//! `amh`, the agent manager helper: parse the command line, log the action, run it, exit.

// Its `eprintln!` replaces the standard one here too: inside amhd, standard error belongs to the request being served.
use crate::shared::{GatherExt as _};
#[macro_use(eprintln)]
extern crate amh_base;

mod actions;
mod last_task;
mod limits;
mod agents;
mod handoff;
mod archive;
mod busy;
mod claude_first;
mod cli;
mod compact;
mod daemon;
mod database;
mod decide;
mod fallback;
mod finished;
mod folders;
mod guest;
mod guest_replace;
mod host_restarts;
mod job_watch;
mod jobs;
mod log;
mod mail;
mod mail_routes;
mod meant;
mod meta_harness;
mod omnigent;
mod org;
mod quota_observer;
mod quota_pause;
mod remote;
mod renew;
mod release;
mod replies;
mod requests;
mod resources;
mod revive;
mod roles;
mod settings_check;
mod sessions;
mod stop_owed;
mod store;
mod state_pages;
mod stuck_queue;
mod tasks;
mod topics;
mod unclaimed;
mod urgent;
mod view;
mod wake;
mod watch;
mod work;
mod zulip;
mod zulip_cleanup;

// Named here so that every module says `crate::settings` whichever crate holds it.
use amh_base::{
    agent_files, agent_history, flagged, guest_files, guest_history, history, http, quota, quota_apikey, quota_core, quota_pace, quota_tokens, reading, request, secrets, settings, shared, taskfile,
};

use std::process::ExitCode;

use clap::{ArgAction, ArgMatches, Command};
use serde_json::{Map, Value};

/// The values that name a task file.
const TASK_KEYS: [&str; 5] = ["task", "who", "source", "to", "task_file"];

/// Copies of what only the calling process can read, removed when the daemon has answered.
#[derive(Default)]
struct Copies(Option<std::path::PathBuf>, usize);
impl Drop for Copies {
    fn drop(&mut self) {
        if let Some(folder) = &self.0 {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}
impl Copies {
    /// `path` as the daemon can read it: standard input, `/dev/fd/N`, `/proc/self/...` and pipes mean something else, or
    /// nothing, in another process, so their contents are copied into a private folder under `state_dir`.
    fn readable(&mut self, path: &str, state_dir: &std::path::Path) -> Result<String, String> {
        use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt};
        let own = ["/dev/stdin", "/dev/fd/", "/proc/self/", "/proc/thread-self/"]
            .iter()
            .any(|start| path.starts_with(start))
            || std::fs::metadata(path).is_ok_and(|meta| meta.file_type().is_fifo());
        if !own {
            return Ok(path.to_owned());
        }
        let failed = |error: std::io::Error| format!("amh: cannot read {path}: {error}");
        let mut from = std::fs::File::open(path).map_err(failed)?;
        let folder = match &self.0 {
            Some(folder) => folder.clone(),
            None => {
                let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
                let folder = state_dir.join(format!("input-{}-{nanos}", std::process::id()));
                std::fs::DirBuilder::new().mode(0o700).create(&folder).map_err(failed)?;
                self.0.insert(folder).clone()
            }
        };
        self.1 += 1;
        let copy = folder.join(format!("{}-{}", self.1, path.rsplit('/').next().unwrap_or_default()));
        let mut to = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&copy).map_err(failed)?;
        std::io::copy(&mut from, &mut to).map_err(failed)?;
        Ok(copy.display().to_string())
    }
}

