//! Every action end to end: find the task files, change them under the lock, reach the agents and the mail, print the result.
//!
//! The decisions and texts are the pure functions of `tasks`, `work`, and `mail`; this module does the input and output around them.

use crate::shared::{GatherExt as _, AddAll as _};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::agents::{self, NewTask};
use crate::mail::{self, Attached, Draft};
use crate::store::Store;
use crate::tasks::{self, Task};
use crate::{decide, guest, omnigent, requests, settings, taskfile, view, watch, work};

pub fn clear_stopped(store: &Store, address: &str) -> Result<(), String> {
    let _phase = crate::store::Phase::new("clear_stopped");
    // Most deliveries go to agents that were never stopped: a record lookup instead of scanning rows. Marks made before the record existed are found once by `index_stopped`.
    if let Some(database) = store.database()?
        && database.record(&format!("stopped:{address}"))?.is_none()
        && database.record("stopped-index:v1")?.is_some()
    {
        return Ok(());
    }
    // Only active tasks whose row names the address (found in SQL), not every task parsed, which would hold the lock long after each delivery.
    let candidates: Vec<Task> = match store.database()? {
        Some(database) => database
            .active_names_mentioning_both(address, "agent_stopped: true")?
            .into_iter()
            .map(|name| store.load(&name))
            .gather::<Result<_, _>>()?,
        None => store.all()?,
    };
    for mut task in candidates
        .into_iter()
        .filter(|task| task.address() == address && task.field("agent_stopped") == Some("true"))
    {
        task.fields.retain(|(key, _)| key != "agent_stopped");
        store.save(&task)?;
    }
    // Forgotten only when no task at the address (of any status) still carries the mark.
    if let Some(database) = store.database()? {
        let still = store.at(address)?.iter().any(|task| task.field("agent_stopped") == Some("true"));
        if !still {
            database.delete_record(&format!("stopped:{address}"))?;
        }
    }
    Ok(())
}

/// Once: remember the address of every active task still marked stopped (for `clear_stopped`'s quick check).
pub fn index_stopped(store: &Store) -> Result<(), String> {
    let Some(database) = store.database()? else {
        return Ok(());
    };
    if database.record("stopped-index:v1")?.is_some() {
        return Ok(());
    }
    let _lock = store.lock()?;
    for name in database.names_mentioning("agent_stopped: true")? {
        let task = store.load(&name)?;
        if task.field("agent_stopped") == Some("true") {
            database.set_record(&format!("stopped:{}", task.address()), "1")?;
        }
    }
    database.set_record("stopped-index:v1", "1")
}

/// Commit dependency releases and delivery intents; the watcher sends them with `deliver_requests`.
pub fn request_effects(store: &Store) -> Result<(), String> {
    let _phase = crate::store::Phase::new("request_effects");
    let database = crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
    let through = database.latest_event_id()?;
    let cursor = database.cursor("request_effects")?;
    if cursor < through {
        // Only requests resolved since the last pass can release a waiter; parsing every task inside the lock on every change is too slow.
        let finding = crate::store::Phase::new("request_effects.subjects_since");
        let resolved = database.subjects_since(cursor, "request resolved")?;
        drop(finding);
        if !resolved.is_empty() {
            let _phase = crate::store::Phase::new("request_effects.unblock");
            let ids: Vec<String> = resolved.iter().map(|(id, ..)| id.clone()).gather();
            let how: BTreeMap<String, String> = resolved.iter().map(|(id, _, evidence)| (id.clone(), evidence.clone())).gather();
            for mut task in store.active_mentioning(&ids)? {
                // Each machine counts its own human's items: `human.md#35` here is not the item another machine's task waits for.
                let ids: Vec<String> = match crate::store::elsewhere(&task) {
                    true => ids.iter().filter(|id| !id.starts_with(&format!("{}#", tasks::HUMAN_TASK))).cloned().gather(),
                    false => ids.clone(),
                };
                let own: Vec<String> = resolved.iter().filter(|(_, actor, _)| actor == task.address()).map(|(id, ..)| id.clone()).gather();
                if requests::unblock(&mut task, &ids, &own, &how)? {
                    store.save(&task)?;
                }
            }
        }
        database.set_cursor("request_effects", through)?;
    }
    Ok(())
}

/// Whether a stored human message in the thread `tag` contains `words`.
/// Only the human's Zulip messages count (`zulip-*.txt`, written by intake alone), and the words must name the main manager.
fn human_wrote_to(store: &Store, tag: &str, words: &str) -> bool {
    let words = words
        .split_whitespace()
        .gather::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if words.len() < 15 || !words.contains("main manager") {
        return false;
    }
    let Ok(entries) = fs::read_dir(store.root.join("manager_mail")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let human = entry.file_name().to_string_lossy().starts_with("zulip-");
        human
            && fs::read_to_string(entry.path()).is_ok_and(|text| {
                text.starts_with(&format!("Subject: [{tag}]"))
                    && text
                        .split_whitespace()
                        .gather::<Vec<_>>()
                        .join(" ")
                        .to_lowercase()
                        .contains(&words)
            })
    })
}

/// Whether the human runs this command: an interactive terminal outside any agent session (scripts and agents' shells have no terminal), or a detached start the human ran.
pub fn human_terminal() -> bool {
    use std::io::IsTerminal;
    match crate::request::var("AMH_HUMAN_STARTED").as_deref() {
        Some("1") => true,
        Some(_) => false,
        None => omnigent::own_address().is_err() && io::stdin().is_terminal(),
    }
}

/// What a closed task left on the machine; empty when nothing.
fn left_running(task: &str) -> String {
    let left = crate::resources::left_by(task);
    if left.is_empty() { String::new() } else { format!("{task} left these running on this machine; stop what nobody needs:\n{}\n", left.join("\n")) }
}

/// Whether the human started this agent: they ran the command, or it carries their quoted message.
fn human_started(quotes_human: bool) -> bool {
    quotes_human || human_terminal()
}

/// Make the end of the new agent's first turn owed to the human, like a reply to a human message; `since_s` is taken before the start, so a fast first turn still counts.
fn owe_first_reply(store: &Store, address: &str, since_s: i64) {
    if let Err(error) = crate::replies::expect_first(&store.state_dir, address.trim(), since_s) {
        eprintln!("amh: the first reply will not be forwarded: {error}");
    }
}

/// Told after a plain `tell human` that asks something: only the urgent channel reaches the human's phone.
const ASK_HINT: &str = "amh: this message asks the human something. Do not ask it again, here or in your final text. If you cannot go on without the answer, record it with `amh todo ask-human 'THE QUESTION' --posted`, which sends the human nothing, and wait for the ID it prints.\n";

/// Whether the unread-merge gate may hold this message back: never a question.
fn gate_applies(body: &str) -> bool {
    !crate::zulip::asks_the_human(body)
}

/// Whether one more plain update would leave the human more than `UNREAD_MAX` unread; `left` are the unread ones it does not replace.
fn too_many_unread(left: &[String]) -> bool {
    left.len() >= crate::zulip::UNREAD_MAX
}

/// The refusal for a plain update while `UNREAD_MAX` earlier ones are unread; it repeats the refused text so it cannot be lost.
fn unread_refusal(left: &[String], body: &str) -> String {
    format!(
        "amh: nothing sent, no item changed: the human has not read {} of your earlier updates, shown below (each starts with its ID, then its text quoted with >), and at most {} may be unread. Send your message again with --replaces zulip:ID for each one it takes the place of, at least one, holding what is still current and needed from those too; one about something else may stay. Drop what is outdated; do not copy old text verbatim.\n{}\nYour refused text, nothing of it was sent (keep every question in it):\n{}",
        left.len(),
        crate::zulip::UNREAD_MAX,
        left.join("\n"),
        body
    )
}

/// What to wait on instead of someone.
const WAIT_HOW: &str = "amh: wait only on a task file (OTHER.md), an item ID (NAME.md#N), or a date (--until 2026-11-20). To wait on the human, give them an item with `amh todo ask-human 'WHAT YOU NEED'` and wait for the ID it prints; to wait on another agent, add an item to its task with `amh task give OTHER.md 'WHAT YOU NEED'` and wait for that item. Without a dependency, do not block: keep the item open.";

/// Post the human's new item `item` in the urgent Zulip channel under the asking task's topic: an item is something the human must do before an agent can go on.
/// Returns whether the thread already showed the question, so that nothing was posted there: `posted` when the asker says so, else as Zulip shows it.
/// A question the thread already shows is not posted again: the human must not be asked the same thing twice.
fn post_human_item(settings: &Settings, task: &Task, item: &str, what: &str, urgent_now: bool, posted: bool) -> bool {
    if !crate::zulip::enabled(settings) {
        return posted;
    }
    let shown = posted || already_asked_within(settings, task.tag(), what).unwrap_or_else(|error| {
        eprintln!("amh: looking for the same question in the thread failed, posting it: {error}");
        false
    });
    // No trailer about item IDs or reply routing: the topic already names the task, and the human's reply there reaches its agent.
    let _ = item;
    let body = format!("{}\n", what.trim());
    if !urgent_now || crate::zulip::urgent_stream(settings).is_none() {
        if !shown && let Err(error) = mail::send(settings, &settings::state_dir(), task.tag(), "", &body, task.address(), &[]) {
            eprintln!("amh: the human's item was not posted in the task's thread: {error}");
        }
        return shown;
    }
    let mut urgent = settings.clone();
    urgent.insert(crate::zulip::URGENT_NOW.to_owned(), "true".to_owned());
    if let Err(error) = mail::send(&urgent, &settings::state_dir(), task.tag(), "", &body, task.address(), &[]) {
        eprintln!("amh: the human's item was not posted in the urgent channel: {error}");
    }
    // The task's own thread gets the item too: the human looks for it there after seeing it in the urgent channel.
    if !shown && let Err(error) = mail::send(settings, &settings::state_dir(), task.tag(), "", &body, task.address(), &[]) {
        eprintln!("amh: the human's item was not posted in the task's own thread: {error}");
    }
    shown
}

/// The open item of `asker` on the human's task that message `body` asks again.
fn repeated_item(store: &Store, asker: &str, body: &str) -> Result<Option<(String, String)>, String> {
    if !store.contains(tasks::HUMAN_TASK)? {
        return Ok(None);
    }
    Ok(requests::read(&store.load(tasks::HUMAN_TASK)?)?
        .into_iter()
        .filter(|r| r.creator == asker && r.stage != requests::Stage::Resolved)
        .map(|r| (r.id, r.text.rsplit_once(" (asked by ").map_or(r.text.as_str(), |(what, _)| what).to_owned()))
        .find(|(_, what)| crate::zulip::asks_same(body, what)))
}

/// Items closed in one call from which on the caller must say what it gives up.
const BULK: usize = 5;
/// Open questions of one task to the human beyond which a new one is refused.
const QUESTIONS: usize = 2;

/// The questions `asker` has open with the human, as `ID: text`, other than `what` itself.
fn open_questions(store: &Store, asker: &str, what: &str) -> Result<Vec<String>, String> {
    if !store.contains(tasks::HUMAN_TASK)? {
        return Ok(Vec::new());
    }
    let same = format!("{} (asked by {asker})", what.trim());
    Ok(requests::read(&store.load(tasks::HUMAN_TASK)?)?
        .into_iter()
        .filter(|r| r.creator == asker && r.stage != requests::Stage::Resolved && !r.text.ends_with(&same))
        .map(|r| format!("{}: {}", r.id, r.text))
        .gather())
}

/// Add an item the human owns, asked by `asker`, to the human's task (made on first use); returns its ID.
fn ask_human(store: &Store, asker: &str, what: &str) -> Result<String, String> {
    let mut human = match store.contains(tasks::HUMAN_TASK)? {
        true => store.load(tasks::HUMAN_TASK)?,
        false => crate::tasks::Task::parse(
            tasks::HUMAN_TASK,
            "---\nstatus: long_running\nrunat: retired\nis_manager: false\npending_task_items: []\n---\nItems the human owns. Agents add them with `amh todo ask-human` and wait for them; the human resolves them with `amh human --done ID`.\n",
        )?,
    };
    let text = format!("{} (asked by {asker})", what.trim());
    let item = match tasks::add_item(&mut human, &text, false)? {
        Some(item) => item,
        None => tasks::open_match(&human, &taskfile::mark(&text, false)?)
            .ok_or("amh: the human's item vanished")?,
    };
    requests::register(&mut human, &item, asker, "amh todo ask-human")?;
    let id = requests::read(&human)?
        .into_iter()
        .find(|r| r.text == item && r.stage != requests::Stage::Resolved)
        .map(|r| r.id)
        .ok_or("amh: the human's item has no request")?;
    store.save(&human)?;
    store.place(&human)?;
    Ok(id)
}

/// Whether the agent that created a request can no longer decide it: its task is gone or closed, its machine is retired, or its session does not run. A task blocked on another machine counts too: nothing runs there for it.
fn creator_gone(settings: &std::collections::BTreeMap<String, String>, store: &Store, creator: &str) -> Result<bool, String> {
    if creator.is_empty() || !creator.ends_with(".md") {
        return Ok(false);
    }
    if !store.contains(creator)? {
        return Ok(true);
    }
    let task = store.load(creator)?;
    if task.field("status") == Some("done") || crate::remote::task_retired(settings, &task) {
        return Ok(true);
    }
    if crate::remote::task_elsewhere(settings, &task) {
        return Ok(task.field("status") == Some("blocked"));
    }
    let state = omnigent::fetched_status(settings, task.address()).0;
    Ok(task.address().is_empty() || !matches!(state, "ready" | "running" | "paused"))
}

/// Release tasks blocked on a task that closed, remind about other blocks and outside waits with backoff, and date undated requests; the watcher calls this every few minutes under the store lock.
/// The task that owns item `id`: first the task its name starts with (`NAME.md#N`), loaded alone; only an item handed to another task (`todo take`) needs the scan of every task.
fn find_owner(store: &Store, id: &str) -> Result<Option<Task>, String> {
    let holds =
        |task: &Task| requests::read(task).is_ok_and(|records| records.iter().any(|r| r.id == id));
    if let Some((name, _)) = id.split_once('#')
        && name.ends_with(".md")
        && name != "TODO.md"
        && store.contains(name)?
    {
        let task = store.load(name)?;
        if holds(&task) {
            return Ok(Some(task));
        }
    }
    Ok(store.all()?.into_iter().find(|task| holds(task)))
}

/// `find_owner`, for item blocks.
fn item_owner(store: &Store, id: &str) -> Result<Option<Task>, String> {
    find_owner(store, id)
}

/// The tasks that own `ids` and, through their blockers, every item those wait on.
fn reachable(store: &Store, ids: &[String]) -> Result<Vec<Task>, String> {
    let mut found: Vec<Task> = Vec::new();
    let mut frontier: Vec<String> = ids.to_vec();
    while let Some(id) = frontier.pop() {
        let Some((name, _)) = id.split_once('#') else {
            continue;
        };
        if !name.ends_with(".md")
            || name == "TODO.md"
            || found.iter().any(|task| task.name == name)
            || !store.contains(name)?
        {
            continue;
        }
        let Some(mut owner) = find_owner(store, &id)? else {
            continue;
        };
        if found.iter().any(|task| task.name == owner.name) {
            continue;
        }
        for record in requests::sync(&mut owner)? {
            frontier.add_all(
                record
                    .blockers
                    .iter()
                    .filter(|b| {
                        !b.starts_with(requests::EXTERNAL) && !b.starts_with(requests::DATE)
                    })
                    .cloned(),
            );
        }
        found.push(owner);
    }
    Ok(found)
}

pub fn maintain(store: &Store) -> Result<Vec<String>, String> {
    let database = crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
    let now = chrono::Utc::now();
    let mut failed = Vec::new();
    // A task with no live Omnigent agent gets no reminders: they could never arrive. One of another machine is reminded by amh there.
    let live = |task: &Task| task.address().starts_with(omnigent::PREFIX) && !crate::store::elsewhere(task);
    // Listed without the store lock; each task then takes it briefly, read fresh, so a pass never holds it for all tasks.
    for task in store.active()?.into_iter().filter(live) {
        let name = task.name.clone();
        let result = store.lock().and_then(|_lock| {
            let fresh = store.load(&name)?;
            if !fresh.is_active() || !live(&fresh) {
                return Ok(());
            }
            maintain_task(store, &database, fresh, now)
        });
        if let Err(error) = result {
            failed.push(format!("{name}: {error}"));
        }
    }
    Ok(failed)
}

/// One task's part of `maintain`.
fn maintain_task(
    store: &Store,
    database: &crate::database::Database,
    mut task: Task,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), String> {
    {
        let added = |id: &str| {
            database
                .first_event_time("request added", id)
                .ok()
                .flatten()
        };
        let mut changed = requests::remind_waits(&mut task, now, added)?;
        // Blocks have no end time: reminders take its place, so an old `blocked_until` field is dropped.
        if task.field("blocked_until").is_some() {
            task.fields.retain(|(key, _)| key != "blocked_until");
            changed = true;
        }
        let on = task.field("blocked_on").unwrap_or_default().to_owned();
        let name = task.name.clone();
        // What a block on a task, an item or a date waits for, and whether it is over; `None` for free text.
        let over = match tasks::block_of(&on) {
            Some(tasks::Block::Task(other)) if store.contains(other)? => {
                Some((store.load(other)?.status() == "done").then(|| format!("{other} is closed")))
            }
            Some(tasks::Block::Item(id)) => {
                let stage = item_owner(store, id)?.and_then(|owner| {
                    requests::read(&owner).ok()?.into_iter().find(|r| r.id == id).map(|r| r.stage)
                });
                match stage {
                    Some(requests::Stage::Resolved) => Some(Some(format!("{id} is resolved"))),
                    Some(_) => Some(None),
                    // Resolved items leave their task's text. One found in neither place is unknown (another machine's, or lost with a database), never "resolved".
                    None if database.resolved_item(id)? => Some(Some(format!("{id} is resolved"))),
                    None => None,
                }
            }
            Some(tasks::Block::Date(at)) => Some((at <= now).then(|| format!("{on} has come"))),
            _ => None,
        };
        match over {
            Some(Some(why)) => {
                let status = match task.status() {
                    "long_running" => "long_running",
                    _ => "running",
                };
                tasks::set_status(&mut task, status, None)?;
                let text = format!(
                    "Your task's block is over ({why}), so it runs again; continue its open items. Closed is not approved: where you need a yes, look for it in the words of whoever had to give it."
                );
                requests::queue(&mut task, &name, &text)?;
                changed = true;
            }
            Some(None) => {}
            None if task.status() == "blocked" => {
                let schedule = task
                    .field(tasks::BLOCK_REMIND)
                    .and_then(requests::parse_schedule);
                let next = match schedule {
                    None => Some(requests::schedule_text(requests::next_reminder(now, 0), 0)),
                    Some((at, n)) if at <= now => {
                        let text = format!(
                            "Your task is still blocked on: {on}. If that is over, set it running (`amh task status {name} running`) and continue; if it waits on another task, block it on that task file instead (`amh task status {name} blocked --on OTHER.md`). Otherwise nothing is needed; the next reminder comes later."
                        );
                        requests::queue(&mut task, &name, &text)?;
                        Some(requests::schedule_text(
                            requests::next_reminder(now, n + 1),
                            n + 1,
                        ))
                    }
                    Some(_) => None,
                };
                if let Some(next) = next {
                    task.fields.retain(|(key, _)| key != tasks::BLOCK_REMIND);
                    task.fields.push((tasks::BLOCK_REMIND.to_owned(), next));
                    changed = true;
                }
            }
            None => {}
        }
        if changed {
            store.save(&task)?;
            store.place(&task)?;
        }
    }
    Ok(())
}

