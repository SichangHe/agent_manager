//! The daemon's outbox: an agent message is a durable row first and is sent by one worker, so `amh tell agent` returns without waiting on Omnigent.
// Every send is a durable row first, sent with bounded backoff and in order per recipient; one that fails for good becomes a dead letter.

use crate::shared::{AddAll as _, GatherExt as _};
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};

use super::commit::{Outcome, Write};

type Settings = std::collections::BTreeMap<String, String>;

fn open(state_dir: &Path) -> Result<Connection, String> {
    let connection =
        Connection::open(state_dir.join("amh.sqlite3")).map_err(|e| format!("amh: SQLite: {e}"))?;
    connection
        .busy_timeout(Duration::from_secs(30))
        .map_err(|e| format!("amh: SQLite: {e}"))?;
    Ok(connection)
}

/// Keep `body` for the agent at `recipient`; the worker sends it.
pub fn enqueue(
    state_dir: &Path,
    recipient: &str,
    body: &str,
    source: &str,
) -> Result<String, String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    // Within a request the id comes from the request id, so a request re-run after a crash queues nothing twice.
    let from_request = REQUEST.with_borrow_mut(|request| {
        request.as_mut().map(|(rid, n)| {
            *n += 1;
            format!("req-{rid}-{n}")
        })
    });
    let id = from_request.unwrap_or_else(|| {
        format!(
            "msg-{}-{}-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        )
    });
    // A re-run request queues the same ids; one already there must hold the same message.
    let queued = write(
        state_dir,
        Write {
            preconditions: vec![super::commit::Precondition {
                sql: "SELECT NOT EXISTS (SELECT 1 FROM outbox WHERE id = ?1 AND (recipient <> ?2 OR body <> ?3))".into(),
                params: vec![id.clone().into(), recipient.to_owned().into(), body.to_owned().into()],
            }],
            statements: vec![super::commit::statement(
                "INSERT OR IGNORE INTO outbox (id, channel, recipient, body, source) VALUES (?1, 'agent', ?2, ?3, ?4)",
                vec![id.clone().into(), recipient.to_owned().into(), body.to_owned().into(), source.to_owned().into()],
            )],
        },
    )
    .map_err(|e| format!("amh: cannot queue the message: {e}"))?;
    if queued == Outcome::Conflict {
        return Err(format!(
            "amh: message id {id} already holds a different message; nothing queued"
        ));
    }
    if let Some(wake) = WAKE.get() {
        let _ = wake.send(());
    }
    Ok(id)
}

thread_local! {
    /// The client request this thread serves, and how many messages it queued so far.
    static REQUEST: std::cell::RefCell<Option<(String, u32)>> = const { std::cell::RefCell::new(None) };
}

/// Name the client request this thread serves, for idempotent message ids, until the returned guard drops.
pub fn serving_request(id: Option<&str>) -> Serving {
    REQUEST.set(id.map(|id| (id.to_owned(), 0)));
    Serving
}

/// Clears the served request, even when the request panics.
pub struct Serving;

impl Drop for Serving {
    fn drop(&mut self) {
        REQUEST.set(None);
    }
}

static WAKE: std::sync::OnceLock<std::sync::mpsc::Sender<()>> = std::sync::OnceLock::new();

/// Attempts before a message becomes a dead letter.
const ATTEMPTS_MAX: i64 = 8;
/// Most sends in flight at once, each to a different recipient.
const PARALLEL: usize = 32;

fn now_s() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Apply `write` through the daemon's writer queue, or directly when there is none (tests).
fn write(state_dir: &Path, write: Write) -> Result<Outcome, String> {
    match super::commit::global() {
        Some(queue) => queue.submit(write),
        None => super::commit::apply_now(&mut open(state_dir)?, &write),
    }
}

fn one(sql: &str, params: Vec<rusqlite::types::Value>) -> Write {
    Write {
        preconditions: vec![],
        statements: vec![super::commit::statement(sql, params)],
    }
}

/// Start the delivery worker.
///
/// Delivery is at-least-once: a row is durably marked `sending` (attempts + 1) before its send, and a send's result is retried into the store until it commits, so a commit failure never resends. Only a daemon crash between the send and that commit repeats a message: at boot, rows still `sending` go back to `pending` with `last_error` saying so. Omnigent has no idempotency key to deduplicate that one case; Meta Harness drops the repeat by the row's ID.
/// Per recipient FIFO; each send runs on its own thread, so a slow recipient blocks only its own rows. A recipient held at send time gets the row dead-lettered, as `amh tell` refuses held agents. A row failing `ATTEMPTS_MAX` times is dead-lettered; otherwise it waits 2^attempts s (at most 10 min).
pub fn start(settings: Settings, state_dir: std::path::PathBuf) -> Result<(), String> {
    // amhd and its watcher both start it, the watcher again after a panic: a second worker would take the sends of the first for interrupted ones.
    static RUNS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if RUNS.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Ok(());
    }
    let started = start_worker(settings, state_dir);
    if started.is_err() {
        RUNS.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    started
}

fn start_worker(settings: Settings, state_dir: std::path::PathBuf) -> Result<(), String> {
    let (wake, woken) = std::sync::mpsc::channel();
    let _ = WAKE.set(wake.clone());
    std::thread::Builder::new()
        .name("amhd-outbox".into())
        .spawn(move || {
            let settings = std::sync::Arc::new(settings);
            let flying = FLYING.get_or_init(Default::default).clone();
            // Again until it works: 1 disk error at the start must not leave all messages unsent.
            while let Err(error) = recover(&state_dir) {
                eprintln!("amhd: outbox recovery: {error}");
                std::thread::sleep(Duration::from_secs(1));
            }
            loop {
                if let Err(error) = dispatch(&settings, &state_dir, &flying, &wake) {
                    eprintln!("amhd: outbox: {error}");
                }
                let _ = woken.recv_timeout(Duration::from_secs(1));
            }
        })
        .map(|_| ())
        .map_err(|e| format!("amh: cannot start the outbox worker: {e}"))
}

