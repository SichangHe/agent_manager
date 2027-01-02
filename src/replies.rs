//! Turn replies: after a human message, the agent's text at its next natural end of turn goes to the human.
// Agents like to reply in their terminal output, so whatever the agent says at the end of the turn is sent by itself;
// it uses `amh tell human` only for what the human needs before that. It is sent when no reply or turn end came since the human
// asked; an interruption by another message is no end of turn. Item notices and replaced messages must keep working with this.
// Replies to messages from the system or other agents do not go back to them.

use crate::shared::{GatherExt as _, SortShared as _};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

type Settings = std::collections::BTreeMap<String, String>;
use crate::store::Store;
use crate::{actions, agents, omnigent, work};

/// A turn that has not ended this long after the latest human message is no longer answered.
const EXPIRY_S: i64 = 12 * 3600;
/// A session that stays `running` with an assistant text as its newest item for this long ended its turn and waits on background commands.
const QUIET_S: i64 = 180;
/// The same, when Omnigent reports no active response: the turn ended, though background tasks keep the session `running`.
const ENDED_S: i64 = 10;
/// The newest items read to find a reply.
const ITEMS_MAX: usize = 500;
/// A reply that keeps failing to send is given up this long after the latest human message.
const RETRY_S: i64 = 600;

fn folder(state_dir: &Path) -> PathBuf {
    state_dir.join("amh-replies")
}

/// Whether any agent still owes the human a turn reply.
pub fn owed(state_dir: &Path) -> bool {
    fs::read_dir(folder(state_dir)).is_ok_and(|mut entries| {
        entries.any(|entry| entry.is_ok_and(|entry| !entry.file_name().to_string_lossy().starts_with('.')))
    })
}

/// The time to pass to `expect`, taken before sending, so no text of the turn predates it.
pub fn now_s() -> i64 {
    chrono::Utc::now().timestamp()
}

/// A message of the human that waits for its answer.
#[derive(Clone, Debug, PartialEq)]
pub struct Owed {
    /// Since when to look for the answer: when amh began to send the message, or later.
    pub at_s: i64,
    /// Its words, when they are known (`mark_of`).
    mark: Option<String>,
}

/// The unanswered human messages in a record row, oldest first; empty for an unreadable or old-format agent row.
fn parse(row: &str) -> Vec<Owed> {
    let mut words = row.split_whitespace();
    if words.next() != Some("human") {
        return Vec::new();
    }
    let mut marks = marks(row);
    // From the end: amh before Jan 2027 left the marks of answered messages before those of the others.
    let mut owed: Vec<Owed> = words.filter_map(|word| word.parse().ok()).gather::<Vec<i64>>().into_iter().rev()
        .map(|at_s| Owed { at_s, mark: marks.iter().rposition(|(of, _)| *of == at_s).map(|at| marks.remove(at).1) })
        .gather();
    owed.reverse();
    owed
}

/// By what the words of a message are known again in the history.
pub fn mark_of(words: &str) -> String {
    amh_base::pending_id::pending_id("", words.trim())
}

/// The times in a record row whose message's words are known, as `TIME=MARK`, which an older amh skips.
fn marks(row: &str) -> Vec<(i64, String)> {
    row.split_whitespace().filter_map(|word| word.split_once('=')).filter_map(|(at, mark)| Some((at.parse().ok()?, mark.to_owned()))).gather()
}

/// `expect`, when the human's message reaches the agent as a message of its own with exactly these `words`, if they are known.
pub fn expect_words(state_dir: &Path, address: &str, asked_s: i64, words: Option<&str>) -> Result<(), String> {
    record(state_dir, address, asked_s, words.map(mark_of))
}

/// Remember that the human sent the agent at `address` a message at `asked_s`; earlier unanswered ones stay.
pub fn expect(state_dir: &Path, address: &str, asked_s: i64) -> Result<(), String> {
    record(state_dir, address, asked_s, None)
}

fn record(state_dir: &Path, address: &str, asked_s: i64, mark: Option<String>) -> Result<(), String> {
    let id = omnigent::session(address)?;
    let dir = folder(state_dir);
    fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let file = dir.join(id);
    let row = fs::read_to_string(&file).unwrap_or_default();
    let mut owed: Vec<Owed> = parse(&row).into_iter().filter(|owed| asked_s - owed.at_s <= EXPIRY_S).gather();
    owed.push(Owed { at_s: asked_s, mark });
    write(&file, owed).map_err(|error| format!("cannot record the reply owed by {address}: {error}"))
}

/// The agent at `address` never read the human's message with these `words`, so it owes no answer to it.
pub fn forget(state_dir: &Path, address: &str, words: &str) -> Result<(), String> {
    let file = folder(state_dir).join(omnigent::session(address)?);
    let Ok(row) = fs::read_to_string(&file) else { return Ok(()) };
    let mut owed = parse(&row);
    let mark = mark_of(words);
    let Some(at) = owed.iter().rposition(|owed| owed.mark.as_ref() == Some(&mark)) else { return Ok(()) };
    owed.remove(at);
    match owed.is_empty() {
        true => fs::remove_file(&file),
        false => write(&file, owed),
    }
    .map_err(|error| format!("cannot drop the reply owed by {address}: {error}"))
}

