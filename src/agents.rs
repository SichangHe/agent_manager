//! The agents of tasks, end to end: start one on a task, find the ones in trouble, close a task, replace a manager.
//!
//! The decisions and texts are the pure functions of `work`; this module does the input and output around them.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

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

/// Point each task whose agent moved to a partial-compaction fork at the fork, and its workers' manager address with it.
pub fn follow_moves(settings: &Settings, store: &Store) -> Result<Vec<String>, String> {
    let mut followed = Vec::new();
    for task in store.active()? {
        let old = task.address().to_owned();
        if !old.starts_with(omnigent::PREFIX) || crate::remote::task_elsewhere(settings, &task) || crate::remote::task_retired(settings, &task) {
            continue;
        }
        let chain = omnigent::moves(settings, &old);
        let Some(new) = chain.last().cloned() else {
            continue;
        };
        // lost_work_mgr.md asked that amh "close a task's superseded sessions itself when it follows a moved_to move"
        for left in std::iter::once(&old).chain(&chain[..chain.len() - 1]) {
            if let Err(error) = omnigent::retire(settings, left) {
                followed.push(format!(
                    "{}: closing its old session {left} failed: {error}",
                    task.name
                ));
            }
        }
        if repoint(store, &task.name, &old, &new)? {
            followed.push(format!("{} moved from {old} to {new}", task.name));
        }
    }
    Ok(followed)
}

