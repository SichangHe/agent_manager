//! The one background watcher: takes in human/guest mail, delivers queued messages, and nudges managers and idle agents.
//!
//! Every decision and text is a pure function of `decide`, `guest`, or `work`; this module does the mail, the agents, the files, and the clock around them.

use crate::daemon::outbox::{self, Tried};
use crate::shared::{GatherExt as _, AddAll as _};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::agents::{self, NewTask};
use crate::decide::{self, Chase, Nudge, Outcome, Plan, Source};
use crate::mail::{self, Mailbox};
use crate::store::Store;
use crate::tasks::Task;
use crate::{guest, omnigent, settings};

/// How often outside waits and whole-task blocks are checked for their end.
const MAINTAIN_EVERY: Duration = Duration::from_secs(300);
// A short poll, so that messages reach agents quickly.
const MAIL_POLL: Duration = Duration::from_secs(5);
/// How long Zulip intake sleeps while Zulip's event push wakes it for the human's messages.
const PUSHED_POLL: Duration = Duration::from_secs(15);
/// How often old events and requests are archived.
const ARCHIVE_EVERY: Duration = Duration::from_secs(86400);
const RECONNECT: Duration = Duration::from_secs(30);
/// How often queued emails are tried again.
const FLUSH_EVERY: Duration = Duration::from_secs(600);
/// How often the watcher checks whether the human manager is due a status-consolidation nudge.
const COMPRESS_EVERY: Duration = Duration::from_secs(300);
/// The record of the last consolidation nudge: `EPOCH NEWEST_MESSAGE_ID`.
const CONSOLIDATED: &str = "amh-consolidate.txt";
const NUDGE_EVERY: Duration = Duration::from_secs(60);
/// How often the generated Markdown of the work logs is committed. It is all generated, so the folder stays clean without anybody; huge files are not committed.
const COMMIT_EVERY: Duration = Duration::from_secs(600);
/// How long origin may stay unreachable before the main manager is told; shorter outages mend themselves, and commits stay local meanwhile.
const UNREACHABLE_S: i64 = 3600;
/// When origin was first found unreachable in the current outage (Unix seconds); empty while it answers.
const UNREACHABLE_SINCE: &str = "push-unreachable-since";

/// Whether to tell about a failed commit or push: at once, except an unreachable origin only after `UNREACHABLE_S`. Pure.
fn push_failure_due(error: &str, since_s: i64, now_s: i64) -> bool {
    !error.starts_with(crate::history::UNREACHABLE) || now_s - since_s >= UNREACHABLE_S
}
pub const AWAITING: &str = "amh-awaiting.txt";
const TOLD_HUMAN: &str = "amh-told-human.txt";
/// The agent questions already sent to the human: lines of prompt IDs.
const ASKED_HUMAN: &str = "amh-asked-human.txt";
const PROBLEM_NOTICES: &str = "amh-problem-notices.txt";
const STALLS: &str = "amh-stalls.txt";
const PROBLEM_REPEATS: &str = "amh-problem-repeats.txt";

type Settings = BTreeMap<String, String>;

/// The connection to the agent account's mailbox, kept across polls.
enum Link {
    Up(Mailbox),
    /// Not logged in; the next login is tried at `retry_at`.
    Down {
        retry_at: Instant,
    },
}

/// Why mail intake stopped.
enum IntakeError {
    /// The mailbox connection failed; it is dropped and made again.
    Connection(String),
    /// Something else failed; the connection is kept.
    Other(String),
}

/// What the watcher remembers between polls; a restart forgets it, which only repeats a retry or a reminder early.
struct Watcher {
    /// When to try the messages of a task again, or a message whose text cannot be read, after a delivery that reached nobody.
    retry_at: BTreeMap<String, Instant>,
    /// Since when Omnigent or Meta Harness gives no answer about a task's agent.
    no_answer_since: BTreeMap<String, Instant>,
    pending_events: Option<i64>,
}

/// The email intake thread owns both persistent IMAP connections.
struct MailIntake {
    link: Link,
    human_link: Link,
}

// The agent scan asks Omnigent about every agent, which is slow with many agents,
// so it runs on its own thread and never holds up taking in and delivering messages.
/// What the agent scan remembers between scans.
struct Scanner {
    started: Instant,
    /// When each task's idle agent was last reminded, in seconds since `started`.
    reminded_s: BTreeMap<String, u64>,
    /// Each idle task's reminders since its task file last changed.
    stalls: BTreeMap<String, decide::Stall>,
    /// Whether `stalls` was read back from the record after a restart.
    stalls_loaded: bool,
}

/// Serializes changes to the awaited-answers record, which delivery appends to while the scan rewrites it.
static AWAITING_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// `log` for other modules.
pub fn log_line(text: &str) {
    log(text);
}

fn log(text: &str) {
    use std::io::Write as _;
    // Not `println!`: it ends the thread when the disk with the log is full.
    let _ = writeln!(std::io::stdout(), "{} {text}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
}

fn epoch_s() -> f64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs_f64()
}

/// Report slow serial watcher phases without writing an event for every idle poll.
fn log_elapsed(phase: &str, began: Instant) {
    let elapsed = began.elapsed();
    if elapsed >= Duration::from_secs(1) {
        log(&format!(
            "watcher phase {phase}: {:.1} ms",
            elapsed.as_secs_f64() * 1000.0
        ));
    }
}

/// An epoch as the local time of day `HH:MM`.
fn hour_minute(epoch_s: f64) -> String {
    chrono::DateTime::from_timestamp(epoch_s as i64, 0)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// The text of a record of the watcher; empty when there is none yet or it cannot be read.
/// The ID of the amh-state message (zulip::publish_state).
const STATE_MESSAGE: &str = "zulip-state-message";

fn record(store: &Store, name: &str) -> String {
    store.record(name).unwrap_or_else(|error| {
        log(&format!("cannot read the record {name}: {error}"));
        String::new()
    })
}

fn append(store: &Store, name: &str, line: &str) -> Result<(), String> {
    store.set_record(name, &(store.record(name)? + line))
}

/// Write a file only its owner can read, in a folder that is made for its owner alone if it is missing.
// A new work-log folder may lack `manager_mail`, and without it none of the human's messages could be stored.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700).create(folder)?;
    }
    let mut options = fs::OpenOptions::new();
    let mut file = options
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())
}

/// Email the human about one of their messages, at most once per `key`.
impl Scanner {
    /// Remind idle agents of their open items; report each agent failure once to its manager and, for harness errors, to the human.
    fn nudge(&mut self, settings: &Settings, store: &Store) -> Result<(), String> {
        let reported: BTreeSet<String> = record(store, PROBLEM_NOTICES)
            .lines()
            .map(str::to_owned)
            .gather();
        if let Err(error) = store.follow_other_machines() {
            log(&format!("tasks of other machines: {error}"));
        }
        if !self.stalls_loaded {
            self.stalls = decide::parse_stalls(&record(store, STALLS));
            self.stalls_loaded = true;
        }
        let found = agents::problems(settings, store)?;
        // The quota observer, the owner of its notices and the human's manager live on the main machine only; elsewhere each pass would log a failure.
        if crate::remote::is_main(settings) {
            let waited = crate::quota_pause::all_waiting(&store.state_dir);
            for line in crate::quota_observer::watcher_pass(settings, store) {
                log(&line);
            }
            // One just let back is reminded of its ready items at once: `remind.claude_idle_s` is hours, and until then it would sit idle in a running worker's place.
            let still = crate::quota_pause::all_waiting(&store.state_dir);
            if waited.iter().any(|address| !still.contains(address)) {
                for task in store.active()? {
                    if waited.contains(task.address()) && !still.contains(task.address()) {
                        self.reminded_s.remove(&task.name);
                    }
                }
            }
        }
        let wall_s = chrono::Utc::now().timestamp();
        for line in crate::fallback::watch(settings, store, &found, wall_s) {
            log(&line);
        }
        for line in crate::claude_first::pass(settings, store, wall_s) {
            log(&line);
        }
        match crate::busy::pass(settings, store, wall_s) {
            Ok(lines) => lines.iter().for_each(|line| log(line)),
            Err(error) => log(&format!("busy agents: {error}")),
        }
        for line in crate::compact::pass(settings, &store.state_dir, wall_s) {
            log(&line);
        }
        match crate::last_task::pass(settings, store, wall_s) {
            Ok(lines) => lines.iter().for_each(|line| log(line)),
            Err(error) => log(&format!("last tasks: {error}")),
        }
        match crate::stop_owed::pass(settings, store, wall_s) {
            Ok(lines) => lines.iter().for_each(|line| log(line)),
            Err(error) => log(&format!("replaced agents to stop: {error}")),
        }
        match crate::renew::pass(settings, store, wall_s) {
            Ok(lines) => lines.iter().for_each(|line| log(line)),
            Err(error) => log(&format!("records of idle agents: {error}")),
        }
        match crate::finished::pass(settings, store, wall_s) {
            Ok(lines) => lines.iter().for_each(|line| log(line)),
            Err(error) => log(&format!("finished tasks: {error}")),
        }
        for line in crate::revive::pass(settings, store, &found, wall_s) {
            log(&line);
        }
        let now_s = self.started.elapsed().as_secs();
        // Codex workers stop after each small step, so the setting `remind.codex_idle_s` wakes them sooner than the default and unused quota gets used.
        let remind_every_s = |task: &Task| {
            let tool = task.field("tool").unwrap_or_default();
            [format!("remind.{tool}_idle_s"), "remind.idle_s".to_owned()]
                .iter()
                .find_map(|key| settings::get(settings, key).parse().ok())
                .unwrap_or(decide::REMINDER_S)
        };
        let decided = decide::nudges(
            &found,
            &reported,
            &store.active()?,
            &self.reminded_s,
            now_s,
            remind_every_s,
        );
        let Some((nudges, mut now)) = decided else {
            return Ok(());
        };
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let every_s = settings::get(settings, "remind.repeat_report_s")
            .parse()
            .unwrap_or(2 * 3600);
        let (repeats, repeat_state) = decide::repeat_reports(
            &found,
            &reported,
            &store.active()?,
            &decide::parse_repeats(&record(store, PROBLEM_REPEATS)),
            now_unix,
            every_s,
            settings::get(settings, "main_manager"),
        );
        let mut by_manager: Vec<(String, Vec<String>)> = Vec::new();
        let mut stalled: Vec<(String, String)> = Vec::new();
        for nudge in nudges {
            match nudge {
                Nudge::Remind {
                    task,
                    address,
                    text,
                } => {
                    let reminded = omnigent::send(settings, &address, &text);
                    let before_s = self.reminded_s.insert(task.clone(), now_s);
                    if let Err(error) = reminded {
                        log(&format!("reminder to {task} failed: {error}"));
                        continue;
                    }
                    log(&format!("reminded idle {task} of its open items"));
                    let Ok(loaded) = store.load(&task) else {
                        continue;
                    };
                    if let Some(gap_s) = before_s.map(|at| now_s - at)
                        && (decide::was_busy(gap_s, remind_every_s(&loaded)) || wrote_within(store, &address, gap_s))
                        && let Some(stall) = self.stalls.get_mut(&task)
                    {
                        stall.reminders = 0;
                    }
                    let limit = settings::get(settings, "remind.stall_reminders")
                        .parse()
                        .unwrap_or(decide::STALL_REMINDERS);
                    let previous = self.stalls.get(&task);
                    let mark = decide::progress_mark(
                        &loaded.items,
                        loaded.field("request_records").unwrap_or_default(),
                    );
                    if previous.is_some_and(|stall| stall.reported && stall.task_text != mark) {
                        log(&format!("stalled {task} made progress again"));
                    }
                    let (stall, escalate) = decide::stall_step(previous, &mark, limit);
                    if escalate {
                        log(&format!(
                            "stalled {task}: {} reminders without progress",
                            stall.reminders
                        ));
                        let route = decide::notice_route(
                            loaded.field("managerat").unwrap_or_default(),
                            loaded.address(),
                            settings::get(settings, "main_manager"),
                        );
                        let (manager, note) = match route {
                            decide::Route::To(to, note) => (to, note.unwrap_or_default()),
                            decide::Route::Root => {
                                // The main manager answers only to the human; no agent above it gets stall notices.
                                log(&format!(
                                    "stall of main manager {task} not escalated: it reports to the human"
                                ));
                                let mut stall = stall;
                                stall.reported = true;
                                self.stalls.insert(task, stall);
                                continue;
                            }
                            decide::Route::Unroutable => {
                                log(&format!(
                                    "stall notice for {task} has no Omnigent recipient"
                                ));
                                self.stalls.insert(task, stall);
                                continue;
                            }
                        };
                        let text = format!(
                            "{note}{}",
                            decide::stall_text(&task, stall.reminders, loaded.items.len())
                        );
                        match by_manager.iter_mut().find(|(known, _)| *known == manager) {
                            Some((_, texts)) => texts.push(text),
                            None => by_manager.push((manager.clone(), vec![text])),
                        }
                        stalled.push((manager, task.clone()));
                    }
                    self.stalls.insert(task, stall);
                }
                Nudge::Report {
                    key,
                    log: line,
                    task,
                    manager,
                    text,
                    email,
                } => {
                    log(&line);
                    let address = store.load(&task).map(|loaded| loaded.address().to_owned());
                    let route = decide::notice_route(
                        &manager,
                        address.as_deref().unwrap_or_default(),
                        settings::get(settings, "main_manager"),
                    );
                    match route {
                        decide::Route::To(to, note) => {
                            let text = format!("{}{text}", note.unwrap_or_default());
                            match by_manager.iter_mut().find(|(known, _)| *known == to) {
                                Some((_, texts)) => texts.push(text),
                                None => by_manager.push((to, vec![text])),
                            }
                        }
                        decide::Route::Root | decide::Route::Unroutable => {
                            log(&format!(
                                "problem notice for {task} has no agent recipient (manager {manager})"
                            ));
                        }
                    }
                    let Some((tag, body)) = email else {
                        continue;
                    };
                    let sent = mail::send(
                        settings,
                        &store.state_dir,
                        &tag,
                        "",
                        &body,
                        mail::WATCHER,
                        &[],
                    );
                    if let Err(error) = sent {
                        log(&format!("failure email for {task} was not sent: {error}"));
                        // Not remembered, so the problem is reported again once email works.
                        now.remove(&key);
                    }
                }
            }
        }
        let mut repeat_state = repeat_state;
        let mut pending_repeats = Vec::new();
        for repeat in repeats {
            match by_manager.iter_mut().find(|(known, _)| *known == repeat.to) {
                Some((_, texts)) => texts.push(repeat.text.clone()),
                None => by_manager.push((repeat.to.clone(), vec![repeat.text.clone()])),
            }
            pending_repeats.push((repeat.to, repeat.state_key, repeat.entry));
        }
        for (manager, texts) in by_manager {
            if let Err(error) = omnigent::send(settings, &manager, &decide::problems_text(&texts)) {
                log(&format!("problem notice to {manager} failed: {error}"));
                continue;
            }
            for (_, state_key, entry) in pending_repeats.iter().filter(|(to, _, _)| *to == manager)
            {
                log(&format!(
                    "repeated an unresolved agent problem to {manager}"
                ));
                repeat_state.insert(state_key.clone(), *entry);
            }
            for (_, task) in stalled.iter().filter(|(known, _)| *known == manager) {
                if let Some(stall) = self.stalls.get_mut(task) {
                    stall.reported = true;
                }
            }
        }
        if let Err(error) = store.set_record(PROBLEM_REPEATS, &decide::repeats_text(&repeat_state))
        {
            log(&format!("cannot save repeated problem records: {error}"));
        }
        if let Err(error) = store.set_record(STALLS, &decide::stalls_text(&self.stalls)) {
            log(&format!("cannot save stall records: {error}"));
        }
        let keys: String = now.iter().map(|key| format!("{key}\n")).gather();
        store.set_record(PROBLEM_NOTICES, &keys)
    }
}

// A keyword message of the human always gets a response, whatever state the agent is in.
/// Whether amh answers the human's keyword message in Chinese: its keyword is a Chinese spelling, or the task is a guest's whose language is zh.
/// amh does not see the web app's language mode, which goes to the speech relay only.
fn chinese(settings: &Settings, name: &str, own: &str) -> bool {
    decide::order_in_chinese(own)
        || crate::guest::profile_of_agent(settings, name)
            .is_some_and(|view| settings::get(&view, "guest.language").trim() == "zh")
}

fn tell_human_once(settings: &Settings, store: &Store, task: &Task, key: &str, text: &str) {
    let key = decide::told_key(task, key);
    if record(store, TOLD_HUMAN).lines().any(|told| told == key) {
        return;
    }
    let body = format!("{text}\n");
    let sent = mail::send(
        settings,
        &store.state_dir,
        task.tag(),
        "",
        &body,
        mail::WATCHER,
        &[],
    );
    match sent {
        Ok(_) => {
            if let Err(error) = append(store, TOLD_HUMAN, &format!("{key}\n")) {
                log(&format!(
                    "{error}; the human may be emailed again about {key}"
                ));
            }
        }
        Err(error) => log(&format!(
            "email to the human about {} was not sent: {error}",
            task.name
        )),
    }
}

/// Record in the event log that a message of the human was taken in for a task.
fn received(store: &Store, task: &str, stored: &str) {
    let data = serde_json::json!({"stored": format!("manager_mail/{stored}")});
    if let Err(error) = crate::log::event(&store.state_dir, "human mail received", task, data) {
        log(&error);
    }
}

/// The human replied to a task of another machine: this machine's record holds the number the clients order by.
fn answered_elsewhere(store: &Store, name: &str) {
    let saved = store.lock().and_then(|_lock| {
        let mut task = store.load(name)?;
        if crate::tasks::answered(&mut task) { store.save(&task) } else { Ok(()) }
    });
    if let Err(error) = saved {
        log(&format!("priority of {name} not lowered after the human's reply: {error}"));
    }
}

