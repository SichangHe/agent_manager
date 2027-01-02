//! The agents of tasks, end to end: start one on a task, find the ones in trouble, close a task, replace a manager.
//!
//! The decisions and texts are the pure functions of `work`; this module does the input and output around them.

use crate::shared::{AddAll as _, GatherExt as _};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::meant::{Confirmed, Meant};
use crate::store::Store;
use crate::tasks::Task;
use crate::work::{self, Problem};
use crate::{mail, omnigent, settings, taskfile};

const GUIDE_WAIT: Duration = Duration::from_secs(30);
const PROMPT_WAIT: Duration = Duration::from_secs(90);

type Settings = BTreeMap<String, String>;

/// An agent to start on the task file `name`: `fields` and `record` go into the task file, `request` ends its first prompt.
/// Task field: the human or a manager asked for Codex by name, so amh neither refuses it while Claude has quota nor moves it back to Claude.
pub const CODEX_ASKED: &str = "codex_asked";

pub struct Start<'a> {
    pub name: &'a str,
    /// The agent it takes the task over from; `None`: the task is new, and an existing one refuses the start.
    pub over: Option<&'a Meant>,
    pub fields: &'a [(String, String)],
    pub tool: &'a str,
    pub model: &'a str,
    pub effort: &'a str,
    pub workdir: &'a str,
    /// The setting with the command that prints its instructions.
    pub guide: &'a str,
    pub request: &'a str,
    pub record: &'a str,
}

/// A task to create or reuse, with the agent to start on it; `None` takes the default.
///
/// `email` and `lines` name the stored human email lines that caused the task; they are quoted to the agent.
pub struct NewTask<'a> {
    pub name: &'a str,
    pub workdir: &'a str,
    pub goal: &'a str,
    pub manager: &'a str,
    pub tool: Option<&'a str>,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub as_manager: bool,
    pub long_running: bool,
    pub email: Option<&'a str>,
    pub lines: Option<&'a str>,
    /// Proxy account group the agent may use; `none` unpins.
    pub account: Option<&'a str>,
}

/// The active tasks whose agent is gone, failed, stuck, or idle with open items, each with its evidence.
pub fn problems(
    settings: &Settings,
    store: &Store,
) -> Result<Vec<(Task, Problem, String)>, String> {
    let mut found = Vec::new();
    for task in store.active()? {
        // Another machine checks and revives its own agents.
        if !work::expects_agent(&task) || crate::remote::task_elsewhere(settings, &task) || crate::remote::task_retired(settings, &task) {
            continue;
        }
        // Waiting for quota on purpose: no reminder, revival or stall count.
        if crate::quota_pause::waiting(task.address()).is_some() {
            continue;
        }
        let (state, evidence) = omnigent::status(settings, task.address());
        if let Some(problem) = work::problem_of(&task, state) {
            found.push((task, problem, evidence));
        }
    }
    Ok(found)
}

#[test]
fn queued_messages_follow_the_same_conversation_after_a_move() -> Result<(), Box<dyn std::error::Error>> {
    let (store, _) = moving_task("follow")?;
    let old = "omnigent://old";
    let new = "omnigent://new";
    assert!(repoint(&store, &Meant::of(&store.load("a.md")?), new)?);
    assert_eq!(crate::renew::follow(&store, old).as_deref(), Some(new));
    std::fs::remove_dir_all(store.root)?;
    Ok(())
}

/// Record that the agent of task `name` moved from `old` to `new`, for the task and its workers; false when its agent changed meanwhile.
fn repoint(store: &Store, meant: &Meant, new: &str) -> Result<bool, String> {
    let lock = store.lock()?;
    let _site = crate::store::Phase::new("agents.line94");
    let old = meant.address();
    let Ok(fresh) = meant.confirm(store, &lock) else { return Ok(false) };
    let mut fresh = fresh.into_task();
    if crate::renew::pending(store, old)? || crate::renew::starting(store, old)? {
        return Ok(false);
    }
    let session = new.strip_prefix(omnigent::PREFIX).unwrap_or(new);
    for (key, value) in &mut fresh.fields {
        match key.as_str() {
            "runat" => *value = new.to_owned(),
            "session_id" => *value = session.to_owned(),
            _ => {}
        }
    }
    store.save_move(&fresh, old)?;
    // A stopped mark moves with the agent: remember it at the new address.
    if fresh.field("agent_stopped") == Some("true")
        && let Some(database) = store.database()?
    {
        database.set_record(&format!("stopped:{new}"), "1")?;
    }
    store.place(&fresh)?;
    for report in work::repointed(store.active()?, old, new) {
        store.save(&report)?;
    }
    Ok(true)
}

#[cfg(test)]
fn moving_task(label: &str) -> Result<(Store, Settings), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("amh-move-{label}-{}", std::process::id()));
    let store = Store { root: root.clone(), state_dir: root.join("state") };
    std::fs::create_dir_all(&store.state_dir)?;
    drop(store.lock()?);
    crate::database::Database::open(&store.state_dir.join("amh.sqlite3"))?;
    store.save(&Task::parse("a.md", "---\nstatus: running\nmachine: away\nrunat: omnigent://old\npending_task_items: []\n---\n")?)?;
    Ok((store, Settings::from([("omnigent.url".into(), "http://127.0.0.1:1".into())])))
}

#[test]
fn only_the_owning_machine_may_move_an_agent() -> Result<(), Box<dyn std::error::Error>> {
    let (store, mut settings) = moving_task("elsewhere")?;
    let bot = store.root.join("bot");
    std::fs::write(&bot, "ZULIP_BOT_EMAIL=here-bot@test.invalid\nZULIP_BOT_API_KEY=fake\nZULIP_SITE=https://test.invalid\n")?;
    settings.insert("zulip.env_file".into(), bot.display().to_string());
    settings.insert("zulip.agent_stream".into(), "agents".into());
    let error = move_to_meta_harness(&settings, &store, &Meant::of(&store.load("a.md")?)).unwrap_err();
    assert!(error.contains("machine away"), "{error}");
    std::fs::remove_dir_all(store.root)?;
    Ok(())
}