/// Turn the chosen action and its values into one JSON object: `group`, `action`, and each value under its name.
/// Send this command to amhd and print its answer; `None` when it should run here (no daemon, opted out, or a command that needs this terminal).
fn through_daemon(values: &Value) -> Option<ExitCode> {
    use std::io::{BufRead, BufReader, Write};
    // Clients use the daemon with `AMH_CLIENT=1`, or after the cut-over, which leaves `amhd.client` in the state dir; `AMH_CLIENT=0` runs here regardless.
    match std::env::var("AMH_CLIENT").as_deref() {
        Ok("1") => {}
        Ok("0") => return None,
        _ if !settings::state_dir().join(daemon::CLIENT_MARK).exists() => return None,
        _ => {}
    }
    let local = matches!(
        (values["group"].as_str(), values["action"].as_str()),
        (
            Some("short"),
            Some("daemon" | "edit" | "view" | "stop" | "release")
        ) | (Some("manager"), Some("watch" | "watchers"))
            | (Some("agent"), Some("view"))
            | (Some("quota"), Some("serve"))
            | (Some("resources"), _)
    ) || (
        // Commands that may ask the human y/N at a terminal run here, where the terminal is.
        std::io::IsTerminal::is_terminal(&std::io::stdin())
            && matches!(
                (values["group"].as_str(), values["action"].as_str()),
                (Some("task"), Some("close" | "start" | "reopen"))
            )
    );
    let stdin_body =
        values["group"] == "tell" && values["text"].is_null() && values["file"].is_null();
    let reads = matches!(values["action"].as_str(), Some("human" | "manager" | "agent"));
    if local || (stdin_body && !reads) {
        return None;
    }
    // Read here, so the daemon never waits on a terminal, and sent like any other text, so it cannot overtake an earlier message.
    let body = match stdin_body.then(|| std::io::read_to_string(std::io::stdin())) {
        Some(Ok(body)) => Some(work::unix_lines(&body)),
        Some(Err(error)) => {
            eprintln!("amh: cannot read standard input: {error}");
            return Some(ExitCode::FAILURE);
        }
        None => None,
    };
    let socket = daemon::socket_path(&settings::state_dir());
    // Without the daemon running, `AMH_CLIENT` unset and no marker ran here above; with them, wait out a restart (about 30 s) instead of writing beside the daemon.
    let mut stream = None;
    for wait_ms in [0, 100, 200, 500, 1000, 2000, 4000, 8000, 15000] {
        std::thread::sleep(std::time::Duration::from_millis(wait_ms));
        if let Ok(connected) = std::os::unix::net::UnixStream::connect(&socket) {
            stream = Some(connected);
            break;
        }
    }
    let Some(mut stream) = stream else {
        eprintln!(
            "amh: amhd is not answering at {}; nothing ran. To run without it: AMH_CLIENT=0 amh ..., or remove {} (rollback)",
            socket.display(),
            daemon::CLIENT_MARK
        );
        return Some(ExitCode::from(75));
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    // Paths are the caller's: make them absolute, since the daemon has its own working directory.
    const PATH_FLAGS: [&str; 7] = [
        "--file", "--attach", "--prompt", "--dir", "--image", "--repo", "--html",
    ];
    let absolute = |path: &str| match path {
        "-" => path.to_owned(),
        _ if path.starts_with('/') => path.to_owned(),
        _ => cwd.join(path).display().to_string(),
    };
    // Those of the path flags that name something to read.
    const READ_FLAGS: [&str; 4] = ["--file", "--attach", "--prompt", "--image"];
    let state_dir = settings::state_dir();
    let mut copies = Copies::default();
    let mut given = |flag: &str, path: &str| {
        let path = absolute(path);
        if READ_FLAGS.contains(&flag) { copies.readable(&path, &state_dir) } else { Ok(path) }
    };
    let mut argv: Vec<String> = Vec::new();
    let mut flag_before: Option<String> = None;
    let mut only_text = false;
    for arg in std::env::args() {
        let shown = match (flag_before.take(), arg.split_once('=')) {
            _ if only_text => Ok(arg.clone()),
            (Some(flag), _) => given(&flag, &arg),
            (None, Some((flag, path))) if PATH_FLAGS.contains(&flag) => given(flag, path).map(|path| format!("{flag}={path}")),
            _ => {
                only_text = arg == "--";
                flag_before = PATH_FLAGS.contains(&arg.as_str()).then(|| arg.clone());
                Ok(arg)
            }
        };
        match shown {
            Ok(shown) => argv.push(shown),
            Err(error) => {
                eprintln!("{error}");
                return Some(ExitCode::FAILURE);
            }
        }
    }
    if let Some(body) = body {
        if !argv.iter().any(|arg| arg == "--") {
            argv.push("--".to_owned());
        }
        argv.push(body);
    }
    let mut env = serde_json::Map::new();
    for name in request::ALLOWED {
        if let Some(value) = request::own_env(name) {
            env.insert(name.to_owned(), value.into());
        }
    }
    if !env.contains_key("AMH_HUMAN_STARTED") {
        let human = if actions::human_terminal() { "1" } else { "0" };
        env.insert("AMH_HUMAN_STARTED".to_owned(), human.into());
    }
    // The daemon names an unidentified caller by the client's pid, not its own.
    env.insert(
        "AMH_CLIENT_PID".to_owned(),
        std::process::id().to_string().into(),
    );
    let id = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let request = serde_json::json!({"argv": argv, "env": env, "cwd": cwd, "id": id});
    // Once connected, never fall back to running here: the daemon may have applied the request. A retry with the same id gets the stored outcome.
    let mut reply = None;
    // About 30 s in all, longer than a daemon restart.
    for wait_ms in [0, 200, 500, 1000, 2000, 4000, 8000, 15000] {
        std::thread::sleep(std::time::Duration::from_millis(wait_ms));
        if wait_ms > 0 {
            match std::os::unix::net::UnixStream::connect(&socket) {
                Ok(again) => stream = again,
                Err(_) => continue,
            }
        }
        let mut line = String::new();
        let sent = stream
            .write_all((request.to_string() + "\n").as_bytes())
            .and_then(|()| BufReader::new(&stream).read_line(&mut line).map(|_| ()));
        if let Ok(Ok(answer)) = sent.map(|()| serde_json::from_str::<Value>(&line)) {
            reply = Some(answer);
            break;
        }
    }
    let Some(reply) = reply else {
        eprintln!("amh: amhd did not answer; the request may or may not have run");
        return Some(ExitCode::from(75));
    };
    print!("{}", reply["out"].as_str().unwrap_or_default());
    eprint!("{}", reply["err"].as_str().unwrap_or_default());
    Some(ExitCode::from(reply["code"].as_u64().unwrap_or(1) as u8))
}

pub(crate) fn parsed(command: &Command, matches: &ArgMatches) -> Value {
    let (group, group_matches) = matches.subcommand().expect("clap requires a group");
    let top = command
        .find_subcommand(group)
        .expect("clap matched this command");
    // A short command for the human has no actions under it; it is its own action in the group `short`.
    let (group, action, values, leaf) = match group_matches.subcommand() {
        Some((action, values)) => {
            let leaf = top
                .find_subcommand(action)
                .expect("clap matched this action");
            (group, action, values, leaf)
        }
        None => ("short", group, group_matches, top),
    };
    let mut object = Map::from_iter([
        ("group".to_owned(), Value::from(group)),
        ("action".to_owned(), Value::from(action)),
    ]);
    for arg in leaf.get_arguments() {
        let id = arg.get_id().as_str();
        let value = match arg.get_action() {
            ArgAction::SetTrue => Value::from(values.get_flag(id)),
            ArgAction::Append => values
                .get_many::<String>(id)
                .map(|many| many.cloned().gather::<Vec<_>>())
                .unwrap_or_default()
                .into(),
            ArgAction::Set => values.get_one::<String>(id).cloned().into(),
            _ => continue,
        };
        // Task names are accepted with or without `.md`, and as full paths.
        let named = |given: &Value| {
            given
                .as_str()
                .map_or(Value::Null, |given| work::task_name(given).into())
        };
        let value = match (TASK_KEYS.contains(&id), &value) {
            (true, Value::String(_)) => named(&value),
            (true, Value::Array(many)) => many.iter().map(named).gather(),
            _ => value,
        };
        object.insert(id.to_owned(), value);
    }
    if let Ok(Some(task)) = values.try_get_one::<String>("task_file") {
        object.insert("task_file".to_owned(), work::task_name(task).into());
    }
    Value::Object(object)
}

fn main() -> ExitCode {
    // Claude Code runs this after every step of every agent: before all else, and never a failure.
    if std::env::args().nth(1).as_deref() == Some("hook") && std::env::args().len() == 2 {
        if let Some(answer) = std::io::read_to_string(std::io::stdin()).ok().and_then(|text| reading::hook(&text)) {
            println!("{answer}");
        }
        return ExitCode::SUCCESS;
    }
    // The detached child launches agents; they must not inherit the marker, or their own starts would block again.
    let detached = std::env::var_os("AMH_DETACHED").is_some();
    // SAFETY: single-threaded at this point.
    unsafe { std::env::remove_var("AMH_DETACHED") };
    let command = cli::command();
    let values = parsed(&command, &command.clone().get_matches());
    // Reads only the settings files, which may be the very thing that keeps every other command from working.
    if values["group"].as_str() == Some("settings") {
        let files: Vec<String> = values["file"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).map(str::to_owned).gather();
        let (report, good) = settings_check::run(&files);
        print!("{report}");
        return ExitCode::from(u8::from(!good));
    }
    // Stage 1 of the rework: with `AMH_CLIENT=1`, commands go to a running amhd instead of opening the store here.
    if let Some(code) = through_daemon(&values) {
        return code;
    }
    let line = match values["group"].as_str() {
        // Its arguments may hold secrets.
        Some("resources") => {
            let mut shown = values.clone();
            let words: Vec<&str> = values["command"].as_array().into_iter().flatten().filter_map(Value::as_str).gather();
            shown["command"] = limits::shown(&words.join(" ")).into();
            shown.to_string()
        }
        _ => values.to_string(),
    };
    // These do not end by themselves, so their start is logged too.
    if matches!(
        (values["group"].as_str(), values["action"].as_str()),
        (Some("agent"), Some("view"))
            | (Some("manager"), Some("watch"))
            | (Some("quota"), Some("serve"))
            | (Some("resources"), Some("run"))
    ) {
        log::record(&line, "started");
    }
    // A start that must wait for a slot (limited per minute on each machine) would block its caller until a tool timeout
    // kills it. Such a start goes on in the background and the caller gets an answer at once.
    if matches!(
        (values["group"].as_str(), values["action"].as_str()),
        (Some("task"), Some("start"))
            | (Some("agent"), Some("replace"))
            | (Some("manager"), Some("rotate"))
    ) && !detached
    {
        // A start queued in the background prints its refusal only to a file, so a bad name is refused here, before queueing.
        if values["action"].as_str() == Some("start")
            && let Some(task) = values.get("task").and_then(|t| t.as_str())
            && let Err(error) = agents::check_name(&work::task_name(task))
            && settings::load().is_ok_and(|s| !store::Store::new(&s).contains(&work::task_name(task)).unwrap_or(true))
        {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
        let ahead = omnigent::start_backlog();
        if ahead > 0 {
            match detach() {
                Ok(out) => {
                    println!(
                        "queued: {ahead} start(s) ahead (machine-wide limit: launch.starts_per_minute in config.toml, default 2); it goes on in the background, output in {out}; check later with `amh agent status`"
                    );
                    log::record(&line, "detached");
                    return ExitCode::SUCCESS;
                }
                Err(error) => {
                    eprintln!("amh: cannot run the start in the background ({error}); waiting here")
                }
            }
        }
    }
    let began = std::time::Instant::now();
    let code = actions::run(&values).unwrap_or_else(|message| {
        eprintln!("{message}");
        1
    });
    // Task files are rebuilt lazily, to keep the lock short: files of the tasks this command changed are written now, after the lock is released.
    if store::LOCKED.load(std::sync::atomic::Ordering::Relaxed)
        && let Err(error) =
            settings::load().and_then(|settings| store::Store::new(&settings).refresh_exports())
    {
        eprintln!("amh: task files not refreshed yet (the watcher will): {error}");
    }
    let us = |us: &std::sync::atomic::AtomicU64| us.load(std::sync::atomic::Ordering::Relaxed);
    log::record(
        &line,
        &format!(
            "exit={code} duration_ms={} lock_wait_us={} lock_hold_us={} build={}",
            began.elapsed().as_millis(),
            us(&store::LOCK_WAIT_US),
            us(&store::LOCK_HOLD_US),
            env!("AMH_BUILD")
        ),
    );
    ExitCode::from(code)
}

/// Run this same command again in its own session, so the caller's exit or kill does not stop it; returns the output file.
fn detach() -> Result<String, String> {
    let out = std::env::temp_dir().join(format!("amh-start-{}.txt", std::process::id()));
    let file = std::fs::File::create(&out).map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new("setsid")
        .arg(exe)
        .args(std::env::args_os().skip(1))
        .env("AMH_DETACHED", "1")
        // The detached start has no terminal; it keeps whether the human ran the command, for the owed first reply.
        .env(
            "AMH_HUMAN_STARTED",
            if actions::human_terminal() { "1" } else { "0" },
        )
        .stdin(std::process::Stdio::null())
        .stdout(file.try_clone().map_err(|e| e.to_string())?)
        .stderr(file)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(out.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tell_accepts_task_file_before_and_after_recipient() -> Result<(), clap::Error> {
        for args in [
            vec!["amh", "--task-file", "a.md", "tell", "manager", "hello"],
            vec!["amh", "tell", "--task-file", "a.md", "manager", "hello"],
            vec!["amh", "tell", "manager", "--task-file", "a.md", "hello"],
            vec![
                "amh",
                "tell",
                "--task-file",
                "a.md",
                "human",
                "--subject",
                "hello",
                "body",
            ],
            vec![
                "amh",
                "tell",
                "--task-file",
                "a.md",
                "agent",
                "b.md",
                "--file",
                "/tmp/message",
            ],
        ] {
            let command = cli::command();
            let matches = command.clone().try_get_matches_from(args)?;
            let values = parsed(&command, &matches);
            assert_eq!(values["task_file"], "a.md");
        }
        Ok(())
    }
}