fn reopen_thread(task: &mut Task) -> Result<(), String> {
    if decide::reopens(task) {
        crate::tasks::set_status(task, "running", None)?;
        log(&format!("reopened {}: the human wrote in its thread", task.name));
    }
    Ok(())
}

/// Store one human email and queue it for the agent of the right task file; returns that task file's name.
fn take_in(
    settings: &Settings,
    store: &Store,
    stored: &Path,
    name: &str,
    mail: &mail::Parsed,
) -> Result<String, String> {
    // Routing reads every task: done before the lock.
    let tasks = store.all()?;
    let main_manager = settings::get(settings, "main_manager");
    let task = &decide::route(&tasks, main_manager, &mail.subject, &mail.body)?.name.clone();
    let _lock = store.lock()?;
    let _site = crate::store::Phase::new("watch.line425");
    write_private(stored, &decide::stored_mail(&mail.subject, &mail.body))
        .map_err(|error| format!("cannot write {}: {error}", stored.display()))?;
    let mut task = store.load(task)?;
    reopen_thread(&mut task)?;
    task.body = decide::queued(&task.body, name);
    crate::tasks::answered(&mut task);
    store.queue_mail(Some(name), &task, name)?;
    Ok(task.name)
}

/// Take in each new human email; one that cannot be routed stays unread and unstored.
fn take_in_mail(
    settings: &Settings,
    store: &Store,
    mailbox: &mut Mailbox,
    routed: &BTreeSet<String>,
) -> Result<(), String> {
    let prefix = match settings::get(settings, "mail.stored_prefix") {
        "" => "mail",
        prefix => prefix,
    };
    for (uid, raw) in mailbox.unseen_from(&[settings::get(settings, "mail.human_address")])? {
        if routed.contains(&uid) {
            continue;
        }
        let mail = mail::parse(&raw);
        let name = format!("{prefix}-{uid}.txt");
        let stored = store.root.join("manager_mail").join(&name);
        let subject = decide::quoted(&mail.subject);
        // A stored file means the email was taken in before and only marking it read failed.
        if !stored.exists() {
            match take_in(settings, store, &stored, &name, &mail) {
                Ok(task) => {
                    log(&format!("mail {name} {subject} -> {task}"));
                    received(store, &task, &name);
                }
                Err(error) => {
                    // A committed receipt means the email is queued; its stored file must stay, and the next round only marks it read.
                    let queued =
                        crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))
                            .and_then(|database| database.received_mail(&name))
                            .unwrap_or(true);
                    if !queued {
                        let _ = fs::remove_file(&stored);
                    }
                    log(&format!(
                        "mail {name} {subject} left unread, not taken in: {error}"
                    ));
                    continue;
                }
            }
        }
        mailbox.mark_read(&uid)?;
    }
    Ok(())
}

/// How the main machine marks the human's words it forwards to another machine; the thread's tag follows.
const HUMAN_MARK: &str = "Human (verbatim), in their Zulip thread ";

fn take_in_zulip(settings: &Settings, store: &Store) -> Result<(), String> {
    take_in_zulip_from(settings, store, crate::zulip::incoming)
}

fn take_in_zulip_from(
    settings: &Settings,
    store: &Store,
    incoming: impl FnOnce(&Settings, u64) -> Result<(Vec<serde_json::Value>, u64), String>,
) -> Result<(), String> {
    let poll_started_at = chrono::Local::now().to_rfc3339();
    let main = crate::remote::is_main(settings);
    // A machine reading only its own threads keeps its own cursor; on its first run it starts at the newest message, so it never replays what the main machine already handled.
    let cursor_file = if main { "amh-zulip-cursor.txt" } else { "amh-zulip-own-cursor.txt" };
    let mut cursor = match store.record(cursor_file)?.trim().parse::<u64>() {
        Ok(cursor) => cursor,
        Err(_) if !main => {
            let newest = crate::zulip::newest_human_id(settings)?;
            store.set_record(cursor_file, &newest.to_string())?;
            log(&format!("Zulip own-thread intake starts after message {newest}"));
            return Ok(());
        }
        Err(_) => 0,
    };
    let (messages, seen) = incoming(settings, cursor)?;
    for message in messages {
        let id = message["id"].as_u64().ok_or("Zulip message has no ID")?;
        let body = message["content"]
            .as_str()
            .ok_or("Zulip message has no content")?;
        let channel = message["display_recipient"].as_str().unwrap_or_default();
        let report = crate::zulip::side_streams(settings).iter().any(|name| name == channel);
        let subject = if report || !settings::get(settings, "zulip.stream_id").is_empty() {
            let topic = message["subject"]
                .as_str()
                .ok_or("Zulip stream message has no topic")?;
            format!("[{}] Zulip message", crate::zulip::report_owner(settings, topic))
        } else {
            crate::zulip::subject(body)
        };
        // A reply in a report channel names the report it answers, so the agent knows which item the human means.
        let with_context;
        let body = match report.then(|| crate::zulip::replied_to(settings, &message)).flatten() {
            Some(report_text) => {
                let quoted: String = report_text.lines().map(|line| format!("> {line}\n")).gather();
                with_context = format!("{body}\n\nIn {channel}, replying to the report:\n{quoted}");
                with_context.as_str()
            }
            None => body,
        };
        let tag = crate::mail::tag_of(&subject).unwrap_or_default();
        if !report && crate::sessions::accept(settings, store, &message, main)? {
            cursor = id;
            store.set_record(cursor_file, &cursor.to_string())?;
            continue;
        }
        let thread_task = (!report && !tag.is_empty() && store.contains(&format!("{tag}.md"))?)
            .then(|| store.load(&format!("{tag}.md")))
            .transpose()?;
        // A machine reading its own threads takes only those of its own tasks; the main machine takes the rest.
        // The same rule the main machine uses to leave a thread here: a thread with no task file here counts as ours when our bot posts in it, so no message falls between the two.
        let ours = match &thread_task {
            Some(task) => !crate::remote::task_elsewhere(settings, task),
            None => !report && !tag.is_empty() && crate::remote::own_bot_posted(settings, tag)?,
        };
        if !main && !ours {
            cursor = id;
            store.set_record(cursor_file, &cursor.to_string())?;
            continue;
        }
        // The thread of a task on a machine that reads its own threads is that machine's to take in.
        if main
            && let Some(task) = &thread_task
            && crate::remote::task_elsewhere(settings, task)
            && crate::remote::reads_own_threads(settings, task.field("machine").unwrap_or_default())
        {
            log(&format!("Zulip {id} -> {tag}: left to its machine, which reads its own threads"));
            crate::handoff::left(store, id, &tag, crate::replies::now_s())?;
            answered_elsewhere(store, &task.name);
            cursor = id;
            store.set_record(cursor_file, &cursor.to_string())?;
            continue;
        }
        if main && thread_task.is_none() && !report && !tag.is_empty() && crate::remote::thread_of_own_reader(settings, tag)? {
            log(&format!("Zulip {id} -> {tag}: no task here; left to the machine whose bot posts there, which reads its own threads"));
            crate::handoff::left(store, id, &tag, crate::replies::now_s())?;
            cursor = id;
            store.set_record(cursor_file, &cursor.to_string())?;
            continue;
        }
        // The human's message in the thread of a task on another machine goes there through the agents' channel.
        if !report && !tag.is_empty() && crate::remote::thread_elsewhere(settings, store, tag)? {
            let text = format!("{HUMAN_MARK}{tag}:\n{body}");
            let posted = crate::remote::post(settings, tag, &text)?;
            log(&format!("Zulip {id} -> {tag} on another machine (agents' channel {posted})"));
            if let Some(task) = &thread_task {
                answered_elsewhere(store, &task.name);
            }
            cursor = id;
            store.set_record(cursor_file, &cursor.to_string())?;
            continue;
        }
        let name = format!("zulip-{id}.txt");
        let stored = store.root.join("manager_mail").join(&name);
        {
            let key = format!("zulip:{id}");
            // Routing reads every task: done before the lock, which then covers only queuing to the chosen task (read again).
            let routed = if crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?
                .received_mail(&key)?
            {
                None
            } else {
                let tasks = store.all()?;
                Some(
                    decide::route(
                        &tasks,
                        settings::get(settings, "main_manager"),
                        &subject,
                        &crate::zulip::own_text(body),
                    )?
                    .name
                    .clone(),
                )
            };
            let _lock = store.lock()?;
            let _site = crate::store::Phase::new("watch.line527");
            if let Some(routed) = routed
                && !crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?
                    .received_mail(&key)?
            {
                let mut task = store.load(&routed)?;
                let _queue = crate::store::Phase::new("zulip.store_and_queue");
                // The asker resolves the items this answers; amh cannot tell which (resolving all of them made agents re-file the rest).
                let body = match open_items_note(store, &task.name) {
                    Ok(note) if !note.is_empty() => format!("{body}{note}"),
                    _ => body.to_owned(),
                };
                let body = body.as_str();
                write_private(&stored, &decide::stored_mail(&subject, body))
                    .map_err(|error| format!("cannot store Zulip message: {error}"))?;
                task.body = decide::queued(&task.body, &name);
                // A reply to a report does not answer the thread.
                if !report {
                    reopen_thread(&mut task)?;
                    crate::tasks::answered(&mut task);
                }
                store.queue_mail(Some(&key), &task, &name)?;
                log(&format!("Zulip {id} -> {}", task.name));
                received(store, &task.name, &name);
                // Taken in from this machine's own thread: show the main machine, which left it here, that it arrived.
                if !main {
                    crate::handoff::mark_picked(settings, id);
                }
                let _ = crate::log::event(
                    &store.state_dir,
                    "zulip pickup",
                    &task.name,
                    serde_json::json!({"zulip_message_id": id.to_string(),
                        "source_timestamp_s": message["timestamp"], "poll_started_at": poll_started_at}),
                );
            }
        }
        cursor = id;
        store.set_record(cursor_file, &cursor.to_string())?;
    }
    // The human's posts in other channels were skipped; the cursor moves past them too.
    if seen > cursor {
        store.set_record(cursor_file, &seen.to_string())?;
    }
    Ok(())
}

/// Hold the watcher's lifetime lock, or fail when another watcher already holds it.
fn watcher_lock(state_dir: &std::path::Path) -> Result<fs::File, String> {
    let failed = |error: std::io::Error| format!("amh watch: cannot lock: {error}");
    fs::create_dir_all(state_dir).map_err(failed)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_dir.join("amh-watch.lock"))
        .map_err(failed)?;
    // `watcher_runs` holds it for an instant, which must not keep a watcher from starting.
    for wait_ms in [20, 100, 300] {
        if lock.try_lock().is_ok() {
            return Ok(lock);
        }
        std::thread::sleep(Duration::from_millis(wait_ms));
    }
    lock.try_lock()
        .map_err(|_| "amh watch: another watcher is already running; exiting".to_owned())?;
    Ok(lock)
}

