//! SQLite records with recoverable markdown exports, under the one lock every writer takes.

use crate::shared::{GatherExt as _, AddAll as _, SortShared as _};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

use crate::tasks::Task;
use crate::{database::Database, log, omnigent, requests, settings, taskfile};

/// The work-log root with the lock every writer of it takes.
pub struct Store {
    pub root: PathBuf,
    pub state_dir: PathBuf,
}

/// A wait for the lock at least this long is logged with the holder's name.
const LONG_LOCK_WAIT_S: u64 = 5;

fn now_ns() -> i128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i128)
}

/// Microseconds spent per export phase since the last `export_phases` call.
static EXPORT_PHASES: std::sync::Mutex<Vec<(&'static str, u128)>> = std::sync::Mutex::new(Vec::new());

fn export_phase(name: &'static str, began: std::time::Instant) {
    let us = began.elapsed().as_micros();
    if let Ok(mut all) = EXPORT_PHASES.lock() {
        match all.iter_mut().find(|(n, _)| *n == name) {
            Some(entry) => entry.1 += us,
            None => all.push((name, us)),
        }
    }
}

/// The export phase times since the last call, in ms, and resets them.
pub fn export_phases() -> String {
    let Ok(mut all) = EXPORT_PHASES.lock() else { return String::new() };
    let out = all.iter().map(|(n, us)| format!("{n} {} ms", us / 1000)).gather::<Vec<_>>().join(", ");
    all.clear();
    out
}

/// The stamp the next lock compares against: now, less 2 s for clock and mtime coarseness.
fn since_next() -> i128 {
    now_ns() - 2_000_000_000
}

/// The start of the last complete full export, if recorded.
fn stamp(database: &Database) -> Result<Option<i128>, String> {
    Ok(database
        .record("export:stamp")?
        .and_then(|t| t.parse().ok()))
}

/// For a routine pass, the event ID after which changed tasks are exported; `None` checks every task (full passes, and before the first routine export).
fn hot_after(database: &Database, full: bool) -> Result<Option<i64>, String> {
    if full {
        return Ok(None);
    }
    Ok(database
        .record("export:through")?
        .and_then(|id| id.parse().ok()))
}

/// The body lines of `file` that are not in `last`, the text amh last exported there: what someone typed.
fn typed_lines(name: &str, file: &str, last: &str) -> Vec<String> {
    let (Ok(typed), Ok(exported)) = (Task::parse(name, file), Task::parse(name, last)) else {
        return Vec::new();
    };
    let mut known: Vec<&str> = exported.body.lines().gather();
    typed
        .body
        .lines()
        .filter(|line| match known.iter().position(|seen| seen == line) {
            Some(at) => {
                known.remove(at);
                false
            }
            None => true,
        })
        .map(str::to_owned)
        .gather()
}

/// True when `path` exists and was last modified before `since`.
fn untouched_since(path: &std::path::Path, since: Option<i128>) -> bool {
    let Some(since) = since else { return false };
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .is_some_and(|at| (at.as_nanos() as i128) < since)
}

/// Microseconds this process waited for the writer lock and held it, over all its acquisitions.
// Lock wait and hold times are logged, and the lock file's holder is cleared on release.
pub static LOCK_WAIT_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// This thread's lock wait and hold, in microseconds, for the daemon's per-request log.
    static THREAD_LOCK_US: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// This thread's lock wait and hold so far, in microseconds; reading resets them.
pub fn thread_lock_us() -> (u64, u64) {
    THREAD_LOCK_US.replace((0, 0))
}
pub static LOCK_HOLD_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The held writer lock; dropping it clears the holder line and counts the hold time.
/// Whether this process took the writer lock; the CLI then exports changed task files after the command, outside the lock.
pub static LOCKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub struct Held {
    file: File,
    since: std::time::Instant,
    state_dir: std::path::PathBuf,
}

thread_local! {
    /// Where the time of the current store-lock hold went, for holds over 1 ms.
    static PHASES: std::cell::RefCell<Vec<(&'static str, u128)>> = const { std::cell::RefCell::new(Vec::new()) };
}

thread_local! {
    /// Store locks this thread holds now.
    static N_HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Called before every network call: every other command would wait for it if this thread held the store lock.
/// A debug build, so every test, panics then; a release build names the call in `amh-lock-holds.log`.
pub fn outside_lock(what: &'static str) {
    if N_HELD.get() > 0 {
        debug_assert!(false, "{what} under the store lock");
        phase(what, std::time::Instant::now());
    }
}

/// Times its scope as one phase of the current lock hold.
pub struct Phase(&'static str, std::time::Instant);

impl Phase {
    pub fn new(name: &'static str) -> Self {
        Self(name, std::time::Instant::now())
    }
}

impl Drop for Phase {
    fn drop(&mut self) {
        phase(self.0, self.1);
    }
}

/// Count `since..now` toward `name` in the current lock hold's breakdown.
pub fn phase(name: &'static str, since: std::time::Instant) {
    PHASES.with_borrow_mut(|phases| phases.push((name, since.elapsed().as_micros())));
}

/// A store-lock hold over 1 ms: the command and where its time went, in `amh-lock-holds.log`.
// Every long hold is logged with its command and where the time went.
fn log_long_hold(state_dir: &std::path::Path, held_us: u64) {
    let phases = PHASES.with_borrow_mut(std::mem::take);
    if held_us < 1000 {
        return;
    }
    let mut sums: Vec<(&'static str, u128, usize)> = Vec::new();
    for (name, us) in phases {
        match sums.iter_mut().find(|s| s.0 == name) {
            Some(s) => {
                s.1 += us;
                s.2 += 1;
            }
            None => sums.push((name, us, 1)),
        }
    }
    let args: Vec<String> = crate::request::args().into_iter().skip(1).take(6).gather();
    let line = format!(
        "{} held {held_us} us by `{}` on {} :: {}\n",
        chrono::Local::now().format("%F %T"),
        args.join(" ").chars().take(160).gather::<String>(),
        std::thread::current().name().unwrap_or("main"),
        sums.iter()
            .map(|(name, us, n)| format!("{name} {us}us x{n}"))
            .gather::<Vec<_>>()
            .join(", ")
    );
    if let Ok(mut file) = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(state_dir.join("amh-lock-holds.log"))
    {
        let _ = file.write_all(line.as_bytes());
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        N_HELD.set(N_HELD.get().saturating_sub(1));
        let _ = self.file.set_len(0);
        let held_us = self.since.elapsed().as_micros() as u64;
        log_long_hold(&self.state_dir, held_us);
        LOCK_HOLD_US.fetch_add(held_us, std::sync::atomic::Ordering::Relaxed);
        THREAD_LOCK_US.with(|cell| {
            let (wait, hold) = cell.get();
            cell.set((wait, hold + held_us));
        });
    }
}

/// Milliseconds spent acquiring the writer lock and repairing derived state.
pub struct LockTiming {
    pub acquire_ms: f64,
    pub import_ms: f64,
    pub export_ms: f64,
}

/// Set when this machine is not the main machine (`zulip.main_bot` names another bot): the shared work log's human.md is then the main
/// machine's alone. This machine keeps its own human items in its database (`amh human`, waits and reply routing are unchanged) but
/// neither writes that file nor takes lines from it, so a git sync of the main machine's copy is never read as typing here.
// Only the configured main machine writes the shared human.md; others keep their database, pending items and reply routing, and never delete the file.
// A second writer would make every work-log sync conflict.
#[cfg(not(test))]
static SECONDARY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Tests run at once in one process, each on its own thread, so there each thread is a machine of its own.
#[cfg(test)]
thread_local! {
    static TEST_SECONDARY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_HERE: std::cell::RefCell<Option<BTreeMap<String, String>>> = const { std::cell::RefCell::new(None) };
}

fn is_secondary() -> bool {
    #[cfg(test)]
    return TEST_SECONDARY.get();
    #[cfg(not(test))]
    SECONDARY.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_secondary(value: bool) {
    #[cfg(test)]
    TEST_SECONDARY.set(value);
    #[cfg(not(test))]
    SECONDARY.store(value, std::sync::atomic::Ordering::Relaxed);
}

/// Whether this machine knows it is not the main one: `zulip.main_bot` is set and this machine's own bot is another.
/// A machine that cannot read its own bot counts as main, so a passing credential-read failure never stops the main machine's export.
pub fn secondary(values: &BTreeMap<String, String>) -> bool {
    match settings::get(values, "zulip.main_bot") {
        "" => false,
        main => crate::remote::me(values).is_ok_and(|me| !me.is_empty() && me != main),
    }
}

/// This machine's name and the settings that name retired machines, as `Store::new` last read them; `None` until then and without a Zulip bot.
#[cfg(not(test))]
static HERE: std::sync::RwLock<Option<BTreeMap<String, String>>> = std::sync::RwLock::new(None);

/// Remember whose machine this is, for `elsewhere`.
pub fn set_here(values: &BTreeMap<String, String>) {
    if crate::remote::machine(values).is_none() {
        return;
    }
    #[cfg(test)]
    TEST_HERE.set(Some(values.clone()));
    #[cfg(not(test))]
    if let Ok(mut here) = HERE.write() {
        *here = Some(values.clone());
    }
}

/// Whether `test` holds for this machine's settings; false while they are unknown.
fn here_is(test: impl Fn(&BTreeMap<String, String>) -> bool) -> bool {
    #[cfg(test)]
    return TEST_HERE.with_borrow(|here| here.as_ref().is_some_and(test));
    #[cfg(not(test))]
    HERE.read().is_ok_and(|here| here.as_ref().is_some_and(test))
}

/// `remote::task_elsewhere` for code without settings: only amh on that machine reminds, unblocks and notifies the agent of such a task.
// Without this, a new machine with an empty database and a clone of the shared work logs sends false notices for other machines' tasks.
pub fn elsewhere(task: &Task) -> bool {
    here_is(|values| crate::remote::task_elsewhere(values, task))
}

/// Whether a task file's `machine:` value names another live machine.
fn elsewhere_named(machine: &str) -> bool {
    here_is(|values| crate::remote::machine(values).is_some_and(|me| me != machine) && !crate::remote::retired(values, machine))
}

/// The human's items of a secondary machine that starts with an empty database: none, as the shared human.md is the main machine's.
/// Numbers go on after every `human.md#N` this machine's own `tasks` name, so an old wait never meets a new item of the same number.
fn fresh_human(tasks: &[Task]) -> Result<Task, String> {
    let id = format!("{}#", crate::tasks::HUMAN_TASK);
    let next = tasks
        .iter()
        .filter(|task| task.name != crate::tasks::HUMAN_TASK && !elsewhere(task))
        .flat_map(|task| {
            let text = task.render();
            text.match_indices(&id)
                .filter_map(|(at, _)| {
                    let digits: String = text[at + id.len()..].chars().take_while(char::is_ascii_digit).gather();
                    digits.parse::<u64>().ok()
                })
                .gather::<Vec<_>>()
        })
        .max()
        .unwrap_or(0)
        + 1;
    Task::parse(
        crate::tasks::HUMAN_TASK,
        &format!("---\nstatus: long_running\nrunat: retired\nis_manager: false\nrequest_next: {next}\npending_task_items: []\n---\nItems the human owns. Agents add them with `amh todo ask-human` and wait for them; the human resolves them with `amh human --done ID`.\n"),
    )
}

/// Whether an agent at `old` is superseded when its task's agent becomes `new`: both are Omnigent sessions and differ.
pub fn superseded_by(old: &str, new: &str) -> bool {
    old.starts_with(crate::omnigent::PREFIX) && new.starts_with(crate::omnigent::PREFIX) && old != new
}

/// What to add when there is no task `name`: the open tasks `known` that look like it. Pure.
fn like(name: &str, known: &[String]) -> String {
    let tag = name.trim_end_matches(".md");
    let far = tag.chars().count() / 5 + 1;
    let near = known.iter().map(|other| other.trim_end_matches(".md")).filter(|other| {
        crate::settings_check::distance(tag, other) <= far || (tag.len() > 3 && other.contains(tag))
    });
    match near.take(3).gather::<Vec<_>>().join(", ") {
        near if near.is_empty() => "; `amh ls` shows the tasks".to_owned(),
        near => format!("; did you mean {near}? `amh ls` shows the tasks"),
    }
}

/// Whether amh leaves the file of task `name` alone on this machine: TODO.md everywhere, human.md on a secondary machine.
pub fn not_exported(name: &str) -> bool {
    name == "TODO.md" || (name == crate::tasks::HUMAN_TASK && is_secondary())
}

impl Store {
    pub fn new(values: &BTreeMap<String, String>) -> Self {
        // Only ever set: a process runs on one machine, and a later Store made without settings (e.g. in a helper) never clears it.
        if secondary(values) {
            set_secondary(true);
        }
        set_here(values);
        Self {
            root: settings::work_logs(values),
            state_dir: settings::state_dir(),
        }
    }

    /// Serialize every writer of the root through one lock file, held until the returned file is dropped.
    pub fn lock(&self) -> Result<Held, String> {
        self.lock_timed().map(|(lock, _)| lock)
    }

    /// Acquire the same writer lock and report its preparation costs.
    pub fn lock_timed(&self) -> Result<(Held, LockTiming), String> {
        let began = std::time::Instant::now();
        let failed = |error: std::io::Error| {
            format!("amh: cannot lock {}: {error}", self.state_dir.display())
        };
        fs::create_dir_all(&self.state_dir).map_err(failed)?;
        let path = self.state_dir.join("amh.lock");
        let mut lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(failed)?;
        // Schema checks happen on a process's first open; do them before taking the lock, so the lock is held for microseconds.
        if self.state_dir.join("amh.sqlite3").exists() {
            Database::open(&self.state_dir.join("amh.sqlite3"))?;
        }
        if lock.try_lock().is_err() {
            // The lock file names its holder, so a long wait can be traced to the run that caused it.
            let holder = fs::read_to_string(&path).unwrap_or_default();
            let started = std::time::Instant::now();
            lock.lock().map_err(failed)?;
            let waited_s = started.elapsed().as_secs();
            if waited_s >= LONG_LOCK_WAIT_S {
                let line = format!(
                    "{} waited {waited_s} s for the amh lock held by: {}\n",
                    chrono::Local::now().format("%F %T"),
                    holder.trim()
                );
                eprint!("amh: {line}");
                if let Ok(mut waits) = fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(self.state_dir.join("amh-lock-waits.log"))
                {
                    let _ = waits.write_all(line.as_bytes());
                }
            }
        }
        let acquire_ms = began.elapsed().as_secs_f64() * 1000.0;
        LOCK_WAIT_US.fetch_add(
            began.elapsed().as_micros() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        THREAD_LOCK_US.with(|cell| {
            let (wait, hold) = cell.get();
            cell.set((wait + began.elapsed().as_micros() as u64, hold));
        });
        let held_from = std::time::Instant::now();
        PHASES.with_borrow_mut(Vec::clear);
        let importing = std::time::Instant::now();
        let me: Vec<String> = crate::request::args().into_iter().take(4).gather();
        lock.set_len(0).map_err(failed)?;
        lock.write_all(format!("pid {} {}", std::process::id(), me.join(" ")).as_bytes())
            .map_err(failed)?;
        let db_path = self.state_dir.join("amh.sqlite3");
        // Check before open: creating a missing database can reuse the deleted file's inode.
        let existing = inode(&db_path);
        let mut database = Database::open(&db_path)?;
        // Both one-time steps below, once done, stay done: checked once per process, not inside every lock (a first read after other writers costs milliseconds).
        static SET_UP: std::sync::Mutex<Vec<(std::path::PathBuf, u64)>> =
            std::sync::Mutex::new(Vec::new());
        let set_up = existing != 0 && SET_UP
            .lock()
            .is_ok_and(|done| done.contains(&(db_path.clone(), existing)));
        if !set_up && !database.initialized()? {
            self.recover_transfer()?;
            let (mut tasks, months): (Vec<Task>, Vec<String>) = self.markdown_files()?.into_iter().unzip();
            // What the files are now: none is written or moved until its task changes here (`imported:`, read by `export`).
            let mut records = Vec::new();
            for (task, month) in tasks.iter().zip(&months) {
                if !month.is_empty() {
                    records.push((format!("month:{}", task.name), month.clone()));
                }
                if let Some(stamp) = file_stamp(&self.root.join(month).join(&task.name)) {
                    records.push((format!("imported:{}", task.name), stamp));
                }
            }
            if not_exported(crate::tasks::HUMAN_TASK) {
                let human = fresh_human(&tasks)?;
                tasks.retain(|task| task.name != crate::tasks::HUMAN_TASK);
                tasks.push(human);
            }
            for task in &mut tasks {
                // Another machine's queued notices are its own to send.
                if elsewhere(task) {
                    requests::set_notifications(task, Vec::new());
                    continue;
                }
                let mut records = requests::read(task)?;
                let mut changed = false;
                for request in &mut records {
                    if request.stage == requests::Stage::Resolved && request.resolved_at.is_none() {
                        request.resolved_at = Some(chrono::Utc::now().to_rfc3339());
                        changed = true;
                    }
                }
                if changed {
                    requests::write(task, &records);
                }
            }
            let mut snapshots: Vec<_> = tasks
                .iter()
                .map(|task| (task.name.clone(), task.render()))
                .gather();
            match fs::read_to_string(self.root.join("TODO.md")) {
                Ok(text) => snapshots.push(("TODO.md".to_owned(), text)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("amh: cannot import TODO.md: {error}")),
            }
            let mut events = Vec::new();
            events.push(log::event_value(
                "markdown imported",
                "work logs",
                serde_json::json!({"legacy_resolution_dates":"retention starts at migration"}),
            ));
            match fs::read_to_string(self.state_dir.join("amh-events.jsonl")) {
                Ok(text) => {
                    for line in text.lines().filter(|line| !line.trim().is_empty()) {
                        events.push(
                            serde_json::from_str(line)
                                .map_err(|error| format!("amh: invalid legacy event: {error}"))?,
                        );
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("amh: cannot import events: {error}")),
            }
            for task in tasks {
                for notification in requests::notifications(&task)? {
                    if !events.iter().any(|event: &serde_json::Value| {
                        event["kind"] == "message queued"
                            && event["subject"] == task.name
                            && event["data"] == notification
                    }) {
                        events.push(log::event_value("message queued", &task.name, notification));
                    }
                }
            }
            database.import_files(&snapshots, &events, &records)?;
        }
        // Task file rebuild is lazy: the lock only orders writers; the watcher imports typed edits and exports task files (`sync_files`).
        if !set_up && database.record("pending-block-queue-v1")?.is_none() {
            let mut snapshots = Vec::new();
            let mut events = Vec::new();
            for (name, text) in database.tasks()? {
                if name == "TODO.md" {
                    continue;
                }
                if !text.contains(taskfile::MARKER) {
                    continue;
                }
                let task = Task::parse(&name, &text)?;
                if !elsewhere(&task) && !taskfile::pending_blocks(&task.body).is_empty() {
                    let (task, queued) = self.prepare(&task)?;
                    snapshots.push((name, task.render()));
                    events.add_all(queued);
                }
            }
            database.commit(&snapshots, &events)?;
            database.set_record("pending-block-queue-v1", "done")?;
        }
        if !set_up && let Ok(mut done) = SET_UP.lock() {
            done.push((db_path.clone(), inode(&db_path)));
        }
        let import_ms = importing.elapsed().as_secs_f64() * 1000.0;
        let exporting = std::time::Instant::now();
        LOCKED.store(true, std::sync::atomic::Ordering::Relaxed);
        N_HELD.set(N_HELD.get() + 1);
        Ok((
            Held {
                file: lock,
                since: held_from,
                state_dir: self.state_dir.clone(),
            },
            LockTiming {
                acquire_ms,
                import_ms,
                export_ms: exporting.elapsed().as_secs_f64() * 1000.0,
            },
        ))
    }

    /// The daemon's form of `with_typed_lines`: `name` as committed (`text`) plus lines typed into its file since `since`.
    pub fn typed_edit(
        &self,
        database: &Database,
        name: &str,
        text: &str,
        since: Option<i128>,
    ) -> Result<Option<Task>, String> {
        let month = database
            .record(&format!("month:{name}"))?
            .unwrap_or_default();
        if not_exported(name) || untouched_since(&self.root.join(month).join(name), since) {
            return Ok(None);
        }
        self.with_typed_lines(database, &Task::parse(name, text)?, false)
    }

    /// `task` with the body lines someone typed into its exported file appended, or `None` when nothing was typed.
    ///
    /// A typed line is one in the file's body that is not in the text amh last exported there.
    // Rewriting a task's body must not drop typed lines.
    fn with_typed_lines(
        &self,
        database: &Database,
        task: &Task,
        force: bool,
    ) -> Result<Option<Task>, String> {
        let _phase = Phase::new("save.typed_lines");
        let name = &task.name;
        let month = database
            .record(&format!("month:{name}"))?
            .unwrap_or_default();
        // A file untouched since the last export holds no typing; one stat instead of reading it (this runs in every save).
        let path = self.root.join(&month).join(name);
        if !force && untouched_since(&path, stamp(database)?) {
            return Ok(None);
        }
        // Nor does a file still exactly as the exporter left it.
        if !force
            && let Some(now) = file_stamp(&path)
            && database.record(&format!("filestat:{name}"))?.as_deref() == Some(now.as_str())
        {
            return Ok(None);
        }
        if not_exported(name) {
            return Ok(None);
        }
        let Ok(file) = fs::read_to_string(self.root.join(&month).join(name)) else {
            return Ok(None);
        };
        let Some(last) = database.export_text(name)? else {
            return Ok(None);
        };
        if file == last || file == task.render() || name == "TODO.md" {
            return Ok(None);
        }
        let added = typed_lines(name, &file, &last);
        if added.iter().all(|line| line.trim().is_empty()) {
            return Ok(None);
        }
        let mut task = task.clone();
        task.body = format!(
            "{}\n{}\n",
            task.body.trim_end_matches('\n'),
            added.join("\n")
        );
        Ok(Some(task))
    }

    /// Where old events and requests go: the shared work logs hold the main machine's, so a secondary machine keeps its own beside its database.
    pub fn archive_dir(&self) -> PathBuf {
        match is_secondary() {
            true => self.state_dir.join("archive"),
            false => self.root.join("archive"),
        }
    }

    pub fn database(&self) -> Result<Option<Database>, String> {
        let path = self.state_dir.join("amh.sqlite3");
        if !path.exists() {
            return Ok(None);
        }
        let database = Database::open(&path)?;
        // Once initialized, a database stays so: asked once per process, not on every open (several per command).
        // Keyed by inode too: a database deleted and made anew is asked again.
        static INITIALIZED: std::sync::Mutex<Vec<(std::path::PathBuf, u64)>> =
            std::sync::Mutex::new(Vec::new());
        let key = (path.clone(), inode(&path));
        if INITIALIZED.lock().is_ok_and(|known| known.contains(&key)) {
            return Ok(Some(database));
        }
        if !database.initialized()? {
            return Ok(None);
        }
        if let Ok(mut known) = INITIALIZED.lock() {
            known.push(key);
        }
        Ok(Some(database))
    }

    /// The lock under which task files are written (exports); held, task files do not change.
    pub fn export_lock(&self) -> Result<File, String> {
        let exporting = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.state_dir.join("amh-export.lock"))
            .map_err(|error| format!("amh: cannot open the export lock: {error}"))?;
        exporting
            .lock()
            .map_err(|error| format!("amh: cannot take the export lock: {error}"))?;
        Ok(exporting)
    }

    /// Regenerate exports on every lock, repairing an interrupted export from committed state.
    fn export(&self, database: &Database, since: Option<i128>, full: bool) -> Result<(), String> {
        // Exporters run outside the writer lock; this lock lets only one write task files at a time, so an older text never overwrites a newer one.
        let exporting = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.state_dir.join("amh-export.lock"))
            .map_err(|error| format!("amh: cannot open the export lock: {error}"))?;
        exporting
            .lock()
            .map_err(|error| format!("amh: cannot take the export lock: {error}"))?;
        let t = std::time::Instant::now();
        // Task-list moves queued by `place` go into TODO.md here, outside the store lock.
        if let Err(error) = Database::open(&self.state_dir.join("amh.sqlite3"))
            .and_then(|mut database| database.fold_todo(false))
        {
            eprintln!("amh: folding task-list moves failed: {error}");
        }
        export_phase("fold_todo", t);
        let t = std::time::Instant::now();
        let mut git = None;
        let mut untaken_names = Vec::new();
        let through = database.latest_event_id()?;
        // A task the daemon is still importing typed lines into keeps its file until the import finishes.
        let importing = database.open_imports()?;
        let states = database.export_states(true, hot_after(database, full)?)?;
        export_phase("states", t);
        let t = std::time::Instant::now();
        for (name, month, exported) in states {
            // TODO.md is not generated (`amh ls` replaces it): the task list stays in the database only.
            if importing.contains(&name) || not_exported(&name) {
                continue;
            }
            // A task unchanged since the last export, whose file (and any stray root copy of a filed one) is untouched since, needs nothing; full passes (no `since`) still check all.
            let stray = self.root.join(&name);
            if exported
                && untouched_since(&self.root.join(&month).join(&name), since)
                && (month.is_empty() || !stray.exists() || untouched_since(&stray, since))
            {
                continue;
            }
            let imported = database.record(&format!("imported:{name}"))?;
            let as_imported = exported && imported.is_some() && imported == file_stamp(&self.root.join(&month).join(&name));
            if as_imported && !month.is_empty() {
                continue;
            }
            // The row as stored, read before the whole text, so `exportrow:` never vouches for a newer row than was exported.
            let row_before = database.task_stored(&name)?;
            let Some(text) = database.task(&name)? else {
                continue;
            };
            // Only its own machine writes or moves a task's file. In a secondary machine's clone, imported tasks that name no machine are the main machine's.
            let machine = crate::history::machine_of(&text);
            if machine.map_or(imported.is_some() && is_secondary(), elsewhere_named) {
                if !exported {
                    database.set_export_text(&name, &text, row_before.as_deref())?;
                }
                continue;
            }
            // A task that is as it was imported keeps its file as it is: header order, wording and folder. Only a done one in the root is still filed.
            if as_imported && !Task::parse(&name, &text).is_ok_and(|task| task.status() == "done") {
                continue;
            }
            let path = self.settle(database, &name, &text, &mut git)?;
            let recorded = database.export_text(&name)?;
            // A file untouched since the last complete export still holds what that export recorded.
            if recorded.as_deref() == Some(&text) && untouched_since(&path, since) {
                continue;
            }
            let current = fs::read_to_string(&path).ok();
            // A file changed since amh last wrote it may hold typing not taken in yet: leave it for the import of the next pass.
            let untaken = match (&current, &recorded) {
                (Some(now), Some(last)) if now != last && *now != text => {
                    typed_lines(&name, now, last).iter().any(|line| {
                        !line.trim().is_empty() && !text.lines().any(|kept| kept == line)
                    })
                }
                _ => false,
            };
            if untaken {
                untaken_names.push(name.clone());
                continue;
            }
            // Someone may have saved the file since it was read above; then leave it for the import.
            if fs::read_to_string(&path).ok() != current {
                untaken_names.push(name.clone());
                continue;
            }
            if current.as_deref() != Some(&text) {
                taskfile::write(&path, &text)
                    .map_err(|error| format!("amh: cannot export {name}: {error}"))?;
            }
            if recorded.as_deref() != Some(&text) {
                database.set_export_text(&name, &text, row_before.as_deref())?;
            }
            // The file as amh left it (mtime and size): a save that finds it so knows nothing was typed without reading it.
            // Recorded only if the file still holds what was exported, read after the stamp: typing that landed meanwhile is never vouched for.
            let key = format!("filestat:{name}");
            match file_stamp(&path) {
                Some(stamp) if fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) => {
                    if database.record(&key)?.as_deref() != Some(stamp.as_str()) {
                        database.set_record(&key, &stamp)?;
                    }
                }
                _ => database.delete_record(&key)?,
            }
        }
        export_phase("tasks", t);
        let t = std::time::Instant::now();
        // Written only on change: an unchanged write still commits and wakes the exporter again.
        if hot_after(database, false)? != Some(through) {
            database.set_record("export:through", &through.to_string())?;
        }
        // Files left alone for typing are imported by the watcher's next pass whatever their mtime.
        if !untaken_names.is_empty() {
            let mut pending: Vec<String> = database
                .record("export:untaken")?
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .gather();
            for name in untaken_names {
                if !pending.contains(&name) {
                    pending.push(name);
                }
            }
            database.set_record("export:untaken", &pending.join("\n"))?;
        }
        export_phase("records", t);
        let t = std::time::Instant::now();
        let events = self.export_events(database);
        export_phase("events", t);
        events
    }

    /// Keep `amh_views/events.md` current by appending only new events; rewrite it whole when it is not the file the last export left.
    // Rebuilding and re-reading the whole view on every lock makes queued calls wait, so only new events are appended.
    fn export_events(&self, database: &Database) -> Result<(), String> {
        const HEAD: &str = "# AMH events\n\n(authored by agents unless marked 🧑)\n\n```json\n";
        const FENCE: &str = "```\n";
        let folder = self.root.join("amh_views");
        fs::create_dir_all(&folder)
            .map_err(|error| format!("amh: cannot create view directory: {error}"))?;
        let path = folder.join("events.md");
        let failed = |error: std::io::Error| format!("amh: cannot export events: {error}");
        let recorded = database.record("export:events")?.and_then(|text| {
            let (id, len) = text.split_once(' ')?;
            Some((id.parse::<i64>().ok()?, len.parse::<u64>().ok()?))
        });
        let tail_is_fence = |len: u64| -> bool {
            use std::io::{Read, Seek, SeekFrom};
            let mut end = [0u8; 4];
            len >= 4
                && File::open(&path)
                    .and_then(|mut file| {
                        file.seek(SeekFrom::Start(len - 4))?;
                        file.read_exact(&mut end)
                    })
                    .is_ok()
                && end == *FENCE.as_bytes()
        };
        if let Some((last, len)) = recorded
            && fs::metadata(&path).is_ok_and(|meta| meta.len() == len)
            && tail_is_fence(len)
        {
            let (lines, newest) = database.event_lines_after(last)?;
            if lines.is_empty() {
                return Ok(());
            }
            let mut file = fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .map_err(failed)?;
            file.set_len(len - 4).map_err(failed)?;
            use std::io::{Seek, SeekFrom};
            file.seek(SeekFrom::End(0)).map_err(failed)?;
            file.write_all(format!("{lines}{FENCE}").as_bytes())
                .map_err(failed)?;
            let len = file.metadata().map_err(failed)?.len();
            return database.set_record("export:events", &format!("{newest} {len}"));
        }
        let (lines, newest) = database.event_lines_after(0)?;
        let text = format!("{HEAD}{lines}{FENCE}");
        if fs::read_to_string(&path).ok().as_deref() != Some(&text) {
            taskfile::write(&path, &text).map_err(failed)?;
        }
        database.set_record("export:events", &format!("{newest} {}", text.len()))
    }

    /// The time before which an unchanged file needs no re-read (the start of the last complete export; none when unknown), and whether this pass checks every task.
    ///
    /// A full pass checks closed tasks too, hourly; it still skips files untouched since the stamp, so it costs stats, not reads (it took 2-3 s inside an agent's `tell human` when it read every file).
    fn export_since(&self, database: &Database) -> Result<(Option<i128>, bool), String> {
        let now = now_ns();
        let full = database
            .record("export:full_at")?
            .and_then(|t| t.parse::<i128>().ok());
        let stamp = database
            .record("export:stamp")?
            .and_then(|t| t.parse().ok());
        // Once a day a deep pass reads every file, for edits that kept an old mtime (git checkout, rsync -t, a clock step).
        let deep = database
            .record("export:deep_at")?
            .and_then(|t| t.parse::<i128>().ok());
        if deep.is_none_or(|at| now - at > 86400 * 1_000_000_000) {
            database.set_record("export:deep_at", &now.to_string())?;
            database.set_record("export:full_at", &now.to_string())?;
            return Ok((None, true));
        }
        if full.is_none_or(|at| now - at > 3600 * 1_000_000_000) {
            database.set_record("export:full_at", &now.to_string())?;
            return Ok((stamp, true));
        }
        Ok((stamp, false))
    }

    /// The `YYYYMM` folders of the root and the task files in them, as `(month, name)`.
    fn month_files(&self) -> Vec<(String, String)> {
        let mut found = Vec::new();
        let Ok(entries) = fs::read_dir(&self.root) else {
            return found;
        };
        for entry in entries.flatten() {
            let month = entry.file_name().to_string_lossy().into_owned();
            if month.len() != 6
                || !month.bytes().all(|b| b.is_ascii_digit())
                || !entry.path().is_dir()
            {
                continue;
            }
            for file in fs::read_dir(entry.path()).into_iter().flatten().flatten() {
                let name = file.file_name().to_string_lossy().into_owned();
                if name.ends_with(".md") && !name.starts_with('.') {
                    found.push((month.clone(), name));
                }
            }
        }
        found.shared_sort();
        found
    }

    /// Where a task file is on disk: the root, else the first month folder holding it.
    fn locate(&self, name: &str) -> PathBuf {
        let root_file = self.root.join(name);
        if root_file.is_file() {
            return root_file;
        }
        match self
            .month_files()
            .into_iter()
            .find(|(_, found)| found == name)
        {
            Some((month, _)) => self.root.join(month).join(name),
            None => root_file,
        }
    }

    /// Add a line to the record of filing problems, which the watcher reports to the main manager.
    fn report_filing(&self, database: &Database, line: &str) -> Result<(), String> {
        let known = database.record("filing-problems")?.unwrap_or_default();
        if !known.lines().any(|seen| seen == line) {
            database.set_record("filing-problems", &format!("{known}{line}\n"))?;
        }
        Ok(())
    }

    /// Commit time of the last change to each root-level Markdown file, from one pass over the history.
    fn git_times(&self) -> BTreeMap<String, i64> {
        let mut times = BTreeMap::new();
        let Ok(out) = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args([
                "log",
                "--format=%ct",
                "--name-only",
                "--no-renames",
                "--",
                "*.md",
            ])
            .output()
        else {
            return times;
        };
        let mut at = 0;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            match line.parse::<i64>() {
                Ok(seconds) => at = seconds,
                Err(_) if !line.is_empty() && !line.contains('/') => {
                    times.entry(line.to_owned()).or_insert(at);
                }
                Err(_) => {}
            }
        }
        times
    }

    /// When the task became done: its last `done` status event, else the last git commit of its file (`git_times`, read at most once per export), else now.
    fn done_month(
        &self,
        database: &Database,
        name: &str,
        git: &mut Option<BTreeMap<String, i64>>,
    ) -> String {
        let from_event = database.done_time(name).ok().flatten().and_then(|time| {
            chrono::DateTime::parse_from_rfc3339(&time)
                .ok()
                .map(|t| t.with_timezone(&chrono::Utc))
        });
        let from_git = |git: &mut Option<BTreeMap<String, i64>>| {
            let seconds = *git.get_or_insert_with(|| self.git_times()).get(name)?;
            chrono::DateTime::from_timestamp(seconds, 0)
        };
        from_event
            .or_else(|| from_git(git))
            .unwrap_or_else(chrono::Utc::now)
            .format("%Y%m")
            .to_string()
    }

    /// Whether the root copy of `name` is exactly the version committed in the work-log git history: an old state restored from git, not an edit, so removing it loses nothing.
    // Such copies come from git bringing committed old versions back to the root; the file would otherwise stay unfiled.
    fn committed_copy(&self, name: &str) -> bool {
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&self.root)
                .args(args)
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        let file = self.root.join(name).to_string_lossy().into_owned();
        match (git(&["rev-parse", "-q", "--verify", &format!("HEAD:{name}")]), git(&["hash-object", "--", &file])) {
            (Some(committed), Some(here)) => !committed.is_empty() && committed == here,
            _ => false,
        }
    }

    /// Decide the file's home from its status and move it there, so the root holds only active tasks.
    ///
    /// A done task goes to the `YYYYMM` folder of the month it became done; a reopened task returns to the root.
    /// A move that would overwrite a different file, or a stray root copy of a filed task, is left alone and reported.
    // A finished task's file moves into its month folder, so the root holds only active tasks.
    fn settle(
        &self,
        database: &Database,
        name: &str,
        text: &str,
        git: &mut Option<BTreeMap<String, i64>>,
    ) -> Result<PathBuf, String> {
        let key = format!("month:{name}");
        let done = name != "TODO.md"
            && text.contains("done")
            && Task::parse(name, text).is_ok_and(|task| task.status() == "done");
        let recorded = database.record(&key)?.filter(|month| !month.is_empty());
        let root_file = self.root.join(name);
        let (from, to) = match (done, recorded) {
            (false, None) => return Ok(root_file),
            (false, Some(month)) => (self.root.join(month).join(name), root_file),
            (true, Some(month)) => {
                let filed = self.root.join(month).join(name);
                if root_file.is_file() {
                    if fs::read(&root_file).ok() == fs::read(&filed).ok() || self.committed_copy(name) {
                        let _ = fs::remove_file(&root_file);
                    } else {
                        self.report_filing(database, &format!("{name}: edited at the root although filed under {}; the root copy is not merged", filed.parent().and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy()))?;
                    }
                }
                return Ok(filed);
            }
            (true, None) => {
                let month = self.done_month(database, name, git);
                let target = self.root.join(&month).join(name);
                // A filed task is exported to its filed location: adopt a filed copy found in any month folder.
                let same = |month: &str| {
                    let filed = fs::read(self.root.join(month).join(name)).ok();
                    filed.as_deref() == Some(text.as_bytes())
                        || (root_file.is_file() && filed == fs::read(&root_file).ok())
                };
                if let Some((found, _)) = self
                    .month_files()
                    .into_iter()
                    .find(|(month, file)| file == name && same(month))
                {
                    database.set_record(&key, &found)?;
                    let filed = self.root.join(&found).join(name);
                    if root_file.is_file() {
                        if fs::read(&root_file).ok() == fs::read(&filed).ok() || self.committed_copy(name) {
                            let _ = fs::remove_file(&root_file);
                        } else {
                            self.report_filing(database, &format!("{name}: edited at the root although filed under {found}; the root copy is not merged"))?;
                        }
                    }
                    return Ok(filed);
                }
                if target.exists() && fs::read(&target).ok() != fs::read(&root_file).ok() {
                    self.report_filing(database, &format!("{name}: not filed, {month}/{name} already exists with different content"))?;
                    return Ok(root_file);
                }
                fs::create_dir_all(self.root.join(&month))
                    .map_err(|error| format!("amh: cannot create {month}: {error}"))?;
                database.set_record(&key, &month)?;
                (root_file, target)
            }
        };
        if !done {
            database.set_record(&key, "")?;
        }
        if from.is_file() && !to.exists() {
            fs::rename(&from, &to).map_err(|error| format!("amh: cannot move {name}: {error}"))?;
        } else if from.is_file() && fs::read(&from).ok() == fs::read(&to).ok() {
            let _ = fs::remove_file(&from);
        }
        Ok(to)
    }

    /// Export changed task files now (no import); without a database, nothing.
    pub fn refresh_exports(&self) -> Result<(), String> {
        if let Some(database) = self.database()? {
            self.export(&database, stamp(&database)?, false)?;
        }
        Ok(())
    }

    /// `refresh_exports` for the daemon, which imports typed edits itself (`daemon::edits`, not by this stamp): also moves the stamp up, so the next pass skips files untouched since this one.
    // Without moving the stamp, every pass re-reads each task file written since the daemon started and keeps a core busy.
    /// The stamp is kept in `since` (starting from the stored one), not written: each write is a commit, and commits wake the exporter, which then ran ~100 passes a second.
    pub fn refresh_exports_advancing(&self, since: &mut Option<Option<i128>>) -> Result<(), String> {
        if let Some(database) = self.database()? {
            let next_stamp = since_next();
            let current = match since {
                Some(stamp) => *stamp,
                None => stamp(&database)?,
            };
            self.export(&database, current, false)?;
            *since = Some(Some(next_stamp));
        }
        Ok(())
    }

    /// Bring the Markdown and the database together, outside the lock: take in lines typed into changed task files (each under a brief lock), then export the tasks that changed.
    ///
    /// The watcher calls this every poll and after each commit wakeup; a file whose mtime did not change since the last pass costs one stat.
    pub fn sync_files(&self) -> Result<(), String> {
        let Some(database) = self.database()? else {
            return Ok(());
        };
        let next_stamp = since_next();
        let (since, full) = self.export_since(&database)?;
        let forced: Vec<String> = database
            .record("export:untaken")?
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .gather();
        database.set_record("export:untaken", "")?;
        let listing = hot_after(&database, full || !forced.is_empty())?;
        for (name, month, _) in database.export_states(false, listing)? {
            let force = forced.contains(&name);
            let touched = force || !untouched_since(&self.root.join(&month).join(&name), since);
            if not_exported(&name) || !touched {
                continue;
            }
            let Some(text) = database.task(&name)? else {
                continue;
            };
            if self
                .with_typed_lines(&database, &Task::parse(&name, &text)?, force)?
                .is_none()
            {
                continue;
            }
            // Typed lines found: save the committed text under the lock; the save takes them in.
            let _lock = self.lock()?;
            let Some(text) = database.task(&name)? else {
                continue;
            };
            self.save_typed(&Task::parse(&name, &text)?, force, &[])?;
        }
        self.export(&database, since, full)?;
        database.set_record("export:stamp", &next_stamp.to_string())
    }

    /// Follow changes to open tasks of other machines and tasks they reopened at the root.
    // Without this, tasks another machine closed stay running here, as nothing reads their files again.
    pub fn follow_other_machines(&self) -> Result<(), String> {
        let Some(database) = self.database()? else {
            return Ok(());
        };
        let mut changed = Vec::new();
        let mut candidates: BTreeMap<_, _> = database.active_tasks()?.into_iter().gather();
        // Look up names back at the root instead of reading every filed task.
        for name in self.root_markdown()? {
            if !candidates.contains_key(&name)
                && let Some(text) = database.task_stored(&name)?
                && !database.record(&format!("month:{name}"))?.is_some_and(|month| !month.is_empty() && self.root.join(month).join(&name).exists())
            {
                candidates.insert(name, text);
            }
        }
        // A task closed here that another machine has open went over to it, though its closed copy may still be in a month folder.
        // Otherwise a machine whose task moved away still takes in the human's messages in its thread.
        for name in self.root_markdown()? {
            let closed_here = |text: &str| {
                !crate::history::machine_of(text).is_some_and(elsewhere_named) && Task::parse(&name, text).is_ok_and(|task| task.status() == "done")
            };
            if !candidates.contains_key(&name)
                && database.task_stored(&name)?.is_some_and(|text| closed_here(&text))
                && let Ok(text) = fs::read_to_string(self.root.join(&name))
                && Task::parse(&name, &text).is_ok_and(|task| !matches!(task.status(), "" | "done"))
            {
                candidates.insert(name, text);
            }
        }
        for (name, text) in candidates {
            if name == crate::tasks::HUMAN_TASK || !crate::history::machine_of(&text).is_some_and(elsewhere_named) {
                continue;
            }
            let known = database.record(&format!("month:{name}"))?.unwrap_or_default();
            let at_root = file_stamp(&self.root.join(&name)).map(|stamp| (String::new(), stamp));
            let now = at_root.or_else(|| file_stamp(&self.root.join(&known).join(&name)).map(|stamp| (known.clone(), stamp)));
            if now.is_none() || now.as_ref().map(|(_, stamp)| stamp) != database.record(&format!("followed:{name}"))?.as_ref() {
                changed.push((name, now));
            }
        }
        if changed.is_empty() {
            return Ok(());
        }
        // A closed task's file moved to a month folder.
        let filed = match changed.iter().any(|(_, now)| now.is_none()) {
            true => self.month_files(),
            false => Vec::new(),
        };
        let _lock = self.lock()?;
        let Some(mut database) = self.database()? else {
            return Ok(());
        };
        for (name, now) in changed {
            let now = now.or_else(|| {
                let (month, _) = filed.iter().rev().find(|(_, file)| *file == name)?;
                Some((month.clone(), file_stamp(&self.root.join(month).join(&name))?))
            });
            let Some((month, stamp)) = now else {
                continue;
            };
            let Ok(text) = fs::read_to_string(self.root.join(&month).join(&name)) else {
                continue;
            };
            // Another machine's still, and not a half-written file or a note of the same name.
            let Some(mut task) = Task::parse(&name, &text).ok().filter(|task| elsewhere(task) && !task.status().is_empty()) else {
                continue;
            };
            requests::set_notifications(&mut task, Vec::new());
            let new = task.render();
            if database.task(&name)?.as_deref() != Some(&new) {
                database.commit(&[(name.clone(), new.clone())], &[])?;
            }
            database.set_record(&format!("month:{name}"), &month)?;
            database.set_export_text(&name, &text, None)?;
            database.set_record(&format!("followed:{name}"), &stamp)?;
        }
        Ok(())
    }

    pub fn contains(&self, name: &str) -> Result<bool, String> {
        match self.database()? {
            Some(database) => Ok(database.task(name)?.is_some()),
            None => Ok(self.locate(name).is_file()),
        }
    }

    /// Take in the file of a task that was made on another machine since this machine's import, so that a start here goes on with its history instead of writing over it.
    ///
    /// Refused while that machine may still run an agent for it, and for a file that is no task.
    // A start keeps the old text, and is refused only while the other machine may still have a live agent for it.
    pub fn adopt(&self, settings: &BTreeMap<String, String>, name: &str) -> Result<(), String> {
        let _lock = self.lock()?;
        if self.contains(name)? {
            return Ok(());
        }
        let Some(mut database) = self.database()? else {
            return Ok(());
        };
        let path = self.locate(name);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(format!("amh: cannot read {}: {error}", path.display())),
        };
        let Some(mut task) = Task::parse(name, &text).ok().filter(|task| !task.status().is_empty()) else {
            return Err(format!("amh: {} exists already and is not a task file; take another name", path.display()));
        };
        if task.is_active() && crate::remote::task_elsewhere(settings, &task) {
            let machine = task.field("machine").unwrap_or_default();
            return Err(format!("amh: {name} is still open on machine {machine}, where its agent may be alive; close it there first, then a start here goes on with its history"));
        }
        requests::set_notifications(&mut task, Vec::new());
        let month = path.parent().filter(|folder| *folder != self.root).and_then(|folder| folder.file_name()).map(|month| month.to_string_lossy().into_owned()).unwrap_or_default();
        database.commit(&[(name.to_owned(), task.render())], &[])?;
        database.set_record(&format!("month:{name}"), &month)?;
        database.set_export_text(name, &text, None)
    }

    /// Finish an interrupted two-file ownership transfer before allowing another writer.
    fn recover_transfer(&self) -> Result<(), String> {
        let path = self.state_dir.join("amh-transfer.json");
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("amh: cannot read transfer recovery: {e}")),
        };
        let records: Vec<(String, String)> = serde_json::from_str(&text)
            .map_err(|e| format!("amh: invalid transfer recovery: {e}"))?;
        for (name, text) in records {
            let task = Task::parse(&name, &text)?;
            self.save(&task)?;
        }
        fs::remove_file(path).map_err(|e| format!("amh: cannot finish transfer recovery: {e}"))
    }

    /// Preserve both markdown after-images before replacing either file, under the store lock.
    pub fn save_transfer(&self, source: &Task, to: &Task) -> Result<(), String> {
        if let Some(mut database) = self.database()? {
            let (to, mut events) = self.prepare(to)?;
            let (source, source_events) = self.prepare(source)?;
            events.add_all(source_events);
            let mut old = self.load(&source.name)?;
            let remaining = requests::read(&source)?;
            for request in requests::sync(&mut old)? {
                if !remaining.iter().any(|record| record.id == request.id) {
                    events.push(log::event_value(
                        "request moved",
                        &request.id,
                        serde_json::json!({"from":source.name,"to":to.name}),
                    ));
                }
            }
            database.commit(
                &[
                    (to.name.clone(), to.render()),
                    (source.name.clone(), source.render()),
                ],
                &events,
            )?;
            return Ok(());
        }
        let data = serde_json::to_string(&[
            (to.name.clone(), to.render()),
            (source.name.clone(), source.render()),
        ])
        .map_err(|e| format!("amh: cannot record transfer: {e}"))?;
        taskfile::write(&self.state_dir.join("amh-transfer.json"), &data)
            .map_err(|e| format!("amh: cannot record transfer recovery: {e}"))?;
        self.recover_transfer()
    }

    pub fn load(&self, name: &str) -> Result<Task, String> {
        let _phase = Phase::new("load");
        if name.contains('/') || !name.ends_with(".md") {
            return Err(format!("amh: no task file {name} in the work-log root"));
        }
        if let Some(database) = self.database()? {
            // As stored: a long task's older body stays in `task_old_body` (its marker field says how long); saving it back keeps that body. `load_whole` reads it all.
            let text = database
                .task_stored(name)?
                .ok_or_else(|| {
                    let known = database.names_not_done().unwrap_or_default();
                    format!("amh: no task file {name} in the work-log root{}", like(name, &known))
                })?;
            return Task::parse(name, &text).map_err(|message| format!("amh: {message}"));
        }
        let text = fs::read_to_string(self.locate(name))
            .map_err(|error| format!("amh: cannot read {name}: {error}"))?;
        Task::parse(name, &text).map_err(|message| format!("amh: {message}"))
    }

    /// The whole task, its older body included, for showing it.
    pub fn load_whole(&self, name: &str) -> Result<Task, String> {
        if let Some(database) = self.database()?
            && let Some(text) = database.task(name)?
        {
            return Task::parse(name, &text).map_err(|message| format!("amh: {message}"));
        }
        self.load(name)
    }

    pub fn save(&self, task: &Task) -> Result<(), String> {
        self.save_typed(task, false, &[])
    }

    /// The same conversation moved. Publish its address and redirect together so queued sends follow it.
    pub fn save_move(&self, task: &Task, old: &str) -> Result<(), String> {
        self.save_typed(task, false, &[
            (format!("superseded:{old}"), Some(task.address())),
            (format!("renew:{old}"), Some("replaced")),
        ])
    }

    /// Publish the new address, the redirect and its undelivered first prompt in one transaction.
    pub fn save_handover(&self, task: &Task, old: &str, handover: Option<crate::renew::Handover<'_>>, prompt: &str, message: &str) -> Result<(), String> {
        let first = serde_json::to_string(&(prompt, message)).map_err(|e| e.to_string())?;
        let mut records = vec![(format!("first:{}", task.address()), Some(first.as_str()))];
        if !old.is_empty() {
            records.add_all([(format!("first:{old}"), None), (format!("superseded:{old}"), Some(task.address()))]);
        }
        if let Some(handover) = handover {
            records.push((format!("renew:{old}"), Some("replaced")));
            if let Some(id) = handover.message_key {
                records.push((format!("handed:{id}"), Some(task.address())));
            }
        }
        self.save_typed(task, false, &records)
    }

    /// `save`; with `force`, lines typed into the file are taken in even when its mtime is older than the last export.
    fn save_typed(&self, task: &Task, force: bool, records: &[(String, Option<&str>)]) -> Result<(), String> {
        let _phase = Phase::new("save");
        // Routine lock passes skip closed tasks, so lines typed into a closed task's file are taken in here, before the save overwrites the file.
        let typed = match self.database()? {
            Some(database) => self.with_typed_lines(&database, task, force)?,
            None => None,
        };
        let (task, events) = self.prepare(typed.as_ref().unwrap_or(task))?;
        if let Some(mut database) = self.database()? {
            let before = database
                .task(&task.name)?
                .and_then(|text| Task::parse(&task.name, &text).ok())
                .map(|old| old.address().to_owned());
            let _commit = Phase::new("save.commit");
            if !task.is_active() || before.as_deref().is_some_and(|old| old != task.address()) {
                database.delete_record(&crate::last_task::key(&task.name))?;
            }
            let mut records = records.to_vec();
            let replaced_s = crate::replies::now_s().to_string();
            if let Some(old) = before.as_deref().filter(|old| superseded_by(old, task.address())) {
                records.push((crate::stop_owed::key(old), Some(&replaced_s)));
            }
            database.commit_with_records(&[(task.name.clone(), task.render())], &events, &records)?;
            // A task whose agent moved to a new session: the old session is superseded, so nothing queued for it starts it again.
            if let Some(old) = before.filter(|old| superseded_by(old, task.address())) {
                database.set_record(&format!("superseded:{old}"), task.address())?;
                // What the old agent still owed the human comes from the new one.
                if let Err(error) = crate::replies::transfer(&self.state_dir, &old, task.address()) {
                    eprintln!("{error}");
                }
            }
            // Typed lines just taken in: export at once, or the next import would take them in again.
            if typed.is_some() {
                self.export(&database, stamp(&database)?, false)?;
            }
            return Ok(());
        }
        self.write(&task.name, &task.render())?;
        for event in events {
            log::event(
                &self.state_dir,
                event["kind"].as_str().unwrap_or_default(),
                event["subject"].as_str().unwrap_or_default(),
                event["data"].clone(),
            )?;
        }
        Ok(())
    }

    /// Record mail disposition and queued notifications together before external mail deletion.
    pub fn receive_mail(&self, key: &str, task: &Task) -> Result<bool, String> {
        let mut database = self
            .database()?
            .ok_or_else(|| "amh: mail receipts require an initialized SQLite store".to_owned())?;
        let (task, events) = self.prepare(task)?;
        let received =
            database.receive_mail(key, &[(task.name.clone(), task.render())], &events)?;
        Ok(received)
    }

    /// Commit a task together with one stored message of the human queued for its agent; with a receipt `key`, at most once.
    pub fn queue_mail(&self, key: Option<&str>, task: &Task, mail: &str) -> Result<bool, String> {
        let mut database = self
            .database()?
            .ok_or_else(|| "amh: queued messages require an initialized SQLite store".to_owned())?;
        let (task, mut events) = self.prepare(task)?;
        events.push(log::event_value(
            "message queued",
            &task.name,
            serde_json::json!({"channel": "human", "to": task.name, "text": mail}),
        ));
        let snapshots = [(task.name.clone(), task.render())];
        let queued = match key {
            Some(key) => database.receive_mail(key, &snapshots, &events)?,
            None => database.commit(&snapshots, &events).map(|()| true)?,
        };
        Ok(queued)
    }

    /// The text of a small named record of the watcher, kept in the `records` table; empty when there is none.
    ///
    /// A record file of that name left in the state folder by an older version is taken over on first use.
    pub fn record(&self, name: &str) -> Result<String, String> {
        let database = Database::open(&self.state_dir.join("amh.sqlite3"))?;
        if let Some(text) = database.record(name)? {
            return Ok(text);
        }
        let legacy = self.state_dir.join(name);
        let text = match fs::read_to_string(&legacy) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(format!("cannot import {name}: {error}")),
        };
        database.import_record(name, &text)?;
        let _ = fs::remove_file(&legacy);
        Ok(database.record(name)?.unwrap_or_default())
    }

    pub fn set_record(&self, name: &str, text: &str) -> Result<(), String> {
        Database::open(&self.state_dir.join("amh.sqlite3"))?.set_record(name, text)?;
        let _ = fs::remove_file(self.state_dir.join(name));
        Ok(())
    }

    /// Import a legacy file first, then atomically append without losing other writers' lines.
    pub fn append_record(&self, name: &str, text: &str) -> Result<(), String> {
        self.record(name)?;
        Database::open(&self.state_dir.join("amh.sqlite3"))?.append_record(name, text)
    }

    /// The IDs of stored human messages and typed/guest blocks queued for a task.
    pub fn queued_mail(&self, name: &str) -> Result<Vec<i64>, String> {
        let Some(database) = self.database()? else {
            return Ok(Vec::new());
        };
        let mut queued = database.pending_messages("human")?;
        queued.add_all(database.pending_messages("block")?);
        Ok(queued
            .iter()
            .filter(|message| message["target"] == name)
            .filter_map(|message| message["id"].as_i64())
            .gather())
    }

    /// The task files and addresses that some undelivered message waits for.
    pub fn awaited(&self) -> Result<std::collections::BTreeSet<String>, String> {
        let Some(database) = self.database()? else { return Ok(Default::default()) };
        let mut awaited = database.awaited()?;
        awaited.add_all(crate::watch::waiting_posts(self)?.into_iter().map(|(_, to, _)| to));
        Ok(awaited)
    }

    /// Give up delivering stored human messages and typed/guest blocks queued for a task.
    pub fn drop_queued_mail(&self, name: &str) -> Result<(), String> {
        let queued = self.queued_mail(name)?;
        if let Some(database) = self.database()? {
            for id in queued {
                database.finish_message(id, true, "")?;
                log::event(
                    &self.state_dir,
                    "message dropped",
                    name,
                    serde_json::json!({"id": id}),
                )?;
            }
        }
        Ok(())
    }

    pub fn prepare(&self, task: &Task) -> Result<(Task, Vec<serde_json::Value>), String> {
        let _phase = Phase::new("save.prepare");
        let mut task = task.clone();
        let current = requests::sync(&mut task)?;
        requests::validate(&task)?;
        let old = match self.database()? {
            Some(database) => database
                .task_stored(&task.name)?
                .map(|text| Task::parse(&task.name, &text))
                .transpose()?,
            None => self.load(&task.name).ok(),
        };
        let previous = match &old {
            Some(task) => requests::read(task)?,
            None => Vec::new(),
        };
        let mut events = Vec::new();
        for (_, block) in taskfile::pending_blocks(&task.body) {
            if let Some(first) = block.first() {
                task.body = crate::decide::without_marker(&task.body, first)
                    .ok_or("pending block disappeared while queuing")?;
                events.push(log::event_value("message queued", &task.name,
                    serde_json::json!({"channel": "block", "to": task.name, "text": block.join("\n")})));
            }
        }
        // A task that now runs at an address (new address, or active again) may share it with the task `own` remembers there: forget that, so `own` scans and finds both.
        if old
            .as_ref()
            .is_none_or(|before| before.address() != task.address() || (!before.is_active() && task.is_active()))
            && let Some(database) = self.database()?
        {
            database.delete_record(&format!("own:{}", task.address()))?;
        }
        if old
            .as_ref()
            .is_none_or(|before| before.render() != task.render())
        {
            events.push(log::event_value(
                "task changed",
                &task.name,
                serde_json::json!({}),
            ));
        }
        for request in &current {
            let before = previous.iter().find(|r| r.id == request.id);
            let kind = match before {
                None => Some("request added"),
                Some(r) if r.stage != request.stage => Some(match request.stage {
                    requests::Stage::Added => "request rejected",
                    requests::Stage::Requested => "resolution requested",
                    requests::Stage::Resolved => "request resolved",
                }),
                Some(r) if r.blockers != request.blockers => Some(if request.blockers.is_empty() {
                    "request unblocked"
                } else {
                    "request blocked"
                }),
                Some(r) if r.text != request.text => Some("request reworded"),
                _ => None,
            };
            if let Some(kind) = kind {
                events.push(log::event_value(
                    kind,
                    &request.id,
                    serde_json::json!({"owner": task.name, "creator": request.creator, "source": request.source, "text": request.text, "blockers": request.blockers, "evidence": request.evidence}),
                ));
            }
            if before.is_none() && request.stage != requests::Stage::Added {
                events.push(log::event_value(
                    if request.stage == requests::Stage::Resolved {
                        "request resolved"
                    } else {
                        "resolution requested"
                    },
                    &request.id,
                    serde_json::json!({"owner": task.name, "creator": request.creator, "evidence": request.evidence}),
                ));
            }
        }
        let mut previous_notifications = match &old {
            Some(task) => requests::notifications(task)?,
            None => Vec::new(),
        };
        for notification in requests::notifications(&task)? {
            if let Some(at) = previous_notifications
                .iter()
                .position(|before| before == &notification)
            {
                previous_notifications.remove(at);
            } else {
                events.push(log::event_value("message queued", &task.name, notification));
            }
        }
        if old
            .as_ref()
            .is_some_and(|before| before.field("agent_stopped") != Some("true"))
            && task.field("agent_stopped") == Some("true")
        {
            events.push(log::event_value(
                "agent stopped",
                &task.name,
                serde_json::json!({"address": task.address()}),
            ));
        }
        if old.as_ref().is_none_or(|before| {
            before.status() != task.status() || before.address() != task.address()
        }) {
            events.push(log::event_value(
                "agent record changed",
                &task.name,
                serde_json::json!({"status": task.status(), "address": task.address()}),
            ));
        }
        // A resolved request leaves the task text for `resolved_items` (still found by its ID, and in `amh log`); the text keeps only open ones.
        let records = requests::read(&task)?;
        if records.iter().any(|r| r.stage == requests::Stage::Resolved) {
            let (resolved, open): (Vec<_>, Vec<_>) = records
                .into_iter()
                .partition(|r| r.stage == requests::Stage::Resolved);
            for request in &resolved {
                let mut one = task.clone();
                requests::write(&mut one, std::slice::from_ref(request));
                let record = one
                    .field(requests::KEY)
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
                    .and_then(|list| list.get(0).cloned())
                    .unwrap_or_default();
                events.push(log::event_value(
                    "request archived",
                    &request.id,
                    serde_json::json!({"owner": task.name, "record": record}),
                ));
            }
            requests::write(&mut task, &open);
        }
        Ok((task, events))
    }

    pub fn write(&self, name: &str, text: &str) -> Result<(), String> {
        if name.contains('/') || !name.ends_with(".md") {
            return Err(format!("amh: invalid work-log filename {name}"));
        }
        if let Some(mut database) = self.database()? {
            if name != "TODO.md" {
                let task = Task::parse(name, text)?;
                return self.save(&task);
            }
            database.commit(&[(name.to_owned(), text.to_owned())], &[])?;
            return Ok(());
        }
        taskfile::write(&self.root.join(name), text)
            .map_err(|error| format!("amh: cannot write {name}: {error}"))
    }

    pub fn list(&self) -> Result<String, String> {
        if let Some(database) = self.database()? {
            return database.todo_text();
        }
        fs::read_to_string(self.root.join("TODO.md"))
            .map_err(|error| format!("amh: cannot read TODO.md: {error}"))
    }

    /// Every task file in the root, by file name; a file that is not a task file is left out.
    pub fn all(&self) -> Result<Vec<Task>, String> {
        if let Some(database) = self.database()? {
            return database
                .tasks()?
                .into_iter()
                .filter(|(name, _)| name != "TODO.md")
                .map(|(name, text)| Task::parse(&name, &text))
                .gather();
        }
        self.markdown_tasks()
    }

    /// Pass every task to `each`, by file name, one at a time; a long task comes without its older body.
    pub fn for_each(&self, mut each: impl FnMut(Task) -> Result<(), String>) -> Result<(), String> {
        let Some(database) = self.database()? else {
            return self.all()?.into_iter().try_for_each(each);
        };
        database.for_each_task(|name, text| match name {
            "TODO.md" => Ok(()),
            _ => each(Task::parse(name, text)?),
        })
    }

    /// The tasks that are not done, by file name.
    pub fn not_done(&self) -> Result<Vec<Task>, String> {
        let Some(database) = self.database()? else {
            return Ok(self.all()?.into_iter().filter(|task| task.status() != "done").gather());
        };
        database.names_not_done()?.iter().map(|name| self.load(name)).gather()
    }

    /// The tasks of any status whose agent runs at `address`, by file name; the others are not read.
    pub fn at(&self, address: &str) -> Result<Vec<Task>, String> {
        let tasks = match self.database()? {
            Some(database) => database
                .names_at(address)?
                .iter()
                .map(|name| self.load_whole(name))
                .gather::<Result<Vec<_>, _>>()?,
            None => self.all()?,
        };
        Ok(tasks.into_iter().filter(|task| task.address() == address).gather())
    }

    /// The tasks named `names`, by file name; a name without a task is left out.
    pub fn named(&self, names: &BTreeSet<&str>) -> Result<Vec<Task>, String> {
        let Some(database) = self.database()? else {
            return Ok(self.all()?.into_iter().filter(|task| names.contains(task.name.as_str())).gather());
        };
        let mut tasks = Vec::new();
        for name in names.iter().filter(|name| **name != "TODO.md") {
            if let Some(text) = database.task(name)? {
                tasks.push(Task::parse(name, &text)?);
            }
        }
        Ok(tasks)
    }

    /// Where the agents of tasks that are not done run (`decide::agent_addresses`), without reading the done tasks.
    pub fn agent_addresses(&self) -> Result<BTreeSet<String>, String> {
        let Some(database) = self.database()? else {
            return Ok(crate::decide::agent_addresses(&self.all()?).into_iter().map(str::to_owned).gather());
        };
        let mut addresses = BTreeSet::new();
        for written in database.addresses_not_done()? {
            let address = taskfile::unscalar(&written)?;
            if address != "retired" {
                addresses.insert(address);
            }
        }
        Ok(addresses)
    }

    fn markdown_tasks(&self) -> Result<Vec<Task>, String> {
        Ok(self.markdown_files()?.into_iter().map(|(task, _)| task).gather())
    }

    fn root_markdown(&self) -> Result<impl Iterator<Item = String>, String> {
        let entries = fs::read_dir(&self.root)
            .map_err(|error| format!("amh: cannot read {}: {error}", self.root.display()))?;
        Ok(entries
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.ends_with(".md") && !name.starts_with('.')))
    }

    /// Every task file, with the month folder it is filed in (empty: the root), by name.
    fn markdown_files(&self) -> Result<Vec<(Task, String)>, String> {
        let mut names: BTreeMap<String, Vec<String>> = self.root_markdown()?
            .map(|name| (name, vec![String::new()]))
            .gather();
        // A filed task is read from its month folder unless a root file of that name exists. The folders are listed once: doing it for each of thousands of filed tasks takes minutes.
        for (month, name) in self.month_files() {
            let months = names.entry(name).or_default();
            if months.first().is_none_or(|first| !first.is_empty()) {
                months.push(month);
            }
        }
        let mut parsed = Vec::new();
        for (name, months) in names {
            // Another month may hold a note of the same name that is no task file, which must not be overwritten by the task.
            for month in months {
                let text = fs::read_to_string(self.root.join(&month).join(&name))
                    .map_err(|e| format!("amh: cannot read {name}: {e}"))?;
                match Task::parse(&name, &text) {
                    Ok(task) => {
                        parsed.push((task, month));
                        break;
                    }
                    Err(error)
                        if text.starts_with("---\n")
                            && (text.contains("\nrequest_records:")
                                || (text.contains("\nstatus:") && text.contains("\nrunat:"))) =>
                    {
                        return Err(format!("amh: {error}"));
                    }
                    Err(_) => {}
                }
            }
        }
        Ok(parsed)
    }

    /// Every task file in the root that is not done, by file name.
    /// The active tasks whose text names one of `words` (e.g. request IDs they wait on); found in SQL, so the rest are never parsed.
    pub fn active_mentioning(&self, words: &[String]) -> Result<Vec<Task>, String> {
        let _phase = Phase::new("active_mentioning");
        let Some(database) = self.database()? else {
            return self.active();
        };
        let mut found = Vec::new();
        for (name, text) in database.active_tasks_mentioning(words)? {
            found.push(Task::parse(&name, &text)?);
        }
        Ok(found.into_iter().filter(Task::is_active).gather())
    }

    pub fn active(&self) -> Result<Vec<Task>, String> {
        let tasks = match self.database()? {
            Some(database) => database
                .active_tasks()?
                .into_iter()
                .map(|(name, text)| Task::parse(&name, &text))
                .gather::<Result<Vec<_>, _>>()?,
            None => self.all()?,
        };
        Ok(tasks.into_iter().filter(Task::is_active).gather())
    }

    /// The caller's task: the named file, else the one active task whose agent runs at the caller's address.
    // An agent gets its task file name at launch and passes it to every helper command.
    pub fn own(&self, named: Option<&str>) -> Result<Task, String> {
        let _phase = Phase::new("own");
        let from_launch =
            crate::request::var("OMO_AGENT_TASK_FILE").filter(|name| !name.is_empty());
        if let Some(name) = named.filter(|name| !name.is_empty()) {
            return self.load(name);
        }
        // The task named at launch, unless the session has since moved on (a rotated or replaced manager keeps its old OMO_AGENT_TASK_FILE):
        // A closed task, or one another session now runs, yields to the address: otherwise a message can reach a closed worker.
        if let Some(name) = from_launch.as_deref() {
            let launched = self.load(name)?;
            let mine = launched.is_active()
                && omnigent::own_address().map_or(true, |at| at == launched.address());
            if mine {
                return Ok(launched);
            }
        }
        let address = omnigent::own_address()?;
        // The task last found at this address, checked: one row read instead of scanning every active row for the address (4–7 ms in each command that names no task file).
        let key = format!("own:{address}");
        if let Some(database) = self.database()?
            && let Some(name) = database.record(&key)?
            && let Ok(task) = self.load(&name)
            && task.address() == address
            && task.is_active()
        {
            return Ok(task);
        }
        // Only the active tasks whose row names the address (an index-free scan in SQLite, no parsing of every task: that held the store lock ~25 ms).
        let mut matches: Vec<Task> = match self.database()? {
            // Indexed lookup first; the text scan only when the front matter quotes the address (then the column does not match it).
            Some(database) => (if let at = database.active_names_at(&address)?
                && !at.is_empty()
            {
                at
            } else {
                database.active_names_mentioning(&address)?
            })
                .into_iter()
                .map(|name| self.load(&name))
                .gather::<Result<Vec<_>, _>>()?,
            None => self.active()?,
        }
        .into_iter()
        .filter(|task| task.address() == address)
        .gather();
        match matches.len() {
            1 => {
                let task = matches.remove(0);
                if let Some(database) = self.database()? {
                    let _ = database.set_record(&key, &task.name);
                }
                Ok(task)
            }
            n => Err(format!(
                "amh: {n} active tasks run at {address}; pass --task-file NAME.md"
            )),
        }
    }

    /// Save a bullet entry without a task record, moving an existing identical bullet.
    // An entry without a task file can be listed too.
    pub fn list_add(&self, entry: &str, section: &str) -> Result<(), String> {
        let entry = entry.trim();
        if entry.is_empty() || entry.contains(['\n', '\r']) {
            return Err("amh: a list entry must be one nonempty line".to_owned());
        }
        let section = format!("{section}:");
        if !taskfile::SECTIONS.contains(&section.as_str()) {
            return Err(format!("amh: invalid task-list section `{section}`"));
        }
        let list = self.list()?;
        let row = format!("- {entry}");
        let mut lines: Vec<_> = list.lines().filter(|line| line.trim() != row).gather();
        let at = lines
            .iter()
            .position(|line| line.trim().eq_ignore_ascii_case(&section))
            .ok_or_else(|| format!("amh: TODO.md has no `{section}` section"))?;
        lines.insert(at + 1, &row);
        let text = lines.join("\n") + "\n";
        if let Some(mut database) = self.database()? {
            let entry = entry.to_owned();
            let section = section.clone();
            // Again inside one write transaction, on the list as it is then.
            return database.todo_change(move |list| {
                let row = format!("- {entry}");
                let mut lines: Vec<_> = list.lines().filter(|line| line.trim() != row).gather();
                let at = lines
                    .iter()
                    .position(|line| line.trim().eq_ignore_ascii_case(&section))
                    .ok_or_else(|| format!("amh: TODO.md has no `{section}` section"))?;
                lines.insert(at + 1, &row);
                Ok(lines.join("\n") + "\n")
            });
        }
        self.write("TODO.md", &text)
    }

    /// The plain bullets of one section of the task list, one per line.
    pub fn list_entries(&self, section: &str) -> Result<String, String> {
        let list = self.list()?;
        let rows = list
            .lines()
            .skip_while(|line| !line.trim().eq_ignore_ascii_case(&format!("{section}:")))
            .skip(1)
            .take_while(|line| !taskfile::SECTIONS.contains(&line.trim().to_lowercase().as_str()));
        Ok(rows
            .filter(|line| line.starts_with("- "))
            .map(|line| format!("{line}\n"))
            .gather())
    }

    /// Remove a plain bullet that `list_add` saved.
    // The human adds and removes their own pending items this way.
    pub fn list_remove(&self, entry: &str) -> Result<(), String> {
        let (list, row) = (self.list()?, format!("- {}", entry.trim()));
        let lines: Vec<_> = list.lines().filter(|line| line.trim() != row).gather();
        if lines.len() == list.lines().count() {
            return Err(format!("amh: the task list has no entry `{row}`"));
        }
        if let Some(mut database) = self.database()? {
            return database.todo_change(move |list| {
                let lines: Vec<_> = list.lines().filter(|line| line.trim() != row).gather();
                Ok(lines.join("\n") + "\n")
            });
        }
        self.write("TODO.md", &(lines.join("\n") + "\n"))
    }

    /// Save up to `limit` large task rows again, each under its own short lock, so they shed resolved requests and old body before a command touches them; returns how many. A row that stays large (e.g. a body inside one long code fence) is skipped next time.
    pub fn compact_rows(&self, limit: usize) -> Result<usize, String> {
        let Some(database) = self.database()? else {
            return Ok(0);
        };
        let mut done = 0;
        for name in database.large_rows(14 * 1024, usize::MAX)? {
            if done == limit {
                break;
            }
            let key = format!("compacted:{name}");
            let size = database.task_stored(&name)?.map_or(0, |text| text.len());
            if database.record(&key)?.as_deref() == Some(size.to_string().as_str()) {
                continue;
            }
            // A row that fails to load or save is marked too, and not tried again until it changes.
            {
                let _lock = self.lock()?;
                if let Err(error) = self.load(&name).and_then(|task| self.save(&task)) {
                    eprintln!("amh: compacting {name} failed: {error}");
                }
            }
            let after = database.task_stored(&name)?.map_or(0, |text| text.len());
            database.set_record(&key, &after.to_string())?;
            done += 1;
        }
        Ok(done)
    }

    /// Put the task's row at the top of its section of the task list.
    pub fn place(&self, task: &Task) -> Result<(), String> {
        let _phase = Phase::new("place");
        let Some(database) = self.database()? else {
            if let Some(list) =
                taskfile::placed(&self.list()?, &task.name, task.address(), task.section())?
            {
                self.write("TODO.md", &list)?;
            }
            return Ok(());
        };
        // Queued, not written: the exporter folds moves into TODO.md (~400 KB) outside the store lock. A task already placed this way queues nothing.
        let key = format!("placed:{}", task.name);
        let seen = format!("{}|{}", task.section(), task.address());
        if database.record(&key)?.as_deref() == Some(seen.as_str()) {
            return Ok(());
        }
        database.todo_move(&task.name, task.address(), task.section())?;
        database.set_record(&key, &seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn a_network_call_under_the_store_lock_panics() -> Result<(), String> {
        let root = std::env::temp_dir().join(format!("amh-outside-lock-{}", std::process::id()));
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        let settings = BTreeMap::from([("omnigent.url".to_owned(), "http://127.0.0.1:1".to_owned())]);
        let call = || std::panic::catch_unwind(|| crate::omnigent::api(&settings, "GET", "/v1/sessions/none", None));
        let lock = store.lock()?;
        assert!(call().is_err(), "the call went out under the lock");
        drop(lock);
        assert!(matches!(call(), Ok(Err(_))));
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn pending_blocks_migrate_once_and_stop_close_follow_the_queue()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "amh-blocks-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&root)?;
        let store = Store {
            root: root.clone(),
            state_dir: root.join("state"),
        };
        taskfile::write(&root.join("TODO.md"), "current:\nt.md\n\nprevious:\n")?;
        taskfile::write(
            &root.join("t.md"),
            "---\nstatus: running\nrunat: omnigent://worker\n---\n\n(pending)\nfirst\nsecond\n\n(pending)\nfirst\nsecond\n\n```\n(pending)\nexample\n```\n",
        )?;
        drop(store.lock()?);
        store.sync_files()?;
        let db = Database::open(&store.state_dir.join("amh.sqlite3"))?;
        let initial = db.pending_messages("block")?;
        assert_eq!(initial.len(), 2);
        assert_eq!(initial[0]["text"], "first\nsecond");
        assert_eq!(initial[1]["text"], "first\nsecond");
        assert!(taskfile::pending_blocks(&store.load("t.md")?.body).is_empty());
        assert!(store.load("t.md")?.body.contains("```\n(pending)\nexample"));
        drop(store.lock()?);
        store.sync_files()?;
        assert_eq!(db.pending_messages("block")?, initial);
        let failure =
            crate::agents::close_task(&BTreeMap::new(), &store, &crate::meant::Meant::of(&store.load("t.md")?), false, false, false);
        assert!(
            failure
                .err()
                .ok_or("closed despite queued blocks")?
                .contains("undelivered message")
        );
        let path = root.join("t.md");
        fs::write(
            &path,
            fs::read_to_string(&path)? + "\n(pending)\nnew typed request\n",
        )?;
        drop(store.lock()?);
        store.sync_files()?;
        assert_eq!(db.pending_messages("block")?.len(), 3);
        {
            let _lock = store.lock()?;
            let mut task = store.load("t.md")?;
            crate::guest::queue(&mut task, "guest_mail", "guest-1.txt");
            assert!(store.receive_mail("guest:guest_mail/guest-1.txt", &task)?);
            assert!(!store.receive_mail("guest:guest_mail/guest-1.txt", &task)?);
        }
        assert_eq!(store.queued_mail("t.md")?.len(), 4);
        assert!(
            db.pending_messages("block")?[3]["text"]
                .as_str()
                .ok_or("missing guest source")?
                .contains("guest_mail/guest-1.txt")
        );
        store.drop_queued_mail("t.md")?;
        assert!(store.queued_mail("t.md")?.is_empty());
        drop(store.lock()?);
        store.sync_files()?;
        assert!(db.pending_messages("block")?.is_empty());
        assert!(store.load("t.md")?.body.contains("new typed request"));
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn concurrent_record_migration_keeps_legacy_and_appended_lines()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "amh-records-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&root)?;
        let store = Store {
            root: root.clone(),
            state_dir: root.clone(),
        };
        Database::open(&root.join("amh.sqlite3"))?;
        fs::write(root.join("sent"), "legacy\n")?;
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| -> Result<(), String> {
            let mut writers = Vec::new();
            for writer in 0..4 {
                let store = &store;
                let barrier = &barrier;
                writers.push(scope.spawn(move || -> Result<(), String> {
                    barrier.wait();
                    for line in 0..20 {
                        store.append_record("sent", &format!("{writer}:{line}\n"))?;
                        Database::open(&store.state_dir.join("amh.sqlite3"))?.remember_ids(
                            "read",
                            &[writer * 20 + line],
                            150,
                        )?;
                    }
                    Ok(())
                }));
            }
            for writer in writers {
                writer.join().map_err(|_| "record writer panicked")??;
            }
            Ok(())
        })?;
        let text = store.record("sent")?;
        assert_eq!(text.lines().count(), 81);
        assert_eq!(
            text.lines()
                .gather::<std::collections::BTreeSet<_>>()
                .len(),
            81
        );
        assert!(text.starts_with("legacy\n"));
        let mut database = Database::open(&root.join("amh.sqlite3"))?;
        assert_eq!(database.remember_ids("read", &[], 150)?.len(), 80);
        assert_eq!(database.remember_ids("read", &[100], 3)?, vec![100, 79, 78]);
        assert!(!root.join("sent").exists());
        fs::write(root.join("sent"), "stale\n")?;
        assert_eq!(store.record("sent")?, text);
        fs::create_dir(root.join("unreadable"))?;
        assert!(store.record("unreadable").is_err());
        assert_eq!(
            Database::open(&root.join("amh.sqlite3"))?.record("unreadable")?,
            None
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn a_done_task_filed_by_hand_is_adopted_not_rewritten_at_the_root()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-adopt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root)?;
        let store = Store {
            root: root.clone(),
            state_dir: root.join("state"),
        };
        let text = "---\nstatus: done\nrunat: omnigent://worker\n---\n\nbody\n";
        taskfile::write(&root.join("t.md"), text)?;
        taskfile::write(&root.join("TODO.md"), "current:\n\nprevious:\n")?;
        fs::create_dir(root.join("190001"))?;
        taskfile::write(&root.join("190001").join("t.md"), text)?;
        drop(store.lock()?);
        store.sync_files()?;
        assert!(!root.join("t.md").exists(), "root copy removed");
        fs::remove_file(root.join("190001").join("t.md"))?;
        fs::create_dir_all(root.join("190001"))?;
        // A closed task's file is repaired by the hourly full pass; force one.
        Database::open(&store.state_dir.join("amh.sqlite3"))?.set_record("export:full_at", "0")?;
        drop(store.lock()?);
        store.sync_files()?;
        assert!(
            root.join("190001").join("t.md").exists(),
            "exported to the filed folder"
        );
        assert!(!root.join("t.md").exists(), "not recreated at the root");
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn a_root_copy_equal_to_the_committed_version_is_recognized() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-committed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root)?;
        let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(&root).args(args).output();
        git(&["init", "-q"])?;
        fs::write(root.join("t.md"), "old\n")?;
        git(&["add", "t.md"])?;
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "x"])?;
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        assert!(store.committed_copy("t.md"));
        fs::write(root.join("t.md"), "edited\n")?;
        assert!(!store.committed_copy("t.md"));
        assert!(!store.committed_copy("absent.md"));
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn a_done_task_moves_to_its_month_folder_and_back_when_reopened()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-month-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root)?;
        let store = Store {
            root: root.clone(),
            state_dir: root.join("state"),
        };
        taskfile::write(
            &root.join("t.md"),
            "---\nstatus: running\nrunat: omnigent://worker\n---\n\nbody\n",
        )?;
        taskfile::write(&root.join("TODO.md"), "current:\n\nprevious:\n")?;
        drop(store.lock()?);
        store.sync_files()?;
        let lock = store.lock()?;
        let mut task = store.load("t.md")?;
        crate::tasks::set_status(&mut task, "done", None)?;
        store.save(&task)?;
        drop(lock);
        store.sync_files()?;
        let month = chrono::Utc::now().format("%Y%m").to_string();
        assert!(!root.join("t.md").exists() && root.join(&month).join("t.md").is_file());
        drop(store.lock()?);
        store.sync_files()?;
        assert!(!root.join("t.md").exists(), "stays filed across exports");
        let lock = store.lock()?;
        let mut task = store.load("t.md")?;
        crate::tasks::set_status(&mut task, "running", None)?;
        store.save(&task)?;
        drop(lock);
        store.sync_files()?;
        assert!(root.join("t.md").is_file() && !root.join(&month).join("t.md").exists());
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    fn month_store(tag: &str) -> Result<(PathBuf, Store), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root)?;
        taskfile::write(
            &root.join("t.md"),
            "---\nstatus: running\nrunat: omnigent://worker\n---\n\nbody\n",
        )?;
        taskfile::write(&root.join("TODO.md"), "current:\n\nprevious:\n")?;
        let store = Store {
            root: root.clone(),
            state_dir: root.join("state"),
        };
        drop(store.lock()?);
        store.sync_files()?;
        Ok((root, store))
    }

    fn close(store: &Store) -> Result<(), Box<dyn std::error::Error>> {
        let lock = store.lock()?;
        let mut task = store.load("t.md")?;
        crate::tasks::set_status(&mut task, "done", None)?;
        store.save(&task)?;
        drop(lock);
        store.sync_files()?;
        Ok(())
    }

    #[test]
    fn a_line_typed_into_a_closed_task_survives_the_next_save()
    -> Result<(), Box<dyn std::error::Error>> {
        let (root, store) = month_store("month-typed")?;
        close(&store)?;
        let month = chrono::Utc::now().format("%Y%m").to_string();
        let path = root.join(&month).join("t.md");
        let typed = fs::read_to_string(&path)? + "a line the human typed\n";
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&path, typed)?;
        let lock = store.lock()?;
        let mut task = store.load("t.md")?;
        task.body += "\n(note)\n";
        store.save(&task)?;
        drop(lock);
        store.sync_files()?;
        let text = fs::read_to_string(&path)?;
        assert!(
            text.contains("a line the human typed") && text.contains("(note)"),
            "{text}"
        );
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn the_month_is_when_the_task_became_done_not_the_file_time()
    -> Result<(), Box<dyn std::error::Error>> {
        let (root, store) = month_store("month-event")?;
        let mut db = Database::open(&store.state_dir.join("amh.sqlite3"))?;
        db.commit(&[], &[serde_json::json!({"time": "2026-08-03T10:00:00+00:00", "actor": "x", "kind": "agent record changed", "subject": "t.md", "data": {"status": "done", "address": "a"}})])?;
        assert_eq!(store.done_month(&db, "t.md", &mut None), "202608");
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .env("GIT_COMMITTER_DATE", "2026-05-02T00:00:00Z")
                .env("GIT_AUTHOR_DATE", "2026-05-02T00:00:00Z")
                .output()
        };
        git(&["init", "-q"])?;
        git(&["add", "t.md"])?;
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e.invalid",
            "commit",
            "-qm",
            "x",
        ])?;
        assert_eq!(
            store.done_month(&db, "other.md", &mut None),
            chrono::Utc::now().format("%Y%m").to_string()
        );
        assert_eq!(
            store.done_month(&db, "t.md", &mut None),
            "202608",
            "events win over git"
        );
        db.commit(&[], &[])?;
        let git_only = Store {
            root: root.clone(),
            state_dir: root.join("none"),
        };
        let empty = Database::open(&root.join("empty.sqlite3"))?;
        assert_eq!(git_only.done_month(&empty, "t.md", &mut None), "202605");
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn a_name_collision_in_the_month_folder_leaves_the_task_at_the_root_and_reports()
    -> Result<(), Box<dyn std::error::Error>> {
        let (root, store) = month_store("month-collide")?;
        let month = chrono::Utc::now().format("%Y%m").to_string();
        fs::create_dir(root.join(&month))?;
        fs::write(root.join(&month).join("t.md"), "different\n")?;
        close(&store)?;
        assert!(root.join("t.md").is_file());
        assert_eq!(
            fs::read_to_string(root.join(&month).join("t.md"))?,
            "different\n"
        );
        assert!(store.record("filing-problems")?.contains("already exists"));
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn a_root_edit_of_a_filed_task_is_reported_and_month_tasks_survive_reinit()
    -> Result<(), Box<dyn std::error::Error>> {
        let (root, store) = month_store("month-stray")?;
        close(&store)?;
        let month = chrono::Utc::now().format("%Y%m").to_string();
        fs::write(root.join("t.md"), "stray\n")?;
        // A closed task's stray root copy is found by the hourly full pass; force one.
        Database::open(&store.state_dir.join("amh.sqlite3"))?.set_record("export:full_at", "0")?;
        drop(store.lock()?);
        store.sync_files()?;
        assert!(
            store
                .record("filing-problems")?
                .contains("edited at the root")
        );
        assert!(root.join(&month).join("t.md").is_file());
        fs::remove_file(root.join("t.md"))?;
        // Losing the database re-imports the filed task from its month folder.
        fs::remove_file(store.state_dir.join("amh.sqlite3"))?;
        drop(store.lock()?);
        store.sync_files()?;
        assert_eq!(store.load("t.md")?.status(), "done");
        assert!(root.join(&month).join("t.md").is_file() && !root.join("t.md").exists());
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn human_items_of_a_new_secondary_machine_start_after_every_number_named_before() -> Result<(), String> {
        let named = Task::parse("a.md", "---\nstatus: blocked\nrunat: omnigent://a\nblocked_on: human.md#35\n---\nsee human.md#7 and human.md#x\n")?;
        let human = Task::parse("human.md", "---\nstatus: long_running\nrunat: retired\n---\nhuman.md#900\n")?;
        assert_eq!(fresh_human(&[named, human])?.field("request_next"), Some("36"));
        assert_eq!(fresh_human(&[])?.field("request_next"), Some("1"));
        Ok(())
    }

    #[test]
    fn a_start_goes_on_with_a_task_file_unknown_here() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-start-unknown-{}", std::process::id()));
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        std::fs::create_dir_all(&store.state_dir)?;
        std::fs::create_dir_all(root.join("202612"))?;
        drop(store.lock()?);
        let env = root.join("zulip.env");
        std::fs::write(&env, "ZULIP_SITE=https://example.invalid\nZULIP_BOT_EMAIL=here-bot@example.invalid\nZULIP_BOT_API_KEY=x\n")?;
        let settings = [("zulip.agent_stream", "agents".to_owned()), ("zulip.env_file", env.display().to_string()), ("zulip.retired_machines", "gone".to_owned())].map(|(key, value)| (key.to_owned(), value)).into();
        assert_eq!(crate::remote::machine(&settings).as_deref(), Some("here"));
        let text = |status: &str, machine: &str| format!("---\nversion: v1.0.0\nstatus: {status}\nrunat: omnigent://old\nmachine: {machine}\npending_task_items: []\n---\nold history\n");
        store.adopt(&settings, "none.md")?;
        assert!(!store.contains("none.md")?);
        for (file, content, said) in [("live.md", text("running", "far"), "close it there first"), ("note.md", "a note\n".to_owned(), "not a task file")] {
            std::fs::write(root.join(file), &content)?;
            assert!(store.adopt(&settings, file).is_err_and(|why| why.contains(said)), "{file}");
            assert!(!store.contains(file)?);
            assert_eq!(std::fs::read_to_string(root.join(file))?, content);
        }
        std::fs::write(root.join("lost.md"), text("running", "gone"))?;
        std::fs::write(root.join("202612/shut.md"), text("done", "far"))?;
        for name in ["lost.md", "shut.md"] {
            store.adopt(&settings, name)?;
            let mut task = store.load(name)?;
            crate::work::record_start(&mut task, &[("status".to_owned(), "running".to_owned()), ("machine".to_owned(), "here".to_owned())], "omnigent://new", "claude", "new request\n");
            store.save(&task)?;
            store.sync_files()?;
            let kept = std::fs::read_to_string(root.join(name))?;
            assert!(kept.contains("old history") && kept.contains("new request") && kept.contains("omnigent://new"), "{kept}");
        }
        assert!(!root.join("202612/shut.md").exists(), "one file per task");
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn a_task_closed_on_another_machine_is_closed_here_too() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-follow-{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()));
        fs::create_dir_all(root.join("202612"))?;
        let pair = |key: &str, value: &str| (key.to_owned(), value.to_owned());
        let env = root.join("zulip.env");
        fs::write(&env, "ZULIP_SITE=https://example.invalid\nZULIP_BOT_EMAIL=alpha-bot@example.invalid\nZULIP_BOT_API_KEY=x\n")?;
        super::set_here(&[pair("zulip.agent_stream", "agents"), pair("zulip.env_file", &env.to_string_lossy())].into());
        assert!(super::elsewhere_named("a"), "this machine has a name");
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        let text = |status: &str, machine: &str, body: &str| format!("---\nstatus: {status}\nrunat: omnigent://a\nmachine: {machine}\npending_task_items: []\n---\n{body}\n");
        for (name, machine) in [("far.md", "a"), ("grows.md", "a"), ("here.md", "alpha")] {
            fs::write(root.join(name), text("running", machine, "work"))?;
        }
        drop(store.lock()?);
        store.sync_files()?;
        assert_eq!(store.active()?.len(), 3);
        // The other machine closes one and writes to another; the files come with a git pull.
        fs::remove_file(root.join("far.md"))?;
        fs::write(root.join("202612/far.md"), text("done", "a", "work"))?;
        fs::write(root.join("grows.md"), text("running", "a", "work\nmore"))?;
        fs::write(root.join("here.md"), text("done", "alpha", "work"))?;
        for _ in 0..2 {
            store.follow_other_machines()?;
            store.sync_files()?;
            let open: Vec<String> = store.active()?.into_iter().map(|task| task.name).gather();
            assert_eq!(open, ["grows.md", "here.md"], "a header typed into this machine's own file changes nothing");
            assert_eq!(store.load("grows.md")?.body.matches("more").count(), 1);
            assert_eq!(fs::read_to_string(root.join("202612/far.md"))?, text("done", "a", "work"), "the other machine's file is only read");
            assert!(!root.join("far.md").exists());
        }
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn a_reopened_task_returns_to_the_other_machines_active_list() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-reopen-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let here = |machine: &str| -> std::io::Result<()> {
            let env = root.join(format!("{machine}.env"));
            fs::write(&env, format!("ZULIP_SITE=https://example.invalid\nZULIP_BOT_EMAIL={machine}-bot@example.invalid\nZULIP_BOT_API_KEY=x\n"))?;
            super::set_here(&[("zulip.agent_stream".into(), "agents".into()), ("zulip.env_file".into(), env.to_string_lossy().into_owned())].into());
            Ok(())
        };
        let owner = Store { root: root.clone(), state_dir: root.join("owner") };
        let reader = Store { root: root.clone(), state_dir: root.join("reader") };
        fs::write(root.join("work.md"), "---\nstatus: running\nmachine: owner\nrunat: omnigent://a\npending_task_items: []\n---\n")?;
        here("reader")?;
        drop(reader.lock()?);
        here("owner")?;
        drop(owner.lock()?);
        for status in ["done", "running"] {
            here("owner")?;
            let lock = owner.lock()?;
            let mut task = owner.load("work.md")?;
            crate::tasks::set_status(&mut task, status, None)?;
            owner.save(&task)?;
            drop(lock);
            owner.sync_files()?;
            assert_eq!(root.join("work.md").exists(), status == "running");
            here("reader")?;
            reader.follow_other_machines()?;
            assert_eq!(reader.load("work.md")?.status(), status);
            if status == "done" {
                fs::write(root.join("work.md"), "---\nstatus: running\nmachine: owner\nrunat: omnigent://old\n---\n")?;
                reader.follow_other_machines()?;
                assert_eq!(reader.load("work.md")?.status(), "done", "a stray copy cannot reopen a filed task");
                fs::remove_file(root.join("work.md"))?;
            }
        }
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn a_task_closed_here_and_opened_on_another_machine_is_that_machines() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-went-over-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let env = root.join("zulip.env");
        fs::write(&env, "ZULIP_SITE=https://example.invalid\nZULIP_BOT_EMAIL=beta-bot@example.invalid\nZULIP_BOT_API_KEY=x\n")?;
        super::set_here(&[("zulip.agent_stream".into(), "agents".into()), ("zulip.env_file".into(), env.to_string_lossy().into_owned())].into());
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        let text = |status: &str, machine: &str| format!("---\nstatus: {status}\nrunat: omnigent://{machine}\nmachine: {machine}\npending_task_items: []\n---\n");
        for name in ["moved.md", "stays.md"] {
            fs::write(root.join(name), text("running", "beta"))?;
        }
        drop(store.lock()?);
        let lock = store.lock()?;
        for name in ["moved.md", "stays.md"] {
            let mut task = store.load(name)?;
            crate::tasks::set_status(&mut task, "done", None)?;
            store.save(&task)?;
        }
        drop(lock);
        store.sync_files()?;
        assert!(!root.join("moved.md").exists(), "its closed copy is in a month folder");
        // The other machine's file comes with a git pull; a file that still names this machine changes nothing.
        fs::write(root.join("moved.md"), text("running", "alpha"))?;
        fs::write(root.join("stays.md"), text("running", "beta"))?;
        for _ in 0..2 {
            store.follow_other_machines()?;
            let moved = store.load("moved.md")?;
            assert_eq!((moved.status(), moved.address()), ("running", "omnigent://alpha"));
            assert!(super::elsewhere(&moved), "messages in its thread are the other machine's");
            assert_eq!(store.load("stays.md")?.status(), "done");
            store.sync_files()?;
            assert_eq!(fs::read_to_string(root.join("moved.md"))?, text("running", "alpha"), "the other machine's file is only read");
        }
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn a_first_import_leaves_every_file_as_and_where_it_is_until_its_task_changes() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-first-{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()));
        for month in ["202608", "202610"] {
            fs::create_dir_all(root.join(month))?;
        }
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        // Header lines in an unusual order, a filed task that is not done, and a report that shares a filed task's name.
        let files = [
            ("a.md", "---\npending_task_items: []\nrunat: retired\nstatus: running\n---\nbody\n"),
            ("202608/closed.md", "---\nstatus: closed\nrunat: retired\n---\nbody\n"),
            ("202608/audit.md", "# A report\n\nnot a task\n"),
            ("202610/audit.md", "---\nstatus: done\nrunat: retired\n---\nthe task\n"),
        ];
        for (name, text) in files {
            fs::write(root.join(name), text)?;
        }
        drop(store.lock()?);
        for _ in 0..2 {
            Database::open(&store.state_dir.join("amh.sqlite3"))?.set_record("export:deep_at", "0")?;
            store.sync_files()?;
            for (name, text) in files {
                assert_eq!(fs::read_to_string(root.join(name)).ok().as_deref(), Some(text), "{name}");
            }
            assert!(!root.join("closed.md").exists() && !root.join("audit.md").exists());
        }
        assert_eq!(store.load("audit.md")?.status(), "done");
        // A task that changes here is written again.
        let mut task = store.load("a.md")?;
        task.body.push_str("more\n");
        store.save(&task)?;
        store.sync_files()?;
        assert!(fs::read_to_string(root.join("a.md"))?.contains("more"));
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn a_secondary_machine_neither_writes_nor_takes_in_the_shared_human_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "amh-secondary-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&root)?;
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        let human = root.join(crate::tasks::HUMAN_TASK);
        let local = "---\nstatus: long_running\nrunat: retired\n---\n\nlocal human item 7\n";
        taskfile::write(&human, local)?;
        taskfile::write(&root.join("TODO.md"), "current:\n\nprevious:\n")?;
        drop(store.lock()?);
        store.sync_files()?;
        set_secondary(true);
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            // A git sync brings the main machine's copy; it is neither taken in nor overwritten, however often amh exports.
            let main_copy = "---\nstatus: long_running\nrunat: retired\n---\n\nmain item 4\nmain item 27\n";
            fs::write(&human, main_copy)?;
            for _ in 0..3 {
                let lock = store.lock()?;
                let mut task = store.load(crate::tasks::HUMAN_TASK)?;
                task.body.push_str("local item 8\n");
                store.save(&task)?;
                drop(lock);
                store.sync_files()?;
                assert_eq!(fs::read_to_string(&human)?, main_copy, "the shared file is untouched, never deleted");
            }
            let kept = store.load(crate::tasks::HUMAN_TASK)?.body;
            assert!(kept.contains("local human item 7") && kept.contains("local item 8"), "local items stay in the database");
            assert!(!kept.contains("main item"), "the main machine's lines are not taken in as typing");
            Ok(())
        })();
        set_secondary(false);
        result?;
        // As the main machine, amh writes the file again from its database.
        store.save(&store.load(crate::tasks::HUMAN_TASK)?)?;
        store.sync_files()?;
        let _ = fs::read_to_string(&human)?;
        assert!(not_exported("TODO.md") && !not_exported(crate::tasks::HUMAN_TASK));
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn the_main_machine_is_the_configured_one_and_standalone_counts_as_main() {
        let none = BTreeMap::new();
        assert!(!secondary(&none), "missing configuration: standalone, main");
        let mut empty = BTreeMap::new();
        empty.insert("zulip.main_bot".to_owned(), String::new());
        assert!(!secondary(&empty));
        let dir = std::env::temp_dir().join(format!("amh-main-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let env = dir.join("zulip.env");
        let _ = fs::write(&env, "ZULIP_SITE=https://example.invalid\nZULIP_BOT_EMAIL=beta-bot@example.invalid\nZULIP_BOT_API_KEY=x\n");
        let with = |main: &str, file: &str| {
            let mut v = BTreeMap::new();
            v.insert("zulip.main_bot".to_owned(), main.to_owned());
            v.insert("zulip.env_file".to_owned(), file.to_owned());
            v
        };
        let env_s = env.display().to_string();
        assert!(secondary(&with("main-bot@example.invalid", &env_s)), "another machine's bot is main");
        assert!(!secondary(&with("beta-bot@example.invalid", &env_s)), "this machine's own bot is main");
        assert!(!secondary(&with("main-bot@example.invalid", "/nonexistent/amh-test.env")), "an unreadable bot counts as main");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_line_typed_into_a_task_file_survives_the_next_export()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "amh-typed-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&root)?;
        let store = Store {
            root: root.clone(),
            state_dir: root.join("state"),
        };
        taskfile::write(
            &root.join("t.md"),
            "---\nstatus: running\nrunat: omnigent://worker\n---\n\nbody\n",
        )?;
        taskfile::write(&root.join("TODO.md"), "current:\n\nprevious:\n")?;
        drop(store.lock()?);
        store.sync_files()?;
        let path = root.join("t.md");
        fs::write(&path, fs::read_to_string(&path)? + "typed by a manager\n")?;
        let lock = store.lock()?;
        let mut task = store.load("t.md")?;
        task.fields.push(("tool".to_owned(), "codex".to_owned()));
        store.save(&task)?;
        drop(lock);
        store.sync_files()?;
        let text = fs::read_to_string(&path)?;
        assert!(text.contains("typed by a manager") && text.contains("tool: codex"));
        assert_eq!(text.matches("typed by a manager").count(), 1);
        drop(store.lock()?);
        store.sync_files()?;
        assert_eq!(fs::read_to_string(&path)?, text);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn a_human_message_is_queued_once_on_its_own_channel() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = std::env::temp_dir().join(format!(
            "amh-queue-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&root)?;
        let store = Store {
            root: root.clone(),
            state_dir: root.join("state"),
        };
        taskfile::write(
            &root.join("t.md"),
            "---\nstatus: running\nrunat: omnigent://worker\n---\n\nbody\n",
        )?;
        taskfile::write(&root.join("TODO.md"), "current:\n\nprevious:\n")?;
        let _lock = store.lock()?;
        let mut task = store.load("t.md")?;
        task.body = crate::decide::queued(&task.body, "m-1.txt");
        assert!(store.queue_mail(Some("k"), &task, "m-1.txt")?);
        assert!(!store.queue_mail(Some("k"), &task, "m-1.txt")?);
        assert!(store.queue_mail(None, &task, "m-2.txt")?);
        let database = Database::open(&store.state_dir.join("amh.sqlite3"))?;
        assert!(database.pending_messages("agent")?.is_empty());
        let queued = database.pending_messages("human")?;
        assert_eq!(queued.len(), 2);
        assert_eq!(queued[0]["target"], "t.md");
        assert_eq!(queued[0]["text"], "m-1.txt");
        assert!(
            store
                .load("t.md")?
                .body
                .ends_with("(record and delegate manager_mail/m-1.txt)\n")
        );
        store.drop_queued_mail("t.md")?;
        assert!(store.queued_mail("t.md")?.is_empty());
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    /// `at`, `named`, `agent_addresses`, `not_done` and `for_each` give what reading every task gives.
    fn same_as_reading_all(store: &Store) -> Result<usize, Box<dyn std::error::Error>> {
        let all = store.all()?;
        let shown = |tasks: Vec<&Task>| tasks.iter().map(|t| (t.name.clone(), t.render())).gather::<Vec<_>>();
        let mut addresses: BTreeSet<&str> = all.iter().map(Task::address).gather();
        addresses.insert("omnigent://nobody");
        for address in &addresses {
            let found = store.at(address)?;
            assert_eq!(shown(found.iter().gather()), shown(all.iter().filter(|t| t.address() == *address).gather()), "{address}");
        }
        let mut names: BTreeSet<&str> = all.iter().map(|t| t.name.as_str()).gather();
        names.add_all(["no such task.md", "TODO.md"]);
        assert_eq!(shown(store.named(&names)?.iter().gather()), shown(all.iter().gather()));
        let expected: BTreeSet<String> = crate::decide::agent_addresses(&all).into_iter().map(str::to_owned).gather();
        assert_eq!(store.agent_addresses()?, expected);
        let not_done: Vec<&Task> = all.iter().filter(|t| t.status() != "done").gather();
        // As stored: a long task has a marker field instead of its older body.
        let head = |tasks: Vec<&Task>| {
            let fields = |t: &Task| t.fields.iter().filter(|(key, _)| key != "older_body_bytes").cloned().gather::<Vec<_>>();
            tasks.iter().map(|t| (t.name.clone(), fields(t), t.items.clone())).gather::<Vec<_>>()
        };
        assert_eq!(head(store.not_done()?.iter().gather()), head(not_done));
        let mut each = Vec::new();
        store.for_each(|task| {
            each.push(task);
            Ok(())
        })?;
        assert_eq!(head(each.iter().gather()), head(all.iter().gather()));
        Ok(all.len())
    }

    #[test]
    fn tasks_found_by_address_or_name_are_those_among_all() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-store-at-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root)?;
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        let long = "an old line\n".repeat(20_000);
        for (name, status, runat, body) in [
            ("a.md", "running", "omnigent://a", "runat: omnigent://b\n"),
            ("b.md", "done", "omnigent://a", "closed"),
            ("c.md", "blocked", "'it''s: quoted'", ""),
            ("d.md", "long_running", "\"double: quoted\"", ""),
            ("e.md", "closed", "omnigent://e", ""),
            ("f.md", "running", "retired", ""),
            ("g.md", "done", "omnigent://g", "status: running\n"),
            ("h.md", "running", "omnigent://h", long.as_str()),
            ("i.md", "running", "''", "mentions omnigent://a"),
        ] {
            taskfile::write(&root.join(name), &format!("---\nstatus: {status}\nrunat: {runat}\n---\n\n{body}"))?;
        }
        taskfile::write(&root.join("TODO.md"), "current:\n\nprevious:\n")?;
        drop(store.lock()?);
        store.compact_rows(9)?;
        assert_eq!(same_as_reading_all(&store)?, 9);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    /// The same on a copy of a real store: `AMH_STORE_COPY=FOLDER_WITH_amh.sqlite3 cargo test --release real_store -- --ignored`.
    #[test]
    #[ignore = "needs a copy of a real store"]
    fn a_copy_of_a_real_store_reads_the_same() -> Result<(), Box<dyn std::error::Error>> {
        let folder = PathBuf::from(std::env::var("AMH_STORE_COPY")?);
        let n = same_as_reading_all(&Store { root: folder.join("root"), state_dir: folder })?;
        eprintln!("{n} tasks compared");
        Ok(())
    }

    #[test]
    fn migration_transfer_and_export_repair_preserve_database_authority()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "amh-store-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&root)?;
        let store = Store {
            root: root.clone(),
            state_dir: root.join("state"),
        };
        let text = "---\nstatus: running\nrunat: omnigent://worker\npending_task_items:\n  - implement SQLite\n---\n\noriginal body\n";
        taskfile::write(&root.join("source.md"), text)?;
        taskfile::write(
            &root.join("target.md"),
            &text
                .replace("worker", "target")
                .replace("implement SQLite", "verify migration"),
        )?;
        taskfile::write(&root.join("TODO.md"), "current:\n\nprevious:\n")?;
        let lock = store.lock()?;
        let mut source = store.load("source.md")?;
        let mut target = store.load("target.md")?;
        let request_id = requests::sync(&mut source)?[0].id.clone();
        requests::transfer(&mut source, &mut target, &request_id)?;
        source.body = "source after transfer\n".to_owned();
        target.body = "target after transfer\n".to_owned();
        store.save_transfer(&source, &target)?;
        store.write("TODO.md", "current:\n- target\n\nprevious:\n")?;
        let expected_source = store.load("source.md")?.render();
        let expected_target = store.load("target.md")?.render();
        drop(lock);
        store.sync_files()?;
        fs::write(root.join("source.md"), "interrupted export")?;
        fs::remove_file(root.join("target.md"))?;
        fs::write(root.join("TODO.md"), "stale task list")?;
        assert_eq!(store.load("source.md")?.render(), expected_source);
        assert_eq!(store.load("target.md")?.render(), expected_target);
        assert_eq!(store.all()?.len(), 2);
        assert!(requests::read(&store.load("source.md")?)?.is_empty());
        assert!(
            requests::read(&store.load("target.md")?)?
                .iter()
                .any(|request| request.id == request_id)
        );
        store.sync_files()?;
        let lock = store.lock()?;
        assert_eq!(fs::read_to_string(root.join("source.md"))?, expected_source);
        assert_eq!(fs::read_to_string(root.join("target.md"))?, expected_target);
        // The task list lives in the database only; amh no longer writes TODO.md, so a stray file stays as it was.
        assert_eq!(fs::read_to_string(root.join("TODO.md"))?, "stale task list");
        assert_eq!(store.list()?, "current:\n- target\n\nprevious:\n");
        let database = store.database()?.ok_or("database was not initialized")?;
        assert!(!database.events()?.is_empty());
        let baseline = database.pending_messages("agent")?.len();
        let mut source = store.load("source.md")?;
        requests::queue(&mut source, "target.md", "repeat")?;
        store.save(&source)?;
        requests::queue(&mut source, "target.md", "repeat")?;
        store.save(&source)?;
        assert_eq!(database.pending_messages("agent")?.len(), baseline + 2);
        drop(database);
        drop(lock);
        store.sync_files()?;
        assert!(fs::read_to_string(root.join("amh_views/events.md"))?.contains("message queued"));
        fs::remove_dir_all(root)?;
        Ok(())
    }
}

/// The inode of `path`, 0 when it does not exist.
fn inode(path: &std::path::Path) -> u64 {
    fs::metadata(path).map_or(0, |meta| std::os::unix::fs::MetadataExt::ino(&meta))
}

/// A file's modification time (ns) and size, as `MTIME:SIZE`; `None` when it cannot be read.
fn file_stamp(path: &std::path::Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let at = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(format!("{}:{}", at.as_nanos(), meta.len()))
}