/// The same for the first prompt of an agent that replaces another: that one prompt also stands for everything `transfer` moved here,
/// so one reply is owed for all of it, not one per message, which would wait for messages that never come.
pub fn expect_first(state_dir: &Path, address: &str, asked_s: i64) -> Result<(), String> {
    let file = folder(state_dir).join(omnigent::session(address)?);
    if let Ok(row) = fs::read_to_string(&file) {
        let later = parse(&row).into_iter().filter(|owed| owed.at_s > asked_s).gather();
        write(&file, later).map_err(|error| format!("cannot record the reply owed by {address}: {error}"))?;
    }
    expect(state_dir, address, asked_s)
}

/// Replace the row in `file` by the messages `owed`.
fn write(file: &Path, mut owed: Vec<Owed>) -> std::io::Result<()> {
    owed.shared_sort_by_key(|owed| owed.at_s);
    let marks = owed.iter().filter_map(|owed| Some(format!("{}={}", owed.at_s, owed.mark.as_ref()?)));
    let row: Vec<String> = owed.iter().map(|owed| owed.at_s.to_string()).chain(marks).gather();
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let temp = file.with_file_name(format!(".{name}.{}", std::process::id()));
    fs::write(&temp, format!("human {}\n", row.join(" "))).and_then(|()| fs::rename(&temp, file))
}

/// Whether a tool call ran `amh tell human` or `amh tell nobody`, so that this turn's final text goes to nobody.
// Text that only mentions the command, e.g. a code search for it, must not count, or a question goes unanswered.
fn told_human(item: &Value) -> bool {
    [&item["arguments"], &item["args"], &item["input"]].into_iter().any(|field| match field {
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(inner @ (Value::Object(_) | Value::Array(_))) => runs_tell(&inner),
            _ => runs_tell(field),
        },
        other => runs_tell(other),
    })
}

/// Whether any command in `call` is such a call: `amh` where a shell expects a command, not in a pattern, a quoted text or a file being written.
fn runs_tell(call: &Value) -> bool {
    let tells = |words: &[&str]| {
        let wrapper = |word: &&&str| ["command", "exec", "env", "time", "timeout"].contains(*word) || word.contains('=') || word.starts_with(|c: char| c.is_ascii_digit());
        let at = words.iter().take_while(wrapper).count();
        let Some((program, mut rest)) = words[at..].split_first() else { return false };
        if *program != "amh" && !program.ends_with("/amh") {
            return false;
        }
        if rest.first() == Some(&"--task-file") {
            rest = rest.get(2..).unwrap_or_default();
        }
        matches!(rest, ["tell", "human" | "nobody", ..]) && !rest.contains(&"--help")
    };
    match call {
        Value::String(text) => text.split(['\n', ';', '&', '|', '(', '{']).any(|part| tells(&part.split_whitespace().gather::<Vec<_>>())),
        Value::Array(parts) => tells(&parts.iter().filter_map(Value::as_str).gather::<Vec<_>>()) || parts.iter().any(runs_tell),
        Value::Object(fields) => fields.values().any(runs_tell),
        _ => false,
    }
}

/// Move what the agent at `old` owes the human to its replacement at `new`, as one reply because one prompt tells the new agent of all of it, so a reply owed when a task's agent is replaced comes from the new one.
// Without this, what a replacement agent says first does not reach the human.
pub fn transfer(state_dir: &Path, old: &str, new: &str) -> Result<(), String> {
    let id = |address: &str| address.strip_prefix(omnigent::PREFIX).map(str::to_owned);
    let (Some(old), Some(new)) = (id(old), id(new)) else {
        return Ok(());
    };
    let from = folder(state_dir).join(&old);
    let Ok(row) = fs::read_to_string(&from) else {
        return Ok(());
    };
    if let Some(at) = parse(&row).into_iter().map(|owed| owed.at_s).max() {
        expect(state_dir, &format!("{}{new}", omnigent::PREFIX), at)?;
    }
    fs::remove_file(&from).map_err(|error| format!("amh: cannot move the owed reply: {error}"))
}

fn text_of(item: &Value) -> Option<String> {
    let text: String = (item["type"] == "message" && item["role"] == "assistant")
        .then(|| item["content"].as_array())
        .flatten()?
        .iter()
        .filter_map(|part| part["text"].as_str())
        .gather::<Vec<_>>()
        .join("\n");
    Some(text.trim().to_owned()).filter(|text| !text.is_empty())
}

/// Where in `items`, newest first, the agent read each of the messages `owed` whose words are known; of equal ones, the first owed was read first.
// Times alone do not tell: they are whole seconds, and a slow send reaches the agent after what others sent later.
fn read_at(items: &[&Value], owed: &[Owed]) -> Vec<Option<usize>> {
    let mut read = Vec::new();
    let messages: Vec<(usize, i64, String)> = items.iter().enumerate().rev()
        .filter(|(_, item)| item["type"] == "message" && item["role"] == "user")
        .filter_map(|(at, item)| Some((at, item["created_at"].as_i64()?, mark_of(&omnigent::words_of(item)))))
        .gather();
    for owed in owed {
        let found = messages.iter().find(|(at, read_s, mark)| owed.mark.as_ref() == Some(mark) && *read_s >= owed.at_s && !read.contains(&Some(*at)));
        read.push(found.map(|(at, ..)| *at));
    }
    read
}