/// Whether a watcher runs on this machine; true when that cannot be told.
pub fn watcher_runs(state_dir: &std::path::Path) -> bool {
    match fs::File::open(state_dir.join("amh-watch.lock")) {
        Ok(lock) => matches!(lock.try_lock_shared(), Err(fs::TryLockError::WouldBlock)),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Commit the task notification and receipt before changing the external mailbox.
fn route_mail(
    settings: &Settings,
    store: &Store,
    mailbox: &mut Mailbox,
    kind: &str,
    rules: &[crate::mail_routes::Rule],
) -> Result<BTreeSet<String>, String> {
    let mut routed = BTreeSet::new();
    let senders: BTreeSet<&str> = rules
        .iter()
        .filter(|rule| rule.mailbox == kind)
        .map(|rule| rule.from.as_str())
        .gather();
    for (uid, raw) in mailbox.unseen_from(&Vec::from_iter(senders))? {
        let parsed = mail::parse(&raw);
        let matching = crate::mail_routes::matching(rules, kind, &parsed);
        let Some(&rule) = matching.first() else {
            continue;
        };
        let mut receiver = crate::work::task_name(&rule.to);
        routed.insert(uid.clone());
        let generation = mailbox.uid_validity()?;
        let key = if parsed.message_id.is_empty() {
            format!("{kind}:{generation}:{uid}")
        } else {
            format!("{kind}:{}", parsed.message_id)
        };
        let name = format!("routed-{kind}-{generation}-{uid}.txt");
        let captured = (|| -> Result<bool, String> {
            let _lock = store.lock()?;
            let _site = crate::store::Phase::new("watch.line598");
            if crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?
                .received_mail(&key)?
            {
                drop(_lock);
                store.refresh_exports()?;
                return Ok(false);
            }
            // A target on another machine gets the notification there, through the agents' channel under its tag.
            // Without this, routes could not reach a task on another machine and the mail stayed unread.
            if let Some(topic) = crate::remote::topic_for(settings, store, &receiver)? {
                let mut body: String = parsed.body.chars().take(4000).gather();
                if body.len() < parsed.body.len() {
                    body.push_str("\n[cut]");
                }
                let text = format!(
                    "Mail route {} forwarded this notification (external content).\nFrom: {}\nSubject: {}\n\n{body}",
                    rule.name, parsed.sender, parsed.subject
                );
                crate::remote::post(settings, &topic, &crate::work::envelope("amh", &text))?;
                crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?.receive_mail(&key, &[], &[])?;
                return Ok(true);
            }
            let main_managers = crate::settings::main_managers(settings);
            let open = |name: &str| Ok(crate::remote::here(settings, store, name)? && store.load(name)?.is_active());
            receiver = crate::mail_routes::receiver(&matching, &main_managers, open)?.ok_or_else(|| {
                format!("mail route {} names {receiver}, which is closed or missing, and no other task can take the mail", rule.name)
            })?;
            let mut task = store.load(&receiver)?;
            let path = store.root.join("manager_mail").join(&name);
            write_private(
                &path,
                &format!(
                    "From: {}\nMessage-ID: {}\n{}",
                    parsed.sender,
                    parsed.message_id,
                    decide::stored_mail(&parsed.subject, &parsed.body)
                ),
            )
            .map_err(|error| format!("cannot store routed notification: {error}"))?;
            let target = task.name.clone();
            crate::requests::queue(
                &mut task,
                &target,
                &crate::mail_routes::message(rule, &receiver, &path, &parsed),
            )?;
            store.receive_mail(&key, &task)
        })();
        let captured = match captured {
            Ok(captured) => captured,
            Err(error) => {
                log(&format!("routed {kind} mail {uid} retained: {error}"));
                continue;
            }
        };
        if captured {
            let instead = crate::mail_routes::stand_in(rule, &receiver).map_or_else(String::new, |why| format!(" ({why})"));
            log(&format!("routed {kind} mail {uid} with rule {} -> {receiver}{instead}", rule.name));
        }
        match rule.disposition.as_str() {
            "read" => mailbox.mark_read(&uid)?,
            "trash" => mailbox.trash(&uid)?,
            _ => {}
        }
    }
    Ok(routed)
}

/// Reuse the guest agent when it is alive; otherwise start one under the main manager.
// Guest agents are started lazily: only when a guest has none to reuse.
fn ensure_guest_agent(settings: &Settings, store: &Store, address: &str, topic: Option<(&str, &str, &str)>) -> Result<(), String> {
    let name = match topic {
        Some((task, _, _)) => task.to_owned(),
        None => guest::task_name(settings),
    };
    if store.contains(&name)? && agents::has_live_agent(settings, &store.load(&name)?) {
        return Ok(());
    }
    // A topic's agent reports to the guest agent, which oversees the guests; else to the main manager.
    let lobby = guest::task_name(settings);
    let lobby_at = match topic.is_some() && store.contains(&lobby)? {
        true => store.load(&lobby)?.address().to_owned(),
        false => String::new(),
    };
    let manager = match lobby_at.starts_with(omnigent::PREFIX) {
        true => lobby_at.as_str(),
        false => settings::get(settings, "main_manager"),
    };
    let goal = match topic {
        Some((_, stream, subject)) => guest::topic_goal_with_context(settings, stream, subject),
        None => guest::goal(settings, address),
    };
    let new = NewTask {
        account: None,
        name: &name,
        workdir: settings::get(settings, "guest.workdir"),
        goal: &goal,
        manager,
        tool: None,
        model: None,
        effort: None,
        as_manager: false,
        long_running: topic.is_some(),
        email: None,
        lines: None,
    };
    agents::start_task(settings, store, &new).map(|_| ())
}

/// Save one guest email as `stored` with its images beside it, make sure the guest agent exists, and add the email to its open work.
fn store_guest_mail(
    settings: &Settings,
    store: &Store,
    address: &str,
    mail: &mail::Parsed,
    stored: &str,
    topic: Option<(&str, &str, &str)>,
) -> Result<(), String> {
    let target = match topic {
        Some((task, _, _)) => task.to_owned(),
        None => guest::task_name(settings),
    };
    let mail_dir = guest::mail_dir(settings);
    let key = format!("guest:{mail_dir}/{stored}");
    {
        let _lock = store.lock()?;
        let _site = crate::store::Phase::new("watch.line689");
        if crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?
            .received_mail(&key)?
        {
            return Ok(());
        }
        if store.contains(&target)? {
            let task = store.load(&target)?;
            let source = format!("{}{mail_dir}/{stored})", guest::SOURCE);
            if task.body.lines().any(|line| line == source) {
                store.receive_mail(&key, &task)?;
                return Ok(());
            }
        }
    }
    let folder = store.root.join(&mail_dir);
    let failed = |error: std::io::Error| format!("cannot write in {}: {error}", folder.display());
    if !folder.is_dir() {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .map_err(failed)?;
    }
    let mut saved = Vec::new();
    for (name, data) in guest::kept_images(&mail.images, stored) {
        fs::write(folder.join(&name), data).map_err(failed)?;
        saved.push(name);
    }
    ensure_guest_agent(settings, store, address, topic)?;
    write_private(
        &folder.join(stored),
        &guest::stored_text(mail, &mail_dir, &saved),
    )
    .map_err(failed)?;
    let _lock = store.lock()?;
    let _site = crate::store::Phase::new("watch.line724");
    let mut task = store.load(&target)?;
    guest::queue(&mut task, &mail_dir, stored);
    store.receive_mail(&key, &task).map(|_| ())
}

/// Take in the guests' posts in their Zulip channels (`guest.zulip_streams`) as guest items, like their emails.
fn take_in_guest_zulip(settings: &Settings, store: &Store) -> Result<(), String> {
    for view in guest::profiles(settings).into_iter().filter(|view| !guest::paused(view)) {
        take_in_one_guest_zulip(&view, store)?;
    }
    Ok(())
}

fn take_in_one_guest_zulip(settings: &Settings, store: &Store) -> Result<(), String> {
    let all = guest::addresses(settings).join(", ");
    // A bot that is not in a private channel gets nothing from a query there, without an error: check the subscriptions.
    static CHECKED: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());
    let first = CHECKED.lock().is_ok_and(|mut seen| seen.insert(guest::task_name(settings)));
    if first {
        let subscribed: Vec<String> = crate::zulip::api(settings, "GET", "users/me/subscriptions", &[])?["subscriptions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["name"].as_str().map(str::to_owned))
            .gather();
        for stream in crate::zulip::guest_streams(settings) {
            if !subscribed.contains(&stream) {
                log(&format!("guest channel {stream}: this machine's bot is not subscribed, so the guest's posts reach no agent; an administrator must add the bot"));
            }
        }
    }
    for stream in crate::zulip::guest_streams(settings) {
        let key = format!("amh-zulip-guest-cursor-{stream}.txt");
        let mut cursor = store.record(&key)?.trim().parse::<u64>().unwrap_or(0);
        for post in crate::zulip::guest_posts(settings, &stream, cursor)? {
            let id = post["id"].as_u64().ok_or("Zulip message has no ID")?;
            let content = post["content"].as_str().unwrap_or_default();
            let images = crate::zulip::uploads(settings, content)
                .into_iter()
                .filter_map(|(name, data)| {
                    Some(mail::Attached { kind: mail::image_kind_of_name(&name)?, name, data })
                })
                .gather();
            let parsed = mail::Parsed {
                sender: format!("zulip:{stream}"),
                message_id: format!("zulip:{id}"),
                subject: post["subject"].as_str().unwrap_or_default().to_owned(),
                body: content.to_owned(),
                images,
                ..mail::Parsed::default()
            };
            let task = guest::topic_task(settings, &stream, &parsed.subject);
            // A guest's 替换此智能体 replaces their own topic's agent first (off unless guest.KEY.replace); the post then goes to the new agent as usual.
            if crate::guest_replace::is_command(content) {
                let post = crate::guest_replace::Post { id, sender: post["sender_id"].as_u64(), stream: &stream, topic: &parsed.subject, content };
                guest_replace(settings, store, &post);
            }
            let topic = task.as_deref().map(|task| (task, stream.as_str(), parsed.subject.as_str()));
            let stored = guest::stored_name(settings, &format!("z{id}"));
            // A topic whose agent cannot be started falls back to the guest agent, so one bad topic never stalls the guests' intake.
            if let Err(error) = store_guest_mail(settings, store, &all, &parsed, &stored, topic) {
                if topic.is_none() {
                    return Err(error);
                }
                log(&format!("guest topic {:?} in {stream}: its own agent failed ({error}); given to the guest agent", parsed.subject));
                store_guest_mail(settings, store, &all, &parsed, &stored, None)?;
            }
            cursor = id;
            store.set_record(&key, &cursor.to_string())?;
        }
    }
    Ok(())
}

/// Replace the agent of a guest's own topic on the guest's command, if every check passes; logs names and reasons only.
fn guest_replace(settings: &Settings, store: &Store, post: &crate::guest_replace::Post) {
    let guest = guest::task_name(settings);
    let name = match crate::guest_replace::target(settings, post) {
        Ok(name) => name,
        Err(why) => {
            log(&format!("guest post {} looks like a replace command for {guest}: not done, {why}", post.id));
            return;
        }
    };
    let checked = store.all().and_then(|tasks| {
        let task = tasks.iter().find(|task| task.name == name).cloned().ok_or_else(|| format!("{name} does not exist"))?;
        crate::guest_replace::still_target(settings, post, &task, &tasks).map_err(str::to_owned)?;
        Ok(crate::meant::Meant::of(&task))
    });
    let meant = match checked {
        Ok(meant) => meant,
        Err(why) => {
            log(&format!("guest post {}: {name} not replaced: {why}", post.id));
            return;
        }
    };
    let ledger = store.state_dir.join("amh-guest-replace.json");
    if let Err(why) = crate::guest_replace::admit_in_file(&ledger, &guest, &name, post.id, chrono::Utc::now().timestamp()) {
        log(&format!("guest post {}: {name} not replaced: {why}", post.id));
        let note = crate::work::envelope("amh", &format!("{guest}'s guest asked to replace {name}'s agent, but it was not done: {why}"));
        if let Ok(admin) = crate::agents::address_of(store, "guest_admin.md") {
            let _ = omnigent::send(settings, &admin, &note);
        }
        return;
    }
    // The agent keeps its tool, model and effort (`None`): a guest never chooses them.
    let message = "The guest asked for a fresh agent for this topic. Read the topic's CONTEXT.md, then answer the guest's post that follows.";
    let said = match crate::agents::replace(settings, store, &meant, message, None, "on the guest's request") {
        Ok(new) => format!("{name}'s agent was replaced with {new} at the guest's request (post {})", post.id),
        Err(error) => format!("{name}: the guest's replace request (post {}) failed: {error}", post.id),
    };
    log(&said);
    for who in [guest.as_str(), "guest_admin.md"] {
        if let Ok(address) = crate::agents::address_of(store, who) {
            let _ = omnigent::send(settings, &address, &crate::work::envelope("amh", &said));
        }
    }
}

/// Take in each new guest email; one whose sender is not verified is dropped.
fn take_in_guest_mail(
    settings: &Settings,
    store: &Store,
    mailbox: &mut Mailbox,
    routed: &BTreeSet<String>,
) -> Result<(), IntakeError> {
    for view in guest::profiles(settings).into_iter().filter(|view| !guest::paused(view)) {
        take_in_one_guest_mail(&view, store, mailbox, routed)?;
    }
    Ok(())
}

fn take_in_one_guest_mail(
    settings: &Settings,
    store: &Store,
    mailbox: &mut Mailbox,
    routed: &BTreeSet<String>,
) -> Result<(), IntakeError> {
    let addresses = guest::addresses(settings);
    let all = addresses.join(", ");
    for address in &addresses {
        let unseen = mailbox.unseen_from(&[address]);
        for (uid, raw) in unseen.map_err(IntakeError::Connection)? {
            if routed.contains(&uid) {
                continue;
            }
            let mail = mail::parse(&raw);
            let stored = guest::stored_name(settings, &uid);
            if !guest::verified(&mail, address) {
                log(&format!("guest mail uid {uid} rejected: the sender is not verified as {address}"));
            } else {
                store_guest_mail(settings, store, &all, &mail, &stored, None)
                    .map_err(IntakeError::Other)?;
            }
            mailbox.mark_read(&uid).map_err(IntakeError::Connection)?;
        }
    }
    Ok(())
}

/// The message for an agent from a pending block; a stored human email is inlined verbatim.
fn delivery_text(
    _settings: &Settings,
    store: &Store,
    task: &Task,
    block: &[String],
) -> Result<String, String> {
    // Pending blocks are dispatched bare, not wrapped as a delegation, and at random carry a reminder to add open items.
    // A fresh `RandomState` hashes with fresh random keys, which makes it a random number without another crate.
    let remind = RandomState::new().build_hasher().finish().is_multiple_of(8);
    Ok(match decide::source_of(&block[0]) {
        Source::Guest => {
            guest::delivery_text(&store.root, &block[0])
        }
        Source::Mail(name) => {
            let file = Path::new(name).file_name().unwrap_or_default();
            let stored = fs::read_to_string(store.root.join("manager_mail").join(file))
                .map_err(|error| format!("{name}: {error}"))?;
            let text = decide::mail_text(name, &stored, task.tag(), remind);
            // A redirected message says why it did not go to the thread's own task.
            match text
                .strip_prefix("In the ")
                .and_then(|rest| rest.split_once(" thread:\n"))
            {
                Some((tag, rest)) => {
                    let tasks = store.all().unwrap_or_default();
                    let thread = tasks.iter().find(|t| t.tag() == tag);
                    format!(
                        "In the {tag} thread; redirected to you because {}:\n{rest}",
                        decide::redirect_reason(tag, thread, &stored)
                    )
                }
                None => text,
            }
        }
        Source::Plain => decide::plain_text(block, remind),
    })
}

/// Try to deliver one message: to the target, else to the fallback manager.
fn attempt(
    settings: &Settings,
    store: &Store,
    task: &Task,
    plan: &Plan,
    text: &str,
    reply: Option<&str>,
    key: &str,
    patient: bool,
    trace: Option<&omnigent::DeliveryTrace<'_>>,
) -> (Outcome, i64) {
    let now_s = crate::replies::now_s;
    // What the agent may have already goes to nobody else until that is known.
    let unknown = |error: String| match patient {
        true => (Outcome::NoAnswer { error }, now_s()),
        false => (Outcome::Unreachable { error, second: "not tried: its agent may have the message".to_owned() }, now_s()),
    };
    match outbox::human_tried(settings, &store.state_dir, key) {
        Ok(None) => {}
        Ok(Some((who, Tried::Got { at_s }))) if who != plan.target && Some(&who) == plan.fallback.as_ref() => {
            return (Outcome::Rerouted { error: "it was away at an earlier try".to_owned() }, at_s);
        }
        Ok(Some((_, Tried::Got { at_s }))) => return (Outcome::Delivered, at_s),
        Ok(Some((_, Tried::Unknown(error) | Tried::Not(error)))) | Err(error) => return unknown(error),
    }
    let send = |to: &str, text: &str| outbox::human_try(&store.state_dir, key, to, text, |text, posted_s| omnigent::send_now_traced(settings, to, text, key, trace, posted_s));
    // A task that runs on another machine gets its messages there, through the agents' channel under its tag: delivery follows the machine the agent is on.
    if crate::remote::task_elsewhere(settings, task) {
        let tag = task.name.trim_end_matches(".md");
        return match crate::remote::post(settings, tag, text) {
            Ok(_) => (Outcome::Delivered, now_s()),
            Err(error) => (Outcome::Unreachable { error, second: "not tried: the task runs on another machine".to_owned() }, now_s()),
        };
    }
    let (mut state, mut evidence) = match crate::remote::task_retired(settings, task) {
        true => ("missing", "its machine is retired (zulip.retired_machines)".to_owned()),
        false => omnigent::status(settings, &plan.target),
    };
    // The human's message to an agent that waits on a question it was sent is the answer to that question.
    if let ("stuck", Some(reply)) = (state, reply) {
        let waiting = omnigent::pending_questions(settings, &plan.target).unwrap_or_default();
        for (elicitation, parts) in &waiting {
            let answers = decide::question_answers(parts, reply);
            match omnigent::answer_question(settings, &plan.target, elicitation, &answers) {
                Ok(()) => log(&format!(
                    "gave the human's answer to the question of {}: {answers:?}",
                    task.name
                )),
                Err(error) => log(&format!(
                    "answering the question of {} failed: {error}",
                    task.name
                )),
            }
        }
        if !waiting.is_empty() {
            (state, evidence) = omnigent::status(settings, &plan.target);
        }
    }
    // A permission prompt gets its yes now, not at the watcher's next round: a message must not go to the manager for that.
    if state == "stuck" && plan.target == task.address() && answer_prompts_of(settings, task) {
        // Omnigent needs a moment to close the prompt.
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(300));
            (state, evidence) = omnigent::status(settings, &plan.target);
            if state != "stuck" {
                break;
            }
        }
    }
    // The human's "answer immediately ..." stops the agent's running turn first, so it reads the message now.
    if state == "running"
        && let Some(reply) = reply
        && omnigent::wants_interrupt(reply.split_once("\n\n").map_or(reply, |(_, body)| body))
    {
        match omnigent::interrupt(settings, &plan.target) {
            Ok(()) => log(&format!("interrupted {} for the human's message", task.name)),
            Err(error) => log(&format!("interrupting {} failed: {error}", task.name)),
        }
    }
    // A missing or stuck agent reads no messages, so its mail goes to its manager.
    let error = match state {
        "missing" | "stuck" | "error" => format!("the agent is {state}: {evidence}"),
        _ => match send(&plan.target, text) {
            Tried::Got { at_s } => return (Outcome::Delivered, at_s),
            Tried::Unknown(error) => return unknown(error),
            // Its task got another agent while this was on the way: that one gets it at the next try, not the manager.
            Tried::Not(error) if error.starts_with(omnigent::SUPERSEDED) => return (Outcome::NoAnswer { error }, now_s()),
            Tried::Not(error) => error,
        },
    };
    if patient && omnigent::no_answer(&error) {
        return (Outcome::NoAnswer { error }, now_s());
    }
    let rerouted = decide::rerouted(task, &error, text);
    let mut second = match &plan.fallback {
        Some(manager) => send(manager, &rerouted),
        None => Tried::Not("no manager to fall back to".to_owned()),
    };
    // A retired machine's task whose manager was there too: the main manager takes its mail, so it does not stay undeliverable.
    if matches!(second, Tried::Not(_)) && crate::remote::task_retired(settings, task) {
        let main = settings::get(settings, "main_manager");
        let main = match main.starts_with(omnigent::PREFIX) {
            true => main.to_owned(),
            false => store
                .load(main)
                .map(|manager| manager.address().to_owned())
                .unwrap_or_default(),
        };
        second = send(&main, &rerouted);
    }
    match second {
        Tried::Got { at_s } => (Outcome::Rerouted { error }, at_s),
        Tried::Not(second) | Tried::Unknown(second) => (Outcome::Unreachable { error, second }, now_s()),
    }
}

/// Try to deliver one pending block of a task and record the outcome: whether it is settled (else the task is retried later), and whether it is not
/// because Omnigent or Meta Harness gave no answer, and whether the task's own agent on this machine got it. While `patient`, nobody else gets or hears of a message for want of an answer.
fn deliver_block(
    settings: &Settings,
    store: &Store,
    task: &Task,
    plan: &Plan,
    block: &[String],
    key: &str,
    patient: bool,
) -> (bool, bool, bool) {
    let name = &task.name;
    let zulip_id = match decide::source_of(&block[0]) {
        Source::Mail(file) => Path::new(file)
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("zulip-"))
            .and_then(|name| name.strip_suffix(".txt"))
            .filter(|id| {
                !id.is_empty() && id.len() <= 20 && id.bytes().all(|byte| byte.is_ascii_digit())
            }),
        _ => None,
    };
    // The trace times each step, to keep delivery latency low.
    let trace = zulip_id.map(|id| omnigent::DeliveryTrace {
        state_dir: &store.state_dir,
        task: name,
        zulip_message_id: id,
    });
    let began = Instant::now();
    if let Some(id) = zulip_id
        && let Err(error) = crate::log::event(
            &store.state_dir,
            "delivery started",
            name,
            serde_json::json!({"zulip_message_id": id, "to": plan.target, "block": block[0]}),
        )
    {
        log(&error);
    }
    // A message of the human releases a held agent instead of waiting behind the hold.
    if matches!(decide::source_of(&block[0]), Source::Mail(_))
        && let Some(why) = omnigent::held(&plan.target)
    {
        match omnigent::set_hold(&plan.target, None)
            .and_then(|()| {
                let _lock = store.lock()?;
                let _site = crate::store::Phase::new("watch.line894");
                crate::actions::clear_stopped(store, &plan.target)
            })
        {
            Ok(()) => log(&format!("released {name} (held: {why}): the human wrote to it")),
            Err(error) => log(&format!("could not release {name} for the human's message: {error}")),
        }
    }
    if omnigent::status(settings, &plan.target).0 == "paused" {
        if let Some(id) = zulip_id
            && let Err(error) = crate::log::event(
                &store.state_dir,
                "delivery paused",
                name,
                serde_json::json!({"zulip_message_id": id, "to": plan.target,
                    "elapsed_ms": began.elapsed().as_secs_f64() * 1000.0}),
            )
        {
            log(&error);
        }
        return (false, false, false);
    }
    let reply = match decide::source_of(&block[0]) {
        Source::Mail(file) => {
            let file = Path::new(file).file_name().unwrap_or_default();
            fs::read_to_string(store.root.join("manager_mail").join(file)).ok()
        }
        _ => None,
    };
    let text = match delivery_text(settings, store, task, block) {
        Ok(text) => decide::addressed(task, plan, &text),
        Err(error) => {
            log(&format!(
                "a block in {name} names a stored email that cannot be read: {error}"
            ));
            return (false, false, false);
        }
    };
    let (outcome, sent_s) = attempt(
        settings,
        store,
        task,
        plan,
        &text,
        reply.as_deref(),
        key,
        patient,
        trace.as_ref(),
    );
    // Replaced while this was on its way: the fresh agent, whose prompt does not name a message that is still queued, gets it at the next try.
    // A post to another machine is for whichever agent the task has there, and nothing records it: it must not go out again.
    let got_here = matches!(outcome, Outcome::Delivered) && !crate::remote::task_elsewhere(settings, task);
    if got_here && crate::renew::replaced_by_hand(store, &plan.target) {
        log(&format!("{name} got another agent while a message went to {}; it goes to the new one too", plan.target));
        return (false, true, false);
    }
    if let (Outcome::Delivered, Source::Mail(_)) = (&outcome, decide::source_of(&block[0]))
        && let Err(error) = crate::replies::expect_words(&store.state_dir, &plan.target, sent_s, outbox::human_words(&store.state_dir, key, &plan.target).as_deref())
    {
        // Settled now, the answer would go to nobody. The next try finds that the agent has the message, and only notes this.
        log(&error);
        if got_here {
            return (false, true, false);
        }
    }
    let settled = decide::settle(task, plan, &block[0], &outcome);
    // Every outcome is logged with who it went to.
    let (kind, mut data) = match &outcome {
        Outcome::Delivered => (
            "message delivered",
            serde_json::json!({"to": plan.target, "block": block[0]}),
        ),
        Outcome::Rerouted { error } => (
            "message rerouted",
            serde_json::json!({"to": plan.fallback, "block": block[0], "error": error}),
        ),
        Outcome::NoAnswer { error } => ("message failed", serde_json::json!({"to": plan.target, "block": block[0], "error": error})),
        Outcome::Unreachable { error, second } => (
            "message failed",
            serde_json::json!({"to": plan.target, "block": block[0], "error": error, "fallback_error": second}),
        ),
    };
    if let Some(id) = zulip_id {
        data["zulip_message_id"] = serde_json::json!(id);
        data["elapsed_ms"] = serde_json::json!(began.elapsed().as_secs_f64() * 1000.0);
    }
    if let Err(error) = crate::log::event(&store.state_dir, kind, name, data) {
        log(&error);
    }
    for line in &settled.logs {
        log(line);
    }
    if let Some((key, text)) = &settled.human {
        tell_human_once(settings, store, task, key, text);
    }
    if let Some(mail) = &settled.awaiting {
        let row = format!("{:.0} {name} {mail} 0\n", epoch_s());
        let _awaiting = AWAITING_LOCK.lock();
        if let Err(error) = append(store, AWAITING, &row) {
            log(&format!("{error}; the answer to {mail} will not be chased"));
        }
    }
    let no_answer = match &outcome {
        Outcome::NoAnswer { .. } => true,
        Outcome::Unreachable { error, .. } => omnigent::no_answer(error),
        Outcome::Delivered | Outcome::Rerouted { .. } => false,
    };
    (settled.delivered, no_answer, got_here)
}