/// Sends that the end of the last amhd interrupted are to be done again; only before this one sends anything.
fn recover(state_dir: &Path) -> Result<Outcome, String> {
    write(
        state_dir,
        one(
            "UPDATE outbox SET state = 'pending', last_error = 'interrupted by a daemon restart after being marked sending; may be delivered twice', item_id = 'sent?' WHERE state = 'sending'",
            vec![],
        ),
    )
}

type Flying = std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>;

static FLYING: std::sync::OnceLock<Flying> = std::sync::OnceLock::new();

/// Sends in flight now.
pub fn in_flight() -> usize {
    FLYING
        .get()
        .and_then(|f| f.lock().ok().map(|f| f.len()))
        .unwrap_or(0)
}

/// An open outbox row, oldest first in a list.
pub(super) struct Row {
    pub id: String,
    pub recipient: String,
    pub body: String,
    pub attempts: i64,
    pub next_at: i64,
    pub state: String,
    pub last_error: String,
    pub created_at: String,
}

#[test]
fn a_move_does_not_let_new_messages_overtake_retries() {
    let row = |to: &str, next_at| Row {
        id: to.into(), recipient: to.into(), body: "probe".into(), attempts: 0,
        next_at, state: "pending".into(), last_error: String::new(), created_at: String::new(),
    };
    let rows = vec![row("old", 99), row("new", 0), row("other", 0)];
    let ready = due(rows, 10, |to| (to == "old").then(|| "new".into()));
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].0.id, "other");
}

/// The rows to send now, and whether each goes through a quota pause: when its agent's line holds the human's words, which may build on what was sent before. Pure.
pub(super) fn due(rows: Vec<Row>, now: i64, redirect: impl Fn(&str) -> Option<String>) -> Vec<(Row, bool)> {
    // Keep the original envelope for send_checked. Only ordering and quota use the shared destination.
    let mut destinations = std::collections::BTreeMap::new();
    for row in &rows {
        destinations.entry(row.recipient.clone()).or_insert_with(|| redirect(&row.recipient).unwrap_or_else(|| row.recipient.clone()));
    }
    let quoted: std::collections::BTreeSet<_> = rows.iter().filter(|row| crate::decide::quotes_human(&row.body)).map(|row| &destinations[&row.recipient]).gather();
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for row in rows {
        let destination = &destinations[&row.recipient];
        let through_pause = quoted.contains(destination);
        // The retry time of a message that waited for quota no longer counts then.
        let ready = row.next_at <= now || through_pause && row.last_error.contains(crate::omnigent::QUOTA_WAIT);
        // FIFO per recipient: only the oldest open row may go, and a `sending` row (in flight) holds the rest back.
        // Only the dispatcher marks rows `sending`, so a row read as `pending` has no send in flight and its `attempts` is current.
        if seen.insert(destination) && row.state == "pending" && ready {
            out.push((row, through_pause));
        }
    }
    out
}