#[test]
fn exceptions_keep_managers_guests_and_named_tasks_off_meta_harness() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("amh-except-{}", std::process::id()));
    let configured = |except: Option<&str>| -> Settings {
        let mut all = vec![("launch.harness", "meta_harness".to_owned()), ("work_logs", root.join("r").display().to_string()), ("state_dir", root.join("s").display().to_string()), ("meta_harness.dir", root.join("mh").display().to_string())];
        all.add_all(except.map(|list| ("launch.harness_except", list.to_owned())));
        all.into_iter().map(|(key, value)| (key.to_owned(), value)).gather()
    };
    fs::create_dir_all(root.join("r"))?;
    fs::create_dir_all(root.join("s"))?;
    fs::create_dir_all(root.join("mh/agents/aa"))?;
    let on = configured(Some("vault.md, mail_*"));
    let store = Store { root: root.join("r"), state_dir: root.join("s") };
    store.save(&Task::parse("guest_ann.md", "---\nstatus: running\nrunat: omnigent://ee\n---\n")?)?;
    let goes = |settings: &Settings, name: &str, fields: &[(&str, &str)], previous: Option<&str>| {
        let fields: Vec<(String, String)> = fields.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).gather();
        let start = Start { name, over: None, fields: &fields, tool: "claude", model: "", effort: "", workdir: "", guide: "", request: "", record: "" };
        let previous = previous.map(|at| Task::parse(name, &format!("---\nstatus: running\nis_manager: true\nrunat: omnigent://{at}\n---\n"))).transpose()?;
        on_meta_harness(settings, &store, &start, previous.as_ref())
    };
    assert!(goes(&on, "work.md", &[("managerat", "omnigent://bb")], None)?);
    assert!(!goes(&on, "vault.md", &[], None)?);
    assert!(!goes(&on, "mail_intake.md", &[], None)?);
    assert!(!goes(&on, "boss.md", &[("is_manager", "true")], None)?);
    assert!(!goes(&on, "guest_bob.md", &[], None)?);
    // Without the setting a replaced manager would go there, with it each replacement stays where the last agent ran.
    assert!(goes(&configured(None), "boss.md", &[], Some("bb"))?);
    assert!(!goes(&on, "boss.md", &[], Some("bb"))?);
    assert!(goes(&on, "boss.md", &[], Some("aa"))?);
    assert!(goes(&configured(Some("")), "vault.md", &[], None)?);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn a_copied_conversation_names_itself_and_keeps_every_line() -> Result<(), Box<dyn std::error::Error>> {
    let (from, to) = (std::env::temp_dir().join(format!("amh-copy-{}", std::process::id())), std::env::temp_dir().join(format!("amh-copy-{}-to", std::process::id())));
    // A conversation may quote its own file; what was said stays.
    std::fs::write(&from, "{\"sessionId\":\"aa\",\"text\":\"see aa.jsonl: {\\\"sessionId\\\":\\\"aa\\\"}\"}\n{\"sessionId\":\"other\"}\n")?;
    copy_conversation(&from, "aa", &to, "bb")?;
    assert_eq!(std::fs::read_to_string(&to)?, "{\"sessionId\":\"bb\",\"text\":\"see aa.jsonl: {\\\"sessionId\\\":\\\"aa\\\"}\"}\n{\"sessionId\":\"other\"}\n");
    assert!(copy_conversation(&from, "aa", &to, "cc").is_err(), "an existing file is never overwritten");
    std::fs::remove_file(&from)?;
    std::fs::remove_file(&to)?;
    Ok(())
}