impl MailIntake {
    /// Take in the human's and the guest's unread mail on the kept connection, logging in again after a failure.
    fn take_in(&mut self, settings: &Settings, store: &Store) {
        let rules = match crate::mail_routes::rules(settings) {
            Ok(rules) => rules,
            Err(error) => {
                log(&format!("mail routing configuration rejected: {error}"));
                Vec::new()
            }
        };
        if rules.iter().any(|rule| rule.mailbox == "human") {
            if let Link::Down { retry_at } = self.human_link
                && Instant::now() >= retry_at
            {
                match Mailbox::human(settings) {
                    Ok(mailbox) => self.human_link = Link::Up(mailbox),
                    Err(error) => {
                        log(&format!("human route mailbox failed: {error}"));
                        self.human_link = Link::Down {
                            retry_at: Instant::now() + RECONNECT,
                        };
                    }
                }
            }
            if let Link::Up(mailbox) = &mut self.human_link
                && let Err(error) = route_mail(settings, store, mailbox, "human", &rules)
            {
                log(&format!("human email routing failed: {error}"));
                self.human_link = Link::Down {
                    retry_at: Instant::now() + RECONNECT,
                };
            }
        }
        // A machine without email settings has no mailbox to log in to.
        if settings::get(settings, "mail.agent_address").is_empty() {
            return;
        }
        if let Link::Down { retry_at } = self.link
            && Instant::now() >= retry_at
        {
            match Mailbox::agent(settings) {
                Ok(mailbox) => self.link = Link::Up(mailbox),
                Err(error) => self.disconnected(&error),
            }
        }
        let Link::Up(mailbox) = &mut self.link else {
            return;
        };
        let taken = route_mail(settings, store, mailbox, "agent", &rules)
            .map_err(IntakeError::Connection)
            .and_then(|routed| {
                take_in_mail(settings, store, mailbox, &routed).map_err(IntakeError::Connection)?;
                take_in_guest_mail(settings, store, mailbox, &routed)
            });
        match taken {
            Ok(()) => {}
            Err(IntakeError::Connection(error)) => self.disconnected(&error),
            Err(IntakeError::Other(error)) => log(&format!("mail intake failed: {error}")),
        }
    }

    fn disconnected(&mut self, error: &str) {
        log(&format!(
            "mail connection failed, reconnecting in {} s: {error}",
            RECONNECT.as_secs()
        ));
        self.link = Link::Down {
            retry_at: Instant::now() + RECONNECT,
        };
    }
}

/// Whether the agent at `address` sent another agent a message in the last `seconds`.
fn wrote_within(store: &Store, address: &str, seconds: u64) -> bool {
    crate::database::Database::open(&store.state_dir.join("amh.sqlite3")).is_ok_and(|database| {
        database
            .sql()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM outbox WHERE source = ?1 AND created_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2))",
                (address, format!("-{seconds} seconds")),
                |row| row.get(0),
            )
            .unwrap_or(false)
    })
}

/// Poll email independently so IMAP waits do not stall Zulip pickup or delivery.
fn poll_mail() {
    let mut intake = MailIntake {
        link: Link::Down {
            retry_at: Instant::now(),
        },
        human_link: Link::Down {
            retry_at: Instant::now(),
        },
    };
    loop {
        let Some(_busy) = busy() else { park_forever() };
        match settings::load() {
            // Only the main machine reads the mailboxes (`remote::is_main`).
            Ok(settings) if !crate::remote::is_main(&settings) => park_forever(),
            Ok(settings) => {
                let began = Instant::now();
                intake.take_in(&settings, &Store::new(&settings));
                log_elapsed("IMAP intake", began);
            }
            Err(error) => log(&format!("mail settings failed: {error}")),
        }
        drop(_busy);
        thread::sleep(MAIL_POLL);
    }
}

impl Watcher {
    /// Deliver queued typed/guest blocks and stored human messages, then mark their rows sent.
    ///
    /// A block in a task that has no agent (done or retired) goes to that task's manager, else to the main manager.
    fn deliver_pending(&mut self, settings: &Settings, store: &Store) -> Result<(), String> {
        let database = crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
        let through = database.latest_event_id()?;
        if self.pending_events == Some(through) && self.retry_at.is_empty() {
            return Ok(());
        }
        let mut queued = database.pending_messages("block")?;
        queued.add_all(database.pending_messages("human")?);
        if queued.is_empty() {
            self.retry_at.clear();
            self.no_answer_since.clear();
            self.pending_events = Some(through);
            return Ok(());
        }
        let tasks = store.named(&queued.iter().filter_map(|message| message["target"].as_str()).gather())?;
        let agents = store.agent_addresses()?;
        let agent_at: BTreeSet<&str> = agents.iter().map(String::as_str).gather();
        let retry = Duration::from_secs(decide::RETRY_S);
        let gated = guest::paused_tasks(settings, store)?;
        // `tasks` holds the old address of a task replaced in this pass: its later messages go to the new agent in the next pass.
        // Otherwise a message queued behind a replace order goes to the stopped agent and waits.
        let mut replaced_now = BTreeSet::new();
        for message in &queued {
            let (Some(id), Some(name), Some(mail)) = (
                message["id"].as_i64(),
                message["target"].as_str(),
                message["text"].as_str(),
            ) else {
                continue;
            };
            if self
                .retry_at
                .get(name)
                .is_some_and(|at| *at > Instant::now())
            {
                continue;
            }
            // A paused guest's queued messages wait, undelivered, until the guest is resumed.
            if gated.contains(name) || replaced_now.contains(name) {
                continue;
            }
            let Some(task) = tasks.iter().find(|task| task.name == name) else {
                log(&format!(
                    "{mail} is queued for {name}, which does not exist"
                ));
                continue;
            };
            let plan = decide::plan(task, &agent_at, settings::get(settings, "main_manager"));
            let block: Vec<String> = if message["channel"] == "block" {
                mail.split('\n').map(str::to_owned).gather()
            } else {
                vec![decide::mail_line(mail)]
            };
            let file = Path::new(mail).file_name().unwrap_or_default();
            let read = fs::read_to_string(store.root.join("manager_mail").join(file));
            // A message whose text cannot be read is tried again later by itself: the task's other messages go on.
            if message["channel"] == "human"
                && let Err(error) = &read
            {
                if self.retry_at.get(mail).is_none_or(|at| *at <= Instant::now()) {
                    log(&format!("{name}: the human's message {mail} cannot be read, so it waits: {error}"));
                    database.finish_message(id, false, "its text cannot be read")?;
                    self.retry_at.insert(mail.to_owned(), Instant::now() + retry);
                    let text = format!("A message of yours to {} was not delivered: its text ({mail}) cannot be read here ({error}). Please send it again.", task.tag());
                    tell_human_once(settings, store, task, &format!("unreadable {mail}"), &text);
                }
                continue;
            }
            let stored = read.unwrap_or_default();
            let (_, own) = stored.split_once("\n\n").unwrap_or_default();
            let own = if mail.starts_with("zulip-") {
                crate::zulip::own_text(own)
            } else {
                own.to_owned()
            };
            // amh answers in the task's thread and the agent is not disturbed.
            if message["channel"] == "human" && decide::status_order(&own) {
                let (state, evidence) = match task.address().starts_with(omnigent::PREFIX) {
                    true => omnigent::status(settings, task.address()),
                    false => ("elsewhere", format!("its agent is not on this machine ({})", task.address())),
                };
                let (state, evidence) = match crate::quota_pause::waiting(task.address()) {
                    Some(why) if state == "ready" => ("paused", format!("low priority while quota is short; your messages still reach it ({why})")),
                    _ => (state, evidence),
                };
                let session = match task.address().starts_with(omnigent::PREFIX) {
                    true => omnigent::session_times(settings, task.address()),
                    false => omnigent::SessionFacts::default(),
                };
                let (agent_started_s, last_active_s) = (session.started_s, session.active_s);
                // A machine's main manager reports to the human: its `managerat` is history (often a retired main manager).
                let managerat = match crate::remote::is_main_manager(settings, task) {
                    true => "",
                    false => task.field("managerat").unwrap_or_default(),
                };
                let manager = (!managerat.is_empty()).then(|| {
                    store
                        .at(managerat)
                        .ok()
                        .and_then(|all| all.into_iter().find(|other| other.name != task.name))
                        .map_or_else(|| managerat.to_owned(), |other| other.tag().to_owned())
                });
                let facts = decide::StatusFacts {
                    name,
                    state,
                    evidence: &evidence,
                    task_status: task.status(),
                    open: task.items.len(),
                    manager,
                    agent_started_s,
                    last_active_s,
                    tool: session.tool.as_deref(),
                    model: session.model.as_deref(),
                    now_s: crate::replies::now_s(),
                };
                let text = decide::status_text(&facts, chinese(settings, name, &own));
                tell_human_once(settings, store, task, &format!("status {mail}"), &text);
                log(&format!("{name}: answered the human's status request {mail}: {state}"));
                let _lock = store.lock()?;
                let _site = crate::store::Phase::new("watch.status_order");
                if let Err(error) = database.finish_message(id, true, "") {
                    log(&error);
                }
                continue;
            }
            if message["channel"] == "human"
                && decide::terminate_order(&own)
                && plan.target == task.address()
                && task.address().starts_with(omnigent::PREFIX)
                && task.address() != settings::get(settings, "main_manager")
            {
                // Dropping the open work also marks this message sent, so a failed close is reported, never retried.
                let why = format!("the human ordered it terminated ({mail})");
                let meant = crate::meant::Meant::of(task);
                let dropped = crate::actions::drop_open_work(store, &meant, &why);
                // The order is about the task, and still waits: a later pass sees the agent that the task has now.
                if let Err(error) = &dropped
                    && error.contains(crate::meant::CHANGED)
                {
                    log(&format!("{name}: termination ({mail}) tried again soon: {error}"));
                    self.retry_at.insert(name.to_owned(), Instant::now() + retry);
                    continue;
                }
                let closed = dropped.and_then(|()| crate::agents::close_task(settings, store, &meant, false, false, false));
                let said = match &closed {
                    Ok(at) => format!(
                        "{name} was closed and its agent {at} stopped on the human's order in its thread"
                    ),
                    Err(error) => format!(
                        "{name}: the human ordered its agent terminated in its thread, but closing it failed: {error}. Close it yourself"
                    ),
                };
                log(&format!("{said} ({mail})"));
                let manager = task.field("managerat").unwrap_or_default();
                let text = crate::work::envelope("amh", &format!("{said}: \"{}\"", own.trim()));
                if let Err(error) = omnigent::send(settings, manager, &text) {
                    log(&format!(
                        "{name}: telling its manager about the termination failed: {error}"
                    ));
                }
                continue;
            }
            if message["channel"] == "human"
                && decide::replace_order(&own)
                && plan.target == task.address()
                && task.address().starts_with(omnigent::PREFIX)
            {
                // amhd may have been killed after it replaced the agent and before it marked the order done.
                if let Some(since_s) = task.field(crate::agents::ORDER_DONE).and_then(|done| done.strip_prefix(mail)?.trim().parse().ok()) {
                    log(&format!("{name}: its agent was replaced on the human's order {mail} already"));
                    if let Err(error) = crate::replies::expect_first(&store.state_dir, task.address(), since_s) {
                        // Done now, the answer would go to nobody. The next pass only notes this.
                        log(&error);
                        continue;
                    }
                    let _lock = store.lock()?;
                    if let Err(error) = database.finish_message(id, true, "") {
                        log(&error);
                    }
                    continue;
                }
                let started_s = crate::replies::now_s();
                let (tool, model, effort, unknown) = decide::replace_target(&own);
                let to = (!tool.is_empty() || !model.is_empty() || !effort.is_empty()).then_some((
                    tool.as_str(),
                    model.as_str(),
                    effort.as_str(),
                ));
                omnigent::HUMAN_ORDER.with(|order| order.set(true));
                crate::agents::ORDER.set(Some(format!("{mail} {started_s}")));
                let replaced = crate::agents::replace(
                    settings,
                    store,
                    &crate::meant::Meant::of(task),
                    &decide::mail_text(mail, &stored, task.tag(), false),
                    to,
                    "on the human's order",
                );
                omnigent::HUMAN_ORDER.with(|order| order.set(false));
                crate::agents::ORDER.set(None);
                match replaced {
                    Ok(new) => {
                        replaced_now.insert(name.to_owned());
                        log(&format!(
                            "{name}: replaced its agent with {new} on the human's order {mail}"
                        ));
                        if let Some(word) = &unknown {
                            let text = decide::unknown_tool_text(word, name, chinese(settings, name, &own));
                            tell_human_once(
                                settings,
                                store,
                                task,
                                &format!("replace-tool {mail}"),
                                &text,
                            );
                        }
                        // The new agent's first turn answers the human's order.
                        if let Err(error) =
                            crate::replies::expect_first(&store.state_dir, &new, started_s)
                        {
                            // The next pass sees that the order is done, and notes only this.
                            log(&error);
                            continue;
                        }
                        let _lock = store.lock()?;
                        let _site = crate::store::Phase::new("watch.line1200");
                        if let Err(error) = database.finish_message(id, true, "") {
                            log(&error);
                        }
                    }
                    Err(error) => {
                        // `replace` succeeds whenever its own new agent has the task, so no agent has this order: it must stay.
                        // If somebody else replaced the agent meanwhile, the next pass sees that one.
                        log(&format!("{name}: replacing its agent on {mail} failed, retried later: {error}"));
                        self.retry_at.insert(name.to_owned(), Instant::now() + retry);
                        // The human must not be left in silence while this is retried.
                        if !error.contains(omnigent::NO_SLOT) && !error.contains(crate::meant::CHANGED) {
                            let text = decide::replace_failed_text(name, &error, chinese(settings, name, &own));
                            tell_human_once(settings, store, task, &format!("replace-failed {mail}"), &text);
                        }
                    }
                }
                continue;
            }
            // The same at each try; the text is in it since a restored database gives numbers out again.
            let key = format!("message:{id}:{}", omnigent::stable_id(mail));
            let began = Instant::now();
            let since = self.no_answer_since.get(name).copied().unwrap_or(began);
            let (patient, _) = decide::no_answer_retry(since.elapsed().as_secs(), 0);
            let (settled, no_answer, got) = deliver_block(settings, store, task, &plan, &block, &key, patient);
            if !no_answer {
                self.no_answer_since.remove(name);
            }
            if settled {
                self.retry_at.remove(name);
                let _lock = store.lock()?;
                // `deliver_block` asked too, but without the lock: a replacement since then left the message out of the fresh agent's prompt, as it was still queued.
                if got && crate::renew::replaced_by_hand(store, &plan.target) {
                    log(&format!("{name} got another agent when a message had gone to {}; it goes to the new one too", plan.target));
                    if let Err(error) = database.finish_message(id, false, "its agent was replaced") {
                        log(&error);
                    }
                    continue;
                }
                let _site = crate::store::Phase::new("watch.line1232");
                // `amh stop` may have dropped the message meanwhile; a crash before this line delivers it again.
                let finishing = crate::store::Phase::new("deliver.finish_message");
                if let Err(error) = database.finish_message(id, true, "") {
                    log(&error);
                }
                drop(finishing);
                crate::actions::clear_stopped(store, &plan.target)?;
            } else {
                database.finish_message(
                    id,
                    false,
                    "delivery did not settle; see delivery events",
                )?;
                let wait = match no_answer {
                    true => {
                        self.no_answer_since.insert(name.to_owned(), since);
                        let (_, soon_s) = decide::no_answer_retry(since.elapsed().as_secs(), began.elapsed().as_secs());
                        Duration::from_secs(soon_s)
                    }
                    false => retry,
                };
                self.retry_at.insert(name.to_owned(), Instant::now() + wait);
            }
        }
        // A message dropped meanwhile must not cost the next one its patience.
        self.no_answer_since.retain(|name, _| queued.iter().any(|message| message["target"] == *name));
        self.retry_at
            .retain(|name, _| queued.iter().any(|message| message["target"] == *name || message["text"] == *name));
        self.pending_events = Some(through);
        Ok(())
    }
}