/// Start a send for the oldest due row of every recipient without one in flight.
fn dispatch(
    settings: &std::sync::Arc<Settings>,
    state_dir: &Path,
    flying: &Flying,
    wake: &std::sync::mpsc::Sender<()>,
) -> Result<(), String> {
    // A stopping daemon starts no new send.
    if super::stopping() {
        return Ok(());
    }
    let connection = open(state_dir)?;
    let rows: Vec<Row> = {
        let mut query = connection
            .prepare("SELECT id, recipient, body, attempts, next_at, state, last_error, created_at FROM outbox WHERE state IN ('pending', 'sending') AND channel = 'agent' ORDER BY created_at, id")
            .map_err(|e| format!("{e}"))?;
        query
            .query_map([], |row| {
                Ok(Row {
                    id: row.get(0)?,
                    recipient: row.get(1)?,
                    body: row.get(2)?,
                    attempts: row.get(3)?,
                    next_at: row.get(4)?,
                    state: row.get(5)?,
                    last_error: row.get(6)?,
                    created_at: row.get(7)?,
                })
            })
            .map_err(|e| format!("{e}"))?
            .gather::<Result<_, _>>()
            .map_err(|e| format!("{e}"))?
    };
    let mut redirected = std::collections::BTreeSet::new();
    if rows.len() > 1 {
        let mut query = connection.prepare(
            "SELECT DISTINCT recipient FROM outbox JOIN records ON name = 'superseded:' || recipient
             WHERE state IN ('pending', 'sending') AND channel = 'agent'"
        ).map_err(|e| e.to_string())?;
        for address in query.query_map([], |row| row.get::<_, String>(0)).map_err(|e| e.to_string())? {
            redirected.insert(address.map_err(|e| e.to_string())?);
        }
    }
    drop(connection);
    let now = now_s();
    let redirect = |to: &str| {
        if !redirected.contains(to) { return None; }
        let store = crate::store::Store::new(settings);
        crate::renew::destination(&store, to).or_else(|| crate::renew::successor(&store, to))
    };
    for (Row { id, recipient, body, attempts, created_at, .. }, through_pause) in due(rows, now, redirect) {
        {
            let mut flying = flying.lock().map_err(|_| "outbox lock poisoned")?;
            if flying.len() >= PARALLEL {
                return Ok(());
            }
            if !flying.insert(recipient.clone()) {
                continue;
            }
        }
        let marked = write(
            state_dir,
            Write {
                preconditions: vec![super::commit::Precondition {
                    sql: "SELECT EXISTS (SELECT 1 FROM outbox WHERE id = ?1 AND state = 'pending')"
                        .into(),
                    params: vec![id.clone().into()],
                }],
                statements: vec![super::commit::statement(
                    "UPDATE outbox SET state = 'sending', attempts = attempts + 1 WHERE id = ?1",
                    vec![id.clone().into()],
                )],
            },
        );
        if !matches!(marked, Ok(Outcome::Committed)) {
            flying
                .lock()
                .map_err(|_| "outbox lock poisoned")?
                .remove(&recipient);
            marked?;
            continue;
        }
        let (settings, dir, flying_now, wake) = (
            settings.clone(),
            state_dir.to_owned(),
            flying.clone(),
            wake.clone(),
        );
        let (sent_id, sent_to) = (id.clone(), recipient.clone());
        let spawned = std::thread::Builder::new()
            .name("amhd-send".into())
            .spawn(move || {
                // Whatever happens below, the recipient leaves the in-flight set and the dispatcher wakes.
                let _done = Landed(flying_now, sent_to.clone(), wake);
                // Held at send time: dead-letter, as `amh tell` refuses messages to held agents. A panic anywhere here counts as a failed send.
                let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match crate::omnigent::held(&sent_to) {
                        Some(why) => Err(why),
                        // env.toml and config.toml as they are now, as the watcher reloads them each pass.
                        None => {
                            let settings = crate::settings::load().unwrap_or_else(|_| (*settings).clone());
                            let key = format!("outbox:{sent_id}");
                            // The answer to an earlier try may have been lost after the agent got the message. Omnigent drops the repeat only until the agent reads it (`message_event`).
                            if attempts > 0 {
                                match reached(&settings, &dir, &sent_id, &key, &sent_to, &body, &created_at) {
                                    Ok(None) => {}
                                    Ok(Some(_)) => {
                                        eprintln!("amhd: outbox {sent_id} to {sent_to}: an earlier try had reached the agent; not sent again");
                                        return Ok(Ok(()));
                                    }
                                    Err(error) => return Ok(Err(error)),
                                }
                            }
                            Ok(match through_pause {
                                true => crate::omnigent::send_through_pause(&settings, &sent_to, &body, Some(&key)),
                                false => crate::omnigent::send_keyed(&settings, &sent_to, &body, &key),
                            })
                        }
                    }
                }));
                super::crash_point("after-send");
                let result = match attempt {
                    Ok(Err(why)) => {
                        eprintln!(
                            "amhd: outbox {sent_id} to {sent_to}: held ({why}); dead-lettered"
                        );
                        store_result(
                            &dir,
                            &sent_id,
                            one(
                                "UPDATE outbox SET state = 'dead', last_error = ?2 WHERE id = ?1",
                                vec![
                                    sent_id.clone().into(),
                                    format!("held at send time: {why}").into(),
                                ],
                            ),
                        );
                        return;
                    }
                    Ok(Ok(result)) => result,
                    Err(_) => Err("send panicked".to_owned()),
                };
                if let Err(error) = &result
                    && error.starts_with(crate::omnigent::SUPERSEDED)
                    && let Some(new) = crate::renew::heir(&crate::store::Store::new(&settings), &sent_to, &body)
                {
                    eprintln!("amhd: outbox {sent_id} to {sent_to}: that agent was replaced; it goes to {new}");
                    return store_result(&dir, &sent_id, Write { preconditions: vec![], statements: vec![to_heir(&sent_id, &new)] });
                }
                if let Err(error) = &result
                    && let Some(note) = fail_over(&settings, &sent_to, attempts + 1, error, &body)
                {
                    eprintln!("amhd: outbox {sent_id} to {sent_to}: {note}");
                    store_result(
                        &dir,
                        &sent_id,
                        one(
                            "UPDATE outbox SET state = 'delivered', last_error = ?2, first_sent_at = strftime('%Y-%m-%dT%H:%M:%fZ') WHERE id = ?1",
                            vec![sent_id.clone().into(), note.into()],
                        ),
                    );
                    return;
                }
                finish(&dir, &sent_id, &sent_to, attempts + 1, result);
            });
        if let Err(error) = spawned {
            flying
                .lock()
                .map_err(|_| "outbox lock poisoned")?
                .remove(&recipient);
            store_result(
                state_dir,
                &id,
                one(
                    "UPDATE outbox SET state = 'pending', attempts = attempts - 1 WHERE id = ?1",
                    vec![id.clone().into()],
                ),
            );
            return Err(format!("amh: cannot start a send: {error}"));
        }
    }
    Ok(())
}

/// Message `id` goes to `new`, as nobody read it: a new message to that agent, in its old place.
fn to_heir(id: &str, new: &str) -> crate::database::Statement {
    super::commit::statement(
        "UPDATE outbox SET recipient = ?2, state = 'pending', attempts = 0, next_at = 0, item_id = NULL, first_sent_at = NULL, last_error = 'its agent was replaced before it read this' WHERE id = ?1",
        vec![id.to_owned().into(), new.to_owned().into()],
    )
}