#[test]
fn a_move_cannot_strand_a_first_prompt() -> Result<(), Box<dyn std::error::Error>> {
    let (store, settings) = moving_task("first")?;
    store.set_record("first:omnigent://old", r#"["prompt","message"]"#)?;
    let error = move_to_meta_harness(&settings, &store, &Meant::of(&store.load("a.md")?)).unwrap_err();
    assert!(error.contains("handover"), "{error}");
    assert!(!repoint(&store, &Meant::of(&store.load("a.md")?), "omnigent://new")?);
    assert!(crate::renew::pending(&store, "omnigent://old")?);
    std::fs::remove_dir_all(store.root)?;
    Ok(())
}

/// Move the idle agent of task `name` from Omnigent to Meta Harness with its conversation; returns its new address.
///
/// When Omnigent wakes a session, it writes the conversation's file anew from its own records, without what was said meanwhile.
/// So the old session is archived, for nobody to wake it; `move_to_omnigent` makes a new one.
pub fn move_to_meta_harness(settings: &Settings, store: &Store, meant: &Meant) -> Result<String, String> {
    let failed = |error: String| format!("amh: {error}");
    let name = meant.task();
    let task = meant.load(store)?;
    if crate::remote::task_elsewhere(settings, &task) || crate::remote::task_retired(settings, &task) {
        return Err(format!("amh: {name} belongs to machine {}; cannot move it here", task.field("machine").unwrap_or_default()));
    }
    let old = task.address().to_owned();
    let id = omnigent::session(&old).map_err(failed)?;
    if crate::meta_harness::runs(settings, id) {
        return Err(format!("amh: {name} already runs on Meta Harness"));
    }
    if crate::renew::pending(store, &old)? || crate::renew::starting(store, &old)? {
        return Err(format!("amh: {name} has a handover in progress; try again after the first prompt arrives"));
    }
    let session = omnigent::api(settings, "GET", &format!("/v1/sessions/{id}?include_items=false"), None).map_err(failed)?;
    // A turn or a background command would be cut.
    let (state, evidence) = omnigent::classify(&session);
    if state != "ready" {
        return Err(format!("amh: {name} is {state}, not idle; try again later ({evidence})"));
    }
    let native = session["external_session_id"].as_str().filter(|native| !native.is_empty());
    let native = native.ok_or_else(|| format!("amh: {name} has no conversation yet; use `amh agent replace`"))?;
    let [tool, model, effort, workdir] = work::relaunch(&session, None, None, None)?;
    if let Some(why) = kept_off(settings, store, name, task.field("is_manager") == Some("true"), task.field("managerat"))? {
        return Err(format!("amh: {name} {why}, so it stays on Omnigent"));
    }
    if !crate::meta_harness::launches(settings, &tool, &managers(store, task.field("managerat"))?) {
        return Err(format!("amh: new {tool} agents of this manager do not start on Meta Harness (settings launch.harness, launch.harness_tools, launch.harness_managers), so none is moved there"));
    }
    if tool == "codex" {
        crate::meta_harness::bring_codex_history(native).map_err(failed)?;
    }
    // Never two programs on one conversation.
    omnigent::stop(settings, &old).map_err(failed)?;
    let new = crate::meta_harness::start(settings, &tool, &model, &effort, &workdir, task.tag(), native)
        .map_err(|error| format!("amh: {name} was not moved; its agent {old} is stopped but keeps its conversation, and the next message wakes it there: {error}"))?;
    let new = format!("{}{new}", omnigent::PREFIX);
    if !repoint(store, meant, &new)? {
        let _ = omnigent::retire(settings, &new);
        return Err(format!("amh: {name} changed agents or started a handover meanwhile; it was not moved. If {old} is still its agent, that one is stopped, and the next message wakes it"));
    }
    if let Err(error) = omnigent::retire(settings, &old) {
        eprintln!("amh: {name} moved, but its old session was not archived; never send it a message: {error}");
    }
    Ok(new)
}

/// Move the idle Claude agent of task `name` from Meta Harness to a new session of Omnigent with its conversation; returns its new address.
///
/// The session gets a copy of the conversation under an ID of its own: Omnigent takes no ID it knows, such as that of the session the
/// agent had before Meta Harness, and the original stays as it was, whatever Omnigent does to the copy.
pub fn move_to_omnigent(settings: &Settings, store: &Store, meant: &Meant) -> Result<String, String> {
    let failed = |error: String| format!("amh: {error}");
    let name = meant.task();
    let task = meant.load(store)?;
    if crate::remote::task_elsewhere(settings, &task) || crate::remote::task_retired(settings, &task) {
        return Err(format!("amh: {name} belongs to machine {}; cannot move it here", task.field("machine").unwrap_or_default()));
    }
    let old = task.address().to_owned();
    if !crate::meta_harness::runs(settings, omnigent::session(&old).map_err(failed)?) {
        return Err(format!("amh: {name} does not run on Meta Harness"));
    }
    if crate::renew::pending(store, &old)? || crate::renew::starting(store, &old)? {
        return Err(format!("amh: {name} has a handover in progress; try again after the first prompt arrives"));
    }
    let session = omnigent::session_value(settings, &old).map_err(failed)?;
    let (state, evidence) = omnigent::classify(&session);
    if !matches!(state, "ready" | "error") {
        return Err(format!("amh: {name} is {state}, not idle; try again later ({evidence})"));
    }
    let [tool, model, effort, workdir] = work::relaunch(&session, None, None, None)?;
    if tool != "claude" {
        return Err(format!("amh: {name} runs on {tool}; only a Claude agent can go back with its conversation. `amh agent replace` gives it a fresh agent"));
    }
    let native = session["external_session_id"].as_str().unwrap_or_default();
    let file = crate::flagged::transcript(native).ok_or_else(|| format!("amh: {name} has no conversation yet; use `amh agent replace`"))?;
    // Never two programs on one conversation, nor a copy of half a line.
    omnigent::stop(settings, &old).map_err(failed)?;
    let fresh = crate::quota_observer::uuid4()?;
    let copy = file.with_file_name(format!("{fresh}.jsonl"));
    let made = copy_conversation(&file, native, &copy, &fresh)
        .map_err(|error| format!("cannot copy {}: {error}", file.display()))
        .and_then(|()| omnigent::import_claude(settings, &fresh, &model, &effort, &workdir, task.tag()));
    let new = made.map_err(|error| {
        let _ = fs::remove_file(&copy);
        format!("amh: {name} was not moved; its agent {old} is stopped but keeps its conversation, and the next message wakes it there: {error}")
    })?;
    if !repoint(store, meant, &new)? {
        let _ = omnigent::retire(settings, &new);
        return Err(format!("amh: {name} changed agents or started a handover meanwhile; it was not moved. If {old} is still its agent, that one is stopped, and the next message wakes it"));
    }
    if let Err(error) = omnigent::retire(settings, &old) {
        eprintln!("amh: {name} moved, but its old agent on Meta Harness was not put away: {error}");
    }
    Ok(new)
}

/// Copy Claude Code's conversation `id` at `from` to `to` as conversation `new`; each line names the conversation it belongs to.
fn copy_conversation(from: &Path, id: &str, to: &Path, new: &str) -> std::io::Result<()> {
    use std::io::{BufRead as _, Write as _};
    use std::os::unix::fs::OpenOptionsExt as _;
    let (old, new) = (format!("\"sessionId\":\"{id}\""), format!("\"sessionId\":\"{new}\""));
    let mut lines = std::io::BufReader::new(fs::File::open(from)?);
    let mut out = std::io::BufWriter::new(fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(to)?);
    let mut line = String::new();
    while lines.read_line(&mut line)? > 0 {
        out.write_all(line.replace(&old, &new).as_bytes())?;
        line.clear();
    }
    out.flush()
}

/// Whether a task's record names an agent and something still runs there.
pub fn has_live_agent(settings: &Settings, task: &Task) -> bool {
    // A failed or stopped task can be restarted on another tool, keeping the task file and its open items.
    if task.status() == "done" || task.address() == "retired" {
        return false;
    }
    match omnigent::status(settings, task.address()).0 {
        "running" | "stuck" | "paused" => true,
        "ready" => task.field("agent_stopped") != Some("true"),
        _ => false,
    }
}

/// Read a pipe to its end on its own thread, so a long output cannot block the command while its end is awaited.
fn drain(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// `error`, and what to do about it when Omnigent does not answer.
fn with_omnigent_hint(error: String) -> String {
    match error.contains("Omnigent is unreachable") {
        true => format!("{error}\namh runs agents through Omnigent (https://github.com/omnigent-ai/omnigent): install and start it here, or set `omnigent.url` in env.toml to where it runs"),
        false => error,
    }
}

/// The user's command that prints what a new agent of this kind reads first; without one no agent starts. The command comes from the configuration, never from amh's code.
fn instructions<'a>(settings: &'a Settings, key: &str) -> Result<&'a str, String> {
    match settings::get(settings, key) {
        "" => Err(format!("`{key}` is not set: put the command that prints what such an agent reads first into config.toml (`amh settings check` names the file), e.g. under [instructions]: {} = \"cat ~/instructions.md\"", key.rsplit('.').next().unwrap_or(key))),
        command => Ok(command),
    }
}

/// The files with the human's last messages to a task; none when the record cannot be read, as that must not stop a start.
/// `replaced` is the task as it was with the agent that is replaced now, if one is.
/// Only files that exist here: the records of tasks that moved from another machine name files that stayed there.
fn human_files(store: &Store, name: &str, replaced: Option<&Task>) -> Vec<String> {
    let Ok(database) = crate::database::Database::open(&store.state_dir.join("amh.sqlite3")) else { return vec![] };
    let mut files = database.human_mail_of(name, 10).unwrap_or_default();
    // A kill between storing a message and its event leaves only the message.
    let new = |file: &String| fs::metadata(store.root.join(file)).and_then(|data| data.modified()).is_ok_and(|at| at.elapsed().map_or(true, |age| age < Duration::from_secs(24 * 3600)));
    let stored = database.human_mail_queued(name, 10).unwrap_or_default();
    let missing: Vec<String> = stored.iter().filter(|(file, _)| !files.contains(file) && new(file)).map(|(file, _)| file.clone()).gather();
    files.add_all(missing);
    // One still on its way comes to the fresh agent as a message. Its answer to one that it only read about would go to nobody.
    // But the order that started the agent that is replaced now was in the first prompt of that one: it comes to nobody else, though amh may not have noted yet that it is done.
    let order = replaced.and_then(|task| task.field(ORDER_DONE)).and_then(|done| done.split_once(' ')).map(|(mail, _)| mail);
    let given = |file: &str| order.is_some() && Path::new(file).file_name() == order.and_then(|mail| Path::new(mail).file_name());
    files.retain(|file| given(file) || !stored.iter().any(|(other, sent)| other == file && !sent));
    files.into_iter().filter(|file| store.root.join(file).is_file()).gather()
}