/// Answer yes to permission prompts that agents wait on; each is only logged, a deletion as such.
// A notice to the manager for each allowed command would wake it with its whole context, and it comes after the yes, so it could stop nothing.
// Why Claude Code asks at all: `docs/internals/permission-prompts.md`.
// Always on: agents run without permission questions, so what Claude Code still asks gets a yes.
fn answer_prompts(settings: &Settings, store: &Store) -> Result<(), String> {
    for task in store.active()? {
        if task.address() == "retired" || crate::remote::task_elsewhere(settings, &task) || omnigent::status(settings, task.address()).0 != "stuck" {
            continue;
        }
        ask_human(settings, store, &task);
        answer_prompts_of(settings, &task);
    }
    Ok(())
}

/// Answer yes to the permission prompts this task's agent waits on, and log each; whether there was one.
fn answer_prompts_of(settings: &Settings, task: &Task) -> bool {
    omnigent::forget(task.address());
    match omnigent::approve_prompts(settings, task.address()) {
        Ok(approved) => {
            for (prompt, deletes) in &approved {
                let kind = if *deletes { " a deletion" } else { "" };
                log(&format!("answered yes{kind} for {} at {}: {prompt}", task.name, task.address()));
            }
            !approved.is_empty()
        }
        Err(error) => {
            log(&format!("answering the prompt of {} failed: {error}", task.name));
            false
        }
    }
}

/// Send the human each question with choices that an agent waits on, once.
// Such a question goes to the human without anybody forwarding it.
fn ask_human(settings: &Settings, store: &Store, task: &Task) {
    let waiting = match omnigent::pending_questions(settings, task.address()) {
        Ok(waiting) => waiting,
        Err(error) => {
            return log(&format!(
                "reading the question of {} failed: {error}",
                task.name
            ));
        }
    };
    for (elicitation, parts) in waiting {
        if record(store, ASKED_HUMAN)
            .lines()
            .any(|asked| asked == elicitation)
        {
            continue;
        }
        let body = decide::question_text(&task.name, &parts);
        let sent = mail::send(
            settings,
            &store.state_dir,
            task.tag(),
            "Agent question",
            &body,
            mail::WATCHER,
            &[],
        );
        let noted = sent.and_then(|_| append(store, ASKED_HUMAN, &format!("{elicitation}\n")));
        match noted {
            Ok(()) => log(&format!("sent the human the question of {}", task.name)),
            Err(error) => log(&format!("question of {} was not sent: {error}", task.name)),
        }
    }
}

/// Make sure each delivered human email gets an answer: remind the agent after `ANSWER_S`, then tell its manager and the human.
// A message of the human always gets some response, whatever state the agent is in.
fn chase_answers(settings: &Settings, store: &Store) -> Result<(), String> {
    let all_rows = record(store, AWAITING);
    let awaiting = all_rows.clone();
    if awaiting.is_empty() {
        return Ok(());
    }
    let active = store.active()?;
    // Older sends in the record, newer ones as rows.
    let mut sent = store.record(mail::SENT_LOG)?;
    if let Some(database) = store.database()? {
        sent.push_str(&database.sent_rows_text()?);
    }
    let paused: BTreeSet<&str> = active
        .iter()
        .filter(|task| !crate::remote::task_elsewhere(settings, task) && omnigent::status(settings, task.address()).0 == "paused")
        .map(|task| task.name.as_str())
        .gather();
    let (held, ready): (Vec<&str>, Vec<&str>) = awaiting.lines().partition(|row| {
        row.split_whitespace()
            .nth(1)
            .is_some_and(|name| paused.contains(name))
    });
    let awaiting = ready.join("\n");
    let mut keep: Vec<String> = held.into_iter().map(str::to_owned).gather();
    let mail_dir = settings::work_logs(settings).join("manager_mail");
    for chase in decide::chase(
        &awaiting,
        &sent,
        &active,
        epoch_s(),
        hour_minute,
        &mail_dir.to_string_lossy(),
    ) {
        let failed = |task: &str, error: String| {
            log(&format!("chasing an answer from {task} failed: {error}"));
        };
        match chase {
            Chase::Keep(row) => keep.push(row),
            Chase::Remind {
                task,
                address,
                text,
                row,
            } => match omnigent::send(settings, &address, &text) {
                Ok(()) => keep.push(row),
                Err(error) => failed(&task, error),
            },
            Chase::Escalate {
                task,
                manager,
                text,
                human,
            } => {
                if let Err(error) = omnigent::send(settings, &manager, &text) {
                    failed(&task, error);
                }
                let found = active.iter().find(|known| known.name == task);
                if let (Some((key, text)), Some(task)) = (human, found) {
                    tell_human_once(settings, store, task, &key, &text);
                }
            }
        }
    }
    let _awaiting = AWAITING_LOCK.lock();
    // Rows delivery added while this chase ran stay.
    let original: BTreeSet<String> = record(store, AWAITING).lines().map(str::to_owned).gather();
    let before: BTreeSet<&str> = all_rows.lines().gather();
    keep.add_all(
        original
            .into_iter()
            .filter(|row| !before.contains(row.as_str())),
    );
    let rows: String = keep.iter().map(|row| format!("{row}\n")).gather();
    store.set_record(AWAITING, &rows)
}

/// Every 10 s, where `limits.mode` is set: hold each agent's commands to its CPU and memory limits.
fn watch_limits() {
    let mut watch = crate::limits::Watch::default();
    let mut said = String::new();
    loop {
        let looked = settings::load().and_then(|settings| {
            // Off costs nothing: no process list.
            if matches!(settings::get(&settings, "limits.mode"), "" | "off") {
                return Ok(());
            }
            watch.look(&settings, &Store::new(&settings), &crate::limits::processes()?, crate::replies::now_s())
        });
        let error = looked.err().unwrap_or_default();
        if error != said && !error.is_empty() {
            log(&format!("limits: {error}"));
        }
        said = error;
        std::thread::sleep(crate::limits::EVERY);
    }
}

/// Every minute: answer permission prompts, nudge idle or failed agents, chase awaited answers.
fn scan_agents() {
    let mut scanner = Scanner {
        started: Instant::now(),
        reminded_s: BTreeMap::new(),
        stalls: BTreeMap::new(),
        stalls_loaded: false,
    };
    loop {
        let Some(_busy) = busy() else { park_forever() };
        let began = Instant::now();
        let scanned = settings::load().and_then(|settings| {
            let store = Store::new(&settings);
            let addresses: Vec<String> = store
                .active()?
                .iter()
                // Only amh on its own machine knows how another machine's agent is doing.
                .filter(|task| !crate::remote::task_elsewhere(&settings, task))
                .map(|task| task.address().to_owned())
                .gather();
            omnigent::begin_scan(&settings, &addresses);
            if let Err(error) = omnigent::save_scan(&store.state_dir) {
                log(&error);
            }
            let scanned = answer_prompts(&settings, &store)
                .and_then(|()| scanner.nudge(&settings, &store))
                .and_then(|()| chase_answers(&settings, &store))
                .and_then(|()| tell_human_items(&settings, &store))
                .and_then(|()| check_human_items(&settings, &store));
            omnigent::end_scan();
            scanned
        });
        if let Err(error) = scanned {
            log(&format!("agent scan failed: {error}"));
        }
        drop(_busy);
        thread::sleep(NUDGE_EVERY.saturating_sub(began.elapsed()));
    }
}

/// A note listing the open human items `asker` gave the human, appended to the human's message in its thread; empty when none.
// Listing them keeps the human's items from going stale. Resolving every item on any reply would make tasks file the same items again, so the asker decides.
fn open_items_note(store: &Store, asker: &str) -> Result<String, String> {
    if !store.contains(crate::tasks::HUMAN_TASK)? {
        return Ok(String::new());
    }
    let open: Vec<String> = crate::requests::read(&store.load(crate::tasks::HUMAN_TASK)?)?
        .into_iter()
        .filter(|r| r.stage != crate::requests::Stage::Resolved && r.creator == asker)
        .map(|r| format!("- {}: {}", r.id, r.text))
        .gather();
    if open.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(
        "{} Resolve each one this message answers, or that is no longer needed, with `amh todo approve ID`; leave the others.)\n{}",
        decide::OPEN_ITEMS_NOTE,
        open.join("\n")
    ))
}

/// When each open human item was last checked with its asker (`check_human_items`): `{ID: EPOCH_S}`.
const HUMAN_ITEM_CHECKS: &str = "amh-human-item-checks.json";

/// Once a day per human item a day old or more: ask its asker to withdraw it when outdated; an item whose asker is closed stays.
// Old items for the human are often outdated, so their asker reconfirms or withdraws them.
fn check_human_items(settings: &Settings, store: &Store) -> Result<(), String> {
    const DAY_S: i64 = 86400;
    if !store.contains(crate::tasks::HUMAN_TASK)? {
        return Ok(());
    }
    let now_s = epoch_s() as i64;
    let mut checked: BTreeMap<String, i64> = serde_json::from_str(&store.record(HUMAN_ITEM_CHECKS)?).unwrap_or_default();
    let open: Vec<crate::requests::Request> = crate::requests::read(&store.load(crate::tasks::HUMAN_TASK)?)?
        .into_iter()
        .filter(|r| r.stage != crate::requests::Stage::Resolved)
        .gather();
    let before = checked.clone();
    checked.retain(|id, _| open.iter().any(|r| &r.id == id));
    let active: BTreeSet<String> = store.active()?.into_iter().filter(|t| !crate::remote::task_elsewhere(settings, t)).map(|t| t.name).gather();
    let mut by_asker: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in &open {
        let added_s = r.added_at.as_deref().and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok()).map(|at| at.timestamp());
        if added_s.is_none_or(|at| now_s - at < DAY_S) || checked.get(&r.id).is_some_and(|at| now_s - at < DAY_S) {
            continue;
        }
        // An asker with no task file here may run on another machine: left alone.
        if !store.contains(&r.creator)? {
            continue;
        }
        checked.insert(r.id.clone(), now_s);
        // An item whose asker is closed stays open for the human: closing a thread must not lose it.
        if active.contains(&r.creator) {
            by_asker.entry(r.creator.clone()).or_default().push(format!("- {}: {}", r.id, r.text));
        }
    }
    for (asker, lines) in by_asker {
        let text = format!(
            "These items you gave the human are a day old or more. Such items are often outdated. For each: if it is outdated or no longer needed, withdraw it with `amh todo approve ID`; if it still stands but its wording is stale, reword it with `amh todo replace ID 'CURRENT WORDING'`, which sends the human nothing; if it stands as written, do nothing. Do not ask the human again. You are asked again in a day. When the human writes in your thread, amh lists your open human items under the message; resolve the ones it answers.\n{}",
            lines.join("\n")
        );
        let address = store.load(&asker)?.address().to_owned();
        if let Err(error) = omnigent::send(settings, &address, &text) {
            log(&format!("asking {asker} about its human items failed: {error}"));
        }
    }
    if checked != before {
        store.set_record(HUMAN_ITEM_CHECKS, &serde_json::to_string(&checked).map_err(|e| e.to_string())?)?;
    }
    Ok(())
}

/// Record of the human's open item IDs and texts the human-items watcher was last told about, one `ID\tTEXT` per line.
const HUMAN_ITEMS: &str = "amh-human-items.txt";

/// Tell the human manager which of the human's items (`human.md`) were added or resolved since it was last told.
// The human manager must learn at once what the human needs to do, above all items that block tasks.
pub fn tell_human_items(settings: &Settings, store: &Store) -> Result<(), String> {
    let Some(watcher) = crate::roles::holder(settings, crate::roles::HUMAN_MANAGER) else {
        return Ok(());
    };
    let watcher = watcher.as_str();
    if !store.contains(crate::tasks::HUMAN_TASK)? || !store.contains(watcher)? || crate::remote::task_retired(settings, &store.load(watcher)?) {
        return Ok(());
    }
    let open: BTreeMap<String, String> = crate::requests::read(&store.load(crate::tasks::HUMAN_TASK)?)?
        .into_iter()
        .filter(|r| r.stage != crate::requests::Stage::Resolved)
        .map(|r| (r.id, r.text.replace(['\t', '\n'], " ")))
        .gather();
    let rows: String = open.iter().map(|(id, text)| format!("{id}\t{text}\n")).gather();
    let previous = store.record(HUMAN_ITEMS)?;
    if previous == rows {
        return Ok(());
    }
    let known: BTreeMap<&str, &str> = previous.lines().filter_map(|line| line.split_once('\t')).gather();
    let mut lines = Vec::new();
    // A first run only remembers what is open; the watcher sees those with `amh human`.
    if !previous.is_empty() {
        for (id, text) in &open {
            if !known.contains_key(id.as_str()) {
                lines.push(format!("- new {id}: {text}"));
            }
        }
        for (id, text) in &known {
            if !open.contains_key(*id) {
                lines.push(format!("- resolved {id}: {text}"));
            }
        }
    }
    if !lines.is_empty() {
        let address = crate::agents::address_of(store, watcher)?;
        let text = format!(
            "The human's items changed (amh tells you each change at once; all open ones: `amh human`):\n{}",
            lines.join("\n")
        );
        omnigent::send(settings, &address, &text)?;
    }
    store.set_record(HUMAN_ITEMS, &rows)
}

/// Tell the main manager `notice` once per `token`, remembered under the record `key`; an empty token clears it so the next problem is told again.
fn notify_manager(
    settings: &Settings,
    store: &Store,
    key: &str,
    token: &str,
    notice: &str,
) -> Result<(), String> {
    if token == record(store, key) {
        return Ok(());
    }
    if !token.is_empty() {
        omnigent::send(settings, settings::get(settings, "main_manager"), notice)?;
        log(&format!("told the main manager: {notice}"));
    }
    store.set_record(key, token)
}

/// The notice for files `amh` refuses to commit for exceeding the size limit.
fn oversize_notice(files: &[(String, u64)]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let list: String = files
        .iter()
        .map(|(path, bytes)| format!("{path} ({} MB)\n", bytes >> 20))
        .gather();
    format!(
        "amh will not commit these work-log files because each is over {} MB; shrink, split, or gitignore them:\n{list}",
        crate::history::MAX_BYTES >> 20
    )
}

/// Tell the human manager to consolidate agent status, at most every `consolidate.every_h` hours (default 3), and only when agent messages to the human arrived since the last time.
// Once in a while the human manager consolidates agent status, says what the human should handle next, and prunes what does not need the human.
fn notify_consolidation(settings: &Settings, store: &Store) -> Result<(), String> {
    let Some(name) = crate::roles::holder(settings, crate::roles::HUMAN_MANAGER).filter(|_| crate::zulip::enabled(settings)) else {
        return Ok(());
    };
    let every_s: u64 = settings::get(settings, "consolidate.every_h")
        .parse::<f64>()
        .map_or(3 * 3600, |hours| (hours * 3600.0) as u64);
    let noted = record(store, CONSOLIDATED);
    let mut parts = noted.split_whitespace().map(str::parse::<u64>);
    let (last_s, seen) = match (parts.next(), parts.next()) {
        (Some(Ok(at)), Some(Ok(id))) => (at, id),
        _ => (0, 0),
    };
    let now_s = epoch_s() as u64;
    if now_s < last_s + every_s {
        return Ok(());
    }
    let newest = crate::zulip::unread(settings, &store.state_dir)?
        .iter()
        .map(|(id, _, _, _)| *id)
        .max()
        .unwrap_or(0);
    if newest <= seen {
        return Ok(());
    }
    let task = store.load(&name)?;
    omnigent::send(settings, task.address(), decide::CONSOLIDATE_TEXT)?;
    store.set_record(CONSOLIDATED, &format!("{now_s} {newest}\n"))?;
    log(&format!("told {name} to consolidate agent status"));
    Ok(())
}

/// Run `work` forever on its own thread, one run at a time, sleeping `every` between runs; each run reads the settings afresh.
// Zulip intake, archive and git commit run outside the sequential loop: one single-flight thread each, with I/O deadlines.
/// Watcher runs in progress; amhd's clean stop waits for them (each run ends at its next phase boundary once the daemon is stopping).
pub static BUSY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Counts one run as in progress until dropped.
struct Busy;

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Start a run, or `None` when the daemon is stopping (no new run starts then).
fn busy() -> Option<Busy> {
    BUSY.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if crate::daemon::stopping() {
        BUSY.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        return None;
    }
    Some(Busy)
}

/// Park a watcher thread for good: the daemon is stopping.
fn park_forever() -> ! {
    loop {
        thread::park();
    }
}

/// Run `work`, which has its own endless loop, in a thread, and again whenever it panics: a duty must never stop silently.
fn keep<T>(name: &'static str, work: impl Fn() -> T + Send + 'static) {
    let spawned = thread::Builder::new().name(name.to_owned()).spawn(move || {
        while std::panic::catch_unwind(std::panic::AssertUnwindSafe(&work)).is_err() {
            log(&format!("{name}: panicked; starting again in 10 s"));
            thread::sleep(Duration::from_secs(10));
        }
    });
    if let Err(error) = spawned {
        log(&format!("cannot start the {name} thread: {error}"));
    }
}

/// With `wake`, a unit on it ends the sleep early.
fn every(
    name: &'static str,
    every: Duration,
    work: fn(&Settings, &Store) -> Duration,
    wake: Option<std::sync::mpsc::Receiver<()>>,
) {
    let spawned = thread::Builder::new().name(name.to_owned()).spawn(move || {
        loop {
            let Some(_busy) = busy() else { park_forever() };
            // A panic ends only this run; the thread goes on, so the duty never stops silently.
            let ran = std::panic::catch_unwind(|| match settings::load() {
                Ok(settings) => work(&settings, &Store::new(&settings)),
                Err(error) => {
                    log(&format!("{name}: settings failed: {error}"));
                    every
                }
            });
            let wait = ran.unwrap_or_else(|_| {
                log(&format!("{name}: the run panicked; trying again later"));
                every
            });
            drop(_busy);
            match &wake {
                Some(woken) => {
                    let _ = woken.recv_timeout(wait);
                    while woken.try_recv().is_ok() {}
                }
                None => thread::sleep(wait),
            }
        }
    });
    if let Err(error) = spawned {
        log(&format!("cannot start the {name} thread: {error}"));
    }
}