/// When the agent took the user messages recorded since `since_s`, oldest first.
fn taken_s<'a>(items: impl Iterator<Item = &'a Value>, since_s: i64) -> Vec<i64> {
    let mut times: Vec<i64> = items
        .filter(|item| item["type"] == "message" && item["role"] == "user")
        .filter_map(|item| item["created_at"].as_i64())
        .filter(|at| *at >= since_s)
        .gather();
    times.shared_sort();
    times
}

/// What stays of the messages `owed` once those in `answered` have their reply. Pure.
/// The rest were not in the turns that answered, so they count from after the messages of those.
fn left(items: &[Value], owed: &[Owed], answered: &[Owed]) -> Vec<Owed> {
    let mut rest = owed.to_vec();
    for done in answered {
        if let Some(at) = rest.iter().position(|owed| owed == done) {
            rest.remove(at);
        }
    }
    let known = read_at(&items.iter().gather::<Vec<_>>(), answered).into_iter().flatten().filter_map(|at| items[at]["created_at"].as_i64()).max();
    let last_taken = answered.first().and_then(|first| taken_s(items.iter(), first.at_s).get(answered.len() - 1).copied()).max(known);
    rest.into_iter().map(|owed| Owed { at_s: last_taken.map_or(owed.at_s, |last| (last + 1).max(owed.at_s)), ..owed }).gather()
}

/// The text an agent ended a turn with.
#[derive(Debug, PartialEq)]
pub struct Said {
    pub text: String,
    pub said_s: i64,
    /// When the turn began, or later when the human wrote: what the agent told the human itself since then belongs to it.
    pub since_s: i64,
}

fn joined(said: &[Said]) -> String {
    said.iter().map(|end| end.text.as_str()).gather::<Vec<_>>().join("\n\n")
}

/// The replies to the human messages `owed` from session items, newest first, and the messages they answer; `None` while none has a natural end of turn yet. Pure.
///
/// A natural end of turn is an assistant text the agent stopped on by itself: the next item is a user message (the agent was idle when it came), or it is the newest item and `newest_ended`.
/// A message that interrupts a turn comes after a tool result, so the text before it is no natural end.
/// Each human message is answered by the first natural end after it; the distinct answers go out oldest first.
/// A message whose words are known is looked up by them; while it is among `waiting`, the marks of what the agent has not read yet, it has no answer.
/// For the others the times decide: the second of several needs a second user message before that end, and so on: until then it waits for a later turn.
pub fn reply_said(items: &[Value], owed: &[Owed], waiting: &[String], newest_ended: bool) -> Option<(Vec<Said>, Vec<Owed>)> {
    // Older messages may be missing from a full page, so they are not counted then.
    let whole = items.len() < ITEMS_MAX || items.last().and_then(|item| item["created_at"].as_i64()) < owed.first().map(|owed| owed.at_s);
    // Other kinds, e.g. `resource_event`, say nothing about turns.
    let items: Vec<&Value> = items
        .iter()
        .filter(|item| {
            ["message", "function_call", "function_call_output"]
                .contains(&item["type"].as_str().unwrap_or_default())
        })
        .gather();
    let ends: Vec<(usize, i64, String)> = items
        .iter()
        .enumerate()
        .filter(|(at, _)| match at {
            0 => newest_ended,
            // Meta Harness lists what the agent has not read yet as the newest messages: they do not show that the turn ended.
            _ if items[at - 1]["waiting"] == true => newest_ended,
            _ => items[at - 1]["type"] == "message" && items[at - 1]["role"] == "user",
        })
        .filter_map(|(at, item)| Some((at, item["created_at"].as_i64()?, text_of(item)?)))
        .gather();
    // Whether item `at` belongs to a turn that knew of the message sent at `asked`: the message before it came no earlier.
    // Without one in these items the turn is long, and the time alone decides.
    // A message sent during a turn waits for the next one; the end of the running turn is not its answer.
    let after = |at: usize, made_s: i64, asked: i64| {
        let before = items[at + 1..].iter().find(|item| item["type"] == "message" && item["role"] == "user");
        before.and_then(|message| message["created_at"].as_i64()).unwrap_or(made_s - 1) >= asked
    };
    let mut answers: Vec<(usize, Said)> = Vec::new();
    let mut answered: Vec<Owed> = Vec::new();
    for (message, read) in owed.iter().zip(read_at(&items, owed)) {
        if read.is_none() && message.mark.as_ref().is_some_and(|mark| waiting.contains(mark)) {
            continue;
        }
        let asked = &message.at_s;
        // Whether item `at` came after the agent read this message.
        let follows = |at: usize, made_s: i64| read.map_or_else(|| after(at, made_s, *asked), |read| at < read);
        // Omnigent records a message up to a second after it was sent, so a second one can look no later than the first one's record.
        let taken = |at: usize| read.is_some() || answered.is_empty() || !whole || taken_s(items[at + 1..].iter().copied(), owed[0].at_s).len() > answered.len();
        let Some(first) = ends.iter().rev().find(|(at, end_s, _)| follows(*at, *end_s) && taken(*at)) else {
            continue;
        };
        answered.push(message.clone());
        // No duplicates to the human: a turn that already messaged the human with `amh tell human` owes no echo.
        let told = items.iter().enumerate().skip(first.0 + 1).any(|(at, item)| {
            item["type"] == "function_call"
                && item["created_at"].as_i64().is_some_and(|made_s| follows(at, made_s))
                && told_human(item)
        });
        if !told && !answers.iter().any(|known| known.0 == first.0) {
            let (at, said_s, text) = first.clone();
            // A message that came during the turn stands after a tool result.
            let began = items[at + 1..].iter().enumerate().find(|(n, item)| {
                item["type"] == "message" && item["role"] == "user" && items.get(at + n + 2).is_none_or(|older| text_of(older).is_some())
            });
            let since_s = began.and_then(|(_, message)| message["created_at"].as_i64()).unwrap_or(*asked).max(*asked);
            answers.push((at, Said { text, said_s, since_s }));
        }
    }
    answers.shared_sort_by_key(|answer| std::cmp::Reverse(answer.0));
    (!answered.is_empty()).then(|| (answers.into_iter().map(|(_, said)| said).gather(), answered))
}