/// The key of a queued notice, the same at each try. With its text, as a restored or new database gives a used number to another notice, which
/// Meta Harness would else drop as a repeat of the old one.
fn notice_key(id: i64, text: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    format!("notice:{id}:{:016x}", hasher.finish())
}

/// Send the queued request notifications; only the watcher calls this, so each message has one sender.
///
/// The network send runs without the amh lock; the lock is taken only to record each delivery.
pub fn deliver_requests(settings: &Settings, store: &Store) -> Result<(), String> {
    let mut database = crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
    let mut failed = Vec::new();
    let mut awakened = Vec::new();
    for message in database.pending_messages("agent")? {
        let to = message["target"]
            .as_str()
            .ok_or("amh: notification lacks recipient")?;
        let text = message["text"]
            .as_str()
            .ok_or("amh: notification lacks text")?;
        let source = message["source"]
            .as_str()
            .ok_or("amh: notification lacks owner")?;
        let id = message["id"].as_i64().ok_or("amh: notification lacks ID")?;
        let now_s = chrono::Utc::now().timestamp();
        let early = message["retry_at"].as_i64().unwrap_or_default() > now_s;
        let waited_for_quota = message["last_error"].as_str().is_some_and(|error| error.contains(omnigent::QUOTA_WAIT));
        if early && !waited_for_quota {
            continue;
        }
        // A notice for a task with no live Omnigent agent (retired, elsewhere, closed) can never arrive, and an outdated one misleads: it is dropped once, with one event.
        let target = match to.ends_with(".md") {
            true => store.load(to).ok(),
            false => None,
        };
        let address = agents::address_of(store, to).unwrap_or_default();
        let dead = !address.starts_with(omnigent::PREFIX)
            || target.as_ref().is_some_and(|task| task.status() == "done" || requests::outdated(task, text));
        // Its agent may be let back long before the next try, and a newer reminder must not overtake it.
        if early && !dead && crate::quota_pause::waiting(&address).is_some() {
            continue;
        }
        let kind = if dead {
            "message dropped"
        } else {
            match omnigent::send_keyed(settings, &address, text, &notice_key(id, text)) {
                Ok(()) => {
                    awakened.push(address.clone());
                    "message delivered"
                }
                Err(error) => {
                    // One event per message: the first failure; later attempts only back off.
                    if message["attempts"].as_i64().unwrap_or_default() == 0 {
                        crate::log::event(
                            &store.state_dir,
                            "message failed",
                            source,
                            serde_json::json!({"to": to, "text": text, "error": error}),
                        )?;
                    }
                    database.defer_message(id, &error, now_s)?;
                    failed.push(format!("{source}: {error}"));
                    continue;
                }
            }
        };
        let _lock = store.lock()?;
        let mut task = store.load(source)?;
        let mut remaining = requests::notifications(&task)?;
        if let Some(at) = remaining
            .iter()
            .position(|queued| queued["to"] == to && queued["text"] == text)
        {
            remaining.remove(at);
        }
        requests::set_notifications(&mut task, remaining);
        let event = crate::log::event_value(
            kind,
            source,
            serde_json::json!({"id":id,"to":to,"text":text,"address":address}),
        );
        database.complete_message(id, &[(task.name.clone(), task.render())], &[event])?;
        drop(_lock);
        store.refresh_exports()?;
    }
    let _lock = store.lock()?;
    for address in awakened {
        clear_stopped(store, &address)?;
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "amh: requests saved; notifications retained for retry: {}",
            failed.join("; ")
        ))
    }
}

fn finish_request(task: &mut Task, item: &str, evidence: &str) -> Result<String, String> {
    let request = requests::finish(task, item, evidence)?;
    if request.stage == requests::Stage::Requested {
        requests::queue(
            task,
            &request.creator,
            &format!(
                "Resolution requested for {}: {}\n{}\nDecide with `amh todo approve {}` or `amh todo reject {} --reason REASON`.",
                request.id, request.text, request.evidence, request.id, request.id
            ),
        )?;
        Ok(String::new())
    } else {
        Ok(request.text)
    }
}

const UNIT: &str = "amh-watch.service";

type Settings = BTreeMap<String, String>;

/// Print to standard output; a reader that went away, as in `amh agent list | head`, does not fail the action.
fn say(text: &str) {
    crate::request::say(text);
}

/// Read a text file as Python's text mode did, so the texts sent on stay the same.
fn read(path: &str) -> Result<String, String> {
    fs::read_to_string(path)
        .map(|text| work::unix_lines(&text))
        .map_err(|error| format!("amh: cannot read {path}: {error}"))
}

/// The text of a message, from TEXT, `--file` or standard input. An empty one is refused, since it means that the caller's
/// input got lost, unless the call carries something else to send (`carries_more`).
fn message_text(text: Option<&str>, file: Option<&str>, carries_more: bool) -> Result<String, String> {
    let body = match (text, file) {
        (Some(text), None) => text.to_owned(),
        (None, Some(file)) => read(file)?,
        (None, None) => io::read_to_string(io::stdin())
            .map(|body| work::unix_lines(&body))
            .map_err(|error| format!("amh: cannot read standard input: {error}"))?,
        _ => return Err("amh: give TEXT or --file, not both".to_owned()),
    };
    if body.trim().is_empty() && !carries_more {
        return Err(format!("amh: nothing sent: {} is empty", file.unwrap_or("the message")));
    }
    Ok(body)
}

/// Run `systemctl --user` with the caller's terminal and return its exit status.
fn systemctl(args: &[&str]) -> Result<u8, String> {
    let mut command = Command::new("systemctl");
    // Agent sessions often lack the variable `systemctl --user` needs to find the user's bus.
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        command.env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"));
    }
    let status = command.arg("--user").args(args).status();
    let status = status.map_err(|error| format!("amh: cannot run systemctl: {error}"))?;
    Ok(status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1))
}

const BATCH_HINT: &str = "This messaged the human by itself. Next time batch: give several items in one call, and when you also have something to tell the human, send it all in one message with `amh tell human --add ITEM --done ITEM`.\n";

/// Email the human at once about the changes one call made to their items on a task; returns the hint to print when an email went out.
// Only items that came from the human are reported to the human; agents' own items are not.
fn report_items(
    settings: &Settings,
    store: &Store,
    task: &Task,
    created: &[String],
    deleted: &[String],
) -> Result<&'static str, String> {
    let text = tasks::changes_text(created, deleted);
    if text.is_empty() {
        return Ok("");
    }
    let sender = format!("{} {}", mail::NOTICE_SENDER, task.address());
    mail::send(
        settings,
        &store.state_dir,
        task.tag(),
        "",
        &text,
        &sender,
        &[],
    )
    .map_err(|error| format!("amh: the items are saved, but {error}"))?;
    Ok(BATCH_HINT)
}

/// Resolve every open item and drop every undelivered message of `name`, so it can be closed; `why` is recorded as the evidence.
pub fn drop_open_work(store: &Store, meant: &crate::meant::Meant, why: &str) -> Result<(), String> {
    let name = meant.task();
    let lock = store.lock()?;
    let mut task = meant.confirm(store, &lock)?.into_task();
    let mut records = requests::sync(&mut task)?;
    for request in &mut records {
        request.stage = requests::Stage::Resolved;
        request.resolved_at = Some(chrono::Utc::now().to_rfc3339());
        request.evidence = why.to_owned();
        request.blockers.clear();
    }
    requests::write(&mut task, &records);
    for item in task.items.clone() {
        tasks::remove_item(&mut task, &item, why)?;
    }
    // An undelivered block keeps its text in the file; only its marker goes, so nothing tries to deliver it later.
    let markers: Vec<usize> = taskfile::pending_blocks(&task.body)
        .into_iter()
        .map(|(at, _)| at)
        .gather();
    let kept: Vec<&str> = task
        .body
        .split('\n')
        .enumerate()
        .filter(|(at, _)| !markers.contains(at))
        .map(|(_, line)| line)
        .gather();
    task.body = kept.join("\n");
    store.save(&task)?;
    // Its questions to the human go with it: they would keep the task open against the human's order to close it.
    if name != tasks::HUMAN_TASK && store.contains(tasks::HUMAN_TASK)? {
        let mut human = store.load(tasks::HUMAN_TASK)?;
        let mut asked = requests::sync(&mut human)?;
        let mut dropped = Vec::new();
        for request in asked.iter_mut().filter(|r| r.creator == name && r.stage != requests::Stage::Resolved) {
            request.stage = requests::Stage::Resolved;
            request.resolved_at = Some(chrono::Utc::now().to_rfc3339());
            request.evidence = why.to_owned();
            request.blockers.clear();
            dropped.push(request.text.clone());
        }
        if !dropped.is_empty() {
            requests::write(&mut human, &asked);
            for item in dropped {
                tasks::remove_item(&mut human, &item, why)?;
            }
            store.save(&human)?;
        }
    }
    store.drop_queued_mail(name)?;
    request_effects(store)?;
    Ok(())
}

/// Said after every `amh tell` that sends.
// Agents tend to restate a sent message in their final text, which the human then reads twice.
const OTHERS_NO_REPEAT: &str = "Never repeat this in your final text.\n";
// The final text is not forwarded but still shows in the session view.
const NO_REPEAT: &str = "amh will not forward your final text, but the human may watch your session, where it still shows: end this turn with at most one short line such as `Sent.`, never a restatement or translation of this message; anything more for the human needs another `amh tell human`.\n";

/// Whether the agent of `task` may message the human: its tool is in `human.writers`, or its model is admitted for that tool.
pub fn writes_to_human(settings: &Settings, task: &Task) -> Result<bool, String> {
    let tool = task.field("tool").unwrap_or_default();
    if settings::allows(settings, "human.writers", tool) {
        return Ok(true);
    }
    // An entry `TOOL:MODEL_PART` admits that tool on matching models only.
    let listed = settings::get(settings, "human.writers");
    let wanted: Vec<&str> = listed
        .split(',')
        .filter_map(|entry| entry.trim().strip_prefix(&format!("{tool}:")))
        .gather();
    let exception = settings::get(
        settings,
        &format!(
            "human.writer_sessions.{}",
            task.address()
                .strip_prefix(omnigent::PREFIX)
                .unwrap_or_default()
        ),
    );
    // `human.writer_tasks.TAG = "TOOL:MODEL"` pins the permission to the task, not the session, so restarts keep it.
    let by_task = settings::get(settings, &format!("human.writer_tasks.{}", task.tag()));
    if wanted.is_empty() && exception.is_empty() && by_task.is_empty() {
        return Ok(false);
    }
    let Some(id) = task.address().strip_prefix(omnigent::PREFIX) else {
        return Ok(false);
    };
    // A slow or failed session lookup must not read as "wrong model" and refuse the agent: retry, then say what failed.
    let path = format!("/v1/sessions/{id}?include_items=false");
    let session = omnigent::api(settings, "GET", &path, None)
        .or_else(|_| omnigent::api(settings, "GET", &path, None))
        .map_err(|error| {
            format!(
                "amh: nothing sent: cannot check which model you run on ({error}); send it again"
            )
        })?;
    let model = omnigent::session_model(&session).unwrap_or_default();
    Ok(wanted.iter().any(|part| model.contains(part))
            || (!model.is_empty() && exception == format!("{}:{tool}:{model}", task.tag()))
            || (!model.is_empty() && by_task == format!("{tool}:{model}")))
}

/// How long a command waits for Zulip to say what the thread already shows before sending anyway.
const UNREAD_CHECK_S: u64 = 15;

/// Run `check` on its own thread and abandon it after `UNREAD_CHECK_S`, so a slow Zulip delays the caller at most that long.
fn zulip_within<T: Send + 'static>(check: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    let (sent, got) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sent.send(check());
    });
    got.recv_timeout(std::time::Duration::from_secs(UNREAD_CHECK_S))
        .unwrap_or_else(|_| Err(format!("Zulip did not answer within {UNREAD_CHECK_S} s")))
}

fn unread_earlier_within(settings: &Settings, tag: &str, replaces: &[String]) -> Result<Vec<String>, String> {
    let (settings, tag, replaces) = (settings.clone(), tag.to_owned(), replaces.to_vec());
    zulip_within(move || crate::zulip::unread_earlier(&settings, &tag, &replaces))
}

fn already_asked_within(settings: &Settings, tag: &str, what: &str) -> Result<bool, String> {
    let (settings, tag, what) = (settings.clone(), tag.to_owned(), what.to_owned());
    zulip_within(move || crate::zulip::already_asked(&settings, &tag, &what))
}

/// Email the human on the caller's thread; returns the receipt and the reminder to merge the caller's earlier unread updates (empty when none).
// The human should get few, combined messages, so callers are pushed to batch and to merge unread ones.
pub fn tell_human(
    settings: &Settings,
    task: &Task,
    subject: &str,
    body: &str,
    replaces: &[String],
    attachments: &[PathBuf],
    urgent: bool,
) -> Result<(String, String), String> {
    let tag = task.tag();
    let zulip = crate::zulip::enabled(settings);
    let mut in_urgent = settings.clone();
    if urgent {
        in_urgent.insert(crate::zulip::URGENT_NOW.to_owned(), "true".to_owned());
    }
    let settings = &in_urgent;
    let sent = mail::send(
        settings,
        &settings::state_dir(),
        tag,
        subject,
        body,
        task.address(),
        attachments,
    );
    let message_id = sent.map_err(|error| format!("amh: {error}"))?;
    if zulip {
        let receipt = format!("Zulip message sent.\nMessage-ID: {message_id}\n{NO_REPEAT}");
        let reminder = zulip_sent_followup(crate::zulip::replace(settings, replaces), || {
            crate::zulip::consolidation_reminder(settings, tag, &message_id)
        })
        .unwrap_or_else(|error| {
            eprintln!("amh: message {message_id} was sent; {error}");
            String::new()
        });
        return Ok((receipt, reminder));
    }
    mail::replace_queued(&settings::state_dir(), &message_id, replaces)
        .map_err(|error| format!("amh: {error}"))?;
    if mail::is_queued(&settings::state_dir(), &message_id) {
        // The emails it replaces stay until it is really sent, so the human loses nothing meanwhile.
        return Ok((
            format!(
                "Email NOT sent yet: Gmail refused it, see the line above. It is queued and the watcher will send it when Gmail allows. Do not send it again.\nMessage-ID: {message_id}\n"
            ),
            String::new(),
        ));
    }
    let reminder = match mail::unread(settings, tag, replaces) {
        Ok(unread) => mail::replace_reminder(&message_id, &unread),
        Err(error) => mail::unread_check_failed(&error),
    };
    Ok((
        format!("Email sent.\nMessage-ID: {message_id}\n{NO_REPEAT}"),
        reminder,
    ))
}

/// Cleanup failure never changes delivery success or requests another copy.
fn zulip_sent_followup(
    cleanup: Result<(), String>,
    reminder: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    cleanup.map_err(|error| format!(
        "earlier-message cleanup failed: {error}. Do not resend or send a merged copy. Report only new information in future updates; retain successful Message-IDs."
    ))?;
    reminder().map_err(|error| {
        format!("checking earlier Zulip updates failed: {error}; do not resend it")
    })
}

/// Run the human's editor on `path` and wait for it to exit.
fn edit(path: &Path) -> Result<(), String> {
    let editor = ["VISUAL", "EDITOR"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|set| !set.is_empty()))
        .unwrap_or_else(|| "vi".to_owned());
    let command = format!("{editor} \"$1\"");
    let edited = Command::new("sh")
        .args(["-c", &command, "sh"])
        .arg(path)
        .status();
    match edited {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => Err(format!(
            "amh: {editor} did not exit cleanly; nothing was taken"
        )),
        Err(error) => Err(format!("amh: cannot run {editor}: {error}")),
    }
}

/// A temporary file for the human to edit, named after what it is for.
fn scratch(purpose: &str) -> PathBuf {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    std::env::temp_dir().join(format!("amh-{}-{purpose}", now.as_nanos()))
}

const NO_WATCHER: &str = "No watcher runs on this machine, so messages to agents wait: start it with `amh manager watch` and keep it running (with systemd: `systemctl --user start amh-watch`)";

/// Text the human types in their editor, below a line that says what to do; refused when left empty.
fn typed(purpose: &str) -> Result<String, String> {
    let path = scratch(purpose);
    let hint = format!("<!-- amh: write your request to {purpose} below this line, then save and quit; leave it empty to do nothing -->\n");
    fs::write(&path, &hint)
        .map_err(|error| format!("amh: cannot write {}: {error}", path.display()))?;
    let text = edit(&path).and_then(|()| {
        fs::read_to_string(&path)
            .map_err(|error| format!("amh: cannot read {}: {error}", path.display()))
    });
    let _ = fs::remove_file(&path);
    match text?.replace(hint.trim_end(), "").trim_start_matches('\n').to_owned() {
        text if text.trim().is_empty() => {
            Err("amh: nothing was typed; nothing was done".to_owned())
        }
        text => Ok(text),
    }
}