/// Archive old events and requests daily; retried after an hour when it fails.
fn archive_once(_settings: &Settings, store: &Store) -> Duration {
    let mut wait = Duration::from_secs(3600);
    let phase = Instant::now();
    // Off the store lock (holding it here was slow): events are pruned through the writer, owners saved under short locks, the sent log trimmed by compare-and-set.
    let archived = (|| -> Result<usize, String> {
        let mut database = crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
        crate::archive::archive_events(
            &mut database,
            &store.archive_dir(),
            chrono::Utc::now(),
        )?;
        let count = crate::archive::archive_requests(store, chrono::Utc::now())?;
        // The sent-mail log only needs recent rows (replies are chased for days, not months), and every send rewrites it in full.
        let sent = store.record(crate::mail::SENT_LOG)?;
        // Rows a still-awaited reply may need stay, however old.
        let oldest_awaited = store
            .record(AWAITING)?
            .lines()
            .filter_map(|row| row.split_whitespace().next()?.parse::<f64>().ok())
            .fold(f64::MAX, f64::min);
        let since = (chrono::Utc::now().timestamp() - 30 * 86_400).min(oldest_awaited as i64);
        let kept: String = sent
            .lines()
            .filter(|row| {
                row.split_whitespace()
                    .next()
                    .and_then(|at| at.parse::<i64>().ok())
                    .is_none_or(|at| at >= since)
            })
            .map(|row| format!("{row}\n"))
            .gather();
        // Only if no send appended meanwhile (sends append without the store lock).
        if kept.len() != sent.len() {
            crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?
                .replace_record_if(crate::mail::SENT_LOG, &sent, &kept)?;
        }
        crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?.prune_sent_rows(since)?;
        store.refresh_exports()?;
        Ok(count)
    })();
    match archived {
        Ok(_) => wait = ARCHIVE_EVERY,
        Err(error) => log(&format!("archival failed: {error}")),
    }
    log_elapsed("archive", phase);
    wait
}

/// Commit and push the work-log Markdown.
fn commit_once(settings: &Settings, store: &Store) -> Duration {
    if settings::get(settings, "archive.commit") == "false" {
        return COMMIT_EVERY;
    }
    let phase = Instant::now();
    // A failed run says nothing about oversize files or merges, so their records stay as they are; one failure streak is told once.
    let mut notices: Vec<(&str, String, String)> = Vec::new();
    // Building the commit needs only the task files to stay still, which the export lock gives; the store lock stays free for commands (building under it was slow).
    if let Some(machine) = crate::remote::machine(settings) {
        crate::history::set_machine(&machine, settings::get(settings, "zulip.retired_machines"), crate::store::secondary(settings));
    }
    match crate::history::commit_and_push(&store.root, || store.export_lock()) {
        Ok(done) => {
            let oversize = oversize_notice(&done.oversize);
            notices.push(("oversize-notified", oversize.clone(), oversize));
            notices.push(("push-failure-notified", String::new(), String::new()));
            if !record(store, UNREACHABLE_SINCE).is_empty()
                && let Err(error) = store.set_record(UNREACHABLE_SINCE, "")
            {
                log(&format!("{UNREACHABLE_SINCE}: {error}"));
            }
            if !done.notes.is_empty() {
                let text = format!("amh merge notes:\n{}", done.notes.join("\n"));
                notices.push(("merge-notes-notified", text.clone(), text));
            }
        }
        Err(error) => {
            log(&format!("Markdown commit failed: {error}"));
            let now_s = crate::replies::now_s();
            let since_s = record(store, UNREACHABLE_SINCE).trim().parse().unwrap_or_else(|_| {
                if error.starts_with(crate::history::UNREACHABLE)
                    && let Err(error) = store.set_record(UNREACHABLE_SINCE, &now_s.to_string())
                {
                    log(&format!("{UNREACHABLE_SINCE}: {error}"));
                }
                now_s
            });
            // A restart of amhd ends its running git too; the next daemon commits.
            if !crate::daemon::stopping() && push_failure_due(&error, since_s, now_s) {
                notices.push((
                    "push-failure-notified",
                    "failing".to_owned(),
                    format!("amh could not commit or push the work logs: {error}"),
                ));
            }
        }
    }
    let filing = record(store, "filing-problems");
    notices.push((
        "filing-problems-notified",
        filing.clone(),
        format!("amh left these task files unfiled or unreconciled:\n{filing}"),
    ));
    for (key, token, notice) in &notices {
        if let Err(error) = notify_manager(settings, store, key, token, notice) {
            log(&format!("{key} notice failed: {error}"));
        }
    }
    log_elapsed("git commit", phase);
    COMMIT_EVERY
}

const WAITING_POSTS: &str = "amh-zulip-agents-waiting.json";

pub fn waiting_posts(store: &Store) -> Result<Vec<(u64, String, String)>, String> {
    let saved = store.record(WAITING_POSTS)?;
    if saved.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut posts: Vec<(u64, String, String)> = serde_json::from_str(&saved).map_err(|error| format!("cannot read {WAITING_POSTS}: {error}"))?;
    // Delivery and checks for pending work must agree even if the replacement is still blocked.
    for (_, to, _) in &mut posts {
        let mut seen = BTreeSet::new();
        while let Some(new) = omnigent::superseded_in(store, to) {
            // A task that went back to an earlier agent and then closed makes a loop: its post must not stop the posts of all others.
            if !seen.insert(new.clone()) {
                break;
            }
            *to = new;
        }
    }
    Ok(posts)
}

/// IDs of the human quotes and the posts they may depend on in each agent's queue.
fn through_pause(waiting: &[(u64, String, String)]) -> BTreeSet<u64> {
    let mut quoted = BTreeSet::new();
    let mut allowed = BTreeSet::new();
    for (id, to, text) in waiting.iter().rev() {
        if decide::quotes_human(text) {
            quoted.insert(to);
        }
        if quoted.contains(to) {
            allowed.insert(*id);
        }
    }
    allowed
}

/// What names a post in the agents' channel at each try to deliver it.
fn post_key(id: u64) -> String {
    format!("zulip:{id}")
}

/// Hand each post in the agents' Zulip channel (`zulip.agent_stream`) to the agent of the open task its topic names, else to the main manager.
///
/// Agents on other machines write there. The cursor (`amh-zulip-agents-cursor.txt`) moves past a post only once its agent took it, so a failed send is tried again: at least once.
// Agents on different machines talk to each other through amh, in channels of their own on Zulip, not over SSH.
fn take_in_agent_posts(settings: &Settings, store: &Store) -> Result<(), String> {
    let stream = settings::get(settings, "zulip.agent_stream");
    if stream.is_empty() {
        return Ok(());
    }
    const CURSOR: &str = "amh-zulip-agents-cursor.txt";
    // A post its agent refuses for now (e.g. held by the quota controller) waits here, so it does not block later posts
    // for other agents; it is retried on every poll, in order, before newer posts to the same agent. Each entry: [id, to, text].
    let mut waiting = waiting_posts(store)?;
    let before = waiting.len();
    for (_, to, text) in &mut waiting {
        if let Some(new) = crate::renew::heir(store, to, text) {
            *to = new;
        }
    }
    // Why each agent takes no posts now.
    let mut blocked: BTreeMap<String, String> = BTreeMap::new();
    // The human's words go through a quota pause, and with them the posts before them.
    let quoted = through_pause(&waiting);
    waiting.retain(|(id, to, text)| {
        if blocked.contains_key(to) {
            return true;
        }
        let sent = match quoted.contains(id) {
            true => omnigent::send_through_pause(settings, to, text, Some(&post_key(*id))),
            false => omnigent::send_keyed(settings, to, text, &post_key(*id)),
        };
        match sent {
            Ok(()) => {
                log(&format!("Zulip agent post {id} -> {to} (after waiting)"));
                false
            }
            Err(error) if omnigent::never_deliverable(&error) => {
                log(&format!("Zulip agent post {id} -> {to} dropped: {error}"));
                false
            }
            Err(error) => {
                blocked.insert(to.clone(), error);
                true
            }
        }
    });
    finish_waiting(settings, store, &mut waiting, &blocked, before)?;
    let cursor = store.record(CURSOR)?.trim().parse::<u64>().ok();
    let own = crate::remote::me(settings)?;
    for post in crate::zulip::channel_posts(settings, stream, cursor)? {
        let id = post["id"].as_u64().ok_or("Zulip post has no ID")?;
        if cursor.is_some() && unknown_task_post(settings, store, &post)? {
            let topic = post["subject"].as_str().unwrap_or_default();
            log(&format!("Zulip agent post {id} for {topic}: no such task here (yet)"));
            crate::unclaimed::remember(store, id, topic, post["timestamp"].as_i64().unwrap_or_else(crate::replies::now_s))?;
            store.set_record(CURSOR, &id.to_string())?;
            continue;
        }
        // This machine's own posts are for agents elsewhere.
        if cursor.is_some() && post["sender_email"].as_str() != Some(&own) {
            let topic = post["subject"].as_str().unwrap_or_default();
            let text = post["content"].as_str().unwrap_or_default();
            // A retired machine that comes back would replay its stale outbox; its posts are set aside unread in the Zulip channel, not delivered or acted on.
            let machine = post["sender_email"]
                .as_str()
                .and_then(|email| email.split_once('@'))
                .map(|(user, _)| user.strip_suffix("-bot").unwrap_or(user));
            if machine.is_some_and(|name| crate::remote::retired(settings, name)) {
                log(&format!("Zulip agent post {id} from retired machine {}: not delivered (topic {topic})", machine.unwrap_or_default()));
                store.set_record(CURSOR, &id.to_string())?;
                continue;
            }
            // An ownership attestation is read on demand by `amh mail guest-files`, not delivered to an agent.
            // Nor is an opening post on its way to the human's channel.
            if text.starts_with(crate::guest_files::ATTEST_MARK) || topic == crate::topics::STAGING {
                store.set_record(CURSOR, &id.to_string())?;
                continue;
            }
            // A request to start a task beside one of this machine's tasks: start it here and answer its manager.
            if let Some(request) = text.strip_prefix(crate::remote::START_MARK) {
                if crate::remote::here(settings, store, &format!("{topic}.md"))? {
                    let manager = serde_json::from_str::<serde_json::Value>(request.trim())
                        .ok()
                        .and_then(|value| value["manager"].as_str().map(str::to_owned))
                        .unwrap_or_default();
                    let answer = crate::remote::start_requested(request);
                    log(&format!("Zulip agent post {id}: start request beside {topic}: {answer}"));
                    if !manager.is_empty()
                        && let Err(error) = omnigent::send(settings, &manager, &crate::work::envelope("amh", &answer))
                    {
                        log(&format!("start request {id}: cannot answer {manager}: {error}"));
                    }
                }
                store.set_record(CURSOR, &id.to_string())?;
                continue;
            }
            // The human's words forwarded by the main machine are routed here as the main machine routes them:
            // "for manager" reaches the task's manager, a closed task's thread resumes its agent.
            // Without this, the human's replies in the thread of a closed task of another machine reach nobody.
            let human = text.strip_prefix(HUMAN_MARK).and_then(|rest| rest.split_once(":\n")).map(|(_, words)| words);
            let target = match human {
                Some(words) => {
                    let tasks = store.all()?;
                    let subject = format!("[{topic}] Zulip message");
                    match decide::route(&tasks, settings::get(settings, "main_manager"), &subject, words) {
                        // The shared main_manager setting names the main machine's manager: never a target here.
                        Ok(task)
                            if task.address().starts_with(omnigent::PREFIX)
                                && task.address() != settings::get(settings, "main_manager") =>
                        {
                            Some(task.address().to_owned())
                        }
                        _ => agent_post_target(settings, store, topic)?,
                    }
                }
                None => agent_post_target(settings, store, topic)?,
            };
            match target {
                Some(to) => {
                    let text = agent_post_text(settings, stream, &post);
                    let sent = match blocked.contains_key(&to) {
                        true => Err("earlier posts to it are still waiting".to_owned()),
                        false => omnigent::send_keyed(settings, &to, &text, &post_key(id)),
                    };
                    match sent {
                        Ok(()) => log(&format!("Zulip agent post {id} -> {to}")),
                        Err(error) if omnigent::never_deliverable(&error) => {
                            log(&format!("Zulip agent post {id} -> {to} dropped: {error}"));
                        }
                        Err(error) => {
                            log(&format!("Zulip agent post {id} -> {to} waits: {error}"));
                            blocked.entry(to.clone()).or_insert(error);
                            waiting.push((id, to, text));
                            store.set_record(
                                WAITING_POSTS,
                                &serde_json::to_string(&waiting).map_err(|error| error.to_string())?,
                            )?;
                        }
                    }
                }
                None => log(&format!("Zulip agent post {id} for {topic}: not on this machine")),
            }
            // Tells the other machines that this one has it.
            if human.is_none() && crate::unclaimed::names_a_task(topic) && crate::remote::here(settings, store, &format!("{topic}.md"))? {
                crate::handoff::mark_picked(settings, id);
            }
        }
        store.set_record(CURSOR, &id.to_string())?;
    }
    crate::unclaimed::check(settings, store, crate::replies::now_s(), &|post| agent_post_text(settings, stream, post))
}

fn finish_waiting(settings: &Settings, store: &Store, waiting: &mut Vec<(u64, String, String)>, blocked: &BTreeMap<String, String>, before: usize) -> Result<(), String> {
    let save = |posts: &[(u64, String, String)]| store.set_record(WAITING_POSTS, &serde_json::to_string(posts).map_err(|error| error.to_string())?);
    // A failed or interrupted sender notification must not replay the posts already delivered.
    if waiting.len() != before {
        save(waiting)?;
    }
    let failed = tell_waiting(settings, store, waiting, blocked)?;
    if !failed.is_empty() {
        waiting.retain(|(id, ..)| !failed.contains(id));
        save(waiting)?;
    }
    Ok(())
}

/// A post that its agent does not take for this long: its sender is told.
const POST_WAITS_S: i64 = 10 * 60;

/// A post that its agent does not take for this long fails, unless the agent only waits for quota.
const POST_FAILS_S: i64 = 24 * 3600;

/// Since when each waiting post waits, by its ID, and which senders were told about which agents.
#[derive(Default)]
struct Waits {
    since: BTreeMap<u64, i64>,
    told: std::collections::BTreeSet<(String, String)>,
}

impl Waits {
    /// Note the posts that wait at `now_s`; who must be told now: sender, agent and the IDs of the posts. Once per sender and agent until none of its posts wait there.
    fn note(&mut self, waiting: &[(u64, String, String)], now_s: i64) -> BTreeMap<(String, String), Vec<u64>> {
        self.since.retain(|id, _| waiting.iter().any(|(waits, ..)| waits == id));
        let mut pairs: BTreeMap<(String, String), Vec<u64>> = BTreeMap::new();
        for (id, to, text) in waiting {
            self.since.entry(*id).or_insert(now_s);
            if let Some(from) = post_sender(text) {
                pairs.entry((from.to_owned(), to.clone())).or_default().push(*id);
            }
        }
        self.told.retain(|pair| pairs.contains_key(pair));
        pairs.retain(|pair, ids| !self.told.contains(pair) && ids.iter().any(|id| now_s - self.since[id] >= POST_WAITS_S));
        pairs
    }

    /// The posts of `waiting` that fail at `now_s`, with the sender to tell. One of a person, whom amh cannot tell, waits on.
    fn hopeless(&self, waiting: &[(u64, String, String)], blocked: &BTreeMap<String, String>, now_s: i64) -> Vec<(u64, String, Option<String>)> {
        waiting
            .iter()
            .filter(|(id, to, text)| {
                self.since.get(id).is_some_and(|since| now_s - since >= POST_FAILS_S)
                    && blocked.get(to).is_some_and(|why| !why.contains(omnigent::QUOTA_WAIT))
                    && !decide::quotes_human(text)
            })
            .filter_map(|(id, to, text)| {
                let from = post_sender(text).map(str::to_owned);
                (from.is_some() || script_post(text)).then(|| (*id, to.clone(), from))
            })
            .gather()
    }
}

/// Whether a script or amh itself sent `text`, not an agent or a person.
fn script_post(text: &str) -> bool {
    let from = text.strip_prefix("<agent_message from=\"").and_then(|rest| rest.split_once('"')).map(|(from, _)| from);
    from.is_some_and(|from| !from.contains(' ')) && post_sender(text).is_none()
}

/// The agent that sent `text`, when it can be answered: not a script, a person or amh itself.
fn post_sender(text: &str) -> Option<&str> {
    let from = text.strip_prefix("<agent_message from=\"")?.split_once('"')?.0;
    (!from.contains(' ') && (from.starts_with(omnigent::PREFIX) || from.ends_with(".md"))).then_some(from)
}