/// What the agent at `address` was given since `since_s`: id, words, and a time shortly before it can have read them; newest first.
// The minute: a send's time is noted after its answer. A send whose answer was lost may have arrived any time since the message was written.
fn delivered_to(state_dir: &Path, address: &str, since_s: i64) -> Result<Vec<(String, String, i64)>, String> {
    let failed = |e: rusqlite::Error| format!("amh: SQLite: {e}");
    open(state_dir)?
        .prepare("SELECT id, trim(body, char(9, 10, 13, 32)),
                CAST(strftime('%s', CASE WHEN first_sent_at IS NULL OR channel = 'agent' AND item_id IS NOT NULL THEN created_at ELSE first_sent_at END) AS INTEGER) - 60
            FROM outbox WHERE recipient = ?1 AND state = 'delivered' AND last_error = '' AND COALESCE(first_sent_at, created_at) >= ?2 ORDER BY created_at DESC, id DESC")
        .map_err(failed)?
        .query_map(rusqlite::params![address, stamp(since_s)], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .map_err(failed)?
        .gather::<Result<_, _>>()
        .map_err(failed)
}

/// How far back to look for what an agent had not read: a message waits for 1 step of its agent.
const DAY_S: i64 = 86400;

/// Whether the outbox row `id` is a message that the watcher sends (`human_try`).
fn of_human(id: &str) -> bool {
    id.starts_with("message:")
}

/// What the agent at `address` had been sent, but had not read when it was stopped or its task was closed: nobody else would ever learn of it, as the harness forgets what waited.
///
/// The human's messages are delivered again, for a closed task to its manager. Of another agent's message its sender is told, or a manager when the sender is gone too; of an unread first prompt, the manager.
/// amh's own words are dropped, but not such a report. Returns what to log, and whether to look again later: something still waits for the agent, or the human's message waits for the end of a hold, which it would undo. An error when Omnigent does not answer.
pub fn give_back_unread(settings: &Settings, store: &crate::store::Store, address: &str, stopped_s: i64) -> Result<(Vec<String>, bool), String> {
    // In this order: a message goes from here to what waits, and from there to what was read.
    let mut sent = delivered_to(&store.state_dir, address, stopped_s - DAY_S)?;
    // A send may have been on its way during the stop; what came later is for the agent's next run.
    sent.retain(|(.., at)| *at <= stopped_s + 60);
    let prompted = format!("{}{address}", crate::renew::PROMPTED);
    let first_mark = store.record(&prompted)?;
    if sent.is_empty() && first_mark.is_empty() {
        return Ok((vec![], false));
    }
    let looked = crate::omnigent::waiting(settings, address).and_then(|waiting| Ok((waiting, crate::omnigent::received(settings, address, false)?)));
    let (read, whole_since_s) = match looked {
        Err(error) if transient(&error) => return Err(error),
        // Such as an agent that Omnigent does not know any more: what it read cannot be known.
        Err(error) => return Ok((vec![format!("what {address} had not read cannot be known: {error}")], false)),
        // Omnigent goes on listing what waited for a stopped agent, until the agent reads something again or for 10 min.
        Ok((waiting, _)) if sent.iter().any(|(_, body, _)| waiting.contains(body)) => return Ok((vec![], true)),
        Ok((_, received)) => received,
    };
    let tasks = store.at(address)?;
    let task = tasks.iter().find(|task| task.is_active()).or(tasks.first());
    let name = task.map_or(address, |task| task.name.as_str());
    let closed = task.is_some_and(|task| !task.is_active());
    let manager = task.and_then(|task| task.field("managerat")).unwrap_or_default();
    let works = |at: &str| at != address && store.at(at).is_ok_and(|tasks| tasks.iter().any(crate::tasks::Task::is_active));
    let told = |sender: &str| [sender, manager].into_iter().find(|at| works(at)).unwrap_or(crate::settings::get(settings, "main_manager")).to_owned();
    let tell = |id: &str, to: &str, text: &str| super::commit::statement(
        "INSERT OR IGNORE INTO outbox (id, channel, recipient, body, source) VALUES (?1, 'agent', ?2, ?3, 'amh')",
        vec![format!("unread:{id}").into(), to.to_owned().into(), crate::work::envelope("amh", &format!("NOT DELIVERED: {text}")).into()],
    );
    let (mut log, mut later) = (vec![], false);
    let held = crate::omnigent::held(address).is_some();
    let to = told(manager);
    if !first_mark.is_empty() && whole_since_s == 0 && !closed && !to.is_empty() && !read.iter().any(|(_, words)| crate::replies::mark_of(words) == first_mark) {
        let text = format!("the agent of {name} was stopped before it read its first prompt, so it knows neither its task nor what the human wrote for it. If the task is to go on, give it a fresh agent: `amh agent replace {name}`");
        write(&store.state_dir, Write { preconditions: vec![], statements: vec![
            tell(&format!("first:{address}"), &to, &text),
            super::commit::statement("DELETE FROM records WHERE name = ?1", vec![prompted.into()]),
        ] })?;
        log.push(format!("{name} ({address}) was stopped before it read its first prompt; {to} is told"));
    }
    // Oldest first, as they are to arrive again in their old order.
    for (id, body) in unread(&sent, &read, whole_since_s).into_iter().rev() {
        const WHY: &str = "its agent was stopped before it read this";
        let row = || vec![id.to_owned().into(), WHY.to_owned().into()];
        let mut statements = vec![super::commit::statement("UPDATE outbox SET state = 'dead', item_id = NULL, last_error = ?2 WHERE id = ?1", row())];
        if of_human(id) && held {
            later = true;
            continue;
        }
        let to = if of_human(id) {
            let Some(message) = id.split(':').nth(1).and_then(|n| n.parse::<i64>().ok()) else { continue };
            // The next delivery expects the answer anew.
            crate::replies::forget(&store.state_dir, address, body)?;
            // A new message, as Meta Harness gives an agent a message with a known ID only once. The old one may not be settled yet.
            statements.push(super::commit::statement("UPDATE messages SET state = 'sent' WHERE id = ?1", vec![message.into()]));
            statements.push(super::commit::statement("INSERT INTO messages (channel, target, text, source) SELECT channel, target, text, source FROM messages WHERE id = ?1", vec![message.into()]));
            "is delivered again".to_owned()
        } else if let Some(sender) = crate::renew::sender(body).or(id.starts_with("unread:").then_some(manager)) {
            let sender = crate::renew::successor(store, sender).unwrap_or_else(|| sender.to_owned());
            let to = told(&sender);
            if to.is_empty() {
                log.push(format!("{id} to {address}: {WHY}, and there is nobody to tell"));
                continue;
            }
            let (what, now) = match closed {
                true => ("its task was closed", "The task stays closed: give it to somebody else if it is still to be done."),
                false => ("it was stopped", "Send it again if it is still needed; that starts the agent again."),
            };
            statements.push(tell(id, &to, &format!("the agent of {name} never read the message below, as {what} first. {now}\n\n{body}")));
            format!("{to} is told")
        } else {
            "is dropped, as amh wrote it".to_owned()
        };
        // Not when somebody else has dealt with it meanwhile.
        let still = super::commit::Precondition { sql: "SELECT EXISTS (SELECT 1 FROM outbox WHERE id = ?1 AND state = 'delivered')".into(), params: vec![id.to_owned().into()] };
        if matches!(write(&store.state_dir, Write { preconditions: vec![still], statements })?, Outcome::Committed) {
            log.push(format!("{id} to {name} ({address}): {WHY}; {to}"));
            // Also makes the watcher look at its queue again.
            crate::log::event(&store.state_dir, "message not read", name, serde_json::json!({"id": id, "to": address, "then": to}))?;
        }
    }
    if let Some(wake) = WAKE.get().filter(|_| !log.is_empty()) {
        let _ = wake.send(());
    }
    Ok((log, later))
}

/// The messages of other agents that the agent at `old` had been sent, but had not read when it was replaced by hand and stopped, go to the agent that has its task now.
///
/// Omnigent takes a message at once, but the agent reads it only at its next step. How many went on; an error when Omnigent does not answer.
pub fn pass_on_unread(settings: &Settings, store: &crate::store::Store, old: &str) -> Result<usize, String> {
    if !crate::renew::replaced_by_hand(store, old) {
        return Ok(0);
    }
    let mut sent = delivered_to(&store.state_dir, old, now_s() - DAY_S)?;
    sent.retain(|(id, ..)| !of_human(id));
    if sent.is_empty() {
        return Ok(0);
    }
    let (read, whole_since_s) = match crate::omnigent::received(settings, old, false) {
        Err(error) if transient(&error) => return Err(error),
        // Such as an agent that Omnigent does not know any more: what it read cannot be known.
        Err(_) => return Ok(0),
        Ok(received) => received,
    };
    let mut statements = vec![];
    for (id, new) in unread(&sent, &read, whole_since_s).into_iter().filter_map(|(id, body)| Some((id, crate::renew::heir(store, old, body)?))) {
        eprintln!("amhd: outbox {id} to {old}: that agent was replaced before it read this; it goes to {new}");
        statements.push(to_heir(id, &new));
    }
    let n = statements.len();
    if n > 0 {
        write(&store.state_dir, Write { preconditions: vec![], statements })?;
        if let Some(wake) = WAKE.get() {
            let _ = wake.send(());
        }
    }
    Ok(n)
}

/// Of the messages `sent` (id, words, time of writing; newest first), those that are not in what the agent `read`, which is complete from `whole_since_s` on. Pure.
fn unread<'a>(sent: &'a [(String, String, i64)], read: &[(i64, String)], whole_since_s: i64) -> Vec<(&'a str, &'a str)> {
    // The same words may have been sent twice: the agent read the older ones.
    let mut n_unread: std::collections::BTreeMap<&str, i64> = std::collections::BTreeMap::new();
    let recent = || sent.iter().filter(|(_, _, at)| *at >= whole_since_s);
    let mut first_at: std::collections::BTreeMap<&str, i64> = std::collections::BTreeMap::new();
    for (_, body, at) in recent() {
        *n_unread.entry(body).or_default() += 1;
        first_at.entry(body).and_modify(|first| *first = (*first).min(*at)).or_insert(*at);
    }
    for (at, words) in read.iter().filter(|(at, _)| *at >= whole_since_s) {
        // What it read before any of these was sent is an older message with the same words.
        if let Some(n) = n_unread.get_mut(words.as_str()).filter(|_| first_at[words.as_str()] <= *at) {
            *n -= 1;
        }
    }
    recent()
        .filter(|(_, body, _)| {
            let Some(n) = n_unread.get_mut(body.as_str()) else { return false };
            *n -= 1;
            *n >= 0
        })
        .map(|(id, body, _)| (id.as_str(), body.as_str()))
        .gather()
}

#[test]
fn only_what_a_replaced_agent_had_not_read_goes_on() {
    let sent = |id: &str, body: &str, at| (id.to_owned(), body.to_owned(), at);
    let all = [sent("5", "again", 50), sent("4", "new", 40), sent("3", "again", 30), sent("2", "read", 20), sent("1", "old", 10)];
    let read = [(31, "again".to_owned()), (21, "read".to_owned())];
    assert_eq!(unread(&all, &read, 0), [("5", "again"), ("4", "new"), ("1", "old")]);
    assert_eq!(unread(&all, &read, 15), [("5", "again"), ("4", "new")], "what is not on the page is not known to be unread");
    assert!(unread(&all, &[], i64::MAX).is_empty());
    assert_eq!(unread(&all[1..2], &[(39, "new".to_owned())], 0), [("4", "new")], "it read the same words before this message was sent");
}

/// Failed sends to this machine's main manager before the message goes to another machine's main manager instead.
pub(super) const FAILOVER_AFTER: i64 = 3;

/// Forward a message this machine's main manager at `recipient` could not take (`attempts` failures, the last `error`) to another machine's main manager, through the agents' channel.
/// Returns what happened, for the row's `last_error`, or None when the message stays here (not the main manager, too few attempts, a replaced session, no other main manager, or the post failed).
// So a message still arrives when one machine's main manager cannot take it.
pub(super) fn fail_over(
    settings: &Settings,
    recipient: &str,
    attempts: i64,
    error: &str,
    body: &str,
) -> Option<String> {
    if attempts < FAILOVER_AFTER || crate::omnigent::never_deliverable(error) {
        return None;
    }
    let settings = crate::settings::load().unwrap_or_else(|_| settings.clone());
    let pick = chrono::Utc::now().timestamp_subsec_nanos() as usize;
    let other = crate::remote::failover_manager(&settings, recipient, pick)?;
    let error: String = error.chars().take(200).gather();
    let text = format!(
        "amh failover: {} could not take this message after {attempts} tries ({error}); you are another machine's main manager, so it comes to you:\n\n{body}",
        crate::settings::get(&settings, "main_manager_task"),
    );
    match crate::remote::post(&settings, other.trim_end_matches(".md"), &text) {
        Ok(id) => Some(format!("failed over to {other} (agents' channel {id}) after: {error}")),
        Err(post_error) => {
            eprintln!("amhd: failover to {other} failed: {post_error}");
            None
        }
    }
}

/// Removes a recipient from the in-flight set when its send thread ends, even by panic.
struct Landed(Flying, String, std::sync::mpsc::Sender<()>);

impl Drop for Landed {
    fn drop(&mut self) {
        if let Ok(mut flying) = self.0.lock() {
            flying.remove(&self.1);
        }
        let _ = self.2.send(());
    }
}

/// Store a send's result, retrying until it commits so a sent message is never sent again.
pub(super) fn finish(
    state_dir: &Path,
    id: &str,
    recipient: &str,
    attempts: i64,
    result: Result<(), String>,
) {
    let update = match &result {
        Ok(()) => one(
            "UPDATE outbox SET state = 'delivered', last_error = '', first_sent_at = strftime('%Y-%m-%dT%H:%M:%fZ') WHERE id = ?1 AND state <> 'delivered'",
            vec![id.to_owned().into()],
        ),
        // A message to a replaced agent or an archived session is never sent: dead at once, the reason recorded without the message text.
        Err(error) if crate::omnigent::never_deliverable(error) => one(
            "UPDATE outbox SET state = 'dead', last_error = ?2 WHERE id = ?1",
            vec![id.to_owned().into(), error.clone().into()],
        ),
        Err(error) if attempts >= ATTEMPTS_MAX && !transient(error) => one(
            "UPDATE outbox SET state = 'dead', last_error = ?2, item_id = COALESCE(item_id, ?3) WHERE id = ?1",
            vec![id.to_owned().into(), error.clone().into(), maybe(error)],
        ),
        Err(error) => one(
            "UPDATE outbox SET state = 'pending', last_error = ?2, next_at = ?3, item_id = COALESCE(item_id, ?4) WHERE id = ?1",
            vec![
                id.to_owned().into(),
                error.clone().into(),
                (now_s() + (1i64 << attempts.clamp(0, 9)).min(600)).into(),
                maybe(error),
            ],
        ),
    };
    if let Err(error) = &result {
        eprintln!("amhd: outbox {id} to {recipient} failed (attempt {attempts}): {error}");
    }
    store_result(state_dir, id, update);
}

/// Store a send's result, retrying until it commits (so a sent message is never sent again) or the writer has stopped.
fn store_result(state_dir: &Path, id: &str, update: Write) {
    let mut wait = Duration::from_millis(50);
    loop {
        let statements = update
            .statements
            .iter()
            .map(|s| super::commit::statement(&s.sql, s.params.clone()))
            .gather();
        match write(
            state_dir,
            Write {
                preconditions: vec![],
                statements,
            },
        ) {
            Ok(_) => return,
            Err(error) if error.contains("commit thread has stopped") => {
                eprintln!(
                    "amhd: outbox {id}: result lost, the writer has stopped; it is resent after restart"
                );
                return;
            }
            Err(error) => {
                eprintln!("amhd: outbox {id}: cannot store the result, retrying: {error}");
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_secs(5));
            }
        }
    }
}