/// Tells the fresh agent of `task` what the agents before it said to the human that amh could not post yet: it reaches the human, so saying it again would answer twice.
fn on_the_way(store: &Store, task: &Task) -> String {
    match crate::zulip::unsent(&store.state_dir, task.tag()).as_slice() {
        [] => String::new(),
        said => format!("\n\nThe agent before you already told the human this, and amh is still sending it. Do not answer the same again:\n{}\n", said.join("\n\n")),
    }
}

/// Run the user's command and return it with what it printed.
fn shown(command: &str) -> Result<(String, String), String> {
    use std::os::unix::process::CommandExt as _;
    let failed = |why: &dyn std::fmt::Display| format!("amh: `{command}` failed: {why}");
    let mut child = Command::new("sh")
        .args(["-c", command])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| failed(&error))?;
    let (out, err) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let deadline = Instant::now() + GUIDE_WAIT;
    let status = loop {
        match child.try_wait().map_err(|error| failed(&error))? {
            Some(status) => break status,
            None if Instant::now() > deadline => {
                // The shell and all it started.
                unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) };
                let _ = child.wait();
                return Err(failed(&"it did not finish in time"));
            }
            None => thread::sleep(Duration::from_millis(50)),
        }
    };
    let (out, err) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    if !status.success() || out.trim().is_empty() {
        // Some programs print on standard output why it could not fetch its pages.
        let why = if err.trim().is_empty() { &out } else { &err };
        return Err(failed(&why.trim()));
    }
    Ok((command.to_owned(), out))
}

/// The active tasks that run at the address of a task's manager.
fn managers(store: &Store, manager: Option<&str>) -> Result<Vec<Task>, String> {
    let at = manager.filter(|at| !at.is_empty()).map_or_else(|| Ok(Vec::new()), |at| store.at(at))?;
    Ok(at.into_iter().filter(Task::is_active).gather())
}

/// The setting that names the tasks whose agents stay off Meta Harness, and keeps managers and guests' agents off it too.
const EXCEPT: &str = "launch.harness_except";

/// Why a new agent of task `name` under `manager` does not belong on Meta Harness, if `launch.harness_except` is set.
fn kept_off(settings: &Settings, store: &Store, name: &str, is_manager: bool, manager: Option<&str>) -> Result<Option<&'static str>, String> {
    let Some(list) = settings.get(EXCEPT) else { return Ok(None) };
    let tag = name.trim_end_matches(".md");
    if list.split(',').any(|entry| crate::roles::fits(entry.trim().trim_end_matches(".md"), tag)) {
        return Ok(Some("is named in launch.harness_except"));
    }
    if is_manager {
        return Ok(Some("is a manager, and launch.harness_except is set"));
    }
    let all = store.all()?;
    let guests = crate::guest::guest_tasks(settings, &all);
    // A task that does not exist yet is known only by its manager.
    let of_guest = |task: &Task| guests.contains(&task.name) && !task.address().is_empty() && Some(task.address()) == manager;
    Ok((guests.contains(name) || name.starts_with("guest_") || all.iter().any(of_guest)).then_some("belongs to a guest, and launch.harness_except is set"))
}

/// Whether the agent that `start` asks for runs on Meta Harness. While `launch.harness_managers` or `launch.harness_except` is set,
/// a task stays where its last agent ran when its agent is replaced, whoever its manager is.
fn on_meta_harness(settings: &Settings, store: &Store, start: &Start, previous: Option<&Task>) -> Result<bool, String> {
    const LIMIT: &str = "launch.harness_managers";
    if (settings.contains_key(LIMIT) || settings.contains_key(EXCEPT))
        && let Some(at) = previous.map(Task::address).filter(|at| !at.is_empty())
    {
        let mut unlimited = settings.clone();
        unlimited.remove(LIMIT);
        let ran_there = omnigent::session(at).is_ok_and(|id| crate::meta_harness::runs(settings, id));
        return Ok(ran_there && crate::meta_harness::launches(&unlimited, start.tool, &[]));
    }
    let manager = start.fields.iter().find(|(key, _)| key == "managerat").map(|(_, at)| at.as_str());
    let manager = manager.or_else(|| previous.and_then(|task| task.field("managerat")));
    let is_manager = start.fields.iter().find(|(key, _)| key == "is_manager").map(|(_, is)| is.as_str());
    let is_manager = is_manager.or_else(|| previous.and_then(|task| task.field("is_manager"))) == Some("true");
    if kept_off(settings, store, start.name, is_manager, manager)?.is_some() {
        return Ok(false);
    }
    Ok(crate::meta_harness::launches(settings, start.tool, &managers(store, manager)?))
}

/// Launch an agent for a task, record where it runs in the task file, give it its first prompt, and return its address.
pub fn start_agent(settings: &Settings, store: &Store, start: &Start) -> Result<String, String> {
    launch_agent(settings, store, start, None, "", &mut None)
}

