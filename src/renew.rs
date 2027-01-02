//! An idle agent with a large context writes down what it knows while the provider still keeps that context; once the provider forgets it, the next message starts a fresh agent with those records. An agent that was never asked is replaced then too; its prompt says that the records may lack something and where the old conversation is.
//!
//! The record `renew:ADDRESS` holds the state (`State`); `on_scan` and `on_message` are all its changes:
//!
//! | state | scan of the watcher | message |
//! |---|---|---|
//! | `Working` (no record) | idle for `idle_min` with a large context: ask, `Asked` | forgotten by the provider, with a large context: `Starting`; else to the agent |
//! | `Asked` | turn ended: `Written`; no turn for `idle_min`: ask again | turn ended: as in `Written`; else as in `Working` |
//! | `Written` | worked since: `Working` | silent for less than `idle_min` or busy: to the agent, `Working`; worked since: as in `Working`; else `Starting` |
//! | `Starting` | cut off (`START_S`): `Working` | waits for the fresh agent; cut off: to the agent, `Working` |
//!
//! | `Replaced` | the task came back to this agent: `Working` | to the fresh agent |
//!
//! A start ends in `Replaced` or, when it failed, in `Working`. An agent that gets no more messages is never replaced.
// Instead of compacting before the cache expires, the agent records tasks, notes and documentation, and a fresh agent inherits them.
// Writing the records refreshes the cache, so the replacement counts from then; the state machine avoids edge cases.

use crate::shared::{GatherExt as _};
use std::collections::BTreeMap;

use serde_json::Value;

use crate::omnigent;
use crate::store::Store;

type Settings = BTreeMap<String, String>;

/// The provider keeps a context for an hour. The request must have read it before that.
const CACHE_MIN: i64 = 60;
const MARGIN_MIN: i64 = 2;
/// Below this a fresh agent costs about what it saves (measured over all agents).
const TOKENS: i64 = 100_000;
/// A start that takes longer than this was cut off.
const START_S: i64 = 300;

const ASK: &str = "Write down now what is not recorded yet: a later message for this task goes to a fresh agent, which has your records but not this conversation.\n\
- Tasks: work left, promised or waited for goes into open items (`amh todo add`, `amh todo replace`), each clear without this conversation, with exact paths, IDs, limits and approvals.\n\
- Knowledge, found out or told to you: facts, decisions with their reasons, dead ends and how things work go into the project's documentation, briefly; without a project, into the open item they concern. Move there what still matters of the notes in your task file.\n\
- Words of the human or your manager that still bind you: word for word in the item they concern, not in general instructions.\n\
- Commit your own finished changes; name unfinished ones and running jobs in an open item.\n\
Check what is already there instead of writing it twice. Start no other work, message nobody, then end your turn.";