/// What `item_id` keeps of a try that failed with `error`: `sent?` when the agent may have the message all the same.
fn maybe(error: &str) -> rusqlite::types::Value {
    match crate::omnigent::maybe_sent(error) {
        true => "sent?".to_owned().into(),
        false => rusqlite::types::Value::Null,
    }
}

/// When an earlier try of message `id` reached the agent at `recipient`, `None` if none did; an error when that cannot be known now, so the message waits.
///
/// `key` is the one it was sent with. Counts how often the agent, or the one that took over from it, got these words, and how often other messages with them were sent there.
pub(super) fn reached(settings: &Settings, state_dir: &Path, id: &str, key: &str, recipient: &str, body: &str, created_at: &str) -> Result<Option<i64>, String> {
    let store = crate::store::Store { state_dir: state_dir.to_owned(), ..crate::store::Store::new(settings) };
    let mut addresses = vec![recipient.to_owned()];
    addresses.extend(crate::renew::destination(&store, recipient));
    let created_s = chrono::DateTime::parse_from_rfc3339(created_at).map_err(|e| e.to_string())?.timestamp();
    let mut got: Vec<i64> = vec![];
    let mut others = 0;
    for address in addresses {
        // Omnigent has it and gives it to the agent: as good as read.
        match crate::omnigent::waits(settings, &address, key) {
            Ok(true) => return Ok(Some(now_s())),
            Err(error) if transient(&error) => return Err(error),
            Ok(false) | Err(_) => {}
        }
        match crate::omnigent::times_got(settings, &address, body, created_s - DAY_S) {
            Ok(times) => got.add_all(times),
            Err(error) if transient(&error) => return Err(error),
            // Such as an agent that Omnigent does not know: `send_checked` decides.
            Err(_) => continue,
        }
        // From a day earlier than the count above, as a message may have waited: rather a repeat than a loss.
        others += open(state_dir)?
            .query_row(
                "SELECT COUNT(*) FROM outbox WHERE recipient = ?1 AND trim(body, char(9, 10, 13, 32)) = ?2 AND id <> ?3 AND created_at >= ?4 AND (state = 'delivered' OR item_id IS NOT NULL)",
                rusqlite::params![address, body.trim(), id, stamp(created_s - 2 * DAY_S)],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|e| format!("amh: SQLite: {e}"))?;
    }
    Ok(got.iter().max().copied().filter(|_| i64::try_from(got.len()).is_ok_and(|n| n > others)))
}