/// Queue text from the human for a task's agent, as a stored email is queued: it is delivered within seconds like an email from the human.
fn queue_from_human(
    settings: &Settings,
    store: &Store,
    name: &str,
    text: &str,
    how: &str,
) -> Result<String, String> {
    let prefix = match settings::get(settings, "mail.stored_prefix") {
        "" => "mail",
        prefix => prefix,
    };
    let tag = name.strip_suffix(".md").unwrap_or(name);
    let _lock = store.lock()?;
    // The file may have changed meanwhile, so the block is appended to its current text.
    let mut task = store.load(name)?;
    let mail_name = store_mail(&store.root, prefix, &decide::stored_mail(&format!("[{tag}] {how}"), text))?;
    task.body = decide::queued(&task.body, &mail_name);
    store.queue_mail(None, &task, &mail_name)?;
    let agents = store.agent_addresses()?;
    let agent_at = agents.iter().map(String::as_str).gather();
    let plan = decide::plan(&task, &agent_at, settings::get(settings, "main_manager"));
    if !plan.orphan {
        return Ok(match crate::watch::watcher_runs(&store.state_dir) {
            true => format!("queued for the agent of {name}; the watcher delivers it within seconds\n"),
            false => format!("queued for the agent of {name}, but NOT delivered yet. {NO_WATCHER}\n"),
        });
    }
    let why = if task.status() == "done" { "is closed" } else { "has no agent" };
    let manager = store.at(&plan.target)?.into_iter().find(Task::is_active).map(|task| task.name);
    Ok(match (manager, plan.target.is_empty()) {
        (Some(manager), _) => format!("{name} {why}, so this is queued for its manager instead, {manager}\n"),
        (None, false) => format!("{name} {why}, so this is queued for its manager instead, at {}\n", plan.target),
        (None, true) => format!("{name} {why} and there is no manager to take this: it stays queued until {name} has an agent\n"),
    })
}

/// The record of an item of the human that the agent of task `me` types now.
fn human_source(store: &Store, me: &Task) -> String {
    let latest = crate::database::Database::open(&store.state_dir.join("amh.sqlite3")).and_then(|database| database.human_mail_to(me.address(), 1)).unwrap_or_default();
    requests::typed_by(&me.name, latest.first().map(String::as_str))
}

/// Store a message of the human in a new file of `manager_mail` and return its name; the caller holds the writer lock.
// Each call needs its own file: several `amh say` in the same millisecond must not overwrite one another.
fn store_mail(root: &Path, prefix: &str, text: &str) -> Result<String, String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let failed = |error: io::Error| format!("amh: cannot store what you wrote: {error}");
    // A mistyped `work_logs` must not become a new folder that nobody reads.
    if !root.is_dir() {
        return Err(format!("amh: nothing was sent: the work-log folder {} does not exist; correct `work_logs` in env.toml, or make the folder", root.display()));
    }
    let folder = root.join("manager_mail");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder).map_err(failed)?;
    let mut ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
    loop {
        let name = format!("{prefix}-edit-{ms}.txt");
        match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(folder.join(&name)) {
            Ok(mut file) => return file.write_all(text.as_bytes()).map(|()| name).map_err(failed),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => ms += 1,
            Err(error) => return Err(failed(error)),
        }
    }
}

/// Let the human add to a task file in their editor and queue what they added for the task's agent.
// Like `crontab -e`: edit a copy, and what was appended is sent on close.
fn edit_task(settings: &Settings, store: &Store, name: &str) -> Result<String, String> {
    let before = store.load(name)?.render();
    let copy = scratch(name);
    fs::write(&copy, &before)
        .map_err(|error| format!("amh: cannot write {}: {error}", copy.display()))?;
    let added = loop {
        if let Err(error) = edit(&copy) {
            let _ = fs::remove_file(&copy);
            return Err(error);
        }
        let after = fs::read_to_string(&copy)
            .map_err(|error| format!("amh: cannot read {}: {error}", copy.display()))?;
        match work::appended(&before, &after) {
            Ok(added) => break added,
            Err(problem) => {
                say(&format!(
                    "amh: {problem}. Reopen the copy to fix it? [Y/n] "
                ));
                let mut answer = String::new();
                // At the end of the input nobody can answer, and asking again would never end.
                if !io::stdin().read_line(&mut answer).is_ok_and(|read| read > 0) {
                    return Err(format!("amh: nothing was taken; your edited copy is {}", copy.display()));
                }
                if answer.trim().to_lowercase().starts_with('n') {
                    let _ = fs::remove_file(&copy);
                    return Err("amh: nothing was taken".to_owned());
                }
            }
        }
    };
    let _ = fs::remove_file(&copy);
    match added {
        Some(added) => queue_from_human(
            settings,
            store,
            name,
            &added,
            "added to the task file in the editor",
        ),
        None => Ok("nothing was added\n".to_owned()),
    }
}

/// The short commands for the human; each maps onto the long action it stands for or does a little more.
// Common tasks, such as starting an agent, need few flags.
fn short(values: &Value) -> Result<u8, String> {
    let text = |key: &str| values[key].as_str().filter(|value| !value.is_empty());
    let name = text("task").unwrap_or_default();
    let long = |group: &str, action: &str, more: Value| {
        let mut object = more;
        object["group"] = group.into();
        object["action"] = action.into();
        run(&object)
    };
    match values["action"].as_str().unwrap_or_default() {
        "ls" => long(
            "agent",
            "tree",
            serde_json::json!({"summarize_retired": true, "all": values["all"]}),
        ),
        "view" => long(
            "agent",
            "view",
            serde_json::json!({"who": values["who"], "read_only": values["read_only"]}),
        ),
        "edit" => long("task", "edit", serde_json::json!({"task": name})),
        "release" => {
            let output = match values["rollback"] == true {
                true => crate::release::rollback()?,
                false => {
                    let repo = text("repo")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("."));
                    crate::release::release(&repo, values["hotfix"] == true)?
                }
            };
            say(&output);
            Ok(0)
        }
        "human" => {
            let settings = settings::load().map_err(|message| format!("amh: {message}"))?;
            let store = Store::new(&settings);
            let _lock = store.lock()?;
            let owned = store.contains(tasks::HUMAN_TASK)?;
            match (text("text"), values["done"] == true) {
                (Some(item), true)
                    if owned && let Some(id) = requests::human_item(&store.load(tasks::HUMAN_TASK)?, item)? =>
                {
                    let mut human = store.load(tasks::HUMAN_TASK)?;
                    requests::finish(&mut human, &id, "the human resolved it")?;
                    store.save(&human)?;
                    request_effects(&store)?;
                    drop(_lock);
                    if let Err(error) = crate::watch::tell_human_items(&settings, &store) {
                        eprintln!("amh: the human-items watcher was not told yet (the next scan will): {error}");
                    }
                }
                (Some(item), true) => store.list_remove(item)?,
                (Some(item), false) => store.list_add(item, "human pending")?,
                (None, _) => {
                    say(&store.list_entries("human pending")?);
                    if owned {
                        say(&requests::listed(&mut store.load(tasks::HUMAN_TASK)?)?);
                    }
                }
            }
            Ok(0)
        }
        // Lets an agent in a long conversation with the human hand other work on with little effort. A message arriving meanwhile
        // is no real race: what is forwarded is the latest message the agent has read.
        "forward" => {
            let settings = settings::load().map_err(|message| format!("amh: {message}"))?;
            let store = Store::new(&settings);
            let me = match (text("task_file"), omnigent::own_address()) {
                (None, Ok(address)) => address,
                (named, _) => store.own(named)?.address().to_owned(),
            };
            let who = text("who").unwrap_or_default();
            if crate::remote::topic_for(&settings, &store, who)?.is_none() && agents::address_of(&store, who)? == me {
                return Err("amh: that is you; nothing was forwarded".to_owned());
            }
            let n = text("last").and_then(|n| n.parse().ok()).unwrap_or(1);
            let database = crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
            let mut parts = Vec::new();
            for name in database.human_mail_to(&me, n)? {
                let stored = fs::read_to_string(store.root.join("manager_mail").join(&name))
                    .map_err(|error| format!("amh: nothing was forwarded: cannot read {name}: {error}"))?;
                parts.push(decide::human_words(&name, &stored));
            }
            if parts.is_empty() {
                return Err("amh: nothing was forwarded: amh delivered no message of the human to you. If the human typed into your session, pass the words on with `amh tell agent WHO --human`".to_owned());
            }
            let given = |key: &str| values[key].as_array().into_iter().flatten().filter_map(Value::as_str).gather::<Vec<_>>();
            let from = store.own(text("task_file")).map_or_else(|_| me.clone(), |task| task.name);
            let words = decide::forwarded(&from, &parts.join("\n\n"), &given("fact"), &given("attach"));
            long("tell", "agent", serde_json::json!({"who": who, "human": true, "task_file": values["task_file"], "attach": values["attach"],
                "text": words}))?;
            say(&format!("Sent to {who}, which answers the human:\n{words}\n"));
            Ok(0)
        }
        "say" => {
            let settings = settings::load().map_err(|message| format!("amh: {message}"))?;
            let store = Store::new(&settings);
            store.load(name)?;
            let said = match text("text") {
                Some(said) if said.trim().is_empty() => return Err("amh: the message is empty; nothing was sent".to_owned()),
                Some(said) => format!("{}\n", said.trim_end()),
                None => typed(name)?,
            };
            say(&queue_from_human(
                &settings,
                &store,
                name,
                &said,
                "said with amh say",
            )?);
            Ok(0)
        }
        "new" => {
            let settings = settings::load().map_err(|message| format!("amh: {message}"))?;
            let store = Store::new(&settings);
            let goal = match text("goal") {
                Some(goal) => goal.to_owned(),
                None => typed(name)?,
            };
            let here = Ok::<_, std::io::Error>(crate::request::cwd())
                .map_err(|error| format!("amh: cannot tell the current directory: {error}"))?;
            let new = NewTask {
                account: None,
                name,
                workdir: &here.to_string_lossy(),
                goal: &goal,
                manager: settings::get(&settings, "main_manager"),
                tool: text("tool"),
                model: None,
                effort: None,
                as_manager: values["as_manager"].as_bool().unwrap_or(false),
                long_running: false,
                email: None,
                lines: None,
            };
            say(&format!(
                "{} started at {}\n",
                name,
                agents::start_task(&settings, &store, &new)?
            ));
            Ok(0)
        }
        "stop" => {
            let settings = settings::load().map_err(|message| format!("amh: {message}"))?;
            let store = Store::new(&settings);
            let found = store.load(name)?;
            // Asked before anything is closed: an agent that cannot be stopped would go on, with nothing left that shows it.
            if found.address().starts_with(omnigent::PREFIX)
                && let Err(error) = omnigent::api(&settings, "GET", &format!("/v1/sessions/{}?include_items=false", omnigent::session(found.address())?), None)
                && error.contains("Omnigent is unreachable")
            {
                return Err(format!("amh: nothing was closed, and the agent of {name} may still run: {error}\nTry again when Omnigent answers; `amh task close {name} --agent-gone` closes the task without stopping an agent"));
            }
            let undelivered =
                taskfile::pending_blocks(&found.body).len() + store.queued_mail(name)?.len();
            if !found.items.is_empty() || undelivered > 0 {
                let listed: String = found
                    .items
                    .iter()
                    .map(|item| format!("  - {item}\n"))
                    .gather();
                say(&format!(
                    "{name} still has {} open item(s) and {undelivered} undelivered message(s):\n{listed}Close it anyway? [y/N] ",
                    found.items.len()
                ));
                let mut answer = String::new();
                let _ = io::stdin().read_line(&mut answer);
                if !answer.trim().to_lowercase().starts_with('y') {
                    return Err("amh: nothing was closed".to_owned());
                }
                drop_open_work(&store, &crate::meant::Meant::of(&found), "the human closed the task with amh stop")?;
            }
            let at = agents::close_task(&settings, &store, &crate::meant::Meant::of(&found), !found.address().starts_with(omnigent::PREFIX), false, false)?;
            say(&format!("closed {name} at {at}\n{}", left_running(name)));
            Ok(0)
        }
        "log" => {
            let settings = settings::load().map_err(|message| format!("amh: {message}"))?;
            let store = Store::new(&settings);
            let at = store.load(name)?.address().to_owned();
            let n = text("lines").and_then(|n| n.parse().ok()).unwrap_or(60);
            // Only the end of each log is read: 4 MB, or 64 MB when that holds fewer than `n` lines about the task.
            // The command must answer fast.
            let read = |bytes: u64| {
                let tail = |file: &str| tail(&store.state_dir.join(file), bytes);
                work::task_log(
                    &tail("amh-watch.log"),
                    &tail("amh-actions.log"),
                    name,
                    &at,
                    n,
                )
            };
            let mut found = read(4 << 20);
            if found.lines().count() < n {
                found = read(64 << 20);
            }
            let database = store.state_dir.join("amh.sqlite3");
            let events = match database.exists() {
                true => crate::database::Database::open(&database)?.task_events(name, n)?,
                false => Vec::new(),
            };
            say(&work::with_events(&found, &events, n));
            Ok(0)
        }
        other => Err(format!("amh: no short command {other}")),
    }
}

/// For `amh ls`: the agents that failed or are gone by the watcher's last scan, since the list itself shows only what is recorded, and whether a watcher runs at all; empty when all is well.
fn broken_note(settings: &Settings, store: &Store) -> Result<String, String> {
    if !crate::watch::watcher_runs(&store.state_dir) {
        return Ok(format!("\n{NO_WATCHER}\n"));
    }
    let Some(states) = omnigent::saved_states(&store.state_dir) else { return Ok(String::new()) };
    let broken = store.active()?.into_iter().filter(|task| {
        work::expects_agent(task) && !crate::remote::task_elsewhere(settings, task) && !crate::remote::task_retired(settings, task)
    });
    let lines: Vec<String> = broken
        .filter_map(|task| {
            let (state, evidence) = states.get(task.address()).filter(|(state, _)| matches!(*state, "error" | "missing"))?;
            let why = omnigent::why_failed(evidence);
            Some(format!("  {}: {state}: {}\n", task.name, why.chars().take(200).gather::<String>()))
        })
        .gather();
    Ok(if lines.is_empty() { String::new() } else { format!("\nNOT WORKING (look with `amh view NAME`):\n{}", lines.concat()) })
}

/// Serve agent states from the watcher's last scan (refreshed every minute) instead of one Omnigent request per session; a note when that scan is over a minute old.
fn saved_scan_note(store: &Store) -> String {
    match omnigent::use_saved_scan(&store.state_dir) {
        Some(age_s) if age_s > 60 => {
            format!("(agent states from the watcher's scan {age_s} s ago)\n")
        }
        Some(_) => String::new(),
        None => "(no watcher scan saved; asking Omnigent per session)\n".to_owned(),
    }
}