/// `reply_said` as one text, for messages whose words are not known.
#[cfg(test)]
pub fn reply(items: &[Value], asked_s: &[i64], newest_ended: bool) -> Option<(String, Vec<i64>)> {
    let owed: Vec<Owed> = asked_s.iter().map(|at_s| Owed { at_s: *at_s, mark: None }).gather();
    reply_said(items, &owed, &[], newest_ended).map(|(said, answered)| (joined(&said), answered.iter().map(|owed| owed.at_s).gather()))
}

/// Send each owed reply whose turn ended naturally; called by the watcher every poll.
pub fn forward(settings: &Settings, store: &Store) -> Vec<String> {
    let Ok(entries) = fs::read_dir(folder(&store.state_dir)) else {
        return Vec::new();
    };
    let mut log = Vec::new();
    for path in entries.flatten().map(|entry| entry.path()) {
        let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        if id.starts_with('.') {
            continue;
        }
        let Ok(row) = fs::read_to_string(&path) else {
            continue;
        };
        let done = |log: &mut Vec<String>, line: String| {
            // A human message recorded meanwhile changes the row, so its reply stays owed.
            if fs::read_to_string(&path).is_ok_and(|now| now == row)
                && let Err(error) = fs::remove_file(&path)
            {
                log.push(format!("cannot remove {}: {error}", path.display()));
            }
            log.push(line);
        };
        let owed = parse(&row);
        let address = format!("{}{}", omnigent::PREFIX, id);
        let Some(latest_s) = owed.last().map(|owed| owed.at_s) else {
            done(
                &mut log,
                format!("turn reply of {address}: not owed to the human; dropped"),
            );
            continue;
        };
        if now_s() - latest_s > EXPIRY_S {
            done(
                &mut log,
                format!("turn reply of {address}: no turn end within 12 h; dropped"),
            );
            continue;
        }
        // Replaced before it answered (e.g. its turn failed and its manager restarted the task): the new agent owes it.
        if let Some(new) = omnigent::superseded_in(store, &address) {
            match transfer(&store.state_dir, &address, &new) {
                Ok(()) => log.push(format!("turn reply of {address}: moved to its replacement {new}")),
                Err(error) => log.push(format!("turn reply of {address}: moving to {new} failed: {error}")),
            }
            continue;
        }
        let (state, evidence) = omnigent::status(settings, &address);
        // A turn that fails has no end text; say so instead of nothing.
        if state == "error" {
            let line = match failed_notice(settings, store, &address, &evidence, latest_s) {
                Ok(to) => format!("turn reply of {address}: the turn failed; told {to}"),
                Err(error) => format!("turn reply of {address}: the turn failed; telling the human failed: {error}"),
            };
            done(&mut log, line);
            continue;
        }
        if state != "ready" && state != "running" {
            continue;
        }
        // Asked before the items: a message goes from here to there, so in the other order it can be missed in both.
        let waiting: Vec<String> = match owed.iter().any(|owed| owed.mark.is_some()).then(|| omnigent::session_value(settings, &address)) {
            None => Vec::new(),
            Some(Ok(session)) if !session.is_null() => {
                session["pending_inputs"].as_array().into_iter().flatten().map(|message| mark_of(&omnigent::words_of(message))).gather()
            }
            Some(answer) => {
                log.push(format!("turn reply of {address}: cannot read what waits for it: {}", answer.err().unwrap_or_else(|| "the answer broke off".to_owned())));
                continue;
            }
        };
        let items = omnigent::api(
            settings,
            "GET",
            &format!("/v1/sessions/{id}/items?limit={ITEMS_MAX}&order=desc"),
            None,
        );
        let items = match items {
            Ok(items) => items["data"].as_array().cloned().unwrap_or_default(),
            Err(error) => {
                log.push(format!(
                    "turn reply of {address}: cannot read items: {error}"
                ));
                continue;
            }
        };
        // Claude sessions stay `running` after the turn ends while background commands run.
        // Without asking whether a response is active, a reply before a wait on a subagent goes out only after `QUIET_S`.
        let responding = || {
            omnigent::api(settings, "GET", &format!("/v1/sessions/{id}?include_items=false"), None)
                .map_or(true, |session| !session["active_response_id"].is_null())
        };
        let quiet = items
            .iter()
            .find(|item| item["type"] != "resource_event")
            .and_then(|item| text_of(item).and(item["created_at"].as_i64()))
            .is_some_and(|at| {
                let age = now_s() - at;
                age >= QUIET_S || (age >= ENDED_S && state == "running" && !responding())
            });
        let Some((said, answered)) = reply_said(&items, &owed, &waiting, state == "ready" || quiet) else {
            continue;
        };
        // Messages recorded meanwhile stay owed.
        let settle = |log: &mut Vec<String>, line: String| {
            let left = left(&items, &parse(&fs::read_to_string(&path).unwrap_or_default()), &answered);
            let kept = match left.is_empty() {
                true if !path.exists() => Ok(()),
                true => fs::remove_file(&path),
                false => write(&path, left),
            };
            if let Err(error) = kept {
                log.push(format!("cannot update {}: {error}", path.display()));
            }
            log.push(line);
        };
        let text = joined(&said);
        // A bare "Sent." (what amh tells agents to end with) is no reply; sending it would be wasted traffic.
        let bare = matches!(text.trim().trim_end_matches('.').to_lowercase().as_str(), "sent" | "done" | "ok" | "sent to manager" | "nothing to send");
        if text.is_empty() || bare {
            settle(&mut log, format!("turn reply of {address}: the turn already told the human with amh; no echo"));
            // Also then, several unread messages get a new turn that tells the human.
            if let Err(error) = merge_nudge(settings, store, &address) {
                log.push(format!("merge reminder for {address} failed: {error}"));
            }
            continue;
        }
        // Replaced while amh asked Omnigent: the new agent answers, so this must not go out too.
        if omnigent::superseded_in(store, &address).is_some() {
            continue;
        }
        match send(settings, store, &address, &said) {
            Ok(to) => settle(&mut log, format!("turn reply of {address} sent to {to}")),
            Err(error) if now_s() - latest_s > RETRY_S => settle(
                &mut log,
                format!("turn reply of {address} failed; dropped: {error}"),
            ),
            Err(error) => log.push(format!("turn reply of {address} failed; retrying: {error}")),
        }
    }
    log
}