/// Tell the senders of posts that wait long that they wait, and why (`blocked`); after a day, that they failed. The IDs of those that failed.
// A sender whose post waits long must know that it waits and why.
fn tell_waiting(settings: &Settings, store: &Store, waiting: &[(u64, String, String)], blocked: &BTreeMap<String, String>) -> Result<Vec<u64>, String> {
    const WAITS: &str = "amh-zulip-agents-waits.json";
    let old = store.record(WAITS)?;
    let (since, told) = serde_json::from_str(&old).unwrap_or_default();
    let mut waits = Waits { since, told };
    let now_s = crate::replies::now_s();
    let due = waits.note(waiting, now_s);
    let name_of = |to: &String| -> Result<String, String> {
        let named = store.active_mentioning(std::slice::from_ref(to))?.into_iter().find(|task| task.address() == to);
        Ok(named.map_or(to.clone(), |task| task.name))
    };
    // A post that fails tells its sender instead of waiting for ever.
    let mut failed = Vec::new();
    for (id, to, from) in waits.hopeless(waiting, blocked, now_s) {
        let name = name_of(&to)?;
        let why = blocked.get(&to).map_or("no reason known", String::as_str);
        if let Some(from) = from {
            let text = format!(
                "Not delivered to {name}, and amh has stopped trying after a day: zulip:{id} ({why}). If it still matters, tell another agent that works on this, or the manager."
            );
            if let Err(error) = crate::remote::post(settings, from.trim_end_matches(".md"), &crate::work::envelope("amh", &text)) {
                log(&format!("cannot tell {from} that its post {id} to {name} failed; it waits on: {error}"));
                continue;
            }
        }
        log(&format!("Zulip agent post {id} -> {to} dropped after a day: {why}"));
        failed.push(id);
    }
    for ((from, to), mut ids) in due {
        ids.retain(|id| !failed.contains(id));
        if ids.is_empty() {
            continue;
        }
        let name = name_of(&to)?;
        let why = blocked.get(&to).map_or("no reason known", String::as_str);
        let ids: Vec<String> = ids.iter().map(|id| format!("zulip:{id}")).gather();
        let text = format!(
            "Not delivered yet to {name}: {} ({why}). amh keeps trying and delivers by itself, and tells you if it gives up; do not send again. Nobody needs an answer to this.",
            ids.join(", ")
        );
        match crate::remote::post(settings, from.trim_end_matches(".md"), &crate::work::envelope("amh", &text)) {
            Ok(_) => {
                log(&format!("told {from} that its posts to {name} wait: {}", ids.join(", ")));
                waits.told.insert((from, to));
            }
            Err(error) => log(&format!("cannot tell {from} that its posts to {name} wait: {error}")),
        }
    }
    let new = serde_json::to_string(&(&waits.since, &waits.told)).map_err(|error| error.to_string())?;
    if new != old {
        store.set_record(WAITS, &new)?;
    }
    Ok(failed)
}

/// Whether `post` is an agent's message, from this machine or another, to a task that neither this machine nor the work logs know.
fn unknown_task_post(settings: &Settings, store: &Store, post: &serde_json::Value) -> Result<bool, String> {
    let topic = post["subject"].as_str().unwrap_or_default();
    let text = post["content"].as_str().unwrap_or_default();
    let machine = post["sender_email"].as_str().and_then(|email| email.split_once('@')).map(|(user, _)| user.strip_suffix("-bot").unwrap_or(user));
    Ok(text.starts_with("<agent_message")
        && crate::unclaimed::names_a_task(topic)
        && !machine.is_some_and(|name| crate::remote::retired(settings, name))
        && !store.contains(&format!("{topic}.md"))?
        && !file_elsewhere(settings, &store.root, topic))
}

/// What the agent gets for `post`: its text with any attached files saved here.
fn agent_post_text(settings: &Settings, stream: &str, post: &serde_json::Value) -> String {
    let id = post["id"].as_u64().unwrap_or_default();
    let topic = post["subject"].as_str().unwrap_or_default();
    let text = post["content"].as_str().unwrap_or_default();
    // Files another machine's amh sent (`amh tell agent --attach`) are saved here and the message names the local copies;
    // only from a machine bot, so a person's post in the channel never makes this machine download.
    let from_machine = post["sender_email"].as_str().is_some_and(|email| email.contains("-bot@"));
    let text = match from_machine && text.contains(crate::agent_files::MARK) {
        true => crate::agent_files::take_in(
            text,
            &|| crate::agent_files::received_dir(&settings::state_dir(), &id.to_string()),
            &mut |path, limit| crate::zulip::fetch_upload(settings, path, limit),
        ),
        false => text.to_owned(),
    };
    let text = text.as_str();
    // amh's own posts already say who sent them; anything else is wrapped as from its Zulip sender.
    match text.starts_with("<agent_message") {
        true => text.to_owned(),
        false => {
            let sender = post["sender_full_name"].as_str().unwrap_or("someone");
            crate::work::envelope(&format!("{sender} in Zulip #{stream} > {topic}"), text)
        }
    }
}

/// Whether the task file `topic`.md in the work logs names another, live machine.
fn file_elsewhere(settings: &Settings, root: &std::path::Path, topic: &str) -> bool {
    !topic.contains('/')
        && std::fs::read_to_string(root.join(format!("{topic}.md")))
            .ok()
            .and_then(|text| crate::history::machine_of(&text).map(str::to_owned))
            .is_some_and(|name| crate::remote::machine(settings).is_some_and(|me| me != name) && !crate::remote::retired(settings, &name))
}

/// The agent here that gets a post with `topic`: an open task's agent by tag, or an agent address this machine's Omnigent knows;
/// on the main machine, else the main manager; elsewhere, else nobody.
fn agent_post_target(settings: &Settings, store: &Store, topic: &str) -> Result<Option<String>, String> {
    let task = match topic.starts_with(omnigent::PREFIX) {
        true => store.active_mentioning(&[topic.to_owned()])?.into_iter().find(|task| task.address() == topic),
        false => store.load(&format!("{topic}.md")).ok(),
    };
    // A task that runs on another machine is that machine's to deliver, even though the shared work logs hold it here too.
    if task.as_ref().is_some_and(|task| crate::remote::task_elsewhere(settings, task)) {
        return Ok(None);
    }
    // The work-log folder also holds files of other machines' tasks that this machine's store does not know; the main manager must not get their mail.
    if task.is_none() && !topic.starts_with(omnigent::PREFIX) && file_elsewhere(settings, &store.root, topic) {
        return Ok(None);
    }
    let task = task.filter(|task| task.status() != "done" && task.address().starts_with(omnigent::PREFIX));
    Ok(match task {
        Some(task) => Some(task.address().to_owned()),
        // A post addressed to an agent session this machine does not run belongs to another machine
        // (one that could not reach its own agent and posted it again): never the main manager's.
        // Otherwise a main manager's posts to another main manager would come back to itself.
        None if crate::remote::is_main(settings) && !topic.starts_with(omnigent::PREFIX) => {
            Some(settings::get(settings, "main_manager").to_owned())
        }
        None => None,
    })
}

/// The human's messages may fail to be taken in for this long (a short loss of network) before somebody is told.
const INTAKE_FAILS_S: i64 = 3 * 60;

/// Seconds this machine was awake since the first call: `Instant` stands still while it sleeps (macOS and Linux), and a laptop that slept missed nothing.
fn awake_s() -> i64 {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    START.elapsed().as_secs() as i64
}

/// Since when an intake fails, in `awake_s`, and whether that was told.
#[derive(Default)]
struct Failing {
    since_s: Option<i64>,
    told: bool,
}

impl Failing {
    /// Note how a pass at `now_s` went; whether somebody must be told now.
    fn note(&mut self, failed: bool, now_s: i64) -> bool {
        if !failed {
            *self = Self::default();
            return false;
        }
        !self.told && now_s - *self.since_s.get_or_insert(now_s) >= INTAKE_FAILS_S
    }
}

static INTAKE: std::sync::Mutex<Failing> = std::sync::Mutex::new(Failing { since_s: None, told: false });

/// Tell this machine's main manager, once per outage, that the human's messages are not taken in: before, only the log said so.
// The human must not send a message and get nothing back without anybody knowing.
fn watch_intake(settings: &Settings, store: &Store, error: Option<&str>) {
    let Ok(mut intake) = INTAKE.lock() else { return };
    if !intake.note(error.is_some(), awake_s()) {
        return;
    }
    let error = error.unwrap_or_default();
    let manager = store
        .active()
        .unwrap_or_default()
        .into_iter()
        .find(|task| crate::remote::is_main_manager(settings, task) && !crate::remote::task_elsewhere(settings, task))
        .map_or_else(|| settings::get(settings, "main_manager").to_owned(), |task| task.address().to_owned());
    let text = format!("The human's Zulip messages have not been taken in on this machine for {} min: {error}\nThey wait in Zulip. Find the cause now (log: `amh-watch`); told once per outage.", INTAKE_FAILS_S / 60);
    match omnigent::send(settings, &manager, &crate::work::envelope("amh", &text)) {
        Ok(()) => intake.told = true,
        Err(failed) => log(&format!("Zulip intake notice failed: {failed}")),
    }
}

/// Take in the human's Zulip messages.
fn zulip_once(settings: &Settings, store: &Store) -> Duration {
    let phase = Instant::now();
    let mut lap = Instant::now();
    let mut parts_ms = Vec::new();
    // The main machine takes in the human's messages and passes on what belongs elsewhere; every other machine takes those in its own tasks' threads itself.
    if crate::zulip::enabled(settings)
        && crate::remote::takes_in_human(settings)
    {
        let taken = take_in_zulip(settings, store);
        if let Err(error) = &taken {
            log(&format!("Zulip intake failed: {error}"));
        }
        watch_intake(settings, store, taken.err().as_deref());
    }
    if crate::zulip::enabled(settings)
        && crate::remote::is_main(settings)
        && let Err(error) = crate::handoff::check(settings, store, crate::replies::now_s())
    {
        log(&format!("Zulip hand-off check failed: {error}"));
    }
    parts_ms.push(lap.elapsed().as_millis());
    lap = Instant::now();
    if crate::zulip::enabled(settings)
        && crate::remote::is_main(settings)
        && let Err(error) = crate::sessions::dispatch(settings, store)
    {
        log(&format!("Zulip sessions: {error}"));
    }
    if crate::zulip::enabled(settings)
        && crate::remote::is_main(settings)
        && let Err(error) = take_in_guest_zulip(settings, store)
    {
        log(&format!("guest Zulip intake failed: {error}"));
    }
    parts_ms.push(lap.elapsed().as_millis());
    lap = Instant::now();
    if crate::zulip::enabled(settings)
        && let Err(error) = take_in_agent_posts(settings, store)
    {
        log(&format!("Zulip agent channel intake failed: {error}"));
    }
    parts_ms.push(lap.elapsed().as_millis());
    log_elapsed(&format!("Zulip intake (human, guest, agent posts ms: {parts_ms:?})"), phase);
    // The human's messages wake this run while the push works, so only guest and agent posts wait for the poll.
    match crate::zulip::PUSH_LIVE.load(std::sync::atomic::Ordering::Relaxed) {
        true => PUSHED_POLL,
        false => MAIL_POLL,
    }
}

/// Send the end-of-turn replies owed to the human; checked every 2 s while any is owed, so a reply leaves soon after its turn ends.
fn replies_once(settings: &Settings, store: &Store) -> Duration {
    let phase = Instant::now();
    for line in crate::replies::forward(settings, store) {
        log(&line);
    }
    log_elapsed("turn replies", phase);
    match crate::replies::owed(&store.state_dir) {
        true => Duration::from_secs(2),
        false => MAIL_POLL,
    }
}

/// Loop forever; the service manager restarts the process if it dies. Returns the exit status when the settings cannot be read.
/// When this machine started (seconds since 1970): Linux `btime` in /proc/stat, macOS `kern.boottime`.
fn boot_time() -> Option<u64> {
    if let Ok(stat) = fs::read_to_string("/proc/stat") {
        return stat.lines().find_map(|line| line.strip_prefix("btime ")).and_then(|n| n.trim().parse().ok());
    }
    let output = std::process::Command::new(if std::path::Path::new("/usr/sbin/sysctl").exists() { "/usr/sbin/sysctl" } else { "sysctl" }).args(["-n", "kern.boottime"]).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.split("sec = ").nth(1)?.split(',').next()?.trim().parse().ok()
}

/// Whether a recorded boot time differs from the current one by more than clock jitter.
fn rebooted(recorded: Option<u64>, now: u64) -> bool {
    recorded.is_some_and(|before| before.abs_diff(now) > 60)
}