/// The last `bytes` of a file, from its first whole line; empty when it cannot be read.
fn tail(path: &Path, bytes: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let size = file.metadata().map_or(0, |meta| meta.len());
    let start = size.saturating_sub(bytes);
    let mut raw = Vec::new();
    if file
        .seek(SeekFrom::Start(start))
        .and_then(|_| file.read_to_end(&mut raw))
        .is_err()
    {
        return String::new();
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    match start {
        0 => text,
        _ => text
            .split_once('\n')
            .map_or(String::new(), |(_, rest)| rest.to_owned()),
    }
}

/// Email an answer to the guest alone, on the thread of the stored guest email `mail_name`; returns what to print.
fn tell_guest(
    settings: &BTreeMap<String, String>,
    store: &Store,
    task_file: Option<&str>,
    mail_name: &str,
    file: &str,
    images: &[&str],
    attach: &[&str],
) -> Result<String, String> {
    let read = |path: &Path| {
        fs::read_to_string(path)
            .map_err(|error| format!("amh: cannot read {}: {error}", path.display()))
    };
    let body = read(Path::new(file))?;
    if body.trim().is_empty() {
        return Err(format!("amh: nothing sent: {file} is empty"));
    }
    let name = Path::new(mail_name).file_name().unwrap_or_default();
    // Each guest's messages live in that guest's own folder; the answer goes back to that guest only.
    let view = guest::profile_of_stored(settings, &store.root, &name.to_string_lossy())
        .ok_or_else(|| format!("amh: no guest's mail folder holds {}", name.to_string_lossy()))?;
    // Guests share no tasks or agents: only that guest's agent, or an agent it started, answers that guest.
    if guest::profiles(settings).len() > 1 {
        let caller = store.own(task_file)?;
        let tasks = store.active()?;
        let mine = guest::subtree(&[guest::task_name(&view)], &tasks);
        if !mine.contains(&caller.name) {
            return Err(format!("amh: {} is not one of {}'s agents, so it cannot answer this guest", caller.name, guest::task_name(&view)));
        }
    }
    let settings = &view;
    let stored = read(&store.root.join(guest::mail_dir(settings)).join(name))?;
    let plan = guest::reply_plan(&stored, &body)?;
    // A guest post from Zulip is answered in its channel and topic.
    if !attach.is_empty() {
        let caller = store.own(task_file)?;
        let origin = guest::zulip_origin(&stored);
        let files = guest::attachments(settings, &caller, origin.as_ref().map(|(s, t)| (s.as_str(), t.as_str())), attach)?;
        let (stream, topic) = origin.ok_or("amh: --attach works only for Zulip replies")?;
        let id = guest::reply_with_files(
            &body,
            &files,
            &mut |file| crate::zulip::upload_bytes(settings, &file.name, &file.data),
            &mut |content| crate::zulip::post_in(settings, &stream, &topic, content),
        )
        .map_err(|error| format!("amh: {error}"))?;
        return Ok(format!("Posted to the guest in Zulip channel {stream} with {} file(s).\nMessage-ID: {id}\n", files.len()));
    }
    if let Some((stream, topic)) = guest::zulip_origin(&stored) {
        if !images.is_empty() {
            return Err("amh: images in Zulip answers to guests are not supported yet; describe them in words".to_owned());
        }
        let id = crate::zulip::post_in(settings, &stream, &topic, &body).map_err(|error| format!("amh: {error}"))?;
        return Ok(format!("Posted to the guest in Zulip channel {stream}.\nMessage-ID: {id}\n"));
    }
    let mut attachments = Vec::new();
    for image in images {
        let path = Path::new(image);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        attachments.push(Attached {
            name: name.into_owned(),
            kind: guest::image_kind(image)?.to_owned(),
            data: fs::read(path).map_err(|error| format!("amh: cannot read {image}: {error}"))?,
        });
    }
    // The reply goes to the guest who sent the email answered.
    let to = guest::sender_of(&stored, &guest::addresses(settings)).ok_or("amh: no guest address is set")?;
    let to = to.as_str();
    let draft = Draft {
        from: settings::get(settings, "mail.agent_address"),
        to,
        subject: &plan.subject,
        body: &body,
        reply_to: &plan.reply_to,
        references: &plan.references,
        sender: "",
        attachments: &attachments,
    };
    let message_id = mail::new_id();
    let raw = mail::compose(&draft, &message_id).map_err(|error| format!("amh: {error}"))?;
    mail::deliver(settings, to, &raw).map_err(|error| format!("amh: {error}"))?;
    Ok(format!(
        "Email sent to the guest.\nMessage-ID: {message_id}\n"
    ))
}

/// Run one action from the parsed command line: a JSON object of `group`, `action`, and the action's values. Returns the exit status, or the refusal to print.
pub fn run(values: &Value) -> Result<u8, String> {
    let text = |key: &str| values[key].as_str().filter(|value| !value.is_empty());
    let need = |key: &str| values[key].as_str().unwrap_or_default();
    let flag = |key: &str| values[key].as_bool().unwrap_or(false);
    let many = |key: &str| -> Vec<&str> {
        let given = values[key].as_array().into_iter().flatten();
        given.filter_map(Value::as_str).gather()
    };
    let action = (need("group"), need("action"));
    if action == ("short", "daemon") {
        return Ok(crate::daemon::run());
    }
    if action == ("short", "keywords") {
        let table = crate::decide::keywords();
        if flag("json") {
            println!("{table}");
        } else {
            for row in table.as_array().into_iter().flatten() {
                let spellings: Vec<&str> = row["spellings"].as_array().into_iter().flatten().filter_map(Value::as_str).gather();
                println!("{}: {}\n  {}\n  {}", row["id"].as_str().unwrap_or_default(), spellings.join(" | "), row["does"].as_str().unwrap_or_default(), row["does_zh"].as_str().unwrap_or_default());
            }
        }
        return Ok(0);
    }
    if action.0 == "short" {
        return short(values);
    }
    if action.0 == "resources" {
        return crate::resources::act(values);
    }
    match action {
        ("agent", "view") => {
            println!("{}", view::open(need("who"), flag("read_only"))?);
            return Ok(0);
        }
        ("manager", "watch") => {
            crate::daemon::limit_arenas();
            return Ok(watch::run());
        }
        ("quota", "serve") => return Ok(crate::quota_observer::serve(flag("live"))),
        _ => {}
    }
    let settings = settings::load().map_err(|message| format!("amh: {message}"))?;
    let store = Store::new(&settings);
    let failed = |error: String| format!("amh: {error}");
    let output = match action {
        ("tell", "nobody") => "amh: the text you end this turn with goes to nobody\n".to_owned(),
        ("tell", "manager") => {
            let task = store.own(text("task_file"))?;
            let state = match (flag("blocked"), flag("done")) {
                (true, _) => "blocked",
                (_, true) => "done",
                _ => "",
            };
            let body = message_text(text("text"), text("file"), false)?;
            let (manager, message) = work::manager_message(&task, &body, state)?;
            // A manager recorded by task name that this machine lacks is on another machine (e.g. that machine's own
            // manager reporting to `main_manager.md`, whose session address changes on rotation): go through Zulip.
            if let Some(topic) = crate::remote::topic_for(&settings, &store, manager)? {
                // `message` already carries the envelope naming this agent.
                let id = crate::remote::post(&settings, &topic, &message).map_err(failed)?;
                say(&format!(
                    "{manager} is not on this machine: sent to your manager through Zulip as zulip:{id}; do not send it again\n"
                ));
                say(OTHERS_NO_REPEAT);
                return Ok(0);
            }
            match agents::report(&settings, &store, manager, &message, !state.is_empty())
                .map_err(failed)?
            {
                Some(sink) => format!(
                    "recorded in {sink}, which your manager reads; it is not woken. Do not send it again. Only a blocker (--blocked) or your final result (--done) wakes your manager\n"
                ),
                None => format!("message sent to your manager; do not send it again\n{OTHERS_NO_REPEAT}"),
            }
        }
        ("tell", "human") => {
            let body = message_text(text("text"), text("file"), ["add", "done", "attach"].iter().any(|name| !many(name).is_empty()))?;
            let mut lock = store.lock()?;
            let mut task = store.own(text("task_file"))?;
            if !writes_to_human(&settings, &task)? {
                return Err(format!(
                    "amh: nothing sent: the human reads only agents running on {}, and you run on {}. Send what the human should hear to your manager with `amh tell manager` (details in a file); your manager writes to the human. Change your items with `amh todo`.",
                    settings::get(&settings, "human.writers"),
                    task.field("tool").unwrap_or_default()
                ));
            }
            // Unread updates should not pile up: a new message replaces earlier ones, keeping only what is still current and needed.
            // Up to `zulip::UNREAD_MAX` may be unread; beyond that nothing is sent and no item changes until the new message replaces earlier ones.
            // An emergency is never held back.
            // A report (subject naming a report channel, e.g. "Re: weekly digest") goes to its own channel and never adds to the task's unread updates.
            let reports_to_channel = !settings::get(
                &settings,
                &format!("zulip.report_streams.{}", mail::bare(text("subject").unwrap_or_default()).trim()),
            )
            .is_empty();
            // A question is never held back: a refused question gets lost.
            if crate::zulip::enabled(&settings) && !flag("email") && !flag("urgent") && !reports_to_channel && gate_applies(&body) {
                let replaces: Vec<String> = many("replaces").into_iter().map(str::to_owned).gather();
                // This Zulip check is made without the store lock, so one slow Zulip reply cannot stall every amh call, and it is
                // given up after UNREAD_CHECK_S: the check only advises.
                drop(lock);
                let checked = unread_earlier_within(&settings, task.tag(), &replaces);
                lock = store.lock()?;
                task = store.own(text("task_file"))?;
                match checked {
                    Ok(left) if too_many_unread(&left) => return Err(unread_refusal(&left, &body)),
                    Ok(_) => {}
                    Err(error) => eprintln!("amh: checking earlier unread updates failed, sending anyway: {error}"),
                }
            }
            // An emergency is never held back, and a message that replaces others may have to repeat their question.
            if crate::zulip::enabled(&settings) && !flag("email") && !flag("urgent") && !reports_to_channel && many("replaces").is_empty()
                && let Some((id, what)) = repeated_item(&store, &task.name, &body)?
            {
                drop(lock);
                let shown = already_asked_within(&settings, task.tag(), &what);
                lock = store.lock()?;
                task = store.own(text("task_file"))?;
                match shown {
                    Ok(true) => {
                        return Err(format!(
                            "amh: nothing sent, no item changed: this asks again what the human already sees in your thread and has not answered ({id}: {what}). Send your message without that question; it stays open. Your refused text:\n{body}"
                        ));
                    }
                    Ok(false) => {}
                    Err(error) => eprintln!("amh: looking for the same question in the thread failed, sending anyway: {error}"),
                }
            }
            let mut added = Vec::new();
            for item in many("add") {
                if let Some(item) = tasks::add_item(&mut task, item, true)? {
                    let typed = human_source(&store, &task);
                    requests::register(&mut task, &item, "human", &format!("amh tell human --add; {typed}"))?;
                    added.push(item);
                }
            }
            let mut done = Vec::new();
            for item in many("done") {
                let finished = finish_request(&mut task, item, text("evidence").unwrap_or_default())?;
                if !finished.is_empty() {
                    done.push(finished);
                }
            }
            if !many("add").is_empty() || !many("done").is_empty() {
                store.save(&task)?;
            }
            drop(lock);
            // The item changes made by this same call go out in this email, under the agent's own text.
            let body = tasks::with_changes(&body, &tasks::changes_text(&added, &done));
            let replaces: Vec<String> = many("replaces").into_iter().map(str::to_owned).gather();
            let attach: Vec<PathBuf> = many("attach").into_iter().map(PathBuf::from).gather();
            // `--email` sends this one message by email.
            let mut by_email = settings.clone();
            by_email.insert("human.transport".to_owned(), "email".to_owned());
            // The thread is set by the task name, for Zulip and email alike, so no title is needed. --subject stays accepted for
            // old callers; only a subject that names a report stream is kept.
            let given = text("subject").unwrap_or_default();
            let report_stream = format!("zulip.report_streams.{}", mail::bare(given).trim());
            let subject = if settings::get(&settings, &report_stream).is_empty() { "" } else { given };
            let (receipt, reminder) = tell_human(
                if flag("email") { &by_email } else { &settings },
                &task,
                subject,
                &body,
                &replaces,
                &attach,
                flag("urgent"),
            )?;
            say(&receipt);
            say(&reminder);
            // A message that unblocks the human's decision should be urgent: a question in a plain update does not reach their phone.
            if !flag("urgent") && crate::zulip::asks_the_human(&body) {
                say(ASK_HINT);
            }
            let _lock = store.lock()?;
            // A task with its own channel ([zulip.task_streams]) is not lifted to the top: that channel already notifies, and the
            // human's ranking holds.
            if flag("urgent")
                && crate::zulip::task_stream(&settings, task.tag()).is_none()
                && let Some(id) = receipt
                    .lines()
                    .find_map(|line| line.strip_prefix("Message-ID: "))
            {
                crate::urgent::mark(&store, task.tag(), id.trim())?;
                say(
                    "Marked urgent: your task is listed first until the human reads this message.\n",
                );
            }
            request_effects(&store)?;
            match done.is_empty() {
                true => String::new(),
                false => tasks::close_hint(&task).to_owned(),
            }
        }
        ("tell", "agent") => {
            let message = message_text(text("text"), text("file"), ["attach"].iter().any(|name| !many(name).is_empty()))?;
            let attached: Vec<String> = many("attach").into_iter().map(str::to_owned).gather();
            let attached = crate::agent_files::checked(&attached).map_err(|e| format!("amh: {e}"))?;
            // A task this machine does not have is on another machine: the message goes there through the agents' Zulip channel (`remote`).
            if let Some(topic) = crate::remote::topic_for(&settings, &store, need("who"))? {
                let mut message = message;
                for (path, size) in &attached {
                    let (name, url) = crate::zulip::upload(&settings, path).map_err(failed)?;
                    message += &format!("\n{}", crate::agent_files::upload_line(&name, &url, *size));
                }
                let from = omnigent::own_address()
                    .ok()
                    .or_else(|| text("from").or(text("task_file")).map(str::to_owned))
                    .ok_or("amh: a script that is no agent passes --from NAME")?;
                let id = crate::remote::post(&settings, &topic, &work::envelope(&from, &message)).map_err(failed)?;
                say(&format!("{} is not on this machine: sent through Zulip as zulip:{id}\n", need("who")));
                say(OTHERS_NO_REPEAT);
                return Ok(0);
            }
            let to = agents::address_of(&store, need("who"))?;
            // Scheduled scripts tied to amh are not supported yet.
            // Until that exists, a script that is no agent names itself with --from.
            let from = match (omnigent::own_address(), text("from")) {
                (Ok(address), _) => address,
                (Err(_), Some(script)) => format!("script {script}"),
                (Err(_), None) => {
                    // `--task-file` names the caller when the session identity is unknown.
                    let task = store.own(text("task_file")).map_err(|error| {
                        format!("{error}; a script that is no agent passes --from NAME")
                    })?;
                    if task.address().is_empty() {
                        return Err(format!(
                            "amh: caller task {} has no runat address; restart its agent or pass --from NAME for a script that is no agent",
                            task.name
                        ));
                    }
                    task.address().to_owned()
                }
            };
            // On this machine the files are copied to the same kind of private folder a remote receiver gets.
            let mut message = message;
            // An agent addressed directly may run on another machine, where a path on this one means nothing: upload then.
            if !attached.is_empty() && omnigent::lives_elsewhere(&settings, &to)? {
                for (path, size) in &attached {
                    let (name, url) = crate::zulip::upload(&settings, path).map_err(failed)?;
                    message += &format!("\n{}", crate::agent_files::upload_line(&name, &url, *size));
                }
            } else if !attached.is_empty() {
                let id = format!("local-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default());
                let dir = crate::agent_files::received_dir(&settings::state_dir(), &id).map_err(|e| format!("amh: {e}"))?;
                for (path, size) in &attached {
                    let bytes = fs::read(path).map_err(|e| format!("amh: cannot read {}: {e}", path.display()))?;
                    let saved = crate::agent_files::save(&dir, &crate::agent_files::plain_name(path), &bytes).map_err(|e| format!("amh: {e}"))?;
                    message += &format!("\n{}", crate::agent_files::saved_line(&saved, *size));
                }
            }
            let relayed = flag("human") || decide::relays_human(&message);
            let sent_s = crate::replies::now_s();
            let message = work::envelope(&from, &message);
            // The human's words release a held agent, relayed or direct.
            if relayed && let Some(why) = omnigent::held(&to) {
                omnigent::set_hold(&to, None)?;
                eprintln!("amh: released {to} (held: {why}) for the human's relayed message");
            }
            // Inside amhd the message becomes an outbox row and the caller does not wait for Omnigent; a held agent is still refused.
            if crate::request::serving() && std::env::var("AMHD_OUTBOX").as_deref() != Ok("0") {
                if let Some(why) = omnigent::held(&to) {
                    return Err(format!("amh: {to} is held ({why}); keep requests pending"));
                }
                crate::daemon::outbox::enqueue(&settings::state_dir(), &to, &message, &from)?;
                if !decide::quotes_human(&message)
                    && let Some(why) = crate::quota_pause::waiting(&to)
                {
                    say(&format!("{} waits for quota, as a low-priority task ({why}): the message is queued and arrives by itself later; do not send it again.\n", need("who")));
                }
            } else {
                // A tell to an agent whose runner is down must not wait in the machine-wide start queue, where a caller's `timeout`
                // loses the message. Ask for a start slot without waiting; with none free the message becomes an outbox row that the
                // watcher's outbox worker sends once a slot frees.
                omnigent::NO_WAIT.store(true, std::sync::atomic::Ordering::Relaxed);
                let sent = omnigent::send(&settings, &to, &message);
                omnigent::NO_WAIT.store(false, std::sync::atomic::Ordering::Relaxed);
                match sent {
                    Err(error) if error == omnigent::NO_SLOT => {
                        // A state without the outbox table (amhd never migrated it) waits for the slot as before.
                        if let Err(error) = crate::daemon::outbox::enqueue(&settings::state_dir(), &to, &message, &from) {
                            eprintln!("{error}; waiting for a start slot instead");
                            omnigent::send(&settings, &to, &message).map_err(failed)?;
                        } else {
                            eprintln!("amh: {to} is down and no agent start slot is free now; the message is queued and the watcher delivers it when one frees");
                        }
                    }
                    sent => sent.map_err(failed)?,
                }
            }
            // A relayed human message is answered like one sent directly: the agent's end-of-turn text goes to the human.
            if relayed && let Err(error) = crate::replies::expect(&store.state_dir, &to, sent_s) {
                eprintln!("amh: the reply to the relayed human message will not be forwarded: {error}");
            }
            say(OTHERS_NO_REPEAT);
            // The writer lock is taken only when there is something to write: a stopped mark to clear, or routed mail to hand over.
            let stopped = store
                .active_mentioning(std::slice::from_ref(&to))?
                .iter()
                .any(|task| task.address() == to && task.field("agent_stopped") == Some("true"));
            // Routed mail belongs to the task that handles it.
            let routed = need("who").ends_with(".md") && !decide::routed_names(&message).is_empty();
            if stopped || routed {
                let _lock = store.lock()?;
                if stopped {
                    clear_stopped(&store, &to)?;
                }
                if routed {
                    hand_over_mail(&store, text("task_file"), need("who"), &message)?;
                }
            }
            String::new()
        }
        // A new guest topic starts its own agent only once something is posted in it, so the guest agent needs a way to open one.
        ("tell", "guest") if text("topic").is_some() => {
            let task = store.own(text("task_file"))?;
            // Each guest agent opens topics in its own guest's channels only.
            let Some(view) = guest::profile_of_agent(&settings, &task.name) else {
                let agents: Vec<String> = guest::profiles(&settings).iter().map(guest::task_name).gather();
                return Err(format!("amh: only a guest agent ({}) opens guest topics", agents.join(", ")));
            };
            let settings = view;
            let (channel, topic) = need("topic")
                .split_once(':')
                .map(|(c, t)| (c.trim(), t.trim()))
                .filter(|(c, t)| !c.is_empty() && !t.is_empty())
                .ok_or("amh: --topic takes CHANNEL:TOPIC, e.g. guest-1234567890:书")?;
            if !crate::zulip::guest_streams(&settings).iter().any(|s| s == channel) {
                return Err(format!("amh: {channel} is not a guest channel (guest.zulip_streams)"));
            }
            if !many("image").is_empty() {
                return Err("amh: images in Zulip posts to guests are not supported yet; describe them in words".to_owned());
            }
            let body = message_text(None, Some(need("file")), false)?;
            let id = crate::zulip::post_in(&settings, channel, topic, &body).map_err(|e| format!("amh: {e}"))?;
            format!("Posted in {channel}, topic {topic}.\nMessage-ID: {id}\nThe topic's own agent starts on the guest's first post there; write its context first to {}\n", guest::context_file(&settings, topic).display())
        }
        ("tell", "guest") => tell_guest(
            &settings,
            &store,
            text("task_file"),
            need("mail"),
            need("file"),
            &many("image"),
            &many("attach"),
        )?,
        // Read without the lock; only a list that gains request records is saved, under it.
        ("todo", "list") => {
            let mut task = store.own(text("task_file"))?;
            let before = task.render();
            let mut listed = requests::listed(&mut task)?;
            if task.render() != before {
                let _lock = store.lock()?;
                let mut task = store.load(&task.name)?;
                let before = task.render();
                listed = requests::listed(&mut task)?;
                if task.render() != before {
                    store.save(&task)?;
                }
            }
            listed
        }
        ("todo", "add") | ("task", "give") => {
            let lock = store.lock()?;
            let mut task = match action.0 {
                "task" => store.load(need("task"))?,
                _ => store.own(text("task_file"))?,
            };
            let mut new: Vec<String> = Vec::new();
            let author = if flag("from_human") {
                "human".to_owned()
            } else if action.0 == "todo" {
                task.name.clone()
            } else {
                store.own(text("task_file"))?.name
            };
            for item in many("item") {
                if let Some(item) = tasks::add_item(&mut task, item, flag("from_human"))? {
                    let typed = match flag("from_human") {
                        true => store.own(text("task_file")).map_or_else(|_| format!("typed by {}", crate::log::caller()), |me| human_source(&store, &me)),
                        false => format!("caller {}", crate::log::caller()),
                    };
                    requests::register(&mut task, &item, &author, &format!("amh {} {}; {typed}", action.0, action.1))?;
                    if flag("long_running")
                        && let Some(request) = requests::read(&task)?.into_iter().find(|r| r.text == item && r.stage != requests::Stage::Resolved)
                    {
                        requests::set_long_running(&mut task, &request.id)?;
                    }
                    new.push(item);
                }
            }
            if !new.is_empty() {
                store.save(&task)?;
            }
            drop(lock);
            let hint = report_items(&settings, &store, &task, &new, &[])?;
            let to = if action.0 == "task" {
                format!(" to {}", task.name)
            } else {
                String::new()
            };
            format!("added {} open item(s){to}\n{hint}", new.len())
        }
        ("todo", "done") => {
            let lock = store.lock()?;
            let mut task = store.own(text("task_file"))?;
            let mut done = Vec::new();
            // Closing many requests at once must say what is given up, or some get closed without being done.
            let evidence = match (many("item").len(), text("given_up")) {
                (_, Some(given_up)) => format!("{}; given up: {}", need("evidence"), given_up.trim()),
                (BULK.., None) => {
                    return Err(format!("amh: nothing resolved: to close {BULK} or more items at once, add --given-up with those not done, or not fully, and what is missing; or --given-up none"));
                }
                _ => need("evidence").to_owned(),
            };
            for item in many("item") {
                let finished = finish_request(
                    &mut task,
                    item,
                    &tasks::quiet_evidence(&evidence, text("quiet_because")),
                )?;
                if !finished.is_empty() {
                    done.push(finished);
                }
            }
            store.save(&task)?;
            drop(lock);
            // With `--quiet-because` the human asked for no notice.
            let hint = match text("quiet_because") {
                Some(_) => "the human is not messaged, as they asked\n",
                None => report_items(&settings, &store, &task, &[], &done)?,
            };
            let _lock = store.lock()?;
            request_effects(&store)?;
            format!(
                "resolved {} item(s); items another task gave you await that task's approval\n{hint}{}",
                done.len(),
                tasks::close_hint(&task)
            )
        }
        ("todo", "replace") => {
            let _lock = store.lock()?;
            let caller = store.own(text("task_file"))?;
            // OLD may be a request ID, also of a human item the caller asked.
            let old = need("old");
            let owner = match find_owner(&store, old)? {
                Some(owner) if owner.name == caller.name => owner,
                Some(owner) if owner.name == tasks::HUMAN_TASK
                    && requests::read(&owner)?.iter().any(|r| r.id == old && r.creator == caller.name) => owner,
                Some(owner) => return Err(format!("amh: {old} is on {}; only its owner, or for a human item its asker, may reword it", owner.name)),
                None => caller,
            };
            let mut owner = owner;
            let item = requests::read(&owner)?
                .into_iter()
                .find(|r| r.id == old && r.stage != requests::Stage::Resolved)
                .map_or_else(|| old.to_owned(), |r| r.text);
            tasks::replace_item(&mut owner, &item, need("new"))?;
            store.save(&owner)?;
            "replaced 1 open item\n".to_owned()
        }
        ("todo", "approve") | ("todo", "reject") => {
            let _lock = store.lock()?;
            let caller = store.own(text("task_file"))?;
            let id = need("id");
            let owner = find_owner(&store, id)?.ok_or("amh: no such request ID")?;
            let mut owner = owner;
            let creator = requests::read(&owner)?.into_iter().find(|r| r.id == id).map(|r| r.creator).unwrap_or_default();
            let in_place = creator != caller.name && {
                let settings = settings::load().map_err(|message| format!("amh: {message}"))?;
                let main = settings::get(&settings, "main_manager");
                let is_main = caller.name == settings::get(&settings, "main_manager_task") || (!main.is_empty() && caller.address() == main);
                is_main && creator_gone(&settings, &store, &creator)?
            };
            let request = requests::decide(
                &mut owner,
                id,
                &caller.name,
                action.1 == "approve",
                need("reason"),
                in_place,
            )?;
            if in_place {
                crate::log::event(&store.state_dir, "request withdrawn for a gone task", &request.id, serde_json::json!({"by": caller.name, "creator": creator}))?;
            }
            let recipient = owner.name.clone();
            requests::queue(
                &mut owner,
                &recipient,
                &format!(
                    "{}: {} ({})",
                    request.id,
                    request.stage.text(),
                    request.evidence
                ),
            )?;
            store.save(&owner)?;
            request_effects(&store)?;
            let reword = if action.1 == "approve" && owner.name == tasks::HUMAN_TASK {
                "To reword a question to the human, leave it open and use `amh todo replace ID 'NEW TEXT'`: what waits for it keeps waiting.\n"
            } else {
                ""
            };
            format!("{}: {}\n{reword}", id, request.stage.text())
        }
        ("todo", "wait") => {
            let _lock = store.lock()?;
            let mut task = store.own(text("task_file"))?;
            let dropped = many("clear_for")
                .into_iter()
                .map(str::to_owned)
                .gather::<Vec<_>>();
            if !dropped.is_empty() {
                requests::unwait(&mut task, need("id"), &dropped)?;
            }
            // A blocker already resolved (its record moved to `resolved_items`) waits for nothing, as before.
            let database = store.database()?;
            let blockers = many("blocker")
                .into_iter()
                .map(str::to_owned)
                .filter(|id| {
                    !database
                        .as_ref()
                        .is_some_and(|database| database.resolved_item(id).unwrap_or(false))
                })
                .gather::<Vec<_>>();
            drop(database);
            if !blockers.is_empty() {
                // Only the tasks a blocker chain reaches, not every task: loading all of them holds the lock too long.
                requests::wait(
                    &mut task,
                    need("id"),
                    &blockers,
                    &reachable(&store, &blockers)?,
                )?;
            }
            if text("on").is_some() {
                return Err(WAIT_HOW.to_owned());
            }
            if flag("clear_on") {
                requests::wait_on(&mut task, need("id"), None)?;
            }
            if flag("long_running") {
                requests::set_long_running(&mut task, need("id"))?;
            }
            if let Some(at) = text("until") {
                requests::wait_until(&mut task, need("id"), requests::parse_date(at)?)?;
            }
            let mut said = String::new();
            if flag("ask_human") {
                let reason = requests::read(&task)?
                    .into_iter()
                    .find(|r| r.id == need("id"))
                    .and_then(|r| {
                        r.blockers
                            .iter()
                            .find_map(|b| b.starts_with(requests::EXTERNAL).then(|| requests::wait_schedule(b).0.to_owned()))
                    })
                    .ok_or("amh: that request waits on nothing in words; give the human an item with `amh todo ask-human`")?;
                let item = ask_human(&store, &task.name, &reason)?;
                post_human_item(&settings, &task, &item, &reason, false, false);
                requests::wait_to_item(&mut task, need("id"), &item)?;
                said = format!(
                    "{} now waits for the human's item {item}: {reason}\n",
                    need("id")
                );
            }
            store.save(&task)?;
            said
        }
        ("todo", "ask-human") => {
            let lock = store.lock()?;
            let task = store.own(text("task_file"))?;
            // No third open question of one task to the human.
            if !flag("urgent")
                && let open = open_questions(&store, &task.name, need("text"))?
                && open.len() >= QUESTIONS
            {
                return Err(format!(
                    "amh: nothing asked: the human still has {} open questions of yours:\n- {}\nWait for an answer, decide it yourself, or replace one that matters less: `amh todo replace ID NEW`. Drop an outdated one with `amh todo approve ID`. If this cannot wait hours, pass --urgent.",
                    open.len(),
                    open.join("\n- ")
                ));
            }
            let item = ask_human(&store, &task.name, need("text"))?;
            drop(lock);
            let shown = post_human_item(&settings, &task, &item, need("text"), flag("urgent"), flag("posted"));
            // The human-items watcher hears of it now, not at the next minute's scan.
            if let Err(error) = crate::watch::tell_human_items(&settings, &store) {
                eprintln!("amh: the human-items watcher was not told yet (the next scan will): {error}");
            }
            format!(
                "{item}\nWait for it with `amh todo wait YOUR_ID --for {item}` or `amh task status {} blocked --on {item}`. {} Do not ask it again, also not in your final text.\n",
                task.name,
                if shown && flag("urgent") {
                    "Your thread already asks it, so it is posted only in the urgent channel, which pushes to the human's phone."
                } else if shown {
                    "Your thread already asks it, so nothing was sent."
                } else if flag("urgent") {
                    "It is posted in the urgent channel, which pushes to the human's phone, and in your thread."
                } else {
                    "It is posted in your thread, not the urgent channel; pass --urgent only when it cannot wait hours."
                }
            )
        }
        ("todo", "creator") => {
            let settings = settings::load().map_err(|message| format!("amh: {message}"))?;
            let _lock = store.lock()?;
            let caller = store.own(text("task_file"))?;
            let id = need("id");
            let to = need("to");
            if !store.contains(to)? {
                return Err(format!("amh: no task {to}"));
            }
            let mut owner = find_owner(&store, id)?.ok_or("amh: no such request ID")?;
            let creator = requests::read(&owner)?
                .into_iter()
                .find(|r| r.id == id)
                .map(|r| r.creator)
                .unwrap_or_default();
            // Only the creator hands its request on, unless its agent is gone, e.g. a replaced manager.
            if creator != caller.name && store.contains(&creator)? {
                let old = store.load(&creator)?;
                let state = omnigent::fetched_status(&settings, old.address()).0;
                if !old.address().is_empty() && (state == "ready" || state == "running") {
                    return Err(format!(
                        "amh: {creator} is running; only it may hand {id} on"
                    ));
                }
            }
            let old = requests::recreate(&mut owner, id, to)?;
            store.save(&owner)?;
            format!("{id}: creator {old} -> {to}\n")
        }
        ("todo", "take") => {
            let _lock = store.lock()?;
            let mut to = store.own(text("task_file"))?;
            let id = need("id");
            let mut source = find_owner(&store, id)?.ok_or("amh: no such request ID")?;
            requests::transfer(&mut source, &mut to, id)?;
            store.save_transfer(&source, &to)?;
            String::new()
        }
        ("task", "start") => {
            if text("email").is_some() != text("lines").is_some() {
                return Err("amh: --email and --lines go together".to_owned());
            }
            let goal = read(need("prompt"))?;
            if goal.trim().is_empty() {
                return Err(format!("amh: nothing started: {} is empty", need("prompt")));
            }
            let manager = match text("manager") {
                Some(manager) => manager.to_owned(),
                None => omnigent::own_address().or_else(|_| {
                    let caller = store.own(text("task_file"))?;
                    if caller.address().is_empty() {
                        return Err(format!(
                            "amh: caller task {} has no runat address; pass --manager ADDRESS",
                            caller.name
                        ));
                    }
                    Ok(caller.address().to_owned())
                })?,
            };
            // `--beside TASK` starts the agent on the machine where that task runs.
            if let Some(beside) = text("beside")
                && let Some(topic) = crate::remote::topic_for(&settings, &store, &work::task_name(beside))?
            {
                let request = serde_json::json!({
                    "task": need("task"), "dir": need("dir"), "goal": goal, "manager": manager,
                    "tool": text("tool"), "model": text("model"), "effort": text("effort"),
                    "account": text("account"), "as_manager": flag("as_manager"),
                });
                let id = crate::remote::request_start(&settings, &topic, &request)?;
                say(&format!(
                    "{beside} is on another machine: asked it to start {} there (zulip:{id}); its address comes to {manager} as a message\n",
                    need("task")
                ));
                return Ok(0);
            }
            let new = NewTask {
                name: need("task"),
                workdir: need("dir"),
                goal: &goal,
                manager: &manager,
                tool: text("tool"),
                model: text("model"),
                effort: text("effort"),
                as_manager: flag("as_manager"),
                long_running: false,
                email: text("email"),
                lines: text("lines"),
                account: text("account"),
            };
            let started_s = crate::replies::now_s();
            let address = agents::start_task(&settings, &store, &new)?;
            // The first reply of an agent the human started goes to the human.
            if human_started(text("email").is_some()) {
                owe_first_reply(&store, &address, started_s);
            }
            // `amh manager become` trusts a manager the human started from their own terminal.
            if human_terminal() {
                let name = need("task");
                let _lock = store.lock()?;
                if let Ok(mut task) = store.load(name) {
                    task.fields.retain(|(key, _)| key != "started_by");
                    task.fields
                        .push(("started_by".to_owned(), "human".to_owned()));
                    store.save(&task)?;
                }
            }
            address + "\n"
        }
        ("quota", "pace") => {
            let snapshot = crate::quota_observer::load_snapshot(&store.state_dir)
                .ok_or("amh: no quota snapshot yet; is `amh quota serve` running?")?;
            let window_h = text("window").map_or(Ok(crate::quota_pace::WINDOW_H), |w| {
                w.parse::<f64>()
                    .ok()
                    .filter(|h| h.is_finite() && *h >= 0.5)
                    .ok_or_else(|| format!("amh: --window wants hours (at least 0.5), not {w}"))
            })?;
            let report = crate::quota_pace::report(
                &store.state_dir,
                &snapshot.buckets,
                chrono::Utc::now().timestamp(),
                window_h,
            )?;
            if flag("json") {
                format!("{report}\n")
            } else {
                crate::quota_pace::text(&report)
                    + &crate::quota_apikey::lines(
                        &snapshot.api_keys,
                        chrono::Utc::now().timestamp(),
                    )
            }
        }
        ("quota", "status") => {
            crate::quota_observer::status(&store.state_dir, chrono::Utc::now().timestamp())?
        }
        ("task", "show") => {
            let shown: Result<Vec<String>, String> = many("task")
                .into_iter()
                .map(|name| Ok(tasks::show(&store.load_whole(name)?)))
                .gather();
            shown?.concat()
        }
        ("task", "close") => {
            let named = many("task");
            // Never close the caller for names that did not arrive as a list.
            if named.is_empty() && !values["task"].is_null() && values["task"] != serde_json::json!([]) {
                return Err("amh: the task names cannot be read; nothing was closed".to_owned());
            }
            if named.len() > 1 || (flag("elsewhere") && !named.is_empty()) {
                let caller = store.own(text("task_file")).ok();
                let tag = caller.as_ref().map_or_else(|| settings::get(&settings, "main_manager_task").trim_end_matches(".md"), |me| me.tag());
                let (closed, refused) = agents::close_tasks(&settings, &store, &named, caller.as_ref().map(|me| me.name.as_str()), (!flag("no_email")).then_some(tag), flag("elsewhere"))?;
                say(&format!("closed {}: {}\n{}", closed.len(), closed.join(", "), closed.iter().map(|name| left_running(name)).gather::<String>()));
                return match refused.is_empty() {
                    true => Ok(0),
                    false => Err(refused.join("\n")),
                };
            }
            let task = match named.first() {
                Some(name) => store.load(name)?,
                None => store.own(text("task_file"))?,
            };
            let name = &task.name;
            if !named.is_empty() && !flag("agent_gone") {
                if crate::renew::pending(&store, task.address())? {
                    return Err(format!("{name} still has an undelivered first prompt"));
                }
                if let Err(why) = agents::in_turn(&settings, &task) {
                    requests::can_close(&task, &store.all()?)?;
                    return Err(why);
                }
            }
            // An agent may also name its own task.
            let own = named.is_empty() || omnigent::own_address().is_ok_and(|own| own == task.address());
            if own && !flag("agent_gone") {
                agents::unread_by_closer(&settings, &task)?;
            }
            let at = agents::close_task(&settings, &store, &crate::meant::Meant::of(&task), flag("agent_gone"), !flag("no_email"), own)?;
            format!("closed {name} at {at}\n")
        }
        ("task", "edit") => edit_task(&settings, &store, need("task"))?,
        // amh tracks open items only; knowledge belongs in the documentation of the project's repository.
        ("task", "note") => {
            return Err("amh: nothing was noted; amh keeps no notes any more. Write knowledge into the documentation of the project's repository, and work left into an open item (`amh todo add`, `amh todo replace`); tell another agent with `amh tell agent`".to_owned());
        }
        ("task", "move") => {
            let _lock = store.lock()?;
            let settings = settings::load().map_err(|message| format!("amh: {message}"))?;
            // A destination on another machine cannot take the request here: its agent gets the request through the agents' channel and adds it there.
            if let Some(topic) = crate::remote::topic_for(&settings, &store, need("to"))? {
                let mut source = store.load(need("source"))?;
                let request = requests::sync(&mut source)?
                    .into_iter()
                    .find(|r| r.stage == requests::Stage::Added && (r.text == need("item") || r.id == need("item")))
                    .ok_or("amh: no such added request")?;
                let message = format!(
                    "{} hands you its request {} (creator {}): {}\nIt is on another machine, so add it to your own list with `amh todo add` (`--from-human` if it starts with 🧑), then reply so {} can resolve its copy.",
                    source.name, request.id, request.creator, request.text, source.name
                );
                let from = omnigent::own_address().unwrap_or_else(|_| source.name.clone());
                let id = crate::remote::post(&settings, &topic, &work::envelope(&from, &message))?;
                say(&format!(
                    "{} is on another machine: offered {} there through Zulip (zulip:{id}); once it confirms, resolve {} here with `amh todo done`\n",
                    need("to"), request.id, request.id
                ));
                return Ok(0);
            }
            let (mut source, to) = (store.load(need("source"))?, store.load(need("to"))?);
            let request = requests::sync(&mut source)?
                .into_iter()
                .find(|r| {
                    r.stage == requests::Stage::Added
                        && (r.text == need("item") || r.id == need("item"))
                })
                .ok_or("amh: no such added request")?;
            if source.name == to.name || to.status() == "done" {
                return Err("amh: destination is done or the current owner".to_owned());
            }
            let message = format!(
                "{} offers you request {}: {}. Take ownership with `amh todo take {}`.",
                source.name, request.id, request.text, request.id
            );
            requests::queue(&mut source, &to.name, &message)?;
            store.save(&source)?;
            request_effects(&store)?;
            "ownership offered; the target must run `amh todo take ID`\n".to_owned()
        }
        ("task", "status") => {
            let _lock = store.lock()?;
            let mut task = store.load(need("task"))?;
            // A task is done only when its items are: closing a thread must not lose the human's pending items.
            if need("status") == "done" {
                requests::can_close(&task, &store.all()?)?;
            }
            // A block names a task, an item or a date, never a person.
            let until = text("until")
                .map(requests::parse_date)
                .transpose()?
                .map(|at| {
                    format!(
                        "until {}",
                        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                    )
                });
            let on = until.as_deref().or(text("on"));
            let known = match on.and_then(tasks::block_of) {
                Some(tasks::Block::Task(other)) => store.contains(other)?,
                Some(tasks::Block::Item(id)) => {
                    item_owner(&store, id)?.is_some_and(|owner| {
                        requests::read(&owner)
                            .is_ok_and(|records| records.iter().any(|r| r.id == id))
                    }) || store
                        .database()?
                        .is_some_and(|database| database.resolved_item(id).unwrap_or(false))
                }
                Some(tasks::Block::Date(_)) => true,
                None => on.is_none(),
            };
            if !known {
                return Err(WAIT_HOW.to_owned());
            }
            // Items wait one by one: blocking the whole task would stop reminders for the items that wait for nothing.
            // Until a date it is a deliberate pause of everything.
            if need("status") == "blocked" && until.is_none() {
                let ready = requests::ready_items(&task).len();
                if ready > 0 {
                    return Err(format!("amh: {ready} open item(s) of {} wait for nothing, and blocking the whole task would silence them. Make each item that must wait do so: `amh todo wait ID --for {}` (IDs: `amh todo list`)", task.name, on.unwrap_or("OTHER.md#N")));
                }
            }
            tasks::set_status(&mut task, need("status"), on)?;
            store.save(&task)?;
            store.place(&task)?;
            String::new()
        }
        // Whole numbers with large gaps allow fine ranking; clients show tasks in this order.
        ("task", "priority") => {
            let _lock = store.lock()?;
            let mut task = store.load(need("task"))?;
            let given = need("priority");
            task.fields.retain(|(key, _)| key != tasks::PRIORITY);
            if given != "none" {
                let n: i64 = given.parse().map_err(|_| {
                    format!("amh: priority must be a whole number or `none`, not `{given}`")
                })?;
                task.fields
                    .push((tasks::PRIORITY.to_owned(), n.to_string()));
            }
            store.save(&task)?;
            String::new()
        }
        ("task", "priorities") => {
            let pinned: Vec<_> = settings::priority_tasks(&settings).gather();
            let mut active = store.active()?;
            let hidden = crate::guest::guest_tasks(&settings, &active);
            active.retain(|task| flag("guests") || !hidden.contains(&task.name));
            let ranked = tasks::by_priority(active, &crate::urgent::tags(&store), &pinned);
            match flag("json") {
                // Written by hand so the keys keep priority order.
                true => {
                    let pairs: Vec<String> = ranked
                        .iter()
                        .map(|(tag, priority)| {
                            let n = priority.map_or("null".to_owned(), |n| n.to_string());
                            format!("{}:{n}", serde_json::Value::from(tag.as_str()))
                        })
                        .gather();
                    format!("{{{}}}\n", pairs.join(","))
                }
                false => ranked
                    .iter()
                    .map(|(tag, priority)| {
                        format!(
                            "{} {tag}\n",
                            priority.map_or("-".to_owned(), |n| n.to_string())
                        )
                    })
                    .gather(),
            }
        }
        ("task", "place") => {
            let _lock = store.lock()?;
            let mut task = store.load(need("task"))?;
            tasks::pin(&mut task, need("under"))?;
            store.save(&task)?;
            store.place(&task)?;
            String::new()
        }
        // The organisation is shaped like a company with the human as CEO.
        ("task", "role") => {
            let _lock = store.lock()?;
            let mut task = store.load(need("task"))?;
            let wanted = if need("role") == "manager" {
                "true"
            } else {
                "false"
            };
            match task.fields.iter_mut().find(|(key, _)| key == "is_manager") {
                Some((_, value)) => *value = wanted.to_owned(),
                None => task
                    .fields
                    .push(("is_manager".to_owned(), wanted.to_owned())),
            }
            store.save(&task)?;
            format!("{} is now recorded as a {}\n", task.name, need("role"))
        }
        ("task", "adopt") => {
            let _lock = store.lock()?;
            let caller = store.own(text("task_file"))?;
            let task = store.load(need("task"))?;
            let old = task.field("managerat").unwrap_or_default().to_owned();
            for report in work::repointed(vec![task], &old, caller.address()) {
                store.save(&report)?;
            }
            String::new()
        }
        ("task", "list-remove") => {
            let _lock = store.lock()?;
            store.list_remove(need("entry"))?;
            String::new()
        }
        ("task", "list-add") => {
            let _lock = store.lock()?;
            store.list_add(need("entry"), need("under"))?;
            String::new()
        }
        ("task", "check") => {
            let findings = tasks::check(&store.list()?, &store.all()?);
            say(&findings
                .iter()
                .map(|finding| format!("{finding}\n"))
                .gather::<String>());
            return Ok(u8::from(!findings.is_empty()));
        }
        ("agent", "problems") => {
            say(&saved_scan_note(&store));
            let found = agents::problems(&settings, &store)?;
            for (task, problem, evidence) in &found {
                say(&(work::problem_line(task, *problem, evidence) + "\n"));
            }
            return Ok(if found.is_empty() { 0 } else { 3 });
        }
        ("agent", "history") => {
            let days = match values["days"].as_str() {
                Some(n) => Some(n.parse().map_err(|_| format!("amh: --days {n}: give a number"))?),
                None => None,
            };
            say(&crate::agent_history::report(&store.root, &store.state_dir, &crate::agent_history::usage_db(&settings), days, values["html"].as_str().map(std::path::Path::new))?);
            return Ok(0);
        }
        ("agent", "list") => {
            say(&saved_scan_note(&store));
            for task in store.active()? {
                let (state, evidence) = match task.address() {
                    "retired" => ("retired", String::new()),
                    _ if crate::remote::task_elsewhere(&settings, &task) => ("elsewhere", crate::remote::where_it_runs(&task)),
                    at => omnigent::status(&settings, at),
                };
                say(&(work::listed(&task, state, &evidence) + "\n"));
            }
            String::new()
        }
        ("agent", "org") => {
            let active = store.active()?;
            let roots = main_manager_roots(&settings, &active);
            let scanned = omnigent::use_saved_scan(&store.state_dir).is_some_and(|age_s| age_s <= 600);
            let chart = crate::org::chart(
                &active,
                &roots.iter().map(String::as_str).gather::<Vec<_>>(),
                |task| match () {
                    () if crate::remote::task_elsewhere(&settings, task) => crate::org::Agent::Elsewhere(task.field("machine").unwrap_or_default().to_owned()),
                    () => match omnigent::held(task.address()) {
                        Some(why) => crate::org::Agent::Held(why),
                        None if scanned => crate::org::Agent::Here(omnigent::status(&settings, task.address()).0),
                        None => crate::org::Agent::Unknown,
                    },
                },
                &decide::parse_stalls(&store.record("amh-stalls.txt").unwrap_or_default()),
            );
            omnigent::end_scan();
            crate::org::with_roles(&chart, |name| crate::roles::of(&settings, name))
        }
        ("agent", "tree") => {
            let active = store.active()?;
            let levels = match text("depth") {
                None => 0,
                Some(given) => given.parse().ok().filter(|n| *n > 0).ok_or("amh: --depth: give a number from 1 on")?,
            };
            // Like `tree` with a depth: from an agent's session, the agents under it; otherwise all, from the main managers down.
            let from = match text("who") {
                Some(who) => {
                    let name = work::task_name(who);
                    Some(active.iter().find(|task| task.name == name || task.address() == who).ok_or_else(|| format!("amh: no active task {who}"))?)
                }
                None if flag("all") => None,
                None => store.own(text("task_file")).ok().and_then(|own| active.iter().find(|task| task.name == own.name)),
            };
            let roots = main_manager_roots(&settings, &active);
            if let Some(from) = from.filter(|from| text("who").is_some() || !roots.iter().any(|root| root == from.address())) {
                let note = if text("who").is_none() { "\n(only the agents under yours; the whole tree: --all)" } else { "" };
                say(&format!("{}{note}\n", work::subtree(&active, from, levels)));
                return Ok(0);
            }
            work::listing(
                active,
                &roots.iter().map(String::as_str).gather::<Vec<_>>(),
                levels,
                |task| flag("summarize_retired") && crate::remote::task_retired(&settings, task),
            ) + "\n" + &match flag("summarize_retired") {
                true => broken_note(&settings, &store)?,
                false => String::new(),
            }
        }
        ("agent", "status") => {
            // This machine's Omnigent knows nothing of another machine's agent, so it would report one as missing.
            let who = need("who");
            let task = match who.starts_with(omnigent::PREFIX) {
                true => store.active_mentioning(&[who.to_owned()])?.into_iter().find(|task| task.address() == who),
                false => store.load(who).ok(),
            };
            // A closed task's stopped agent still answers as idle, which reads as if it was never closed.
            let closed = if task.as_ref().is_some_and(|task| task.status() == "done") { "the task is closed; its agent: " } else { "" };
            if let Some(task) = task.filter(|task| crate::remote::task_elsewhere(&settings, task)) {
                say(&format!("elsewhere: {closed}{}\n", crate::remote::where_it_runs(&task)));
                return Ok(0);
            }
            let at = agents::address_of(&store, need("who"))?;
            // From the watcher's scan when it is under 2 min old, else asked live.
            struct EndScan;
            impl Drop for EndScan {
                fn drop(&mut self) {
                    omnigent::end_scan();
                }
            }
            let _end = EndScan;
            let note = match omnigent::use_saved_scan(&store.state_dir) {
                Some(age_s) if age_s <= 120 => format!(" (watcher scan {age_s} s ago)"),
                _ => {
                    omnigent::end_scan();
                    String::new()
                }
            };
            let (state, evidence) = omnigent::status(&settings, &at);
            omnigent::end_scan();
            format!("{state}: {closed}{evidence}{note}\n")
        }
        ("agent", "stop") => {
            let at = agents::address_of(&store, need("who"))?;
            crate::stop_owed::look_back(&store, &at)?;
            let said = omnigent::stop(&settings, &at).map_err(failed)?;
            // Candidates found in SQL before the lock (parsing every task under it is slow); each is read again under it.
            let names = match store.database()? {
                Some(database) => database.names_mentioning(&at)?,
                None => store.all()?.into_iter().map(|task| task.name).gather(),
            };
            let _lock = store.lock()?;
            // Remembered, so clearing stopped marks after each delivery looks only when one exists.
            if let Some(database) = store.database()? {
                database.set_record(&format!("stopped:{at}"), "1")?;
            }
            for mut task in names
                .iter()
                .filter_map(|name| store.load(name).ok())
                .filter(|task| task.address() == at)
            {
                task.fields.retain(|(key, _)| key != "agent_stopped");
                task.fields
                    .push(("agent_stopped".to_owned(), "true".to_owned()));
                store.save(&task)?;
            }
            said.to_owned()
        }
        // Like Ctrl+C in a terminal.
        ("agent", "interrupt") => {
            let at = agents::address_of(&store, need("who"))?;
            omnigent::interrupt(&settings, &at).map_err(failed)?;
            if let Some(message) = text("message") {
                omnigent::send(&settings, &at, message).map_err(failed)?;
            }
            format!("{at} is interrupted{}\n", if text("message").is_some() { " and has your message" } else { "" })
        }
        ("agent", "hold") => {
            let at = agents::address_of(&store, need("who"))?;
            // Pausing an intake agent breaks the watch on incoming messages.
            // Intake and watch agents, and the main manager, are never held, whoever asks (`hold.never`: task files, `prefix*` allowed).
            let name = store.all()?.into_iter().find(|task| task.address() == at).map(|task| task.name);
            let main = at == settings::get(&settings, "main_manager");
            let listed = name.as_deref().is_some_and(|name| {
                settings::get(&settings, "hold.never").split(',').map(str::trim).any(|rule| match rule.strip_suffix('*') {
                    Some(prefix) => !prefix.is_empty() && name.starts_with(prefix),
                    None => !rule.is_empty() && name == rule,
                })
            });
            if main || listed {
                return Err(format!(
                    "amh: {} is never held: it watches or takes in work (setting hold.never), or is the main manager",
                    name.as_deref().unwrap_or(&at)
                ));
            }
            omnigent::set_hold(&at, Some(need("reason")))?;
            crate::stop_owed::look_back(&store, &at)?;
            let said = omnigent::stop(&settings, &at).map_err(failed)?;
            format!("{at} is held: stopped, and messages wait until amh agent release\n{said}")
        }
        ("agent", "release") => {
            let at = agents::address_of(&store, need("who"))?;
            if omnigent::held(&at).is_none() {
                return Err(format!("amh: {at} is not held"));
            }
            omnigent::set_hold(&at, None)?;
            clear_stopped(&store, &at)?;
            let message = text("message").unwrap_or(
                "You were paused on purpose and are released now: resume the work you were doing.",
            );
            omnigent::send(&settings, &at, message).map_err(failed)?;
            format!("{at} is released and told to resume\n")
        }
        ("agent", "replace") => {
            let name = work::task_name(need("who"));
            let meant = crate::meant::Meant::of(&store.load(&name)?);
            let message = text("message").unwrap_or_default();
            if let Some(account) = text("account") {
                let lock = store.lock()?;
                let mut task = meant.confirm(&store, &lock)?.into_task();
                task.fields.retain(|(key, _)| key != "account");
                task.fields.push(("account".to_owned(), account.to_owned()));
                store.save(&task)?;
            }
            let started_s = crate::replies::now_s();
            let dir = match text("dir") {
                Some(dir) if !crate::folders::usable(dir) => {
                    return Err(format!("amh: --dir {dir}: give an existing absolute directory"));
                }
                dir => dir.map(str::to_owned),
            };
            work::NEW_DIR.with_borrow_mut(|new| *new = dir);
            let ordered = if human_started(false) { "on the human's order".to_owned() } else { format!("by {}", crate::log::caller()) };
            let new = agents::replace_with(
                &settings,
                &store,
                &meant,
                message,
                text("tool").map(|tool| (tool, text("model").unwrap_or_default(), "")),
                &ordered,
                flag("trust_notes"),
                None,
            );
            work::NEW_DIR.with_borrow_mut(|new| *new = None);
            let new = new?;
            if human_started(false) {
                owe_first_reply(&store, &new, started_s);
            }
            format!("{name} now runs at {new}\n")
        }
        ("agent", "move") => {
            let mut refused = Vec::new();
            for who in many("who") {
                let name = work::task_name(who);
                let moved = store.load(&name).and_then(|task| {
                    let meant = crate::meant::Meant::of(&task);
                    if flag("back") { agents::move_to_omnigent(&settings, &store, &meant) } else { agents::move_to_meta_harness(&settings, &store, &meant) }
                });
                match moved {
                    Ok(new) => say(&format!("{name} now runs at {new}\n")),
                    Err(why) => refused.push(why),
                }
            }
            if !refused.is_empty() {
                return Err(refused.join("\n"));
            }
            String::new()
        }
        ("agent", "folder") => {
            let task = store.load(&work::task_name(need("who")))?;
            let current = omnigent::session_value(&settings, task.address())?;
            if omnigent::fetched_status(&settings, task.address()).0 != "ready" || !current["active_response_id"].is_null() {
                return Err(format!("amh: the agent of {} is not idle; its folder changes only between turns", task.name));
            }
            let old = current["workspace"].as_str().unwrap_or_default();
            let dir = match text("dir") {
                Some(dir) if !crate::folders::usable(dir) => return Err(format!("amh: {dir}: give an existing absolute folder")),
                Some(dir) => dir.to_owned(),
                None if old.starts_with(&*store.state_dir.to_string_lossy()) => return Err(format!("amh: {} starts in the local folder {old} already", task.name)),
                None => crate::folders::local(&store.state_dir, &task.name, old)?,
            };
            crate::folders::change(&settings, task.address(), &current, &dir).map_err(failed)?;
            format!("{} starts in {dir} from its next message on (before: {old})\n", task.name)
        }
        ("agent", "retire") => {
            let at = need("who").to_owned();
            if store
                .all()?
                .iter()
                .any(|task| task.address() == at && task.status() != "done")
            {
                return Err(format!(
                    "amh: {at} is a task's current agent; use amh agent stop or amh task close"
                ));
            }
            crate::stop_owed::look_back(&store, &at)?;
            omnigent::retire(&settings, &at).map_err(failed)?;
            format!("{at} is stopped and archived; its history stays readable\n")
        }
        ("agent", "compact") => {
            let at = match (text("who"), text("task_file"), omnigent::own_address()) {
                (Some(who), ..) => agents::address_of(&store, who)?,
                (None, None, Ok(address)) => address,
                (None, named, _) => store.own(named)?.address().to_owned(),
            };
            crate::compact::ask(&settings, &store.state_dir, &at).map_err(failed)?;
            let _lock = store.lock()?;
            clear_stopped(&store, &at)?;
            match text("who") {
                Some(who) => format!("{who} is compacted now, or once its turn ends.\n"),
                None => "Your context is compacted once this turn ends. Finish the turn soon; any later message, such as a reminder of your open items, starts the next one.\n".to_owned(),
            }
        }
        ("mail", "guest-files") => 'gf: {
            let caller = store.own(text("task_file"))?;
            let name = Path::new(need("mail")).file_name().unwrap_or_default().to_string_lossy().into_owned();
            let view = guest::profile_of_stored(&settings, &store.root, &name)
                .ok_or_else(|| format!("amh: no guest's mail folder holds {name}"))?;
            let stored = fs::read_to_string(store.root.join(guest::mail_dir(&view)).join(&name))
                .map_err(|e| format!("amh: cannot read {name}: {e}"))?;
            let (stream, topic) = guest::zulip_origin(&stored).ok_or("amh: guest-files works only for a guest's Zulip post")?;
            guest::may_act(&view, &caller, &stream, &topic)?;
            let id: u64 = stored
                .lines()
                .find_map(|line| line.strip_prefix("Message-ID: zulip:"))
                .and_then(|id| id.trim().parse().ok())
                .ok_or("amh: the stored post has no Zulip message ID")?;
            // Trusted metadata: the post as Zulip has it now, not the stored copy.
            let post = crate::zulip::api(&view, "GET", &format!("messages/{id}"), &[("apply_markdown", "false".to_owned())])
                .map_err(|e| format!("amh: {e}"))?;
            let post = &post["message"];
            if post["display_recipient"].as_str() != Some(stream.as_str()) || post["subject"].as_str().map(str::trim) != Some(topic.trim()) {
                return Err("amh: the post is no longer in the guest's channel and topic it was stored from".to_owned());
            }
            let senders: Vec<u64> = settings::get(&view, "guest.zulip_senders")
                .split(',')
                .filter_map(|id| id.trim().parse().ok())
                .gather();
            let attesters: Vec<u64> = settings::get(&view, "guest.attest_bots")
                .split(',')
                .filter_map(|id| id.trim().parse().ok())
                .gather();
            // Ownership comes from the guest's own Zulip account, the only one Zulip tells who uploaded what (a bot that is no admin cannot):
            // either an attestation that account's machine posted (`guest.KEY.attest_bots`, its key never leaves that machine),
            // or that account's key here (`guest.KEY.fetch_env_file`). With neither, or a refused attestation, nothing is downloaded.
            let fetcher = match settings::get(&view, "guest.fetch_env_file") {
                "" => None,
                file => {
                    let mut fetcher = view.clone();
                    fetcher.insert("zulip.env_file".to_owned(), file.to_owned());
                    Some(fetcher)
                }
            };
            let owned: Option<Vec<String>> = if !attesters.is_empty() {
                let guest_key = settings::get(&view, "guest.key").to_owned();
                let (attester, attestation) = crate::zulip::latest_attestation(&view, &attesters, &guest_key, id)
                    .map_err(|e| format!("amh: cannot read ownership attestations: {e}"))?
                    .ok_or_else(|| format!("amh: no ownership attestation for post {id} yet (ask your manager to have `amh mail guest-attest` run where the guest's key is); nothing is downloaded"))?;
                Some(
                    crate::guest_files::attested_uploads(&attestation, Some(attester), &attesters, &guest_key, &senders, post)
                        .map_err(|e| format!("amh: {e}"))?,
                )
            } else {
                match &fetcher {
                    Some(fetcher) => Some(
                        crate::zulip::api(fetcher, "GET", "attachments", &[])
                            .map_err(|e| format!("amh: cannot list the guest's uploads: {e}"))?["attachments"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|a| a["path_id"].as_str().map(str::to_owned))
                            .gather(),
                    ),
                    None => None,
                }
            };
            let linked = crate::guest_files::links(post["content"].as_str().unwrap_or_default());
            if flag("verify") {
                let dir = crate::guest_files::destination(settings::get(&view, "guest.workdir"), need("dir")).map_err(|e| format!("amh: {e}"))?;
                let audit = crate::guest_files::audit_saved(&dir, &id.to_string(), post["sender_id"].as_u64(), &senders, &linked, owned.as_deref());
                let passing = linked
                    .iter()
                    .filter(|link| crate::guest_files::verified_links(post["sender_id"].as_u64(), &senders, std::slice::from_ref(link), owned.as_deref()).is_ok())
                    .count();
                break 'gf format!(
                    "{} link(s) in the post, {passing} verified as the guest's own; of the files already saved, {} verified, {} unverifiable, {} not reconciled with the post's links; nothing downloaded or opened\n",
                    linked.len(),
                    audit.verified,
                    audit.unverifiable,
                    audit.ambiguous
                );
            }
            // All links, saved ones included, pass before any run: an earlier save is no authorization.
            let all = crate::guest_files::verified_links(post["sender_id"].as_u64(), &senders, &linked, owned.as_deref())
                .map_err(|e| format!("amh: {e}"))?;
            // With an attestation, this machine's own bot downloads: Zulip serves it an upload only from a message it can read.
            let view = fetcher.unwrap_or(view);
            let dir = crate::guest_files::destination(settings::get(&view, "guest.workdir"), need("dir")).map_err(|e| format!("amh: {e}"))?;
            let number = |key: &str| text(key).unwrap_or("0").parse::<usize>().map_err(|_| format!("amh: --{key} must be a number"));
            let (from, count) = (number("from")?, number("count")?);
            let outcome = crate::guest_files::save_batch(&dir, &id.to_string(), &all, from, count, &mut |path, limit| {
                crate::zulip::fetch_upload(&view, path, limit)
            })
            .map_err(|e| format!("amh: {e} (files saved before it stay; rerun the same command to continue)"))?;
            let mut out = format!("{} link(s) in the post; saved {} into {}, {} already saved earlier\n", outcome.total, outcome.saved.len(), dir.display(), outcome.skipped);
            for (index, name) in &outcome.saved {
                out += &format!("  {index}: {name}\n");
            }
            out += &match outcome.next {
                Some(next) => format!("Next batch: --from {next}\n"),
                None => "All links done.\n".to_owned(),
            };
            out
        }
        // Verified on the machine that holds the guest's key, which never leaves it: the result names the guest, the post and the
        // exact attachments, and exposes no credential, content or unrelated data.
        ("mail", "guest-attest") => {
            let guest = need("guest");
            let id: u64 = need("message").parse().map_err(|_| "amh: --message takes a Zulip message ID".to_owned())?;
            let mut account_view = settings.clone();
            account_view.insert("zulip.env_file".to_owned(), need("account_env").to_owned());
            let account = crate::zulip::api(&account_view, "GET", "users/me", &[])
                .map_err(|e| format!("amh: cannot read the guest account: {e}"))?["user_id"]
                .as_u64()
                .ok_or("amh: Zulip gave no user ID for the guest account")?;
            let post = crate::zulip::api(&account_view, "GET", &format!("messages/{id}"), &[("apply_markdown", "false".to_owned())])
                .map_err(|e| format!("amh: the guest account cannot read post {id}: {e}"))?;
            let uploads: Vec<String> = crate::zulip::api(&account_view, "GET", "attachments", &[])
                .map_err(|e| format!("amh: cannot list the guest account's uploads: {e}"))?["attachments"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a["path_id"].as_str().map(str::to_owned))
                .gather();
            let attestation = crate::guest_files::Attestation::of(guest, account, &post["message"], &uploads).map_err(|e| format!("amh: {e}"))?;
            let owned = attestation.owned.iter().filter(|owned| **owned).count();
            let summary = format!(
                "post {id}: {} link(s), {owned} owned by account {account}, {} not",
                attestation.links.len(),
                attestation.links.len() - owned
            );
            if flag("dry_run") {
                format!("{summary}; not posted (--dry-run)\n")
            } else {
                // Posted by this machine's own bot, so the receiver knows from Zulip which machine attests.
                let run = chrono::Utc::now().timestamp_millis() as u64;
                let mut posted = Vec::new();
                for text in attestation.texts(run) {
                    posted.push(crate::remote::post(&settings, crate::guest_files::ATTEST_TOPIC, &text).map_err(|e| format!("amh: {e}"))?.to_string());
                }
                format!("{summary}; attestation posted as message(s) {}\n", posted.join(", "))
            }
        }
        ("mail", "guest-history") => {
            let caller = store.own(text("task_file"))?;
            let topics: Vec<String> = need("topics").split(',').map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).gather();
            // The caller's guest: the one whose guest agent it is, or whose topic (one of those named) it serves.
            let view = guest::profiles(&settings)
                .into_iter()
                .find(|view| {
                    guest::task_name(view) == caller.name
                        || crate::zulip::guest_streams(view).iter().any(|stream| topics.iter().any(|topic| guest::topic_task(view, stream, topic).as_deref() == Some(caller.name.as_str())))
                })
                .ok_or_else(|| format!("amh: {} is no guest agent or guest topic agent", caller.name))?;
            let streams = crate::zulip::guest_streams(&view);
            let stream = match (text("stream"), streams.as_slice()) {
                (Some(named), _) if streams.iter().any(|s| s == named) => named.to_owned(),
                (Some(named), _) => return Err(format!("amh: {named} is not a channel of {}", guest::task_name(&view))),
                (None, [only]) => only.clone(),
                (None, _) => return Err("amh: this guest has several channels; name one with --stream".to_owned()),
            };
            crate::guest_history::may_export(&caller.name, &guest::task_name(&view), &topics, &|topic| guest::topic_task(&view, &stream, topic))
                .map_err(|e| format!("amh: {e}"))?;
            for topic in &topics {
                guest::may_act(&view, &caller, &stream, topic)
                    .or_else(|e| if caller.name == guest::task_name(&view) { Ok(()) } else { Err(e) })?;
            }
            if guest::paused(&view) {
                return Err(format!("amh: {} is paused (guest.paused); nothing is done", guest::task_name(&view)));
            }
            let guests: Vec<u64> = settings::get(&view, "guest.zulip_senders").split(',').filter_map(|id| id.trim().parse().ok()).gather();
            if guests.is_empty() {
                return Err("amh: the guest's Zulip accounts are not configured (guest.KEY.zulip_senders); nothing is exported".to_owned());
            }
            let instant = |key: &str| {
                chrono::DateTime::parse_from_rfc3339(need(key)).map(|t| t.timestamp()).map_err(|_| format!("amh: --{key} takes a time like 2026-12-17T16:00:00Z"))
            };
            let (from, until) = (instant("from")?, instant("until")?);
            if until <= from || until - from > 31 * 86_400 {
                return Err("amh: --until must be after --from, at most 31 days later".to_owned());
            }
            let zone: chrono_tz::Tz = text("tz").unwrap_or("Asia/Shanghai").parse().map_err(|_| "amh: --tz takes a zone like Asia/Shanghai".to_owned())?;
            // Read with this machine's own bot, the guest agent's voice in the channel; no guest key is used.
            let agent_bot = crate::zulip::api(&view, "GET", "users/me", &[]).map_err(|e| format!("amh: {e}"))?["user_id"]
                .as_u64()
                .ok_or("amh: Zulip gave no user ID for this machine's bot")?;
            let mut messages = Vec::new();
            let mut all_read = true;
            for topic in &topics {
                let narrow = serde_json::json!([{"operator": "channel", "operand": stream}, {"operator": "topic", "operand": topic}]).to_string();
                let (posts, complete) = crate::guest_history::paginate(from, &mut |anchor, include| {
                    let page = crate::zulip::api(
                        &view,
                        "GET",
                        "messages",
                        &[
                            ("anchor", anchor.to_owned()),
                            ("num_before", crate::guest_history::PAGE.to_string()),
                            ("num_after", "0".to_owned()),
                            ("include_anchor", include.to_string()),
                            ("apply_markdown", "false".to_owned()),
                            ("narrow", narrow.clone()),
                        ],
                    )?;
                    Ok((page["messages"].as_array().cloned().unwrap_or_default(), page["found_oldest"].as_bool().unwrap_or(false)))
                })
                .map_err(|e| format!("amh: cannot read topic {topic:?}: {e}"))?;
                all_read &= complete;
                messages.add_all(posts);
            }
            let (entries, left) = crate::guest_history::select(&messages, &stream, &topics, &guests, agent_bot, from, until);
            let now = chrono::Utc::now().timestamp();
            let days = crate::guest_history::days(zone, from, until, now, all_read);
            let agent_name = match settings::get(&view, "guest.agent_name").trim() {
                "" => "agent".to_owned(),
                name => name.to_owned(),
            };
            let record = crate::guest_history::render(&entries, zone, &stream, &topics, from, until, &days, &agent_name);
            let out = Path::new(need("out"));
            let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let parent = out.parent().map(|p| p.to_string_lossy().into_owned()).filter(|p| !p.is_empty()).unwrap_or_else(|| ".".to_owned());
            let dir = crate::guest_files::destination(settings::get(&view, "guest.workdir"), &parent).map_err(|e| format!("amh: {e}"))?;
            let path = crate::guest_history::write_private(&dir, &name, &record).map_err(|e| format!("amh: {e}"))?;
            let guest_posts = entries.iter().filter(|e| e.speaker == crate::guest_history::Speaker::Guest).count();
            let incomplete: Vec<&str> = days.iter().filter(|(_, ok)| !ok).map(|(d, _)| d.as_str()).gather();
            format!(
                "wrote {} (mode 600): {} post(s), {guest_posts} by the guest, {} by the agent, from {} topic(s); left out {} by other speakers; incomplete day(s): {}\n",
                path.display(),
                entries.len(),
                entries.len() - guest_posts,
                topics.len(),
                left.other_speakers,
                if incomplete.is_empty() { "none".to_owned() } else { incomplete.join(", ") }
            )
        }
        ("mail", "recent") => {
            let hours: u64 = need("hours")
                .parse()
                .map_err(|_| "amh: --hours takes a whole number".to_owned())?;
            let since = chrono::Utc::now().timestamp() - (hours as i64) * 3600;
            let dir = store.root.join("manager_mail");
            let mut entries = Vec::new();
            for entry in fs::read_dir(&dir)
                .map_err(|e| format!("amh: cannot read {}: {e}", dir.display()))?
            {
                let Ok(entry) = entry else { continue };
                let Ok(at) = entry.metadata().and_then(|m| m.modified()) else {
                    continue;
                };
                let at = at
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                if at < since {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                let text = fs::read_to_string(entry.path()).unwrap_or_default();
                entries.push((name, at, text));
            }
            let mail_dir = settings::work_logs(&settings).join("manager_mail");
            let out = decide::recent_human(&entries, since, &mail_dir.to_string_lossy());
            if out.is_empty() {
                format!("nothing from the human in the last {hours} h\n")
            } else {
                out
            }
        }
        ("mail", "unread") => {
            let task = store.own(text("task_file"))?;
            // The stream-wide scan sees only the newest updates, so it can miss an old unread one that `tell human`, which asks the
            // task's own topic, refuses for. The task's own topic is asked the same way here.
            if crate::zulip::enabled(&settings) && !flag("all") {
                let earlier = crate::zulip::unread_earlier(&settings, task.tag(), &[]).map_err(failed)?;
                earlier
                    .iter()
                    .map(|entry| {
                        let (id, body) = entry.split_once(":\n").unwrap_or((entry, ""));
                        format!("== {id} topic {}\n{body}\n", task.tag())
                    })
                    .gather()
            } else if crate::zulip::enabled(&settings) {
                let waiting = crate::zulip::unread(&settings, &store.state_dir).map_err(failed)?;
                let shown = waiting
                    .iter()
                    .filter(|(_, topic, _, _)| flag("all") || topic == task.tag());
                shown
                    .map(|(id, topic, body, _)| format!("== zulip:{id} topic {topic}\n{body}\n"))
                    .gather()
            } else {
                let unread = mail::unread(&settings, task.tag(), &[]).map_err(failed)?;
                let theirs = unread.iter().filter(|header| header.is_own());
                theirs.map(|header| header.listed() + "\n").gather()
            }
        }
        ("mail", "handled") => {
            let _lock = store.lock()?;
            let mut task = store.own(text("task_file"))?;
            let (kept, n) =
                decide::without_awaiting(&store.record(watch::AWAITING)?, &task.name, need("mail"));
            if n == 0 {
                return Err(format!(
                    "amh: no message {} of the human is waiting for an answer from {}",
                    need("mail"),
                    task.name
                ));
            }
            store.set_record(watch::AWAITING, &kept)?;
            tasks::add_note(
                &mut task,
                &format!(
                    "handled the human's message {} without replying, because the human wrote: {}",
                    need("mail"),
                    need("because")
                ),
            );
            store.save(&task)?;
            "noted; you will not be reminded to answer that message\n".to_owned()
        }
        ("mail", "done") => {
            let source = Path::new(need("mail"));
            let name = source
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            let path = store.root.join("manager_mail").join(name);
            let stored = fs::read_to_string(&path)
                .map_err(|error| format!("amh: cannot read {}: {error}", path.display()))?;
            let (kind, generation, uid, key) = decide::routed_mail(name, &stored)?;
            let task = store.own(text("task_file"))?;
            let database = crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
            let owner = database.mail_owner(&key)?;
            if owner.as_deref() != Some(task.name.as_str()) {
                return Err(format!(
                    "amh: {name} was not routed to {} (recorded owner: {}); the owner hands it over by naming the file in `amh tell agent` to your task",
                    task.name,
                    owner.as_deref().unwrap_or("none")
                ));
            }
            let mut mailbox = match kind.as_str() {
                "human" => mail::Mailbox::human(&settings)?,
                "agent" => mail::Mailbox::agent(&settings)?,
                other => return Err(format!("amh: unknown mailbox {other} in {name}")),
            };
            if mailbox.uid_validity()? != generation {
                return Err(format!(
                    "amh: the {kind} mailbox was renumbered since {name} arrived; mark it read by hand"
                ));
            }
            mailbox.mark_read(&uid)?;
            let _lock = store.lock()?;
            let mut task = store.load(&task.name)?;
            tasks::add_note(
                &mut task,
                &format!("marked routed email {name} read after handling it"),
            );
            store.save(&task)?;
            format!("marked {name} read\n")
        }
        ("manager", "watchers") => {
            // After the stage-2 cut-over the daemon runs the watcher; restarting amh-watch would stop it (Conflicts=).
            let unit = if settings::state_dir()
                .join(crate::daemon::CLIENT_MARK)
                .exists()
            {
                "amhd.service"
            } else {
                UNIT
            };
            // A Mac has no systemd: the watcher is a launchd job (`watch.launchd_label`), restarted with launchctl.
            if cfg!(target_os = "macos") {
                let label = crate::release::launchd_label(&settings);
                // SAFETY: getuid has no preconditions.
                let target = format!("gui/{}/{label}", unsafe { libc::getuid() });
                let status = Command::new("launchctl")
                    .args(["kickstart", "-k", &target])
                    .status()
                    .map_err(|error| format!("amh: cannot run launchctl: {error}"))?;
                return Ok(status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(1));
            }
            let restarted = systemctl(&["restart", unit])?;
            return match restarted {
                0 => systemctl(&["--no-pager", "--lines=3", "status", unit]),
                failed => Ok(failed),
            };
        }
        // An agent can make itself main manager, when the human asks.
        ("manager", "become") => {
            // Only the caller's own session counts: --task-file could name someone else's task.
            let me = omnigent::own_address()
                .map_err(|_| "amh: run this from your agent session".to_owned())?;
            let lock = store.lock()?;
            let caller = store
                .active()?
                .into_iter()
                .find(|task| task.address() == me)
                .ok_or("amh: no active task runs at your session")?;
            let started_as_manager = caller.field("started_by") == Some("human")
                && caller.field("is_manager") == Some("true");
            let asked =
                text("because").is_some_and(|words| human_wrote_to(&store, caller.tag(), words));
            if !started_as_manager && !asked {
                return Err("amh: nothing changed: only an agent the human started as a manager, or one the human asked in its own thread (quote their words, naming the main manager, with --because), may become the main manager".to_owned());
            }
            let old = settings::get(&settings, "main_manager").to_owned();
            if old == me {
                say("you are already the main manager\n");
                return Ok(0);
            }
            let env = settings::state_dir().join("env.toml");
            let text_now = fs::read_to_string(&env).map_err(|error| format!("amh: {error}"))?;
            let backup = env.with_file_name(format!(
                "env.toml.pre-mainmgr-{}",
                chrono::Local::now().format("%Y%m%d%H%M%S")
            ));
            fs::write(&backup, &text_now)
                .map_err(|error| format!("amh: cannot back up env.toml: {error}"))?;
            let temp = env.with_file_name("env.toml.new");
            fs::write(&temp, work::with_main_manager(&text_now, &caller.name))
                .and_then(|()| fs::rename(&temp, &env))
                .map_err(|error| format!("amh: cannot write env.toml: {error}"))?;
            let mut adopted = 0;
            for mut report in work::repointed(store.active()?, &old, &me) {
                // The new main manager reports to nobody.
                if report.address() == me {
                    report.fields.retain(|(key, _)| key != "managerat");
                } else {
                    adopted += 1;
                }
                store.save(&report)?;
            }
            let previous = store
                .active()?
                .into_iter()
                .find(|task| task.address() == old);
            if let Some(mut previous) = previous.clone() {
                previous.fields.retain(|(key, _)| key != "managerat");
                previous.fields.push(("managerat".to_owned(), me.clone()));
                store.save(&previous)?;
            }
            // The message goes out after the lock is released.
            drop(lock);
            let told = match previous {
                Some(previous) => {
                    let text = work::envelope(
                        &me,
                        &format!(
                            "{} is the main manager now, on the human's order. Hand over each open item with `amh task move {} {} ITEM` (or finish it), then close your task with `amh task close {}`.",
                            caller.name, previous.name, caller.name, previous.name
                        ),
                    );
                    match omnigent::send(&settings, &old, &text) {
                        Ok(()) => format!("; told {} to hand over and close", previous.name),
                        Err(error) => format!("; telling {} failed: {error}", previous.name),
                    }
                }
                None => format!("; the old main manager {old} has no active task to hand over"),
            };
            format!(
                "you are the main manager; env.toml backed up to {}; {adopted} tasks now report to you{told}\n",
                backup.display()
            )
        }
        ("manager", "rotate") => {
            let meant = crate::meant::Meant::of(&store.load(need("who"))?);
            let (tool, model, effort) = (text("tool"), text("model"), text("effort"));
            let started_s = crate::replies::now_s();
            let dir = match text("dir") {
                Some(dir) if !crate::folders::usable(dir) => {
                    return Err(format!("amh: --dir {dir}: give an existing absolute directory"));
                }
                dir => dir.map(str::to_owned),
            };
            work::NEW_DIR.with_borrow_mut(|new| *new = dir);
            let new = agents::rotate(&settings, &store, &meant, tool, model, effort);
            work::NEW_DIR.with_borrow_mut(|new| *new = None);
            let new = new?;
            if human_started(false) {
                owe_first_reply(&store, &new, started_s);
            }
            new + "\n"
        }
        ("manager", "worktree") => {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
            let mut report = String::new();
            for repo in [home.join(".config"), store.root.clone()] {
                let git = Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["status", "--porcelain"])
                    .output()
                    .map_err(|error| format!("amh: cannot run git: {error}"))?;
                let dirty = String::from_utf8_lossy(&git.stdout);
                report += &work::worktree(&repo.display().to_string(), &dirty);
            }
            report
        }
        (group, action) => return Err(format!("amh: no action `{group} {action}`")),
    };
    say(&output);
    Ok(0)
}