fn launch_agent(settings: &Settings, store: &Store, start: &Start, renewing: Option<crate::renew::Handover<'_>>, message: &str, launched: &mut Option<String>) -> Result<String, String> {
    let previous = start.over.map(|meant| meant.load(store)).transpose()?;
    let known = human_files(store, start.name, None);
    if let Some(existing) = &previous
        && omnigent::status(settings, existing.address()).0 == "paused"
        && existing.field("tool") == Some(start.tool)
    {
        return Err(format!(
            "amh: {} is paused for its provider session quota; keep its goals until reset",
            start.name
        ));
    }
    let account = match start.fields.iter().find(|(key, _)| key == "account") {
        Some((_, value)) => Some(value.clone()),
        None => previous.as_ref().and_then(|task| task.field("account")).map(str::to_owned),
    };
    let model = &pinned_model(account.as_deref(), start.model);
    let agent = |error: String| format!("amh: {error}");
    let instructions = match instructions(settings, start.guide) {
        Ok(command) => command,
        Err(missing) => {
            // Both missing things in one answer, not one per try.
            let omnigent = omnigent::api(settings, "GET", "/v1/agents?limit=1", None).err().filter(|error| error.contains("Omnigent is unreachable"));
            let omnigent = omnigent.map(|error| format!("\n{}", with_omnigent_hint(error)));
            return Err(format!("amh: cannot start an agent: {missing}{}", omnigent.unwrap_or_default()));
        }
    };
    let mut guide = shown(instructions)?;
    guide.1 = guide.1.trim_end().to_owned() + &crate::roles::instructions(settings, start.name, shown);
    let mut prompt = work::first_prompt(start.name, &guide, start.request);
    let title = start.name.strip_suffix(".md").unwrap_or(start.name);
    let flag = |key: &str| {
        start.fields.iter().any(|(k, v)| k == key && v == "true")
            || previous.as_ref().is_some_and(|task| task.field(key) == Some("true"))
    };
    let is_manager = flag("is_manager");
    if start.tool == "codex" && crate::claude_first::claude_only(settings, start.name) {
        return Err(format!("amh: {} cannot start on codex: listed in launch.claude_only", start.name));
    }
    let keep_codex = is_manager
        && start.tool == "codex"
        && crate::claude_first::keep_codex(settings, start.name);
    if !keep_codex
        && !crate::claude_first::allowed(settings, &store.state_dir, start.tool, is_manager, flag(CODEX_ASKED))
    {
        let reason = if is_manager {
            "check manager.tools and manager.outage_tools (requires confirmed Claude exhaustion)"
        } else {
            "Claude exhaustion unconfirmed; use Claude or explicitly request Codex"
        };
        return Err(format!("amh: {} cannot start on {}: {reason}", start.name, start.tool));
    }
    let address = omnigent::launch(
        settings,
        on_meta_harness(settings, store, start, previous.as_ref())?,
        start.tool,
        model,
        start.effort,
        start.workdir,
        title,
    )
    .map_err(|error| agent(with_omnigent_hint(error)))?;
    let expected = previous.as_ref().map_or("", Task::address);
    let pending = match crate::renew::take_pending(settings, store, expected) {
        Ok(pending) => pending,
        Err(error) => {
            let _ = omnigent::stop(settings, &address);
            return Err(error);
        }
    };
    {
        let lock = store.lock()?;
        let _site = crate::store::Phase::new("agents.line223");
        let found = match start.over {
            Some(meant) => meant.confirm(store, &lock).map(Confirmed::into_task),
            None => match store.contains(start.name)? {
                true => Err(format!("amh: {} was started by somebody else meanwhile", start.name)),
                false => Ok(work::new_task(start.name)),
            },
        };
        let mut task = match found {
            Ok(task) => task,
            Err(why) => {
                drop(lock);
                let _ = omnigent::stop(settings, &address);
                return Err(why);
            }
        };
        let old = task.address().to_owned();
        let starting = crate::renew::starting(store, &old)?;
        if starting != renewing.is_some()
            || renewing.is_some_and(|handover| handover.old != old || !task.is_active())
        {
            drop(lock);
            let _ = omnigent::stop(settings, &address);
            return Err(format!("{} changed or is handing over; retry later", start.name));
        }
        *launched = Some(address.clone());
        work::record_start(&mut task, start.fields, &address, start.tool, start.record);
        if start.tool != "codex" || is_manager {
            task.fields.retain(|(key, _)| key != CODEX_ASKED);
        }
        if let Some(machine) = crate::remote::machine(settings) {
            task.fields.retain(|(key, _)| key != "machine");
            task.fields.push(("machine".to_owned(), machine));
        }
        // The old agent got these while this one was being started, and may be stopped before it answers.
        let meanwhile: Vec<String> = human_files(store, start.name, None).into_iter().filter(|file| !known.contains(file) && !prompt.contains(file.as_str())).gather();
        if !meanwhile.is_empty() {
            prompt.push_str(&format!("\n\nThe human wrote this while you were being started, in {}: {}", store.root.display(), meanwhile.join(", ")));
        }
        // The prompt is kept with the new address, so the watcher delivers it if this fails: otherwise the agent works without knowing its task.
        if let Some(first) = &pending {
            let earlier = &first.message;
            prompt.push_str(&format!("\n\nEarlier undelivered message:\n{earlier}"));
            store.save_handover(&task, &old, renewing, &prompt, &format!("{earlier}\n{message}"))?;
        } else {
            store.save_handover(&task, &old, renewing, &prompt, message)?;
        }
        drop(pending);
        store.place(&task)?;
        if !old.is_empty() && old != address {
            for report in work::repointed(store.active()?, &old, &address) {
                store.save(&report)?;
            }
            if old == settings::get(settings, "main_manager") {
                let env = store.state_dir.join("env.toml");
                let failed =
                    |error: io::Error| format!("amh: cannot rewrite {}: {error}", env.display());
                let text = fs::read_to_string(&env).map_err(failed)?;
                taskfile::write(&env, &text.replace(&old, &address)).map_err(failed)?;
            }
        }
    }
    // Starting the session and giving the first prompt are two steps, and the prompt's arrival is checked.
    crate::renew::deliver_first(settings, store, &address)
        .map_err(|error| format!("amh: {} now runs at {address}, but could not get its first prompt yet; amh gives it as soon as it can, so do not send it: {error}", start.name))?;
    let deadline = Instant::now() + PROMPT_WAIT;
    while !omnigent::saw_message(settings, &address, &prompt).map_err(agent)? {
        if Instant::now() > deadline {
            return Err(format!(
                "amh: {address} runs and {} records it, but the first prompt did not show up in its history; send it again with `amh tell agent`",
                start.name
            ));
        }
        thread::sleep(Duration::from_secs(1));
    }
    Ok(address)
}

/// Where the agent of `who` runs: the address a task file records; an address is passed through.
pub fn address_of(store: &Store, who: &str) -> Result<String, String> {
    if who.ends_with(".md") {
        Ok(store.load(who)?.address().to_owned())
    } else {
        Ok(who.to_owned())
    }
}

