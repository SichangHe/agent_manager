//! The action log: one line for every `amh` action, saying when, who, what, and how it ended.
// 🧑 "We should also log all the events (resolution requested, etc.) and who did those (agent ID or tmux window)."
// 🧑 "We need auditability and observability instead so agents can diagnose when bugs do occur"

use std::fs::{self, OpenOptions};
use std::io::Write;

use crate::settings;

/// Who is calling: the agent's Omnigent session, else its tmux pane, else the login name.
pub fn caller() -> String {
    let set = |name: &str| crate::request::var(name).filter(|value| !value.is_empty());
    if let Some(session) = set("OMNIGENT_RUNNER_PRIMARY_SESSION_ID") {
        format!("omnigent://{session}")
    } else if let Some(task) = task_caller() {
        task
    } else if let Some(pane) = set("TMUX_PANE") {
        format!("tmux-pane:{pane}")
    } else {
        set("USER").map_or_else(
            || {
                format!(
                    "terminal:{}",
                    set("AMH_CLIENT_PID").unwrap_or_else(|| std::process::id().to_string())
                )
            },
            |user| format!("user:{user}"),
        )
    }
}

/// A caller that explicitly supplies its launch identity when the runner environment is absent.
fn task_caller() -> Option<String> {
    let args: Vec<String> = crate::request::args();
    let named = args
        .windows(2)
        .find(|pair| pair[0] == "--task-file")
        .map(|pair| pair[1].clone())
        .or_else(|| {
            args.iter()
                .find_map(|arg| arg.strip_prefix("--task-file=").map(str::to_owned))
        })
        .or_else(|| crate::request::var("OMO_AGENT_TASK_FILE"))?;
    let values = settings::load().ok()?;
    let name = crate::work::task_name(&named);
    let text = fs::read_to_string(settings::work_logs(&values).join(&name)).ok()?;
    let task = crate::tasks::Task::parse(&name, &text).ok()?;
    (!task.address().is_empty()).then(|| task.address().to_owned())
}

/// Append a structured domain event; unlike diagnostic action logging, report write failure.
pub fn event(
    folder: &std::path::Path,
    kind: &str,
    subject: &str,
    data: serde_json::Value,
) -> Result<(), String> {
    if folder.join("amh.sqlite3").exists() {
        return crate::database::Database::open(&folder.join("amh.sqlite3"))?
            .commit(&[], &[event_value(kind, subject, data)]);
    }
    fs::create_dir_all(folder).map_err(|e| format!("amh: cannot create event directory: {e}"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join("amh-events.jsonl"))
        .map_err(|e| format!("amh: cannot open event log: {e}"))?;
    writeln!(file, "{}", serde_json::json!({"time": chrono::Local::now().to_rfc3339(), "actor": caller(), "kind": kind, "subject": subject, "data": data}))
        .map_err(|e| format!("amh: cannot append event: {e}"))
}

pub fn event_value(kind: &str, subject: &str, data: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"time": chrono::Local::now().to_rfc3339(), "actor": caller(), "kind": kind, "subject": subject, "data": data})
}

/// Append one line to `amh-actions.log` in the state folder; a failure to log never fails the action.
pub fn record(parsed: &str, outcome: &str) {
    let folder = settings::state_dir();
    let _ = fs::create_dir_all(&folder);
    if let Ok(mut log) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join("amh-actions.log"))
    {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(log, "{now} {} {outcome} {parsed}", caller());
    }
}

/// The file standard output is redirected to (by systemd, launchd or a shell), when it is a regular file.
fn stdout_file() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "linux")]
    let path = std::fs::read_link("/proc/self/fd/1").ok();
    #[cfg(target_os = "macos")]
    let path = {
        let mut buf = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH writes at most PATH_MAX bytes into `buf`.
        let got = unsafe { libc::fcntl(1, libc::F_GETPATH, buf.as_mut_ptr()) };
        (got != -1).then(|| {
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            std::path::PathBuf::from(String::from_utf8_lossy(&buf[..end]).into_owned())
        })
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let path: Option<std::path::PathBuf> = None;
    path.filter(|path| path.metadata().is_ok_and(|meta| meta.is_file()))
}

/// Keep amh's own log (its standard output and error) under `log.max_mb` (default 64): past it, the file moves to `NAME.1` (replacing the older one) and a fresh file takes its place.
// 🤖 (lab hosts) "the Mac's amhd log reached 15.5 GB (238.7M lines) ... lab watchers now append ... with no rotation"
pub fn cap_own_log(settings: &std::collections::BTreeMap<String, String>) {
    let max_mb: u64 = crate::settings::get(settings, "log.max_mb").parse().unwrap_or(64);
    let Some(path) = stdout_file() else { return };
    if path.metadata().map_or(0, |meta| meta.len()) < max_mb * 1024 * 1024 {
        return;
    }
    let mut old = path.clone().into_os_string();
    old.push(".1");
    if std::fs::rename(&path, &old).is_err() {
        return;
    }
    let Ok(fresh) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else { return };
    use std::os::fd::AsRawFd;
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    // SAFETY: dup2 onto the process's own standard output and error, with a descriptor that stays open for the call.
    unsafe {
        libc::dup2(fresh.as_raw_fd(), 1);
        libc::dup2(fresh.as_raw_fd(), 2);
    }
    println!("amh: log passed {max_mb} MB: the earlier part is in {}", std::path::Path::new(&old).display());
}