fn stamp(at_s: i64) -> String {
    chrono::DateTime::from_timestamp(at_s, 0).unwrap_or_default().format("%Y-%m-%dT%H:%M:%S.000Z").to_string()
}

/// How a try to send a message of the human ended.
#[derive(Debug, PartialEq)]
pub enum Tried {
    /// The agent has it, sent or read at this time, in seconds since the epoch. An answer from before is to another message.
    Got { at_s: i64 },
    /// Nobody has it.
    Not(String),
    /// The agent may have it. So nobody else must get it, and this must be tried again.
    Unknown(String),
}

/// Which agent has the message `key` of the human from an earlier try, or may have it; `None` if none has.
///
/// Every agent that it was sent to counts, except one that was replaced since: the fresh agent must get the message too.
pub fn human_tried(settings: &Settings, state_dir: &Path, key: &str) -> Result<Option<(String, Tried)>, String> {
    type Row = (String, String, String, String, Option<i64>);
    let failed = |e: rusqlite::Error| format!("amh: SQLite: {e}");
    let tries: Vec<Row> = {
        let connection = open(state_dir)?;
        let mut tries = connection
            .prepare("SELECT id, recipient, body, created_at, CASE state WHEN 'delivered' THEN CAST(strftime('%s', first_sent_at) AS INTEGER) END FROM outbox WHERE id >= ?1 || ':' AND id < ?1 || ';' AND (state = 'delivered' OR item_id IS NOT NULL) ORDER BY state = 'delivered' DESC")
            .map_err(failed)?;
        let rows = tries.query_map([key], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))).map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)?
    };
    let mut unknown = None;
    let store = crate::store::Store { state_dir: state_dir.to_owned(), ..crate::store::Store::new(settings) };
    for (id, recipient, body, created_at, known_s) in tries {
        if crate::renew::replaced_by_hand(&store, &recipient) {
            continue;
        }
        let got_s = match known_s {
            Some(_) => Ok(known_s),
            None => reached(settings, state_dir, &id, key, &recipient, &body, &created_at),
        };
        match got_s {
            Ok(Some(at_s)) => {
                got(state_dir, &id, at_s);
                return Ok(Some((recipient, Tried::Got { at_s })));
            }
            Ok(None) => {}
            Err(error) => unknown = Some((recipient, Tried::Unknown(error))),
        }
    }
    Ok(unknown)
}