/// Give `text` to the manager at `manager`: wake it, or, when `report_sink.TAG` names a file for the manager's task and the report is not `urgent` (a blocker or a final result), append there. Returns the file used.
// Short-lived agents that another task's script starts send acknowledgements and done messages, each waking the manager for nothing; a sink takes them.
pub fn report(
    settings: &Settings,
    store: &Store,
    manager: &str,
    text: &str,
    urgent: bool,
) -> Result<Option<String>, String> {
    let tasks = store.all()?;
    let owner = tasks.iter().find(|task| task.address() == manager);
    let sink = owner.map_or("", |task| {
        settings::get(settings, &format!("report_sink.{}", task.tag()))
    });
    if sink.is_empty() || urgent {
        omnigent::send(settings, manager, text)?;
        return Ok(None);
    }
    let entry = format!(
        "{}\n{text}\n\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    );
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(sink)
        .and_then(|mut file| file.write_all(entry.as_bytes()))
        .map_err(|error| format!("cannot write {sink}: {error}"))?;
    Ok(Some(sink.to_owned()))
}

/// Mark a task done and move it to `previous`, if none of the unresolved requests `open` keeps it.
pub(crate) fn mark_done(store: &Store, task: Confirmed<'_>, open: &[(String, crate::requests::Request)]) -> Result<Task, String> {
    let mut task = task.into_task();
    let name = &task.name;
    crate::requests::can_close_among(&task, open)?;
    if !store.queued_mail(name)?.is_empty() || crate::renew::pending(store, task.address())? || crate::renew::starting(store, task.address())? {
        return Err(format!(
            "amh: {name} still has an undelivered message; finish or cancel delivery before closing"
        ));
    }
    work::close(&mut task)?;
    store.save(&task)?;
    store.place(&task)?;
    crate::stop_owed::look_back(store, task.address())?;
    Ok(task)
}

/// Why another agent may not close `task` now: its agent is in a turn, whose work would be cut off.
pub fn in_turn(settings: &Settings, task: &crate::tasks::Task) -> Result<(), String> {
    let own = omnigent::own_address().is_ok_and(|own| own == task.address());
    if own || !task.address().starts_with(omnigent::PREFIX) {
        return Ok(());
    }
    let session = match omnigent::session_value(settings, task.address()) {
        Ok(session) => session,
        Err(error) if error.starts_with("Omnigent answered 404") && !crate::remote::task_elsewhere(settings, task) => return Ok(()),
        Err(error) => return Err(format!("amh: cannot check whether {} is in a turn: {error}", task.name)),
    };
    if matches!(session["status"].as_str(), Some("idle" | "failed")) && session["active_response_id"].is_null() {
        return Ok(());
    }
    Err(format!("amh: the agent of {} is in a turn; close it when that has ended (`amh agent status {}`), or end the turn first with `amh agent interrupt`", task.name, task.name))
}

/// Why an agent may not close its own task now: messages wait that it has not read, and closing ends it.
// When the harness does not answer, the task may be closed: `stop_owed` finds what was not read later.
pub fn unread_by_closer(settings: &Settings, task: &Task) -> Result<(), String> {
    match omnigent::waiting(settings, task.address()).map_or(0, |waiting| waiting.len()) {
        0 => Ok(()),
        n => Err(format!("amh: {} is not closed: {n} message(s) to you came in that you have not read. You get them at your next step, at the latest when this turn ends: act on them, then close again.", task.name)),
    }
}

/// Why `task` cannot be closed on this machine: its own machine writes its file and runs its agent.
fn only_there(settings: &Settings, task: &Task) -> Option<String> {
    crate::remote::task_elsewhere(settings, task).then(|| format!("amh: {} must be closed on machine {}", task.name, task.field("machine").unwrap_or_default()))
}

/// Why `task` is not closed together with others: only by a call of its own.
fn only_alone(settings: &Settings, guests: &std::collections::BTreeSet<String>, task: &Task, caller: Option<&str>, elsewhere: bool) -> Option<String> {
    let why = if task.status() == "done" {
        return Some(format!("amh: {} is closed already", task.name));
    } else if let Some(why) = only_there(settings, task).filter(|_| !elsewhere) {
        return Some(why);
    } else if caller == Some(task.name.as_str()) || omnigent::own_address().is_ok_and(|own| own == task.address()) {
        "is your own task"
    } else if guests.contains(&task.name) || task.name.starts_with("guest_") {
        "belongs to a guest"
    } else if (task.field("is_manager") == Some("true") || task.status() == "long_running") && !crate::remote::task_elsewhere(settings, task) {
        // A record of another machine gets here only with `elsewhere`: no role here ends with it.
        "is a standing role"
    } else {
        return None;
    };
    Some(format!("amh: {} {why}: close it in a call of its own", task.name))
}

/// Close several finished tasks with one message to the human in the thread `tag`: returns the closed ones, and why others are not (or their agent still runs).
/// With `elsewhere`, the records of other machines are closed here too, and nothing is done there: for tasks those machines do not have.
pub fn close_tasks(settings: &Settings, store: &Store, names: &[&str], caller: Option<&str>, tag: Option<&str>, elsewhere: bool) -> Result<(Vec<String>, Vec<String>), String> {
    let mut names = names.to_vec();
    let mut seen = std::collections::BTreeSet::new();
    names.retain(|name| seen.insert(work::task_name(name)));
    let guests = crate::guest::guest_tasks(settings, &store.all()?);
    let (mut able, mut refused) = (Vec::new(), Vec::new());
    for name in names {
        let checked = store.load(name).and_then(|task| match only_alone(settings, &guests, &task, caller, elsewhere) {
            Some(why) => Err(why),
            None if crate::remote::task_elsewhere(settings, &task) => Ok(Meant::of(&task)),
            None => in_turn(settings, &task).map(|()| Meant::of(&task)),
        });
        match checked {
            Ok(meant) => able.push(meant),
            Err(why) => refused.push(why),
        }
    }
    let mut closed = Vec::new();
    {
        let lock = store.lock()?;
        let all = store.all()?;
        let guests = crate::guest::guest_tasks(settings, &all);
        let open = crate::requests::unresolved(&all)?;
        let awaited = store.awaited()?;
        for meant in able {
            let result = meant.confirm(store, &lock).and_then(|task| {
                let (name, address) = (meant.task(), meant.address());
                if let Some(why) = only_alone(settings, &guests, &task, caller, elsewhere) {
                    return Err(why);
                }
                if awaited.contains(address) {
                    return Err(format!("amh: {name} still has an undelivered message for {address}"));
                }
                mark_done(store, task, &open)
            });
            match result {
                Ok(task) => closed.push(task),
                Err(why) => refused.push(why),
            }
        }
    }
    if let Some(tag) = tag.filter(|_| !closed.is_empty()) {
        let list: String = closed.iter().map(|task| format!("- {}\n", task.tag())).gather();
        let body = format!("Closed {} finished tasks. Write in the thread of one to open it again.\n{list}", closed.len());
        if let Err(error) = mail::send(settings, &store.state_dir, tag, "", &body, "amh", &[]) {
            refused.push(format!("amh: the human was not told: {error}"));
        }
    }
    let rules = crate::mail_routes::rules(settings).unwrap_or_default();
    for task in &closed {
        if crate::remote::task_elsewhere(settings, task) {
            continue;
        }
        crate::request::say(&crate::mail_routes::still_named(&rules, &task.name));
        match omnigent::stop(settings, task.address()) {
            Err(error) if !error.starts_with("Omnigent answered 404") => {
                refused.push(format!("amh: {} is marked done, but its agent was not stopped: {error}", task.name));
            }
            _ => {}
        }
    }
    Ok((closed.into_iter().map(|task| task.name).gather(), refused))
}

/// Mark a task done, move it to `previous`, tell the human, stop its agent last, and return the agent's address.
///
/// `own` means the agent closes itself: its manager is told, and stopping the session ends the caller.
pub fn close_task(
    settings: &Settings,
    store: &Store,
    checked: &Meant,
    agent_gone: bool,
    email: bool,
    own: bool,
) -> Result<String, String> {
    let task = {
        let lock = store.lock()?;
        let _site = crate::store::Phase::new("agents.line314");
        let task = checked.confirm(store, &lock)?;
        if let Some(why) = only_there(settings, &task) {
            return Err(why);
        }
        mark_done(store, task, &crate::requests::unresolved(&store.all()?)?)?
    };
    finish_close(settings, store, task, agent_gone, email, own)
}

pub(crate) fn finish_close(settings: &Settings, store: &Store, task: Task, agent_gone: bool, email: bool, own: bool) -> Result<String, String> {
    let name = &task.name;
    let at = task.address();
    // The human hears in the task's thread that it was closed, and which agent it had.
    if email && crate::requests::from_human(&task) {
        let body = format!("Closed {at}\n");
        mail::send(settings, &store.state_dir, task.tag(), "", &body, at, &[])
            .map_err(|error| format!("amh: {error}"))?;
    }
    // Such mail goes to the next matching route's task or the main manager; the route should still be fixed.
    let routes = crate::mail_routes::rules(settings).map_or_else(|_| String::new(), |rules| crate::mail_routes::still_named(&rules, name));
    crate::request::say(&routes);
    if own {
        crate::request::say(&format!("closed {name}; stopping your own session now\n"));
        let manager = task.field("managerat").unwrap_or_default();
        let _ = report(settings, store, manager, &format!("{}\n{routes}", work::self_closed(&task)), true);
    }
    match omnigent::stop(settings, at) {
        // Omnigent of this machine does not know the session: no agent of it can run.
        Err(error) if error.starts_with("Omnigent answered 404") && !crate::remote::task_elsewhere(settings, &task) => Ok(at.to_owned()),
        Err(error) if !agent_gone => Err(format!(
            "amh: {name} is marked done, but its agent was not stopped: {error}"
        )),
        _ => Ok(at.to_owned()),
    }
}

/// Replace a manager with a fresh agent that takes over its task file and its reports; returns the new agent's address.
pub fn rotate(
    settings: &Settings,
    store: &Store,
    meant: &Meant,
    tool: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<String, String> {
    let agent = |error: String| format!("amh: {error}");
    let (name, old) = (meant.task(), meant.address().to_owned());
    let task = meant.load(store)?;
    let Some(id) = old.strip_prefix(omnigent::PREFIX) else {
        return Err("amh: only Omnigent managers can be rotated".to_owned());
    };
    let path = format!("/v1/sessions/{id}?include_items=false");
    let session = omnigent::api(settings, "GET", &path, None).map_err(agent)?;
    let is_main = old == settings::get(settings, "main_manager");
    // Managers belong on Claude: a rotated manager restarts on Claude unless told otherwise.
    let (tool, model) = if tool.is_none() && model.is_none() { (Some("claude"), Some(settings::get(settings, "launch.claude.model")).filter(|m| !m.is_empty())) } else { (tool, model) };
    let effort = effort.or(Some(settings::get(settings, "launch.claude.effort")).filter(|e| !e.is_empty()));
    let [tool, model, effort, workdir] = work::relaunch(&session, tool, model, effort)?;
    let root = store.root.display().to_string();
    let (request, record) = work::handover(name, &old, &root, &human_files(store, name, Some(&task)));
    let request = request + &on_the_way(store, &task);
    let start = Start {
        name,
        over: Some(meant),
        fields: &[],
        tool: &tool,
        model: &model,
        effort: &effort,
        workdir: &workdir,
        guide: work::guide(true, is_main),
        request: &request,
        record: &record,
    };
    let new = start_agent(settings, store, &start)?;
    omnigent::stop(settings, &old).map_err(agent)?;
    Ok(new)
}

/// Replace the agent of a task for `why` (e.g. on the human's order): start a fresh agent on the same tool, model, effort, and folder, or on the given `tool`, `model` and `effort`, with the original request, a replacement note, the human's `message`, and the open items; then stop the old agent and tell the manager. Returns the new address.
pub fn replace(
    settings: &Settings,
    store: &Store,
    meant: &Meant,
    message: &str,
    to: Option<(&str, &str, &str)>,
    why: &str,
) -> Result<String, String> {
    replace_with(settings, store, meant, message, to, why, false, None)
}

/// The task field that names the human's replace order carried out last, and when.
pub const ORDER_DONE: &str = "replaced_on_order";

thread_local! {
    /// The order that the running `replace` carries out, as `ORDER_DONE` keeps it: saved with the new address, so it is not done twice.
    pub static ORDER: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Replace the agent of a task that has written its records: a fresh one takes over with them and `message`. Nobody is told, as nothing is to be done.
pub fn renew(settings: &Settings, store: &Store, meant: &Meant, message: &str, handover: crate::renew::Handover<'_>) -> Result<String, String> {
    replace_with(settings, store, meant, message, None, "after a long silence", true, Some(handover))
}

/// `replace`; `trust`: the old agent did well and its notes hold. Only automatic handovers skip the manager notice.
#[expect(clippy::too_many_arguments, reason = "the options of one command")]
pub fn replace_with(
    settings: &Settings,
    store: &Store,
    meant: &Meant,
    message: &str,
    to: Option<(&str, &str, &str)>,
    why: &str,
    trust: bool,
    renewing: Option<crate::renew::Handover<'_>>,
) -> Result<String, String> {
    let agent = |error: String| format!("amh: {error}");
    let name = meant.task();
    let mut task = meant.load(store)?;
    let old = task.address().to_owned();
    if renewing.is_none() && crate::renew::starting(store, &old)? {
        return Err(format!("{name} is handing over; retry replacement later"));
    }
    let Some(id) = old.strip_prefix(omnigent::PREFIX) else {
        return Err(format!(
            "amh: {name} does not run on Omnigent, so it cannot be replaced"
        ));
    };
    let session = omnigent::api(
        settings,
        "GET",
        &format!("/v1/sessions/{id}?include_items=false"),
        None,
    )
    .map_err(agent)?;
    let [tool, mut model, mut effort, workdir] =
        work::relaunch(&session, to.map(|t| t.0), to.map(|t| t.1), to.map(|t| t.2))?;
    // A new tool without a model or effort takes that tool's defaults, not the old tool's.
    let current = session["harness"]
        .as_str()
        .unwrap_or_default()
        .trim_end_matches("-native");
    if tool != current {
        let is_manager = task.field("is_manager") == Some("true");
        let (default_model, default_effort) =
            omnigent::launch_default(settings, &tool, is_manager).map_err(agent)?;
        if to.is_none_or(|t| t.1.is_empty()) {
            model = default_model;
        }
        if to.is_none_or(|t| t.2.is_empty()) {
            effort = default_effort;
        }
    }
    let open = crate::requests::listed(&mut task)?;
    let root = store.root.display().to_string();
    // The starter request sits at the start of the body, which for a long task is kept apart: read it whole.
    let whole = store
        .load_whole(&task.name)
        .unwrap_or_else(|_| task.clone());
    let request = work::replacement(&whole, &old, &root, &human_files(store, &task.name, Some(&task)), message, &open, trust.then(|| renewing.is_none_or(|handover| handover.wrote))) + &on_the_way(store, &task);
    let is_manager = task.field("is_manager") == Some("true");
    let is_main = old == settings::get(settings, "main_manager");
    let record = format!("(agent replaced {why}: {old} handed over to a fresh agent)\n");
    let asked: Vec<(String, String)> = to
        .is_some_and(|to| to.0 == "codex" && why != crate::claude_first::TO_CODEX)
        .then(|| (CODEX_ASKED.to_owned(), "true".to_owned()))
        .into_iter()
        .chain(ORDER.with_borrow(|order| order.clone().map(|order| (ORDER_DONE.to_owned(), order))))
        .gather();
    let mut launched = None;
    let started = launch_agent(
        settings,
        store,
        &Start {
            name,
            over: Some(meant),
            fields: &asked,
            tool: &tool,
            model: &model,
            effort: &effort,
            workdir: &workdir,
            guide: work::guide(is_manager, is_main),
            request: &request,
            record: &record,
        },
        renewing,
        message,
        &mut launched,
    );
    // An agent that launched but did not show its first prompt in time is still the replacement: stop the old one regardless.
    let new = match started {
        Ok(new) => new,
        Err(error) => match store.load(name).map(|fresh| fresh.address().to_owned()) {
            Ok(new) if launched.as_ref() == Some(&new) && new != old => {
                eprintln!("{error}");
                new
            }
            _ => return Err(error),
        },
    };
    // `stop_owed` does both again later, as either may fail here.
    match omnigent::stop(settings, &old) {
        Err(error) => eprintln!("amh: {name}: the replaced agent {old} was not stopped: {error}"),
        Ok(_) => {
            if let Err(error) = crate::daemon::outbox::pass_on_unread(settings, store, &old) {
                eprintln!("amh: {name}: what {old} had not read is looked up later: {error}");
            }
        }
    }
    if let Some(manager) = task
        .field("managerat")
        .filter(|manager| renewing.is_none() && *manager != old && !manager.is_empty())
    {
        let text = work::envelope(
            &new,
            &format!(
                "{name}: amh replaced its agent {old} with {new} {why}; it got the original request, the message and the open items; nothing to do."
            ),
        );
        let _ = report(settings, store, manager, &text, false);
    }
    Ok(new)
}

/// The model name that makes the proxy use only the accounts tagged with `account`; no account or `none` gives the plain model, which the proxy serves only from untagged accounts.
// Pinning lets some sessions use up certain accounts, while others stay reserved for more important agents.
pub fn pinned_model(account: Option<&str>, model: &str) -> String {
    let Some(account) = account.filter(|a| !a.is_empty()) else {
        return model.to_owned();
    };
    let plain = model.split_once('/').map_or(model, |(_, rest)| rest);
    if account.eq_ignore_ascii_case("none") || plain.is_empty() {
        plain.to_owned()
    } else {
        format!("{account}/{plain}")
    }
}

/// A value the caller gave; an empty one counts as not given.
fn given(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.is_empty())
}

/// Create or reuse a task file, launch its agent with the goal as its manager's request, and return the agent's address.
pub fn start_task(settings: &Settings, store: &Store, new: &NewTask) -> Result<String, String> {
    let mut fields = work::start_fields(new.manager, new.as_manager);
    if new.long_running
        && let Some((_, status)) = fields.iter_mut().find(|(key, _)| key == "status")
    {
        *status = "long_running".to_owned();
    }
    let pinned = given(new.model).is_some() || given(new.effort).is_some();
    fields.push(("model_pinned".to_owned(), pinned.to_string()));
    if let Some(account) = given(new.account) {
        if !account
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(format!(
                "amh: account name {account:?} may only have letters, digits, - and _"
            ));
        }
        fields.push(("account".to_owned(), account.to_owned()));
    }
    if !store.contains(new.name)? {
        check_name(new.name)?;
        store.adopt(settings, new.name)?;
    }
    let old = store.contains(new.name)?.then(|| store.load(new.name)).transpose()?;
    if let Some(old) = &old {
        let migrating = given(new.tool).is_some_and(|tool| old.field("tool") != Some(tool))
            && omnigent::status(settings, old.address()).0 == "paused";
        if !migrating && has_live_agent(settings, old) {
            return Err(format!(
                "amh: {} already has a live agent at {}; message it, or stop it first",
                new.name,
                old.address()
            ));
        }
        if old.status() == "long_running" {
            for (key, value) in &mut fields {
                if key == "status" {
                    *value = "long_running".to_owned();
                }
            }
        }
    }
    if given(new.tool) == Some("codex") {
        fields.retain(|(key, _)| key != CODEX_ASKED);
        fields.push((CODEX_ASKED.to_owned(), "true".to_owned()));
    }
    let tool = match given(new.tool) {
        Some(tool) => tool,
        None => {
            let tool = work::default_tool(settings, new.as_manager)?;
            if new.as_manager || pinned {
                tool
            } else {
                crate::fallback::default_tool(settings, tool)
            }
        }
    };
    let (model, effort) = omnigent::launch_default(settings, tool, new.as_manager)
        .map_err(|error| format!("amh: {error}"))?;
    let quoted = match given(new.email) {
        Some(email) => {
            work::span(new.lines.unwrap_or_default())?;
            let name = Path::new(email)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let path = settings::work_logs(settings)
                .join("manager_mail")
                .join(&name);
            let stored = fs::read_to_string(&path)
                .map_err(|error| format!("amh: cannot read {}: {error}", path.display()))?;
            Some((name, stored))
        }
        None => None,
    };
    let quoted = quoted.as_ref().map(|(name, stored)| {
        (
            name.as_str(),
            new.lines.unwrap_or_default(),
            stored.as_str(),
        )
    });
    let request = work::request(new.manager, new.goal, quoted)?;
    start_agent(
        settings,
        store,
        &Start {
            name: new.name,
            over: old.as_ref().map(Meant::of).as_ref(),
            fields: &fields,
            tool,
            model: given(new.model).unwrap_or(&model),
            effort: given(new.effort).unwrap_or(&effort),
            workdir: new.workdir,
            // A main manager started again by hand, as rotation needs its old session.
            guide: work::guide(new.as_manager, new.as_manager && new.name == settings::get(settings, "main_manager_task")),
            request: &request,
            record: &request,
        },
    )
}

#[cfg(test)]
mod account_tests {
    #[test]
    fn pinned_model_tags_and_unpins() {
        use super::pinned_model;
        assert_eq!(
            pinned_model(Some("spare"), "gpt-6.1-sol"),
            "spare/gpt-6.1-sol"
        );
        assert_eq!(
            pinned_model(Some("spare"), "old/gpt-6.1-sol"),
            "spare/gpt-6.1-sol"
        );
        assert_eq!(
            pinned_model(Some("none"), "spare/gpt-6.1-sol"),
            "gpt-6.1-sol"
        );
        assert_eq!(pinned_model(None, "vendor/m"), "vendor/m");
        assert_eq!(pinned_model(Some("None"), "spare/m"), "m");
    }
}


/// Task file names must be unique, descriptive, and shorter than 25 characters.
pub fn check_name(name: &str) -> Result<(), String> {
    let file_name = name.rsplit('/').next().unwrap_or(name);
    if file_name.trim_end_matches(".md").chars().count() + 3 >= 25 {
        return Err(format!(
            "amh: task file name {file_name:?} must be shorter than 25 characters, `.md` included"
        ));
    }
    Ok(())
}