#[cfg(test)]
mod maintain_tests {
    use crate::shared::{GatherExt as _};
    use crate::store::Store;
    use crate::taskfile;

    #[test]
    fn undeliverable_notices_drop_once_and_failures_back_off()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "amh-notices-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir(&root)?;
        let store = Store {
            root: root.clone(),
            state_dir: root.join("state"),
        };
        for (name, at) in [
            ("retired.md", "retired"),
            ("live.md", "omnigent://nowhere"),
            ("src.md", "omnigent://src"),
        ] {
            taskfile::write(
                &root.join(name),
                &format!("---\nstatus: running\nrunat: {at}\n---\n"),
            )?;
        }
        taskfile::write(
            &root.join("TODO.md"),
            "current:\n\nhuman pending:\n\nlow priority:\n\nprevious:\n",
        )?;
        {
            let _lock = store.lock()?;
            let mut source = store.load("src.md")?;
            crate::requests::queue(&mut source, "retired.md", "to nobody")?;
            crate::requests::queue(&mut source, "live.md", "to a dead port")?;
            store.save(&source)?;
        }
        // Nothing listens on port 9, so every send fails at once.
        let settings =
            super::Settings::from([("omnigent.url".to_owned(), "http://127.0.0.1:9".to_owned())]);
        for _ in 0..3 {
            let _ = super::deliver_requests(&settings, &store);
        }
        let database = crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
        let pending = database.pending_messages("agent")?;
        assert_eq!(pending.len(), 1);
        assert_eq!(
            (
                pending[0]["target"].as_str(),
                pending[0]["attempts"].as_i64()
            ),
            (Some("live.md"), Some(1))
        );
        let kinds: Vec<String> = database
            .events()?
            .iter()
            .filter_map(|event| event["kind"].as_str().map(str::to_owned))
            .filter(|kind| kind.starts_with("message ") && kind != "message queued")
            .gather();
        assert_eq!(kinds, ["message dropped", "message failed"]);
        // It failed for quota and nobody waits for quota now, so it is tried at once; for any other reason it waits its time.
        database.defer_message(pending[0]["id"].as_i64().unwrap_or_default(), super::omnigent::QUOTA_WAIT, chrono::Utc::now().timestamp())?;
        for _ in 0..2 {
            let _ = super::deliver_requests(&settings, &store);
        }
        assert_eq!(database.pending_messages("agent")?[0]["attempts"].as_i64(), Some(3));
        assert!(
            !crate::requests::notifications(&store.load("src.md")?)?
                .iter()
                .any(|n| n["to"] == "retired.md")
        );
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn a_notice_has_one_key_and_another_notice_of_its_number_a_different_one() {
        assert_eq!(super::notice_key(7, "a"), super::notice_key(7, "a"));
        assert_ne!(super::notice_key(7, "a"), super::notice_key(7, "b"));
        assert_ne!(super::notice_key(7, "a"), super::notice_key(8, "a"));
    }