/// Record that the agent of task `name` moved from `old` to `new`, for the task and its workers; false when its agent changed meanwhile.
fn repoint(store: &Store, name: &str, old: &str, new: &str) -> Result<bool, String> {
    let _lock = store.lock()?;
    let _site = crate::store::Phase::new("agents.line94");
    let mut fresh = store.load(name)?;
    if fresh.address() != old {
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
    store.save(&fresh)?;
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

/// Move the idle agent of task `name` from Omnigent to Meta Harness with its conversation; returns its new address.
///
/// There is no way back with the conversation: when Omnigent wakes a session, it writes the conversation's file anew from its own
/// records, without what was said meanwhile. So the old session is archived, for nobody to wake it.
pub fn move_to_meta_harness(settings: &Settings, store: &Store, name: &str) -> Result<String, String> {
    let failed = |error: String| format!("amh: {error}");
    let task = store.load(name)?;
    let old = task.address().to_owned();
    let id = omnigent::session(&old).map_err(failed)?;
    if crate::meta_harness::runs(settings, id) {
        return Err(format!("amh: {name} already runs on Meta Harness"));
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
    if !crate::meta_harness::launches(settings, &tool) {
        return Err(format!("amh: new {tool} agents do not start on Meta Harness (setting launch.harness), so none is moved there"));
    }
    if tool == "codex" {
        crate::meta_harness::bring_codex_history(native).map_err(failed)?;
    }
    // Never two programs on one conversation.
    omnigent::stop(settings, &old).map_err(failed)?;
    let new = crate::meta_harness::start(settings, &tool, &model, &effort, &workdir, task.tag(), native).map_err(failed)?;
    let new = format!("{}{new}", omnigent::PREFIX);
    if !repoint(store, name, &old, &new)? {
        let _ = omnigent::retire(settings, &new);
        return Err(format!("amh: {name} got another agent meanwhile; it was not moved"));
    }
    if let Err(error) = omnigent::retire(settings, &old) {
        eprintln!("amh: {name} moved, but its old session was not archived; never send it a message: {error}");
    }
    Ok(new)
}

/// Whether a task's record names an agent and something still runs there.
pub fn has_live_agent(settings: &Settings, task: &Task) -> bool {
    // 🧑 "Make restarting a failed or stopped task on another tool work, keeping the task file and its open items"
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

/// The user's command that prints what a new agent of this kind reads first; without one no agent starts.
// 🧑 "It sounds like which command to run is hard coded into AMH. That is unacceptable. ... AMH should allow users to specify which command to run. For everything, and this should be in our configuration instead of be in the core AMH"
fn instructions<'a>(settings: &'a Settings, key: &str) -> Result<&'a str, String> {
    match settings::get(settings, key) {
        "" => Err(format!("`{key}` is not set: put the command that prints what such an agent reads first into config.toml (`amh settings check` names the file), e.g. under [instructions]: {} = \"cat ~/instructions.md\"", key.rsplit('.').next().unwrap_or(key))),
        command => Ok(command),
    }
}

/// The files with the human's last messages to a task; none when the record cannot be read, as that must not stop a start.
/// Only files that exist here: the records of tasks that moved from another machine name files that stayed there.
fn human_files(store: &Store, name: &str) -> Vec<String> {
    crate::database::Database::open(&store.state_dir.join("amh.sqlite3")).and_then(|database| database.human_mail_of(name, 10)).unwrap_or_default().into_iter().filter(|file| store.root.join(file).is_file()).collect()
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

/// Launch an agent for a task, record where it runs in the task file, give it its first prompt, and return its address.
pub fn start_agent(settings: &Settings, store: &Store, start: &Start) -> Result<String, String> {
    let previous = store.contains(start.name)?.then(|| store.load(start.name)).transpose()?;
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
    let prompt = work::first_prompt(start.name, &guide, start.request);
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
        start.tool,
        model,
        start.effort,
        start.workdir,
        title,
    )
    .map_err(|error| agent(with_omnigent_hint(error)))?;
    {
        let _lock = store.lock()?;
        let _site = crate::store::Phase::new("agents.line223");
        let mut task = if store.contains(start.name)? {
            store.load(start.name)?
        } else {
            work::new_task(start.name)
        };
        let old = task.address().to_owned();
        work::record_start(&mut task, start.fields, &address, start.tool, start.record);
        if start.tool != "codex" || is_manager {
            task.fields.retain(|(key, _)| key != CODEX_ASKED);
        }
        // 🧑 "change the task metadata to include which machine it runs on"
        if let Some(machine) = crate::remote::machine(settings) {
            task.fields.retain(|(key, _)| key != "machine");
            task.fields.push(("machine".to_owned(), machine));
        }
        store.save(&task)?;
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
    // 🧑 "Make the agent spawning script start the session and then inject the prompt, in 2 separate steps, and verify that it works"
    omnigent::send(settings, &address, &prompt).map_err(agent)?;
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
// vl_catchup.md: "each Codex reader that vl_lit_dig.md's dispatcher script starts sends it an acknowledgement and a done message ... each waking an Opus agent for nothing ... let a task name a sink (a file or script) in place of its manager for such reports"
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
    // The main manager: "make sure a blocker or a final result still wakes the manager"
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

/// Mark a task done and move it to `previous`, if none of the unresolved requests `open` keeps it. The caller holds the lock.
fn mark_done(store: &Store, name: &str, open: &[(String, crate::requests::Request)]) -> Result<crate::tasks::Task, String> {
    let mut task = store.load(name)?;
    crate::requests::can_close_among(&task, open)?;
    if !store.queued_mail(name)?.is_empty() {
        return Err(format!(
            "amh: {name} still has an undelivered message; finish or cancel delivery before closing"
        ));
    }
    work::close(&mut task)?;
    store.save(&task)?;
    store.place(&task)?;
    Ok(task)
}

/// Why another agent may not close `task` now: its agent is in a turn, whose work would be cut off.
pub fn in_turn(settings: &Settings, task: &crate::tasks::Task) -> Result<(), String> {
    let own = omnigent::own_address().is_ok_and(|own| own == task.address());
    if own || !task.address().starts_with(omnigent::PREFIX) || omnigent::status(settings, task.address()).0 != "running" {
        return Ok(());
    }
    Err(format!("amh: the agent of {} is in a turn; close it when that has ended (`amh agent status {}`), or end the turn first with `amh agent interrupt`", task.name, task.name))
}

/// Why `task` is not closed together with others: only by a call of its own.
fn only_alone(guests: &std::collections::BTreeSet<String>, task: &crate::tasks::Task) -> Option<String> {
    let why = if task.status() == "done" {
        return Some(format!("amh: {} is closed already", task.name));
    } else if omnigent::own_address().is_ok_and(|own| own == task.address()) {
        "is your own task"
    } else if guests.contains(&task.name) || task.name.starts_with("guest_") {
        "belongs to a guest"
    } else if task.field("is_manager") == Some("true") || task.status() == "long_running" {
        "is a standing role"
    } else {
        return None;
    };
    Some(format!("amh: {} {why}: close it in a call of its own", task.name))
}

/// Close several finished tasks with one message to the human in the thread `tag`: returns the closed ones, and why others are not (or their agent still runs).
// 🧑 "One thing managers have been doing poorly is closing agents. I think agents just sit around forever."
pub fn close_tasks(settings: &Settings, store: &Store, names: &[&str], tag: Option<&str>) -> Result<(Vec<String>, Vec<String>), String> {
    let mut names = names.to_vec();
    let mut seen = std::collections::BTreeSet::new();
    names.retain(|name| seen.insert(work::task_name(name)));
    let guests = crate::guest::guest_tasks(settings, &store.all()?);
    let (mut able, mut refused) = (Vec::new(), Vec::new());
    for name in names {
        let checked = store.load(name).and_then(|task| match only_alone(&guests, &task) {
            Some(why) => Err(why),
            None => in_turn(settings, &task).map(|()| task.name),
        });
        match checked {
            Ok(name) => able.push(name),
            Err(why) => refused.push(why),
        }
    }
    let mut closed = Vec::new();
    {
        let _lock = store.lock()?;
        let open = crate::requests::unresolved(&store.all()?)?;
        for name in able {
            match mark_done(store, &name, &open) {
                Ok(task) => closed.push(task),
                Err(why) => refused.push(why),
            }
        }
    }
    if let Some(tag) = tag.filter(|_| !closed.is_empty()) {
        let list: String = closed.iter().map(|task| format!("- {}\n", task.tag())).collect();
        let body = format!("Closed {} finished tasks. Write in the thread of one to open it again.\n{list}", closed.len());
        if let Err(error) = mail::send(settings, &store.state_dir, tag, "", &body, "amh", &[]) {
            refused.push(format!("amh: the human was not told: {error}"));
        }
    }
    let rules = crate::mail_routes::rules(settings).unwrap_or_default();
    for task in &closed {
        crate::request::say(&crate::mail_routes::still_named(&rules, &task.name));
        match omnigent::stop(settings, task.address()) {
            Err(error) if !error.starts_with("Omnigent answered 404") => {
                refused.push(format!("amh: {} is marked done, but its agent was not stopped: {error}", task.name));
            }
            _ => {}
        }
    }
    Ok((closed.into_iter().map(|task| task.name).collect(), refused))
}

/// Mark a task done, move it to `previous`, tell the human, stop its agent last, and return the agent's address.
///
/// `own` means the agent closes itself: its manager is told, and stopping the session ends the caller.
pub fn close_task(
    settings: &Settings,
    store: &Store,
    name: &str,
    agent_gone: bool,
    email: bool,
    own: bool,
) -> Result<String, String> {
    let task = {
        let _lock = store.lock()?;
        let _site = crate::store::Phase::new("agents.line314");
        mark_done(store, name, &crate::requests::unresolved(&store.all()?)?)?
    };
    let at = task.address();
    // 🧑 "When closing an agent, use the last email chain the agent used to send an automatic email ‘Closed xx:n’ with the agent’s window."
    if email && crate::requests::from_human(&task) {
        let body = format!("Closed {at}\n");
        mail::send(settings, &store.state_dir, task.tag(), "", &body, at, &[])
            .map_err(|error| format!("amh: {error}"))?;
    }
    // Such mail goes to the next matching route's task or the main manager; the route should still be fixed.
    let routes = crate::mail_routes::rules(settings).map_or_else(|_| String::new(), |rules| crate::mail_routes::still_named(&rules, name));
    crate::request::say(&routes);
    // 🧑 "Agents should be able to close themselves. Have a command in amh for that"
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
// 🧑 "Make it s.t. rotation works for Omnigent overall"
pub fn rotate(
    settings: &Settings,
    store: &Store,
    name: &str,
    tool: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<String, String> {
    let agent = |error: String| format!("amh: {error}");
    let old = store.load(name)?.address().to_owned();
    let Some(id) = old.strip_prefix(omnigent::PREFIX) else {
        return Err("amh: only Omnigent managers can be rotated".to_owned());
    };
    let path = format!("/v1/sessions/{id}?include_items=false");
    let session = omnigent::api(settings, "GET", &path, None).map_err(agent)?;
    let is_main = old == settings::get(settings, "main_manager");
    // 🧑 "I thought we banned Codex for manager roles? Switch everything to Claude ASAP!!": a rotated manager restarts on Claude unless told otherwise.
    let (tool, model) = if tool.is_none() && model.is_none() { (Some("claude"), Some(settings::get(settings, "launch.claude.model")).filter(|m| !m.is_empty())) } else { (tool, model) };
    let effort = effort.or(Some(settings::get(settings, "launch.claude.effort")).filter(|e| !e.is_empty()));
    let [tool, model, effort, workdir] = work::relaunch(&session, tool, model, effort)?;
    let root = store.root.display().to_string();
    let (request, record) = work::handover(name, &old, &root, &human_files(store, name));
    let start = Start {
        name,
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
// 🧑 "I see \"replace this agent\" does not trigger automatic replacement. It should"
pub fn replace(
    settings: &Settings,
    store: &Store,
    name: &str,
    message: &str,
    to: Option<(&str, &str, &str)>,
    why: &str,
) -> Result<String, String> {
    let agent = |error: String| format!("amh: {error}");
    let mut task = store.load(name)?;
    let old = task.address().to_owned();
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
    let request = work::replacement(&whole, &old, &root, &human_files(store, &task.name), message, &open);
    let is_manager = task.field("is_manager") == Some("true");
    let is_main = old == settings::get(settings, "main_manager");
    let record = format!("(agent replaced {why}: {old} handed over to a fresh agent)\n");
    let asked: Vec<(String, String)> = to
        .is_some_and(|to| to.0 == "codex" && why != crate::claude_first::TO_CODEX)
        .then(|| (CODEX_ASKED.to_owned(), "true".to_owned()))
        .into_iter()
        .collect();
    let started = start_agent(
        settings,
        store,
        &Start {
            name,
            fields: &asked,
            tool: &tool,
            model: &model,
            effort: &effort,
            workdir: &workdir,
            guide: work::guide(is_manager, is_main),
            request: &request,
            record: &record,
        },
    );
    // An agent that launched but did not show its first prompt in time is still the replacement: stop the old one regardless.
    let new = match started {
        Ok(new) => new,
        Err(error) => match store.load(name).map(|fresh| fresh.address().to_owned()) {
            Ok(new) if new != old => {
                eprintln!("{error}");
                new
            }
            _ => return Err(error),
        },
    };
    if let Err(error) = omnigent::stop(settings, &old) {
        eprintln!("amh: {name}: the replaced agent {old} was not stopped: {error}");
    }
    if let Some(manager) = task
        .field("managerat")
        .filter(|manager| *manager != old && !manager.is_empty())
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
// 🧑 "We need the ability to pin agent sessions to accounts, so burner sessions only burns the accounts. We want to use up and other accounts support that will be reserved for more important agents."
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
    }
    if store.contains(new.name)? {
        let old = store.load(new.name)?;
        let migrating = given(new.tool).is_some_and(|tool| old.field("tool") != Some(tool))
            && omnigent::status(settings, old.address()).0 == "paused";
        if !migrating && has_live_agent(settings, &old) {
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
            pinned_model(Some("burner"), "gpt-6.1-sol"),
            "burner/gpt-6.1-sol"
        );
        assert_eq!(
            pinned_model(Some("burner"), "old/gpt-6.1-sol"),
            "burner/gpt-6.1-sol"
        );
        assert_eq!(
            pinned_model(Some("none"), "burner/gpt-6.1-sol"),
            "gpt-6.1-sol"
        );
        assert_eq!(pinned_model(None, "vendor/m"), "vendor/m");
        assert_eq!(pinned_model(Some("None"), "burner/m"), "m");
    }
}


/// 🧑 "Task file names MUST be unique, descriptive, and shorter than 25 characters."
pub fn check_name(name: &str) -> Result<(), String> {
    let file_name = name.rsplit('/').next().unwrap_or(name);
    if file_name.trim_end_matches(".md").chars().count() + 3 >= 25 {
        return Err(format!(
            "amh: task file name {file_name:?} must be shorter than 25 characters, `.md` included"
        ));
    }
    Ok(())
}