fn key(address: &str) -> String {
    format!("renew:{address}")
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum State {
    Working,
    /// Asked for its records at this time, with a context of this size.
    Asked(i64, i64),
    /// It has written them; the session last changed at this time.
    Written(i64),
    /// A fresh agent starts since this time.
    Starting(i64),
    /// The fresh agent has its first prompt and takes all later messages.
    Replaced,
}

impl State {
    fn parse(text: &str) -> Self {
        let mut words = text.split_whitespace();
        let word = words.next().unwrap_or_default();
        let numbers: Vec<i64> = words.filter_map(|word| word.parse().ok()).gather();
        match (word, numbers.as_slice()) {
            ("asked", [at, tokens]) => Self::Asked(*at, *tokens),
            ("written", [at]) => Self::Written(*at),
            ("starting", [at]) => Self::Starting(*at),
            ("replaced", []) => Self::Replaced,
            _ => Self::Working,
        }
    }

    fn text(self) -> String {
        match self {
            Self::Working => String::new(),
            Self::Asked(at, tokens) => format!("asked {at} {tokens}"),
            Self::Written(at) => format!("written {at}"),
            Self::Starting(at) => format!("starting {at}"),
            Self::Replaced => "replaced".to_owned(),
        }
    }

    /// `Asked` whose turn has ended is `Written`; `Written` after more work, and a start that was cut off, are `Working`. Pure.
    fn settled(self, live: &omnigent::Live, now_s: i64) -> Self {
        match self {
            // A turn that ended changes the size; the request alone does not.
            Self::Asked(at, tokens) if live.quiet() && live.tokens.is_some_and(|now| now != tokens) => live.acted_s.filter(|acted_s| *acted_s >= at).map_or(self, Self::Written),
            Self::Written(at) if !live.quiet() || live.acted_s != Some(at) => Self::Working,
            Self::Starting(at) if now_s - at >= START_S => Self::Working,
            // Only an agent whose task came back to it gets here; `follow` finds the fresh one of any other.
            Self::Replaced => Self::Working,
            _ => self,
        }
    }

    /// The state after a scan, and whether the agent is asked now. Pure.
    fn on_scan(self, live: &omnigent::Live, idle_min: i64, least_tokens: i64, now_s: i64) -> (Self, bool) {
        let state = self.settled(live, now_s);
        let may_ask = match state {
            Self::Working => true,
            Self::Asked(at, _) => now_s - at >= idle_min * 60,
            Self::Written(_) | Self::Starting(_) | Self::Replaced => false,
        };
        match may_ask && due(live, idle_min, least_tokens, now_s) {
            true => (Self::Asked(now_s, live.tokens.unwrap_or_default()), true),
            false => (state, false),
        }
    }

    /// The state after a message: `Starting` when a fresh agent gets it, else `Working`, and the agent gets it. Pure.
    // The original agent need not be woken, also without records: the starter prompt, the open items and the working directory are enough.
    fn on_message(self, live: &omnigent::Live, idle_min: i64, least_tokens: i64, now_s: i64) -> Self {
        match self.settled(live, now_s) {
            Self::Starting(at) => Self::Starting(at),
            // Until then the provider still has the old agent's context, so it answers cheaply and knows more.
            Self::Written(at) if now_s - at >= idle_min * 60 => Self::Starting(now_s),
            Self::Working | Self::Asked(..) if !matches!(self, Self::Starting(_)) && forgotten(live, least_tokens, now_s) => Self::Starting(now_s),
            _ => Self::Working,
        }
    }
}

/// Whether an idle agent is asked now: a large context, silent for `idle_min` minutes but not yet so long that the provider forgot it. Pure.
fn due(live: &omnigent::Live, idle_min: i64, least_tokens: i64, now_s: i64) -> bool {
    let (Some(tokens), Some(acted_s)) = (live.tokens, live.acted_s) else {
        return false;
    };
    let silent_s = now_s - acted_s;
    live.quiet() && tokens >= least_tokens && silent_s >= idle_min * 60 && silent_s < (CACHE_MIN - MARGIN_MIN) * 60
}

/// Whether waking this idle agent would make the provider read a large context anew, for more than a fresh agent costs. Pure.
fn forgotten(live: &omnigent::Live, least_tokens: i64, now_s: i64) -> bool {
    live.quiet() && live.tokens.is_some_and(|tokens| tokens >= least_tokens) && live.acted_s.is_some_and(|acted_s| now_s - acted_s >= CACHE_MIN * 60)
}

fn least_tokens(settings: &Settings) -> i64 {
    crate::settings::get(settings, "renew.tokens").parse().unwrap_or(TOKENS)
}

/// `renew.idle_min`; `None`: off.
fn idle_min(settings: &Settings) -> Option<i64> {
    crate::settings::get(settings, "renew.idle_min").parse().ok().filter(|n| *n > 0)
}

fn eligible(settings: &Settings, task: &crate::tasks::Task, guests: &std::collections::BTreeSet<String>) -> bool {
    crate::settings::get(settings, "renew.agents").split(',').any(|entry| crate::roles::fits(entry.trim(), &task.name))
        && !task.name.starts_with("guest_") && !guests.contains(&task.name)
        && task.field("tool") == Some("claude") && crate::work::expects_agent(task)
        && !crate::remote::task_elsewhere(settings, task)
}

/// One pass of the watcher's scan: ask idle Claude agents for their records, and note which have written them.
///
/// Off unless `renew.idle_min` is set; `renew.agents` names the tasks (`*`: all).
pub fn pass(settings: &Settings, store: &Store, now_s: i64) -> Result<Vec<String>, String> {
    let mut log = Vec::new();
    if let Some(database) = store.database()? {
        for address in database.pending_prompts()? {
            if let Err(error) = deliver_first(settings, store, &address) {
                log.push(format!("{address}: first prompt pending: {error}"));
            }
        }
    }
    let Some(idle_min) = idle_min(settings) else {
        return Ok(log);
    };
    let least_tokens = least_tokens(settings);
    let awaited = store.awaited()?;
    let active = store.active()?;
    let guests = crate::guest::guest_tasks(settings, &active);
    for task in active {
        let address = task.address();
        if !eligible(settings, &task, &guests)
            || omnigent::status(settings, address).0 != "ready"
            // It gets a last task instead, and its end.
            || task.items.is_empty() && !crate::settings::get(settings, "last_task.idle_min").is_empty()
        {
            continue;
        }
        let Some(live) = omnigent::live(address) else {
            continue;
        };
        let before = State::parse(&store.record(&key(address))?);
        let (mut state, ask) = before.on_scan(&live, idle_min, least_tokens, now_s);
        if ask {
            let (tokens, acted_s) = (live.tokens.unwrap_or_default(), live.acted_s.unwrap_or_default());
            let sent = match awaited.contains(address) || awaited.contains(&task.name) {
                true => Err("a message waits for it".to_owned()),
                false => omnigent::send_if_idle(settings, address, ASK, acted_s),
            };
            match sent {
                Ok(()) => log.push(format!("{}: asked for its records, idle for {} min with {tokens} tokens", task.name, (now_s - acted_s) / 60)),
                Err(error) => {
                    log.push(format!("{}: idle, not asked for its records: {error}", task.name));
                    state = before;
                }
            }
        } else if matches!(state, State::Written(_)) && state != before {
            log.push(format!("{}: wrote its records; a message after {idle_min} silent min starts a fresh agent", task.name));
        }
        // A message may have changed it meanwhile; that change holds.
        if state != before && !swap(store, address, before, state)? {
            log.push(format!("{}: a message came during the scan", task.name));
        }
    }
    Ok(log)
}

pub fn pending(store: &Store, address: &str) -> Result<bool, String> {
    let Some(db) = store.database()? else { return Ok(false) };
    Ok(db.record(&format!("first:{address}"))?.is_some())
}

fn prompt_path(store: &Store, address: &str) -> std::path::PathBuf {
    store.state_dir.join(format!("first-{}.lock", address.replace('/', "_")))
}

pub struct Pending {
    lock: std::fs::File,
    prompt: String,
    pub message: String,
}

/// Serialize delivery and transfer. After an interrupted POST, allow history to catch up before either.
pub fn take_pending(settings: &Settings, store: &Store, address: &str) -> Result<Option<Pending>, String> {
    if !pending(store, address)? {
        return Ok(None);
    }
    let path = prompt_path(store, address);
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    let Some(db) = store.database()? else { return Ok(None) };
    let name = format!("first:{address}");
    let Some(first) = db.record(&name)? else { return Ok(None) };
    let (prompt, message): (String, String) = serde_json::from_str(&first).map_err(|e| e.to_string())?;
    if lock.metadata().map_err(|e| e.to_string())?.len() != 0 {
        let start = std::time::Instant::now();
        loop {
            if omnigent::saw_prompt(settings, address, &prompt)? {
                db.delete_record(&name)?;
                let _ = std::fs::remove_file(path);
                return Ok(None);
            }
            if start.elapsed() >= std::time::Duration::from_secs(3) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
    Ok(Some(Pending { lock, prompt, message }))
}

/// Before an agent's address: the record by which its first prompt is known again in its history.
pub const PROMPTED: &str = "prompted:";

/// The launcher, watcher after restart and later senders all finish the same prompt first.
pub fn deliver_first(settings: &Settings, store: &Store, address: &str) -> Result<(), String> {
    let Some(first) = take_pending(settings, store, address)? else { return Ok(()) };
    if !store.at(address)?.iter().any(crate::tasks::Task::is_active) {
        return Err("the new task address is not active".to_owned());
    }
    first.lock.set_len(1).map_err(|e| e.to_string())?;
    omnigent::first_prompt(settings, address, &first.prompt)?;
    let database = store.database()?.ok_or("missing first prompt database")?;
    database.set_record(&format!("{PROMPTED}{address}"), &crate::replies::mark_of(&first.prompt))?;
    database.delete_record(&format!("first:{address}"))?;
    let _ = std::fs::remove_file(prompt_path(store, address));
    Ok(())
}

/// Change the state of `address` unless another run changed it first.
fn swap(store: &Store, address: &str, before: State, after: State) -> Result<bool, String> {
    if before == State::Replaced && omnigent::superseded_in(store, address).is_some() {
        return Ok(false);
    }
    // Both callers already imported the row with Store::record.
    let name = key(address);
    match store.database()? {
        Some(database) => database.replace_record_if(&name, &before.text(), &after.text()),
        None => Ok(false),
    }
}

/// What becomes of a message to an agent.
pub enum Next {
    /// It goes to the agent as usual.
    Same,
    /// A fresh agent started with it.
    Started,
    /// Another message has just started this fresh agent.
    Moved(String),
}

/// An unfinished handover reserves its task until it publishes the first prompt or times out.
pub fn starting(store: &Store, address: &str) -> Result<bool, String> {
    let Some(db) = store.database()? else { return Ok(false) };
    let state = State::parse(&db.record(&key(address))?.unwrap_or_default());
    Ok(matches!(state, State::Starting(at) if crate::replies::now_s() - at < START_S))
}

/// The session being replaced and the retry key of the message included in its successor's prompt.
#[derive(Clone, Copy)]
pub struct Handover<'a> {
    pub old: &'a str,
    pub message_key: Option<&'a str>,
    /// Whether the old agent has written its records since it last worked.
    pub wrote: bool,
}

/// Start a fresh agent with the message when the state says so.
pub fn on_message(settings: &Settings, handover: Handover<'_>, current: &Value, text: &str, human: bool) -> Result<Next, String> {
    let Some(idle_min) = idle_min(settings) else {
        return Ok(Next::Same);
    };
    let store = Store::new(settings);
    on_message_in(settings, &store, handover, current, text, human, idle_min)
}

fn on_message_in(settings: &Settings, store: &Store, handover: Handover<'_>, current: &Value, text: &str, human: bool, idle_min: i64) -> Result<Next, String> {
    let address = handover.old;
    loop {
        let before = State::parse(&store.record(&key(address))?);
        // The status GET may have started before another sender handed over.
        if matches!(before, State::Replaced | State::Starting(_))
            && let Some(new) = follow(store, address)
        {
            return Ok(Next::Moved(new));
        }
        let now_s = crate::replies::now_s();
        let live = omnigent::live_of(current);
        let wrote = matches!(before.settled(&live, now_s), State::Written(_));
        let after = match before.on_message(&live, idle_min, least_tokens(settings), now_s) {
            State::Starting(at) if before == State::Starting(at) => continue,
            // A failed turn, or no open task to hand over: the agent itself decides what to do.
            State::Starting(_) if current["status"] != "idle" => State::Working,
            after => after,
        };
        if before == State::Working && after == State::Working {
            return Ok(Next::Same);
        }
        if !swap(store, address, before, after)? {
            continue;
        }
        let task = store.at(address)?.into_iter().find(crate::tasks::Task::is_active);
        return match (after, task) {
            (State::Starting(_), Some(task)) => {
                if !eligible(settings, &task, &crate::guest::guest_tasks(settings, &store.active()?))
                    || !current["harness"].as_str().is_some_and(|name| name.starts_with("claude"))
                {
                    store.set_record(&key(address), "")?;
                    return Ok(Next::Same);
                }
                let handover = Handover { wrote, ..handover };
                start(settings, store, handover, &crate::meant::Meant::of(&task), text, human)
            }
            // Not a handover it was asked to prepare: the agent may serve nobody's task, and gets its message as ever.
            (State::Starting(_), None) if !wrote => {
                store.set_record(&key(address), "")?;
                Ok(Next::Same)
            }
            (State::Starting(_), None) => {
                store.set_record(&key(address), "")?;
                Err(format!("{address} no longer owns an active task; check the recipient"))
            }
            _ => Ok(Next::Same),
        };
    }
}

/// The agent that took over from `address` by this module, through later handovers too; waits for one that is starting, whose first prompt must come first.
///
/// Also follows a conversation moved to another session. After a replacement by hand only the messages of other agents go on: see `heir`.
pub fn follow(store: &Store, address: &str) -> Option<String> {
    follow_inner(store, address, true)
}

/// The dispatcher groups retries by destination but must never wait for a start.
pub fn destination(store: &Store, address: &str) -> Option<String> {
    follow_inner(store, address, false)
}

/// Whether the task of the agent at `address` has a fresh agent that did not take over its messages: what only the old one got, the fresh one does not know.
pub fn replaced_by_hand(store: &Store, address: &str) -> bool {
    omnigent::superseded_in(store, address).is_some() && destination(store, address).is_none()
}

/// The agent that has the task of the replaced agent at `address` now; `None` when no agent has it any more.
pub fn successor(store: &Store, address: &str) -> Option<String> {
    let mut at = address.to_owned();
    let mut seen = std::collections::BTreeSet::new();
    while seen.insert(at.clone()) {
        match omnigent::superseded_in(store, &at) {
            Some(new) => at = new,
            None => return (at != address).then_some(at),
        }
    }
    None
}

/// The agent that gets `text`, sent to the agent at `address`, which was replaced before it read it: what another agent wrote is still to be done.
/// `None` for amh's own words, such as reminders.
pub fn heir(store: &Store, address: &str, text: &str) -> Option<String> {
    sender(text)?;
    successor(store, address)
}

/// The agent that wrote the message `text`; `None` for amh's own words.
pub fn sender(text: &str) -> Option<&str> {
    let sender = text.trim_start().strip_prefix("<agent_message from=\"")?.split('"').next()?;
    (sender != "amh" && !sender.starts_with("job ")).then_some(sender)
}

fn follow_inner(store: &Store, address: &str, wait: bool) -> Option<String> {
    let mut at = address.to_owned();
    let mut seen = std::collections::BTreeSet::new();
    while seen.insert(at.clone()) {
        let new = loop {
            match State::parse(&store.record(&key(&at)).ok()?) {
                State::Replaced => break omnigent::superseded_in(store, &at),
                State::Starting(since) if crate::replies::now_s() - since >= START_S => break omnigent::superseded_in(store, &at),
                State::Starting(_) if wait => std::thread::sleep(std::time::Duration::from_millis(500)),
                _ => break None,
            }
        };
        match new {
            Some(new) => at = new,
            None => break,
        }
    }
    (at != address).then_some(at)
}

fn start(settings: &Settings, store: &Store, handover: Handover<'_>, meant: &crate::meant::Meant, text: &str, human: bool) -> Result<Next, String> {
    let (name, address) = (meant.task(), handover.old);
    let order = omnigent::HUMAN_ORDER.with(|order| order.replace(human || order.get()));
    let new = crate::agents::renew(settings, store, meant, text, handover);
    omnigent::HUMAN_ORDER.with(|set| set.set(order));
    match new {
        Ok(new) => {
            eprintln!("{name}: fresh agent {new} took over from {address} {}", if handover.wrote { "with its records" } else { "without new records" });
            Ok(Next::Started)
        }
        // The old agent still knows everything: better it than nobody.
        Err(error) if omnigent::superseded_in(store, address).is_none() => {
            store.set_record(&key(address), "")?;
            eprintln!("{name}: no fresh agent, the message goes to the old one: {error}");
            Ok(Next::Same)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use crate::shared::{GatherExt as _};
    use super::State::{self, Asked, Replaced, Starting, Working, Written};
    use crate::omnigent::Live;

    const MIN: i64 = 60;

    fn live(tokens: i64, acted_s: i64) -> Live {
        Live { online: false, runner: String::new(), ended: true, jobs: Vec::new(), model: None, tokens: Some(tokens), acted_s: Some(acted_s), asked: false }
    }

    /// The same session with a turn, a question or a background command.
    fn busy(live: &Live) -> [Live; 3] {
        [Live { ended: false, ..live.clone() }, Live { asked: true, ..live.clone() }, Live { jobs: vec!["a command".into()], ..live.clone() }]
    }

    fn scan(state: State, live: &Live, now_s: i64) -> (State, bool) {
        state.on_scan(live, 50, 100_000, now_s)
    }

    fn message(state: State, live: &Live, now_s: i64) -> State {
        state.on_message(live, 50, 100_000, now_s)
    }

    #[test]
    fn a_working_agent_is_asked_while_its_cache_holds() {
        let large = live(150_000, 0);
        let asked: Vec<i64> = (0..120).filter(|minute| scan(Working, &large, minute * MIN).1).gather();
        assert_eq!((asked[0], asked[asked.len() - 1]), (50, 57));
        assert_eq!(scan(Working, &large, 50 * MIN), (Asked(50 * MIN, 150_000), true));
        assert_eq!(scan(Working, &live(99_999, 0), 55 * MIN), (Working, false), "a small context");
        assert!(busy(&large).iter().all(|live| scan(Working, live, 55 * MIN) == (Working, false)));
        assert_eq!(message(Working, &large, 59 * MIN), Working, "the old agent answers from the cache");
        assert_eq!(message(Working, &large, 60 * MIN), Starting(60 * MIN), "never asked, and the cache is gone");
        assert_eq!(message(Working, &live(99_999, 0), 500 * MIN), Working, "a small context is cheap to read again");
        assert!(busy(&large).iter().all(|live| message(Working, live, 500 * MIN) == Working));
    }

    #[test]
    fn an_asked_agent_has_written_only_after_its_turn() {
        let asked = Asked(50 * MIN, 150_000);
        let waits = live(150_000, 0);
        for minute in 50..58 {
            assert_eq!(scan(asked, &waits, minute * MIN), (asked, false), "not asked twice");
        }
        let took_request = live(150_000, 100 * MIN);
        assert_eq!(scan(asked, &took_request, 101 * MIN), (asked, false), "the turn failed");
        assert!(scan(asked, &took_request, 150 * MIN).1, "asked again");
        assert_eq!(message(asked, &took_request, 101 * MIN), Working);
        let ended = live(152_000, 52 * MIN);
        assert_eq!(scan(asked, &ended, 53 * MIN), (Written(52 * MIN), false));
        assert!(busy(&ended).iter().all(|live| scan(asked, live, 53 * MIN) == (asked, false) && message(asked, live, 300 * MIN) == Working));
        assert_eq!(message(asked, &ended, 53 * MIN), Working, "no scan yet, the cache holds");
        assert_eq!(message(asked, &ended, 110 * MIN), Starting(110 * MIN), "no scan yet, the cache is gone");
    }

    #[test]
    fn a_fresh_agent_starts_only_once_the_cache_is_gone() {
        let written = Written(52 * MIN);
        let quiet = live(152_000, 52 * MIN);
        assert_eq!(message(written, &quiet, 101 * MIN), Working, "the old agent answers from the cache");
        assert_eq!(message(written, &quiet, 102 * MIN), Starting(102 * MIN));
        for minute in 52..2000 {
            assert_eq!(scan(written, &quiet, minute * MIN), (written, false), "never asked or replaced without a message");
        }
        let worked = live(160_000, 70 * MIN);
        assert_eq!(scan(written, &worked, 71 * MIN), (Working, false), "somebody used its terminal");
        assert_eq!(message(written, &worked, 105 * MIN), Working, "it worked since, and its cache holds");
        assert!(scan(written, &worked, 120 * MIN).1, "asked again when idle again");
        assert!(busy(&quiet).iter().all(|live| message(written, live, 500 * MIN) == Working));
    }

    #[test]
    fn a_start_is_waited_for_until_it_was_cut_off() {
        let quiet = live(152_000, 0);
        assert_eq!(message(Starting(1000), &quiet, 1299), Starting(1000));
        assert_eq!(scan(Starting(1000), &quiet, 1299), (Starting(1000), false));
        assert_eq!(message(Starting(1000), &quiet, 1300), Working);
        assert_eq!(scan(Starting(1000), &quiet, 1300).0, Working);
    }

    #[test]
    fn all_messages_follow_a_handover_and_other_agents_messages_any_replacement() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-renew-{}", std::process::id()));
        let store = crate::store::Store { root: root.clone(), state_dir: root.join("state") };
        std::fs::create_dir_all(&store.state_dir)?;
        drop(store.lock()?);
        crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
        let run = |id: &str| -> Result<(), String> {
            store.save(&crate::tasks::Task::parse("a.md", &format!("---\nstatus: running\nrunat: omnigent://{id}\npending_task_items: []\n---\n"))?)
        };
        for id in ["1", "2", "3"] {
            run(id)?;
        }
        let follow = |id: &str| super::follow(&store, &format!("omnigent://{id}"));
        assert_eq!(follow("1"), None, "replaced by hand");
        let heir = |id: &str, text: &str| super::heir(&store, &format!("omnigent://{id}"), text);
        let said = crate::work::envelope("b.md", "do it");
        assert_eq!(heir("1", &said).as_deref(), Some("omnigent://3"), "through two replacements");
        assert_eq!(heir("3", &said), None, "not replaced");
        assert_eq!(heir("1", &crate::work::envelope("amh", "a reminder")), None);
        assert_eq!(heir("1", "the human's words have their own way"), None);
        store.set_record("renew:omnigent://2", &Replaced.text())?;
        assert_eq!(follow("2").as_deref(), Some("omnigent://3"));
        store.set_record("renew:omnigent://1", &Replaced.text())?;
        assert_eq!(follow("1").as_deref(), Some("omnigent://3"), "through two handovers");
        let stale = super::on_message_in(&Default::default(), &store, super::Handover { old: "omnigent://1", message_key: None, wrote: false }, &serde_json::json!({"status":"idle"}), "late", false, 50)?;
        assert!(matches!(stale, super::Next::Moved(ref to) if to == "omnigent://3"));
        assert_eq!(follow("1").as_deref(), Some("omnigent://3"), "a delayed status answer cannot undo a handover");
        let (scanned, _) = scan(Replaced, &live(10, 0), 60);
        assert!(!super::swap(&store, "omnigent://1", Replaced, scanned)?, "stale scan must not erase a redirect");
        assert_eq!(follow("1").as_deref(), Some("omnigent://3"));
        store.set_record("renew:omnigent://1", &Starting(crate::replies::now_s() - super::START_S + 2).text())?;
        assert_eq!(follow("1").as_deref(), Some("omnigent://3"), "a cut-off start whose agent runs");
        run("1")?;
        assert_eq!(follow("1"), None, "the task came back");
        store.set_record("renew:omnigent://3", &Replaced.text())?;
        store.save(&crate::tasks::Task::parse("a.md", "---\nstatus: done\nrunat: omnigent://1\npending_task_items: []\n---\n")?)?;
        assert_eq!(follow("2"), None, "a loop of closed agents ends");
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn states_are_read_back_and_nonsense_is_working() {
        for state in [Working, Asked(3, 4), Written(5), Starting(6), Replaced] {
            assert_eq!(State::parse(&state.text()), state);
        }
        for text in ["asked 3", "written", "x 1", "starting x"] {
            assert_eq!(State::parse(text), Working);
        }
    }
}