    #[test]
    fn a_new_database_beside_shared_work_logs_leaves_other_machines_tasks_alone() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-foreign-{}-{}", std::process::id(), chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()));
        std::fs::create_dir(&root)?;
        let env = root.join("bot.env");
        std::fs::write(&env, "ZULIP_BOT_EMAIL=foreigntest-bot@example.invalid\nZULIP_BOT_API_KEY=x\nZULIP_SITE=https://example.invalid\n")?;
        let values: super::Settings = [("zulip.agent_stream", "agents"), ("zulip.env_file", &*env.to_string_lossy())].iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).gather();
        assert_eq!(crate::remote::machine(&values).as_deref(), Some("foreigntest"));
        crate::store::set_here(&values);
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        let file = |name: &str, machine: &str, on: &str| {
            let old = r#"[{"to":"NAME","text":"old notice"}]"#.replace("NAME", name);
            let records = format!(r#"[{{"id":"{name}#1","text":"wait","creator":"{name}","source":"t","stage":"added","evidence":"","blockers":["until: 2026-01-01T00:00:00Z"]}}]"#);
            taskfile::write(&root.join(name), &format!("---\nstatus: blocked\nrunat: omnigent://{name}\nmachine: {machine}\nblocked_on: {on}\nrequest_next: 2\nrequest_records: '{records}'\nrequest_notifications: '{old}'\npending_task_items:\n  - wait\n---\n"))
        };
        file("theirs.md", "foreignother", "human.md#35")?;
        file("theirs_date.md", "foreignother", "until 2026-01-01T00:00:00Z")?;
        file("ours.md", "foreigntest", "human.md#35")?;
        file("ours_date.md", "foreigntest", "until 2026-01-01T00:00:00Z")?;
        taskfile::write(&root.join("TODO.md"), "current:\n\nhuman pending:\n\nlow priority:\n\nprevious:\n")?;
        drop(store.lock()?);
        assert!(super::maintain(&store)?.is_empty());
        let database = crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
        let queued = database.pending_messages("agent")?;
        assert!(queued.iter().all(|m| !m["target"].as_str().unwrap_or_default().starts_with("theirs")), "{queued:?}");
        assert!(queued.iter().any(|m| m["target"] == "ours.md" && m["text"] == "old notice"));
        assert!(queued.iter().any(|m| m["target"] == "ours_date.md" && m["text"].as_str().is_some_and(|t| t.contains("block is over"))));
        // An item found nowhere is not "resolved": the task stays blocked.
        assert!(!queued.iter().any(|m| m["text"].as_str().is_some_and(|t| t.contains("human.md#35 is resolved"))));
        assert_eq!((store.load("ours.md")?.status(), store.load("theirs.md")?.status()), ("blocked", "blocked"));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn the_humans_order_to_end_an_agent_drops_its_questions_to_them() -> Result<(), Box<dyn std::error::Error>> {
        use crate::{requests, store::Store, tasks, tasks::Task};
        let root = std::env::temp_dir().join(format!("amh-terminate-{}", std::process::id()));
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        std::fs::create_dir_all(&store.state_dir)?;
        drop(store.lock()?);
        let settings = std::collections::BTreeMap::new();
        let mut human = Task::parse(tasks::HUMAN_TASK, "---\nstatus: running\nrunat: human\npending_task_items: []\n---\n")?;
        for (question, creator) in [("May I look?", "ended.md"), ("Tea or coffee?", "other.md")] {
            let item = tasks::add_item(&mut human, question, false)?.ok_or("no item")?;
            requests::register(&mut human, &item, creator, "test")?;
        }
        store.save(&human)?;
        let job = Task::parse("ended.md", "---\nstatus: running\nrunat: script:job\npending_task_items: []\n---\n")?;
        store.save(&job)?;
        let refused = crate::agents::close_task(&settings, &store, &crate::meant::Meant::of(&job), true, false, false);
        assert!(refused.is_err_and(|why| why.contains("still waits on the human")), "nobody else closes it");
        super::drop_open_work(&store, &crate::meant::Meant::of(&store.load("ended.md")?), "the human ordered it terminated")?;
        let _ = crate::agents::close_task(&settings, &store, &crate::meant::Meant::of(&store.load("ended.md")?), true, false, false);
        assert!(!store.load("ended.md")?.is_active());
        let left = store.load(tasks::HUMAN_TASK)?.items;
        assert!(left.len() == 1 && left[0].contains("Tea"), "{left:?}");
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn closing_a_task_releases_tasks_blocked_on_it_and_other_blocks_get_reminders()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "amh-maintain-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir(&root)?;
        let store = Store {
            root: root.clone(),
            state_dir: root.join("state"),
        };
        let file = |name: &str, status: &str, on: &str| {
            taskfile::write(
                &root.join(name),
                &format!(
                    "---\nstatus: {status}\nrunat: omnigent://{name}\nblocked_on: {on}\n---\n"
                ),
            )
        };
        file("other.md", "running", "")?;
        file("waiter.md", "blocked", "other.md")?;
        file("standing.md", "long_running", "other.md")?;
        file("human.md", "blocked", "human reviewing docs/plan.md")?;
        taskfile::write(
            &root.join("TODO.md"),
            "current:\n\nhuman pending:\n\nlow priority:\n\nprevious:\n",
        )?;
        // `maintain` takes the store lock per task itself.
        drop(store.lock()?);
        assert!(super::maintain(&store)?.is_empty());
        assert_eq!(store.load("waiter.md")?.status(), "blocked");
        let human = store.load("human.md")?;
        assert!(
            human
                .field(crate::tasks::BLOCK_REMIND)
                .is_some_and(|at| at.ends_with(" #0"))
        );
        let mut other = store.load("other.md")?;
        crate::tasks::set_status(&mut other, "done", None)?;
        store.save(&other)?;
        assert!(super::maintain(&store)?.is_empty());
        let waiter = store.load("waiter.md")?;
        assert_eq!(
            (waiter.status(), waiter.field("blocked_on")),
            ("running", None)
        );
        let standing = store.load("standing.md")?;
        assert_eq!(
            (standing.status(), standing.field("blocked_on")),
            ("long_running", None)
        );
        let database = crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
        let queued = database.pending_messages("agent")?;
        assert!(queued.iter().any(|m| {
            m["target"] == "waiter.md"
                && m["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("block is over (other.md is closed)"))
        }));
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}

#[cfg(test)]
mod zulip_followup_tests {
    #[test]
    fn delivered_message_with_cleanup_failure_does_not_request_merge() {
        let result = super::zulip_sent_followup(
            Err("You don't have permission to delete this message".to_owned()),
            || panic!("must not request consolidation after failed cleanup"),
        );
        let Err(error) = result else {
            panic!("cleanup failure must be reported")
        };
        assert!(error.contains("permission to delete"));
        assert!(error.contains("Do not resend or send a merged copy"));
        assert!(error.contains("Report only new information"));
        assert!(!error.contains("Merge them now"));
    }

    #[test]
    fn successful_cleanup_keeps_normal_reminder() {
        assert_eq!(
            super::zulip_sent_followup(Ok(()), || Ok("normal reminder".to_owned())),
            Ok("normal reminder".to_owned())
        );
        assert_eq!(
            super::zulip_sent_followup(Ok(()), || Ok(String::new())),
            Ok(String::new())
        );
    }
}

/// A routed email named in a forwarded message now belongs to the receiving task, so it can run `amh mail done`.
/// Only the sender that owns it, or anyone for a receipt with no recorded owner, hands it over.
fn hand_over_mail(
    store: &Store,
    sender: Option<&str>,
    receiver: &str,
    message: &str,
) -> Result<(), String> {
    let sender = store.own(sender).ok().map(|task| task.name.clone());
    let database = crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
    for name in decide::routed_names(message) {
        let Ok(stored) = fs::read_to_string(store.root.join("manager_mail").join(&name)) else {
            continue;
        };
        let Ok((_, _, _, key)) = decide::routed_mail(&name, &stored) else {
            continue;
        };
        let owner = database.mail_owner(&key)?;
        if owner.is_none() || owner == sender {
            database.set_mail_owner(&key, receiver)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod question_tests {
    use super::{Store, ask_human, repeated_item};

    #[test]
    fn a_message_repeating_the_askers_open_item_names_it() -> Result<(), String> {
        let root = std::env::temp_dir().join(format!("amh-repeated-question-{}", std::process::id()));
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        std::fs::write(root.join("TODO.md"), "current:\n\nhuman pending:\n\nlow priority:\n\nprevious:\n").map_err(|e| e.to_string())?;
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        let id = ask_human(&store, "a.md", "Should the parser accept tabs between columns?")?;
        let again = "Tests pass. Should the parser accept tabs (between columns)?";
        assert_eq!(repeated_item(&store, "a.md", again)?.map(|found| found.0), Some(id));
        assert_eq!(repeated_item(&store, "b.md", again)?, None);
        assert_eq!(repeated_item(&store, "a.md", "The parser accepts no tabs between columns for now.")?, None);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn a_question_skips_the_unread_gate() {
        assert!(!super::gate_applies("Push them now, or wait?"));
        assert!(super::gate_applies("Done: pushed."));
    }

    #[test]
    fn two_updates_may_be_unread_and_the_third_is_refused() {
        let unread = ["zulip:2:\n> b".to_owned(), "zulip:1:\n> a".to_owned()];
        assert!(!super::too_many_unread(&[]));
        assert!(!super::too_many_unread(&unread[..1]));
        assert!(super::too_many_unread(&unread));
    }

    #[test]
    fn a_refusal_echoes_the_refused_text() {
        let text = "Push them now?";
        let refusal = super::unread_refusal(&["1:\n> old".to_owned()], text);
        assert!(refusal.contains("nothing sent") && refusal.ends_with(text));
    }
}

/// The addresses of every machine's main manager among `tasks`, this machine's own first.
fn main_manager_roots(settings: &std::collections::BTreeMap<String, String>, tasks: &[crate::tasks::Task]) -> Vec<String> {
    let mut roots = vec![settings::get(settings, "main_manager").to_owned()];
    for task in tasks.iter().filter(|task| crate::remote::is_main_manager(settings, task)) {
        if !roots.iter().any(|root| root == task.address()) {
            roots.push(task.address().to_owned());
        }
    }
    roots
}