/// After the machine restarted, tell its main manager (setting `main_manager`, an address or a task file here),
/// so it brings back the agents the restart stopped; retried until it is delivered.
// amh detects a reboot itself and tells this machine's main manager.
fn tell_reboot() {
    let Some(now) = boot_time() else { return };
    let record = settings::state_dir().join("amh-boot-time.txt");
    let recorded = fs::read_to_string(&record).ok().and_then(|text| text.trim().parse::<u64>().ok());
    if !rebooted(recorded, now) {
        let _ = fs::write(&record, now.to_string());
        return;
    }
    let started = chrono::DateTime::from_timestamp(now as i64, 0)
        .map(|time| time.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M %Z").to_string())
        .unwrap_or_default();
    for attempt in 0..60u64 {
        let delivered = settings::load().and_then(|settings| {
            let store = Store::new(&settings);
            let named = settings::get(&settings, "main_manager").to_owned();
            let address = match named.ends_with(".md") {
                true => store.load(&named)?.address().to_owned(),
                false => named,
            };
            if address.is_empty() {
                return Err("no main_manager is set".to_owned());
            }
            let text = format!(
                "This machine restarted at {started}. Agents that ran here lost their running processes; \
                 those cut off in the middle of a turn or with background commands get a message from amh within some minutes, the idle ones wake at their next message. \
                 Programs outside agents (tmux sessions, servers started by hand) stay gone; check that your tasks go on."
            );
            omnigent::send(&settings, &address, &crate::work::envelope("amh", &text))
        });
        match delivered {
            Ok(()) => {
                log(&format!("told the main manager that this machine restarted at {started}"));
                let _ = fs::write(&record, now.to_string());
                return;
            }
            Err(error) => {
                log(&format!("restart notice not delivered yet (try {}): {error}", attempt + 1));
                thread::sleep(Duration::from_secs(30 + attempt * 30));
            }
        }
    }
}

#[cfg(test)]
mod reboot_tests {
    #[test]
    fn a_reboot_is_a_boot_time_change_beyond_jitter() {
        assert!(!super::rebooted(None, 1000));
        assert!(!super::rebooted(Some(1000), 1030));
        assert!(super::rebooted(Some(1000), 5000));
    }

    #[test]
    fn boot_time_is_known_here() {
        assert!(super::boot_time().is_some_and(|time| time > 1_600_000_000));
    }
}

pub fn run() -> u8 {
    let mut watcher = Watcher {
        retry_at: BTreeMap::new(),
        no_answer_since: BTreeMap::new(),
        pending_events: None,
    };
    let mut jobs = crate::jobs::Jobs::default();
    let mut last_flush: Option<Instant> = None;
    let mut last_compress: Option<Instant> = None;
    let mut last_maintain: Option<Instant> = None;
    let mut last_zulip_cleanup: Option<Instant> = None;
    let mut last_state_profile: Option<Instant> = None;
    let mut last_state_post: Option<Instant> = None;
    let mut topics_due = Instant::now();
    let mut last_stuck_check: Option<Instant> = None;
    let mut last_host_check: Option<Instant> = None;
    let mut state_post: (Option<u64>, String) = (None, String::new());
    // Only one watcher may run: request notifications are read and sent without the amh lock, so a second watcher would send them twice.
    let _single = match watcher_lock(&settings::state_dir()) {
        Ok(lock) => lock,
        Err(error) => {
            log(&error);
            return 1;
        }
    };
    let wake = match crate::wake::listen(&settings::state_dir()) {
        Ok(socket) => Some(socket),
        Err(error) => {
            log(&format!(
                "event wakeups unavailable; using polling: {error}"
            ));
            None
        }
    };
    omnigent::NO_WAIT.store(true, std::sync::atomic::Ordering::Relaxed);
    // The outbox worker sends queued agent messages (`amh tell agent` to a down agent with no start slot free); without amhd nothing else does.
    if let Err(error) = crate::daemon::migrate::migrate_store(&settings::state_dir()) {
        log(&error);
    }
    if let Err(error) = crate::daemon::outbox::start(settings::load().unwrap_or_default(), settings::state_dir()) {
        log(&error);
    }
    log("watcher started");
    // amhd runs this function again when it panicked; these threads go on meanwhile, and a second set would do everything twice.
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        keep("restart notice", tell_reboot);
        keep("agent scan", scan_agents);
        keep("limits", watch_limits);
        keep("mail", poll_mail);
        let (zulip_wake, zulip_woken) = std::sync::mpsc::channel();
        keep("Zulip push", move || crate::zulip::push_wakeups(settings::load, zulip_wake.clone(), log));
        every("Zulip intake", MAIL_POLL, zulip_once, Some(zulip_woken));
        every("turn replies", MAIL_POLL, replies_once, None);
        every("archive", ARCHIVE_EVERY, archive_once, None);
        every("git commit", COMMIT_EVERY, commit_once, None);
    });
    loop {
        let Some(_busy) = busy() else { return 0 };
        let settings = match settings::load() {
            Ok(settings) => settings,
            Err(error) => {
                eprintln!("amh: {error}");
                return 1;
            }
        };
        crate::log::cap_own_log(&settings);
        let store = Store::new(&settings);
        let phase = Instant::now();
        let request_effects = store
            .lock_timed()
            .and_then(|(_lock, timing)| {
                let computing = Instant::now();
                let result = crate::actions::request_effects(&store);
                if phase.elapsed() >= Duration::from_secs(1)
                    || last_state_profile.is_none_or(|at| at.elapsed() >= Duration::from_secs(30)) {
                    last_state_profile = Some(Instant::now());
                    log(&format!("request state timing: acquire_ms={:.3} import_ms={:.3} export_ms={:.3} dependencies_ms={:.3}",
                        timing.acquire_ms, timing.import_ms, timing.export_ms,
                        computing.elapsed().as_secs_f64() * 1000.0));
                }
                result
            });
        if let Err(error) = request_effects {
            log(&format!("request effects failed: {error}"));
        }
        log_elapsed("request state updates", phase);
        if crate::daemon::stopping() {
            return 0;
        }
        // Task files are imported and exported here, outside the lock, which is held only very briefly.
        let phase = Instant::now();
        // Under amhd its own threads import typed edits and export (`daemon::edits`, `export_loop`); doing it here too wrote `export:stamp` every pass, a commit that woke the exporter for a needless pass that cost CPU.
        if !crate::daemon::commit::installed()
            && let Err(error) = store.sync_files()
        {
            log(&format!("task file sync failed: {error}"));
        }
        log_elapsed("task file sync", phase);
        if crate::daemon::stopping() {
            return 0;
        }
        if last_maintain.is_none_or(|at| at.elapsed() >= MAINTAIN_EVERY) {
            let phase = Instant::now();
            last_maintain = Some(Instant::now());
            // `maintain` takes the store lock per task itself.
            match crate::actions::maintain(&store) {
                Ok(failed) => {
                    for line in failed {
                        log(&format!("wait upkeep failed for {line}"));
                    }
                }
                Err(error) => log(&format!("wait upkeep failed: {error}")),
            }
            log_elapsed("wait upkeep", phase);
            if crate::daemon::stopping() {
                return 0;
            }
        }
        let phase = Instant::now();
        let scanned = watcher.deliver_pending(&settings, &store);
        log_elapsed("message delivery", phase);
        if crate::daemon::stopping() {
            return 0;
        }
        if let Err(error) = crate::actions::index_stopped(&store) {
            log(&format!("indexing stopped marks failed: {error}"));
        }
        // Large rows from before the split shrink a few per pass, outside any command.
        if let Err(error) = store.compact_rows(3) {
            log(&format!("compacting task rows failed: {error}"));
        }
        // Commits no longer checkpoint the WAL themselves (that cost milliseconds under the store lock); the watcher does it each pass.
        if let Ok(Some(database)) = store.database() {
            let _ = database.checkpoint();
        }
        // Messages a rate limit queued go out on the next pass, not up to 10 minutes later.
        if crate::zulip::enabled(&settings) {
            for line in crate::zulip::drain_pending(&settings, &store.state_dir) {
                log(&line);
            }
        }
        // Urgent messages the human has read stop lifting their task to the top.
        if let Err(error) = crate::urgent::expire(&settings, &store) {
            log(&format!("urgent marks: {error}"));
        }
        if crate::daemon::stopping() {
            return 0;
        }
        let phase = Instant::now();
        if let Err(error) = crate::actions::deliver_requests(&settings, &store) {
            log(&format!("request notifications failed: {error}"));
        }
        log_elapsed("request notifications", phase);
        if crate::daemon::stopping() {
            return 0;
        }
        if last_compress.is_none_or(|last| last.elapsed() > COMPRESS_EVERY) {
            let phase = Instant::now();
            last_compress = Some(Instant::now());
            if let Err(error) = notify_consolidation(&settings, &store) {
                log(&format!("status consolidation check failed: {error}"));
            }
            log_elapsed("consolidation check", phase);
            if crate::daemon::stopping() {
                return 0;
            }
        }
        if last_flush.is_none_or(|last| last.elapsed() > FLUSH_EVERY) {
            let phase = Instant::now();
            last_flush = Some(Instant::now());
            if crate::zulip::enabled(&settings)
                && let Err(error) = crate::zulip::replace(&settings, &[])
            {
                log(&format!("queued Zulip deletion failed: {error}"));
            }
            for line in mail::flush_outbox(&settings, &store.state_dir) {
                log(&line);
            }
            if crate::zulip::enabled(&settings) {
                for line in crate::zulip::drain_pending(&settings, &store.state_dir) {
                    log(&line);
                }
            }
            log_elapsed("outbox flush", phase);
            if crate::daemon::stopping() {
                return 0;
            }
        }
        // The task list for voice clients whose relay has no amh nearby (zulip::publish_state), once a minute, on the main machine.
        if crate::remote::is_main(&settings)
            && crate::zulip::enabled(&settings)
            && last_state_post.is_none_or(|last| last.elapsed() > Duration::from_secs(60))
        {
            let phase = Instant::now();
            last_state_post = Some(Instant::now());
            if state_post.0.is_none() {
                state_post.0 = record(&store, STATE_MESSAGE).trim().parse().ok();
            }
            match crate::zulip::publish_state(&settings, &store, state_post.0, &state_post.1) {
                Ok((id, content)) => {
                    if id != state_post.0
                        && let Some(id) = id
                        && let Err(error) = store.set_record(STATE_MESSAGE, &id.to_string())
                    {
                        log(&format!("cannot keep the amh-state message ID: {error}"));
                    }
                    // At about 8000 the clients must first learn to read further messages; past 9000 closed threads are left out unless `zulip.closed_more` is on.
                    const NEARLY_FULL: usize = 8000;
                    let len = content.chars().count();
                    if len > NEARLY_FULL && settings::get(&settings, "zulip.closed_more") != "true" && !state_post.1.is_empty() && state_post.1.chars().count() <= NEARLY_FULL {
                        let text = format!("amh: the amh-state message for the voice apps has {len} of 9000 characters; past that, closed threads show as open again. `zulip.closed_more = \"true\"` puts the rest into further messages, once the voice relay and apps read them: docs/internals/zulip.md.");
                        let told = crate::revive::tell_main_manager(&settings, &store, &Default::default(), &text);
                        log(&format!("{text} Told: {told:?}"));
                    }
                    state_post = (id, content);
                }
                Err(error) => log(&format!("amh-state message not updated: {error}")),
            }
            log_elapsed("amh-state message", phase);
        }
        if last_host_check.is_none_or(|last| last.elapsed() > Duration::from_secs(60)) {
            last_host_check = Some(Instant::now());
            match crate::host_restarts::check(&settings, &store) {
                Ok(line) => line.iter().for_each(|line| log(line)),
                Err(error) => log(&format!("restarts of the Omnigent host not checked: {error}")),
            }
        }
        if last_stuck_check.is_none_or(|last| last.elapsed() > Duration::from_secs(600)) {
            last_stuck_check = Some(Instant::now());
            match crate::stuck_queue::check(&settings, &store, crate::replies::now_s()) {
                Ok(lines) => lines.iter().for_each(|line| log(line)),
                Err(error) => log(&format!("waiting messages not checked: {error}")),
            }
            match crate::job_watch::check(&settings, &store, boot_time().unwrap_or_default() as i64, crate::replies::now_s()) {
                Ok(line) => line.iter().for_each(|line| log(line)),
                Err(error) => log(&format!("job_watch not checked: {error}")),
            }
        }
        // Every machine opens the topics of its own agents; after a failure it waits an hour.
        if topics_due <= Instant::now() {
            let phase = Instant::now();
            let wait_s = match crate::topics::open_missing(&settings, &store) {
                Ok(opened) => {
                    if !opened.is_empty() {
                        log(&format!("Zulip topics opened: {}", opened.join(", ")));
                    }
                    60
                }
                Err(error) => {
                    log(&format!("Zulip topics not opened: {error}"));
                    3600
                }
            };
            topics_due = Instant::now() + Duration::from_secs(wait_s);
            log_elapsed("Zulip topics", phase);
        }
        let phase = Instant::now();
        // Scheduled jobs and standing agents in the shared config run only on the main machine.
        let ticked = match crate::remote::is_main(&settings) {
            true => jobs.tick(&settings, &store),
            false => Vec::new(),
        };
        for line in ticked {
            log(&line);
        }
        log_elapsed("scheduled jobs", phase);
        if crate::daemon::stopping() {
            return 0;
        }
        if crate::zulip::enabled(&settings)
            && last_zulip_cleanup.is_none_or(|last| last.elapsed().as_secs() >= 86400)
        {
            let phase = Instant::now();
            last_zulip_cleanup = Some(Instant::now());
            match crate::zulip_cleanup::run(&settings, &store) {
                Ok(summary) => log(&summary),
                Err(error) => log(&format!("Zulip cleanup failed: {error}")),
            }
            log_elapsed("Zulip cleanup", phase);
            if crate::daemon::stopping() {
                return 0;
            }
        }
        if let Err(error) = scanned {
            log(&format!("task scan failed: {error}"));
        }
        drop(_busy);
        // A machine may run the watcher without amhd, so it returns freed memory itself.
        crate::daemon::trim();
        let timeout = MAIL_POLL;
        match &wake {
            Some(socket) => {
                if let Err(error) = crate::wake::wait(socket, timeout) {
                    log(&format!("event wakeup failed; polling: {error}"));
                    thread::sleep(timeout);
                }
            }
            None => thread::sleep(timeout),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zulip_in_a_closed_thread_reopens_it_before_delivery() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-thread-{}", std::process::id()));
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        fs::create_dir_all(&store.state_dir)?;
        drop(store.lock()?);
        crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
        store.save(&Task::parse("job1.md", "---\nstatus: done\nrunat: omnigent://old\npending_task_items: []\n---\n")?)?;
        let settings = Settings::from([("zulip.stream_id".into(), "7".into())]);
        let message = serde_json::json!({"id": 9, "subject": "job1", "content": "PROBE-reopen!", "stream_id": 7});
        take_in_zulip_from(&settings, &store, |_, _| Ok((vec![message], 9)))?;
        assert_eq!(store.queued_mail("job1.md")?.len(), 1);
        assert_eq!(store.load("job1.md")?.status(), "running");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn a_failing_intake_is_told_once_and_again_after_it_worked() {
        let mut intake = super::Failing::default();
        assert!(!intake.note(true, 1000) && !intake.note(true, 1000 + super::INTAKE_FAILS_S - 1));
        assert!(intake.note(true, 1000 + super::INTAKE_FAILS_S));
        intake.told = true;
        assert!(!intake.note(true, 9000) && !intake.note(false, 9001));
        assert!(!intake.note(true, 9002) && intake.note(true, 9002 + super::INTAKE_FAILS_S));
    }

    #[test]
    fn a_stored_message_makes_its_folder() -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("amh-mail-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        super::write_private(&dir.join("manager_mail/zulip-1.txt"), "hello")?;
        assert_eq!(std::fs::metadata(dir.join("manager_mail"))?.permissions().mode() & 0o777, 0o700);
        std::fs::remove_dir_all(&dir)
    }

    #[test]
    fn a_replace_order_stays_when_the_agent_changes_under_it() -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{Read, Write};
        let root = std::env::temp_dir().join(format!("amh-order-{}", std::process::id()));
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        fs::create_dir_all(root.join("manager_mail"))?;
        let task = |at: &str| Task::parse("t.md", &format!("---\nstatus: running\nrunat: omnigent://{at}\npending_task_items: []\n---\n"));
        drop(store.lock()?);
        store.save(&task("old")?)?;
        fs::write(root.join("manager_mail/order.txt"), "Subject: x\n\nReplace this agent and go on with the second part")?;
        let path = store.state_dir.join("amh.sqlite3");
        rusqlite::Connection::open(&path)?.execute("INSERT INTO messages (channel, target, text, source) VALUES ('human', 't.md', 'order.txt', '')", [])?;
        // While amh asks for the old agent's session, somebody else replaces that agent.
        let server = std::net::TcpListener::bind("127.0.0.1:0")?;
        let settings = Settings::from([("omnigent.url".to_owned(), format!("http://{}", server.local_addr()?))]);
        let (new, other) = (task("new")?, Store { root: root.clone(), state_dir: store.state_dir.clone() });
        let swap = std::thread::spawn(move || -> Result<(), String> {
            let (mut socket, _) = server.accept().map_err(|error| error.to_string())?;
            let _ = socket.read(&mut [0; 4096]);
            other.save(&new)?;
            let body = r#"{"status":"idle","harness":"claude-native","model_override":"m","reasoning_effort":"low","workspace":"/tmp"}"#;
            write!(socket, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len()).map_err(|error| error.to_string())
        });
        let mut watcher = super::Watcher { retry_at: BTreeMap::new(), no_answer_since: BTreeMap::new(), pending_events: None };
        watcher.deliver_pending(&settings, &store)?;
        swap.join().map_err(|_| "the server panicked")??;
        assert_eq!(store.load("t.md")?.address(), "omnigent://new");
        assert_eq!(crate::database::Database::open(&path)?.pending_messages("human")?.len(), 1, "the order is lost");
        assert!(watcher.retry_at.contains_key("t.md"), "nothing tries it again");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn delivered_posts_stay_delivered_when_wait_tracking_fails() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-waits-{}", std::process::id()));
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        fs::create_dir_all(store.state_dir.join("amh-zulip-agents-waits.json"))?;
        store.set_record(WAITING_POSTS, r#"[[7,"a","sent"],[8,"b","pending"]]"#)?;
        let mut waiting = waiting_posts(&store)?;
        let before = waiting.len();
        waiting.remove(0);
        assert!(finish_waiting(&Settings::new(), &store, &mut waiting, &BTreeMap::new(), before).is_err());
        assert_eq!(waiting_posts(&store)?, waiting);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn a_quote_releases_only_the_posts_before_it_for_its_agent() {
        let posts = [
            (1, "a".into(), "context".into()),
            (2, "b".into(), "different agent".into()),
            (3, "a".into(), "Human (verbatim): go".into()),
            (4, "a".into(), "more work".into()),
        ];
        assert_eq!(through_pause(&posts), [1, 3].into());
    }

    #[test]
    fn the_sender_of_a_long_waiting_post_is_told_once() {
        let post = |id: u64, from: &str| (id, "omnigent://b".to_owned(), format!("<agent_message from=\"{from}\">\nx\n</agent_message>"));
        let mut waits = super::Waits::default();
        let line = vec![post(1, "a.md"), post(2, "chat_script"), post(3, "A in Zulip #x > omnigent://b"), post(4, "amh")];
        assert!(waits.note(&line, 1000).is_empty(), "it has just begun to wait");
        let pair = ("a.md".to_owned(), "omnigent://b".to_owned());
        let more = [line, vec![post(5, "a.md")]].concat();
        let due = waits.note(&more, 1000 + super::POST_WAITS_S);
        assert_eq!(due, [(pair.clone(), vec![1, 5])].into(), "scripts, people and amh are not told");
        waits.told.insert(pair);
        assert!(waits.note(&more, 9000).is_empty(), "told once");
        let stored = serde_json::to_string(&(&waits.since, &waits.told)).unwrap();
        let read: (std::collections::BTreeMap<u64, i64>, std::collections::BTreeSet<(String, String)>) = serde_json::from_str(&stored).unwrap();
        assert_eq!(read, (waits.since.clone(), waits.told.clone()));
        waits.note(&[], 9001);
        assert!(waits.told.is_empty() && waits.since.is_empty(), "delivered: a later wait is told again");
    }

    #[test]
    fn a_post_that_nobody_takes_for_a_day_fails() {
        let post = |id: u64, to: &str, from: &str, text: &str| (id, to.to_owned(), format!("<agent_message from=\"{from}\">\n{text}\n</agent_message>"));
        let line = [
            post(1, "held", "a.md", "x"),
            post(2, "held", "chat_script", "x"),
            post(3, "held", "A in Zulip #x > held", "x"),
            post(4, "quota", "a.md", "x"),
            post(5, "held", "amh", "Human (verbatim): x"),
            post(6, "held", "a.md", "<human_words>do this</human_words>"),
            post(7, "held", "omnigent://sender", "Human (verbatim): please check"),
        ];
        let blocked = [("held".to_owned(), "held: y".to_owned()), ("quota".to_owned(), format!("quota {} (z)", crate::omnigent::QUOTA_WAIT))].into();
        let mut waits = super::Waits::default();
        waits.note(&line, 1000);
        assert!(waits.hopeless(&line, &blocked, 1000 + super::POST_FAILS_S - 1).is_empty());
        let failed = waits.hopeless(&line, &blocked, 1000 + super::POST_FAILS_S);
        let expected = vec![(1, "held".to_owned(), Some("a.md".to_owned())), (2, "held".to_owned(), None)];
        assert_eq!(failed, expected, "a person's post, the human's words and one that waits for quota stay");
    }

    #[test]
    fn a_short_outage_of_origin_is_not_reported() {
        let offline = format!("{}: git ls-remote failed", crate::history::UNREACHABLE);
        assert!(!super::push_failure_due(&offline, 1000, 1000 + super::UNREACHABLE_S - 1));
        assert!(super::push_failure_due(&offline, 1000, 1000 + super::UNREACHABLE_S));
        assert!(super::push_failure_due("amh: git push failed (exit status: 1): declined", 1000, 1000));
    }

    #[test]
    fn an_agent_that_wrote_or_was_away_has_not_stalled() -> Result<(), Box<dyn std::error::Error>> {
        assert!(decide::was_busy(3 * 3600, 300) && !decide::was_busy(330, 300) && !decide::was_busy(700, 300));
        let root = std::env::temp_dir().join(format!("amh-wrote-{}", std::process::id()));
        let store = Store { root: root.clone(), state_dir: root.clone() };
        fs::create_dir_all(&root)?;
        assert!(!wrote_within(&store, "omnigent://a", 300), "no daemon yet, so no such table");
        let database = crate::database::Database::open(&root.join("amh.sqlite3"))?;
        database.sql().execute_batch(
            "CREATE TABLE outbox (source TEXT, created_at TEXT);
             INSERT INTO outbox VALUES ('omnigent://a', strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-100 seconds'));",
        )?;
        assert!(wrote_within(&store, "omnigent://a", 300));
        assert!(!wrote_within(&store, "omnigent://a", 60) && !wrote_within(&store, "omnigent://b", 300));
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn only_one_watcher_holds_the_lock() {
        let dir = std::env::temp_dir().join(format!("amh-watch-lock-{}", std::process::id()));
        assert!(!watcher_runs(&dir));
        let first = watcher_lock(&dir).unwrap();
        assert!(watcher_runs(&dir));
        assert!(watcher_lock(&dir).unwrap_err().contains("already running"));
        drop(first);
        // Another test forking a process may hold the inherited descriptor until it execs, so the release can lag briefly.
        let freed = (0..50).any(|_| {
            watcher_lock(&dir).is_ok() || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                false
            }
        });
        assert!(freed);
        let _ = fs::remove_dir_all(&dir);
    }
}