/// Start a turn of the agent at `address` asking it to merge its unread updates when the human has 3 or more unread.
fn merge_nudge(settings: &Settings, store: &Store, address: &str) -> Result<(), String> {
    let Some(task) = store.active()?.into_iter().find(|task| task.address() == address) else {
        return Ok(());
    };
    if !crate::zulip::enabled(settings) || !actions::writes_to_human(settings, &task)? {
        return Ok(());
    }
    let reminder = crate::zulip::consolidation_reminder(settings, task.tag(), "")?;
    if reminder.is_empty() {
        return Ok(());
    }
    omnigent::send(settings, address, &reminder)
}

/// Tell the human that the turn of the agent at `address` they started failed (`evidence`, from Omnigent), not before `failed_s`; returns who was told.
fn failed_notice(settings: &Settings, store: &Store, address: &str, evidence: &str, failed_s: i64) -> Result<String, String> {
    let why: String = omnigent::why_failed(evidence)
        .chars()
        .take(300)
        .gather();
    send(
        settings,
        store,
        address,
        &[Said {
            text: format!("(amh) The agent's turn on your message failed, so it has no reply: {why}"),
            said_s: failed_s,
            since_s: failed_s,
        }],
    )
}

/// Send `said`, the end-of-turn replies of the agent at `address`, to the human, or to its manager when it may not write to the human or its task is closed; returns who got it.
/// amh may have been killed right after it sent all of it or the first ones, and an outage may have kept it from trying again for hours.
fn send(settings: &Settings, store: &Store, address: &str, said: &[Said]) -> Result<String, String> {
    // A replaced agent's notice goes out under its task, now run by the new agent.
    let current = omnigent::superseded_in(store, address).unwrap_or_else(|| address.to_owned());
    // A closed task must not make its agent's reply fail over and over and be dropped.
    let tasks = store.at(&current)?;
    let Some(task) = tasks.iter().find(|task| task.is_active()).or(tasks.first()).cloned() else {
        return Ok("nobody: no task has this agent".to_owned());
    };
    if task.is_active() && actions::writes_to_human(settings, &task)? {
        // Trying again would not help, and once Zulip is set up nobody wants the old replies.
        if !crate::mail::reaches_human(settings) {
            return Ok("nobody: neither Zulip nor mail is set up; the human reads it with `amh view`".to_owned());
        }
        let mut left = said;
        // A try sent some from the first on, as one message.
        while let Some(n_sent) = (1..=left.len()).rev().find(|n| {
            crate::zulip::already_sent(&store.state_dir, task.tag(), "", &joined(&left[..*n]), left[0].said_s, left[0].since_s)
        }) {
            left = &left[n_sent..];
        }
        let Some(first) = left.first() else {
            return Ok("human at an earlier try".to_owned());
        };
        let mut as_reply = settings.clone();
        as_reply.insert(crate::zulip::REPLY_SAID_S.to_owned(), first.said_s.to_string());
        let (receipt, reminder) = actions::tell_human(&as_reply, &task, "", &joined(left), &[], &[], false)?;
        if !reminder.is_empty() {
            let note = format!(
                "amh sent the text you ended your turn with to the human.\n{receipt}{reminder}"
            );
            omnigent::send(settings, address, &note)?;
        }
        return Ok("human".to_owned());
    }
    let text = joined(said);
    let manager = task.field("managerat").unwrap_or_default().to_owned();
    let clipped: String = text.chars().take(work::MANAGER_MESSAGE_CHARS_MAX).gather();
    let more = if text.chars().count() > work::MANAGER_MESSAGE_CHARS_MAX {
        "…"
    } else {
        ""
    };
    let message = work::envelope(
        address,
        &format!("{} (end of turn): {clipped}{more}", task.name),
    );
    agents::report(settings, store, &manager, &message, false)?;
    Ok(manager)
}