/// The words with which the agent at `recipient` got the message `key` of the human: those of the first try, as a later one may end with another reminder. `None` when unknown, e.g. when it got them another way.
pub fn human_words(state_dir: &Path, key: &str, recipient: &str) -> Option<String> {
    open(state_dir).ok()?.query_row("SELECT body FROM outbox WHERE id = ?1 AND state = 'delivered'", [format!("{key}:{recipient}")], |row| row.get(0)).ok()
}

fn got(state_dir: &Path, id: &str, at_s: i64) {
    store_result(state_dir, id, one("UPDATE outbox SET state = 'delivered', last_error = '', first_sent_at = ?2 WHERE id = ?1 AND state <> 'delivered'", vec![id.to_owned().into(), stamp(at_s).into()]));
}

/// Give the agent at `recipient` the message `key` of the human with `send`, after `human_tried` found that none has it.
/// `send` gets the words of the first try, so that they can be found again, and sets when it posted them.
///
/// Kept in the outbox table as `dead` until the agent has it, as the watcher sends it, not the outbox worker; so an older amh leaves it alone too.
pub fn human_try(state_dir: &Path, key: &str, recipient: &str, text: &str, send: impl FnOnce(&str, &std::cell::Cell<i64>) -> Result<(), String>) -> Tried {
    let id = format!("{key}:{recipient}");
    let begin = || -> Result<(String, bool), String> {
        let before: Option<String> = open(state_dir)?.query_row("SELECT item_id FROM outbox WHERE id = ?1", [&id], |row| row.get(0)).optional().map_err(|e| format!("amh: SQLite: {e}"))?.flatten();
        write(state_dir, Write { preconditions: vec![], statements: vec![
            super::commit::statement(
                "INSERT OR IGNORE INTO outbox (id, channel, recipient, body, source, state) VALUES (?1, 'human', ?2, ?3, 'human', 'dead')",
                vec![id.clone().into(), recipient.to_owned().into(), text.to_owned().into()],
            ),
            super::commit::statement("UPDATE outbox SET attempts = attempts + 1, item_id = 'sent?', last_error = 'the watcher sends it' WHERE id = ?1", vec![id.clone().into()]),
        ] })?;
        let body = open(state_dir)?.query_row("SELECT body FROM outbox WHERE id = ?1", [&id], |row| row.get(0)).map_err(|e| format!("amh: SQLite: {e}"))?;
        Ok((body, before.is_some()))
    };
    let (body, maybe_before) = match begin() {
        Ok(begun) => begun,
        // A fault of our own database is no refusal of the agent: try again, and nobody else gets the message.
        Err(error) => return Tried::Unknown(error),
    };
    let posted_s = std::cell::Cell::new(now_s());
    match send(&body, &posted_s) {
        Ok(()) => {
            let at_s = posted_s.get();
            super::crash_point("after-human-send");
            got(state_dir, &id, at_s);
            Tried::Got { at_s }
        }
        Err(error) => {
            let maybe = crate::omnigent::maybe_sent(&error);
            let update = match !maybe && !maybe_before {
                true => "UPDATE outbox SET last_error = ?2, item_id = NULL WHERE id = ?1",
                false => "UPDATE outbox SET last_error = ?2 WHERE id = ?1",
            };
            store_result(state_dir, &id, one(update, vec![id.clone().into(), error.clone().into()]));
            // Any other refusal, e.g. "no such agent", is an answer: the message was not taken.
            // A fault of our own database, which sending asks too, says nothing about the agent: nobody else gets the message for it.
            match maybe || own_fault(&error) {
                true => Tried::Unknown(error),
                false => Tried::Not(error),
            }
        }
    }
}