#[cfg(test)]
mod tests {
    use super::reply;
    use crate::shared::{GatherExt as _};
    #[test]
    fn an_owed_reply_moves_to_the_replacement_and_tell_nobody_silences_it() {
        let dir = std::env::temp_dir().join(format!("amh-replies-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        super::expect(&dir, "omnigent://old", 100).unwrap();
        super::transfer(&dir, "omnigent://old", "omnigent://new").unwrap();
        assert!(!super::folder(&dir).join("old").exists());
        let row = std::fs::read_to_string(super::folder(&dir).join("new")).unwrap();
        assert_eq!(times(&super::parse(&row)), vec![100]);
        // Two unanswered messages and the order to replace the agent: the new agent's one prompt owes one reply; a message after it owes its own.
        let owed = |id: &str| super::parse(&std::fs::read_to_string(super::folder(&dir).join(id)).unwrap());
        for at in [200, 210] {
            super::expect(&dir, "omnigent://two", at).unwrap();
        }
        super::transfer(&dir, "omnigent://two", "omnigent://fresh").unwrap();
        super::expect(&dir, "omnigent://fresh", 230).unwrap();
        super::expect_first(&dir, "omnigent://fresh", 220).unwrap();
        assert_eq!(times(&owed("fresh")), [220, 230]);
        let first_turn = [said(226, "took over"), user(222)];
        assert_eq!(super::reply(&first_turn, &[220], true), Some(("took over".to_owned(), vec![220])));
        let call = serde_json::json!({"type": "function_call", "arguments": "{\"command\": \"amh tell nobody\"}"});
        assert!(super::told_human(&call));
        let ran = |command: &str| super::told_human(&serde_json::json!({"arguments": serde_json::json!({"command": command}).to_string()}));
        for command in [
            "cd /tmp && amh tell human --file /tmp/h.txt | tail -3",
            "cat > /tmp/h <<'E'\nhello\nE\namh --task-file x.md tell human < /tmp/h",
            "A=1 timeout 30 ~/.cargo/bin/amh tell nobody",
        ] {
            assert!(ran(command), "{command}");
        }
        assert!(super::told_human(&serde_json::json!({"input": {"command": ["bash", "-lc", "amh tell human hi"]}})));
        for command in [
            r#"cd ~/src/amh; grep -n "tell nobody\|\"nobody\"" -r src"#,
            "python3 - <<'E'\ns.replace('need no `amh tell nobody`', '')\nE",
            "amh tell human --help",
            "amh tell manager 'I will tell human later'",
        ] {
            assert!(!ran(command), "{command}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    use serde_json::{Value, json};

    /// Messages whose words are not known.
    fn unmarked(asked_s: &[i64]) -> Vec<super::Owed> {
        asked_s.iter().map(|at_s| super::Owed { at_s: *at_s, mark: None }).gather()
    }
    fn times(owed: &[super::Owed]) -> Vec<i64> {
        owed.iter().map(|owed| owed.at_s).gather()
    }
    fn left(items: &[Value], owed: &[i64], answered: &[i64]) -> Vec<i64> {
        times(&super::left(items, &unmarked(owed), &unmarked(answered)))
    }
    fn reply_said(items: &[Value], asked_s: &[i64], newest_ended: bool) -> Option<(Vec<super::Said>, Vec<i64>)> {
        super::reply_said(items, &unmarked(asked_s), &[], newest_ended).map(|(said, answered)| (said, times(&answered)))
    }
    fn said(at: i64, text: &str) -> Value {
        json!({"type":"message","role":"assistant","created_at":at,"content":[{"type":"output_text","text":text}]})
    }
    fn user(at: i64) -> Value {
        json!({"type":"message","role":"user","created_at":at,"content":[]})
    }
    fn tool(at: i64) -> Value {
        json!({"type":"function_call","created_at":at,"arguments":"amh tell human x"})
    }
    fn output(at: i64) -> Value {
        json!({"type":"function_call_output","created_at":at})
    }

    #[test]
    fn the_same_words_as_the_answer_before_are_an_answer_of_their_own() {
        // The second message came during the turn on the first, so it is owed from just after the first was taken.
        let items = [said(4000, "Yes."), user(41), said(40, "Yes."), user(10)];
        let rest = left(&items[2..], &[10, 20], &[10]);
        assert_eq!(reply_said(&items, &rest, true), Some((vec![super::Said { text: "Yes.".to_owned(), said_s: 4000, since_s: 41 }], rest)));
        // The turn before told the human itself and ended without a text: what it told is no answer to a later message.
        let after_a_silent_turn = [said(90, "Yes."), user(80), output(49), user(41), said(40, "No.")];
        assert_eq!(reply_said(&after_a_silent_turn, &[79], true).map(|(said, _)| said[0].since_s), Some(79));
        // A message that interrupted the turn does not begin it.
        let interrupted = [said(60, "Yes."), user(50), output(49), user(41), said(40, "No.")];
        assert_eq!(reply_said(&interrupted, &[41], true).map(|(said, _)| said[0].since_s), Some(41));
    }

    #[test]
    fn what_else_was_read_in_the_second_of_the_humans_message_is_not_the_humans() {
        let read = |at: i64, text: &str| json!({"type":"message","role":"user","created_at":at,"content":[{"text":text}]});
        let mark = super::mark_of("Please do it.");
        let answer = |items: Vec<Value>, mark: Option<&String>, waiting: &[String]| {
            super::reply_said(&items, &[super::Owed { at_s: 10, mark: mark.cloned() }], waiting, true).map(|(said, _)| super::joined(&said))
        };
        let (known, waits) = (Some(&mark), std::slice::from_ref(&mark));
        let noted = vec![said(20, "Noted."), read(10, "Task tag: t"), said(5, "old")];
        assert_eq!(answer(noted.clone(), known, waits), None);
        assert_eq!(answer([vec![said(90, "Done."), read(60, "Please do it.")], noted.clone()].concat(), known, &[]).as_deref(), Some("Done."));
        assert_eq!(answer(vec![said(20, "Done."), read(10, "Go on."), read(10, "Please do it.")], known, &[]).as_deref(), Some("Done."), "read together: 1 answer to all");
        assert_eq!(answer(noted.clone(), None, &[]).as_deref(), Some("Noted."), "words unknown, e.g. in a first prompt: the times alone decide");
        // Sent at 10, but so slowly that the agent read another message before it.
        let slow = vec![read(30, "Please do it."), said(25, "Noted."), read(20, "Go on.")];
        assert_eq!(answer(slow.clone(), known, &[]), None);
        assert_eq!(answer([vec![said(40, "Done.")], slow].concat(), known, &[]).as_deref(), Some("Done."));
    }

    #[test]
    fn each_of_several_messages_gets_its_own_answer() {
        let read = |at: i64, text: &str| json!({"type":"message","role":"user","created_at":at,"content":[{"text":text}]});
        let owed = |at_s: i64, text: &str| super::Owed { at_s, mark: Some(super::mark_of(text)) };
        let text = |answer: Option<(Vec<super::Said>, Vec<super::Owed>)>| answer.map(|(said, answered)| (super::joined(&said), answered));
        // Both sent in second 10, and the agent read a message of another agent together with the first.
        let both = [owed(10, "one"), owed(10, "two")];
        let first = [said(20, "Done 1."), read(10, "Go on."), read(10, "one")];
        let waits = [super::mark_of("two")];
        assert_eq!(text(super::reply_said(&first, &both, &waits, true)), Some(("Done 1.".to_owned(), both[..1].to_vec())));
        let rest = super::left(&first, &both, &both[..1]);
        assert_eq!(rest, [owed(11, "two")], "the mark of the answered one is gone");
        assert_eq!(super::reply_said(&first, &rest, &waits, true), None);
        let second = [vec![said(40, "Done 2."), read(30, "two")], first.to_vec()].concat();
        assert_eq!(text(super::reply_said(&second, &rest, &[], true)), Some(("Done 2.".to_owned(), rest.clone())));
        // The first still waits; the second, whose words are not known, was read and answered.
        let relayed = [owed(10, "one"), super::Owed { at_s: 12, mark: None }];
        let second = [said(25, "Done 2."), read(20, "relayed")];
        assert_eq!(text(super::reply_said(&second, &relayed, &[super::mark_of("one")], true)), Some(("Done 2.".to_owned(), relayed[1..].to_vec())));
        // The same words twice, the first sent so slowly that the agent read others' messages before it.
        let same = [owed(10, "yes"), owed(11, "yes")];
        let first = [said(40, "Done 1."), read(30, "yes"), said(25, "Noted."), read(20, "Go on.")];
        assert_eq!(text(super::reply_said(&first, &same, &[super::mark_of("yes")], true)), Some(("Done 1.".to_owned(), same[..1].to_vec())));
        let rest = super::left(&first, &same, &same[..1]);
        assert_eq!(super::reply_said(&first, &rest, &[super::mark_of("yes")], true), None, "the first answer does not go out again");
        let second = [vec![said(60, "Done 2."), read(50, "yes")], first.to_vec()].concat();
        assert_eq!(text(super::reply_said(&second, &rest, &[], true)), Some(("Done 2.".to_owned(), rest.clone())));
    }

    #[test]
    fn the_mark_stays_with_its_message() {
        let dir = std::env::temp_dir().join(format!("amh-marks-{}", std::process::id()));
        super::expect_words(&dir, "omnigent://a", 100, Some(" Please do it.\n")).unwrap();
        super::expect(&dir, "omnigent://a", 110).unwrap();
        let row = std::fs::read_to_string(super::folder(&dir).join("a")).unwrap();
        assert_eq!((times(&super::parse(&row)), super::marks(&row)), (vec![100, 110], vec![(100, super::mark_of("Please do it."))]));
        super::transfer(&dir, "omnigent://a", "omnigent://b").unwrap();
        let row = std::fs::read_to_string(super::folder(&dir).join("b")).unwrap();
        assert_eq!((times(&super::parse(&row)), super::marks(&row)), (vec![110], vec![]), "the fresh agent reads it in its first prompt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_message_sent_before_the_one_before_was_recorded_has_an_answer_of_its_own() {
        // The first is recorded at 11 and its turn ends at 24; only then is the second recorded.
        let items = [said(26, "second"), user(24), said(24, "first"), user(11), said(5, "old"), user(4)];
        for owed in [[10, 11], [11, 11], [9, 10], [10, 10]] {
            let both = Some(("first\n\nsecond".to_owned(), owed.to_vec()));
            assert_eq!(reply(&items, &owed, true), both, "{owed:?}: seen only after both turns");
            let first = reply(&items[2..], &owed, true);
            assert_eq!(first, Some(("first".to_owned(), vec![owed[0]])), "{owed:?}");
            let rest = left(&items[2..], &owed, &[owed[0]]);
            assert_eq!(rest, [12]);
            assert_eq!(reply(&items[2..], &rest, true), None, "the first turn does not answer again");
            assert_eq!(reply(&items, &rest, true), Some(("second".to_owned(), rest.clone())));
            assert!(left(&items, &rest, &rest).is_empty());
        }
        // Both taken into one turn, as Codex does: one answer.
        let one_turn = [said(26, "both"), user(12), output(11), user(11)];
        assert_eq!(reply(&one_turn, &[10, 11], true), Some(("both".to_owned(), vec![10, 11])));
        // A message recorded as owed meanwhile stays as it is.
        assert_eq!(left(&one_turn, &[10, 11, 30], &[10, 11]), [30]);
        // Older messages may be missing from a full page: the times alone decide.
        let long: Vec<Value> = [said(900, "end")].into_iter().chain((0..499).map(|n| output(899 - n))).gather();
        assert_eq!(reply(&long, &[10, 11], true), Some(("end".to_owned(), vec![10, 11])));
    }

    #[test]
    fn owed_reply_is_the_first_natural_end_after_each_human_message() {
        let asked = [10];
        assert_eq!(reply(&[user(10), said(5, "old")], &asked, true), None);
        // Still working: newest text not known to have ended the turn.
        assert_eq!(reply(&[said(12, "working"), user(10)], &asked, false), None);
        // A turn that ran `amh tell human` already answered: the end-of-turn text is not echoed.
        let event = json!({"type":"resource_event","created_at":15});
        let ended = [event, said(14, " done \n"), output(13), tool(12), user(10)];
        assert_eq!(reply(&ended, &asked, true), Some((String::new(), vec![10])));
        // An agent that compacted itself: the compaction after its answer hides nothing.
        let compacted = [json!({"type":"slash_command","created_at":16}), json!({"type":"compaction","created_at":16}), said(14, "answer"), user(10)];
        assert_eq!(reply(&compacted, &asked, true), Some(("answer".to_owned(), vec![10])));
        // Another tool call does not count.
        let other = json!({"type":"function_call","created_at":12,"arguments":"ls"});
        let plain = [said(14, "done"), output(13), other, user(10)];
        assert_eq!(reply(&plain, &asked, true), Some(("done".to_owned(), vec![10])));
        // A task: the answer ended the turn; a notification started another turn, whose text is not owed.
        let steer = [
            said(30, "later"),
            user(29),
            said(20, "answer"),
            output(15),
            json!({"type":"function_call","created_at":12,"arguments":"ls"}),
            user(10),
        ];
        assert_eq!(
            reply(&steer, &asked, true),
            Some(("answer".to_owned(), vec![10]))
        );
        // A message interrupting a turn after a tool result is no end; the text before it is not sent.
        let interrupted = [
            said(30, "final"),
            output(28),
            user(25),
            output(22),
            said(20, "mid"),
            user(10),
        ];
        assert_eq!(
            reply(&interrupted, &asked, true),
            Some(("final".to_owned(), vec![10]))
        );
        // Two human messages answered by two natural ends, oldest first.
        let two = [said(40, "second"), user(35), said(20, "first"), user(10)];
        assert_eq!(
            reply(&two, &[10, 35], true),
            Some(("first\n\nsecond".to_owned(), vec![10, 35]))
        );
        assert_eq!(
            reply(&two[1..], &[10, 35], false),
            Some(("first".to_owned(), vec![10]))
        );
        // A text in the same second as the delivery belongs to the previous turn.
        assert_eq!(reply(&[user(10), said(10, "old")], &asked, true), None);
        // Both asked before one natural end: one answer.
        assert_eq!(
            reply(&[said(40, "both"), user(12), user(10)], &[10, 12], true),
            Some(("both".to_owned(), vec![10, 12]))
        );
    }
}