/// A fault of amh's own disk or database, which sending asks too.
fn own_fault(error: &str) -> bool {
    ["amh: SQLite: ", "amh: cannot lock ", "(os error 5)", "(os error 28)"].iter().any(|sign| error.contains(sign))
}

/// A failure that says nothing about the message: amh's own disk failed, the agent is paused or held for quota, no start slot, its runner is offline, or Omnigent is unreachable. Such rows keep retrying (backoff at most 10 min) and never become dead letters, as in the watcher's queue.
pub(super) fn transient(error: &str) -> bool {
    error.contains("keep requests pending")
        || error == crate::omnigent::NO_SLOT
        || error.contains("runner")
        || error.contains("onnect")
        || error.contains("timed out")
        || crate::omnigent::no_answer(error)
        || own_fault(error)
}

/// This daemon run; a request claimed by an earlier run that never stored its outcome is run again.
fn boot() -> &'static str {
    static BOOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BOOT.get_or_init(|| {
        format!(
            "{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        )
    })
}

/// The stored outcome of request `id`, or `None` when this call should run it; a request running in this daemon run is waited for, and one an earlier run claimed but never finished is taken over and run again.
pub fn claim(state_dir: &Path, id: &str) -> Result<Option<(u8, String, String)>, String> {
    let inserted = write(
        state_dir,
        Write {
            preconditions: vec![super::commit::Precondition {
                sql: "SELECT NOT EXISTS (SELECT 1 FROM request_outcomes WHERE id = ?1)".into(),
                params: vec![id.to_owned().into()],
            }],
            statements: {
                let mut statements = vec![super::commit::statement(
                    "INSERT INTO request_outcomes (id, boot) VALUES (?1, ?2)",
                    vec![id.to_owned().into(), boot().to_owned().into()],
                )];
                // Day-old outcomes go at most once a minute: the delete scans all stored replies, too slow to do in every request's write.
                static PRUNED: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
                let now_s = chrono::Utc::now().timestamp();
                if now_s - PRUNED.load(std::sync::atomic::Ordering::Relaxed) >= 60 {
                    PRUNED.store(now_s, std::sync::atomic::Ordering::Relaxed);
                    statements.push(super::commit::statement(
                        "DELETE FROM request_outcomes WHERE at < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 day')",
                        vec![],
                    ));
                }
                statements
            },
        },
    )?;
    if inserted == Outcome::Committed {
        return Ok(None);
    }
    let connection = open(state_dir)?;
    for _ in 0..600 {
        let stored: Option<(Option<i64>, String, String, String)> = connection
            .query_row(
                "SELECT code, out, err, boot FROM request_outcomes WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(|e| format!("amh: {e}"))?;
        match stored {
            Some((Some(code), out, err, _)) => return Ok(Some((code as u8, out, err))),
            Some((None, _, _, claimed)) if claimed != boot() => {
                let taken = write(state_dir, Write {
                    preconditions: vec![super::commit::Precondition {
                        sql: "SELECT EXISTS (SELECT 1 FROM request_outcomes WHERE id = ?1 AND code IS NULL AND boot = ?2)".into(),
                        params: vec![id.to_owned().into(), claimed.into()],
                    }],
                    statements: vec![super::commit::statement("UPDATE request_outcomes SET boot = ?2, at = strftime('%Y-%m-%dT%H:%M:%fZ') WHERE id = ?1", vec![id.to_owned().into(), boot().to_owned().into()])],
                })?;
                if taken == Outcome::Committed {
                    return Ok(None);
                }
            }
            // Pruned while waiting: claim it afresh.
            None => {
                let fresh = write(
                    state_dir,
                    Write {
                        preconditions: vec![super::commit::Precondition {
                            sql: "SELECT NOT EXISTS (SELECT 1 FROM request_outcomes WHERE id = ?1)"
                                .into(),
                            params: vec![id.to_owned().into()],
                        }],
                        statements: vec![super::commit::statement(
                            "INSERT INTO request_outcomes (id, boot) VALUES (?1, ?2)",
                            vec![id.to_owned().into(), boot().to_owned().into()],
                        )],
                    },
                )?;
                if fresh == Outcome::Committed {
                    return Ok(None);
                }
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("amh: request {id} is still running"))
}

/// Keep the outcome of request `id` for its retries.
pub fn record(state_dir: &Path, id: &str, code: u8, out: &str, err: &str) -> Result<(), String> {
    write(
        state_dir,
        one(
            "UPDATE request_outcomes SET code = ?2, out = ?3, err = ?4 WHERE id = ?1",
            vec![
                id.to_owned().into(),
                i64::from(code).into(),
                out.to_owned().into(),
                err.to_owned().into(),
            ],
        ),
    )
    .map(|_| ())
}
