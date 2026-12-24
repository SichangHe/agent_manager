//! One amh request: who calls (request-scoped environment) and where its output goes, per thread, so the daemon can run many requests at once; outside the daemon both fall back to the process.
// The rework design: "CLI: ... sends a request id, argv, cwd and an allowlist of request-scoped env (`--task-file`, caller session); global settings (state dir, endpoints) are the daemon's own and never taken from a request"

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Write as _;

/// The environment variables a request may carry; everything else is the daemon's own.
pub const ALLOWED: [&str; 6] = [
    "AMH_CLIENT_PID",
    "OMNIGENT_RUNNER_PRIMARY_SESSION_ID",
    "OMO_AGENT_TASK_FILE",
    "AMH_HUMAN_STARTED",
    "TMUX_PANE",
    "USER",
];

thread_local! {
    static ENV: RefCell<Option<BTreeMap<String, String>>> = const { RefCell::new(None) };
    static OUT: RefCell<Option<String>> = const { RefCell::new(None) };
    static ERR: RefCell<Option<String>> = const { RefCell::new(None) };
    static ARGS: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    static CWD: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
}

/// Whether this thread serves a daemon request.
pub fn serving() -> bool {
    ENV.with_borrow(Option::is_some)
}

/// The command line of the request, or of this process.
pub fn args() -> Vec<String> {
    ARGS.with_borrow(Clone::clone)
        .unwrap_or_else(|| std::env::args().collect())
}

/// The caller's working directory.
pub fn cwd() -> std::path::PathBuf {
    CWD.with_borrow(Clone::clone)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
}

/// A line for standard error: captured for the request, else printed.
pub fn err(text: &str) {
    let captured = ERR.with_borrow_mut(|out| match out {
        Some(out) => {
            out.push_str(text);
            out.push('\n');
            true
        }
        None => false,
    });
    if !captured {
        let _ = writeln!(std::io::stderr(), "{text}");
    }
}

/// A request-scoped variable: from the request being served, else the process environment.
pub fn var(name: &str) -> Option<String> {
    ENV.with_borrow(|env| match env {
        Some(env) => env.get(name).cloned(),
        None => own_env(name),
    })
}

/// This process's variable `name`, except an agent identity it only inherited (`inherited_identity`).
pub fn own_env(name: &str) -> Option<String> {
    if name != "OMNIGENT_RUNNER_PRIMARY_SESSION_ID" {
        return std::env::var(name).ok();
    }
    // Meta Harness names its agents in `MH_AGENT`.
    let value = std::env::var(name).or_else(|_| std::env::var("MH_AGENT")).ok()?;
    (!inherited_identity()).then_some(value)
}

/// Whether this process's agent identity came through a tmux server that is not the agent's own Omnigent terminal:
/// a tmux server keeps the environment of whoever started it and hands it to every later pane, so another agent's workers there ran as that agent.
/// The nearest tmux ancestor decides: an Omnigent terminal (`omnigent-terminal-` socket) is the agent's own; any other tmux server is shared.
/// Under `mh serve` the identity is the agent's own, whatever the service itself was started in.
// (via oak_main_manager.md) "make amh stop agents' identity from leaking into tmux servers they start (or have amh ignore an inherited identity that doesn't match the caller)"
// oak_vl_lex_iter.md's Codex workers in tmux session cxb4 ran `amh human --add` as oak_browser.md, which had started oak's default tmux server.
pub fn inherited_identity() -> bool {
    let mut pid = std::process::id();
    for _ in 0..64 {
        let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
            return false;
        };
        let Some(parent) = status.lines().find_map(|line| line.strip_prefix("PPid:")).and_then(|p| p.trim().parse::<u32>().ok()) else {
            return false;
        };
        if parent <= 1 {
            return false;
        }
        let cmdline = std::fs::read(format!("/proc/{parent}/cmdline")).unwrap_or_default();
        let argv: Vec<String> = cmdline.split(|byte| *byte == 0).map(|part| String::from_utf8_lossy(part).into_owned()).collect();
        if let Some(inherited) = inherited_from(&argv) {
            return inherited;
        }
        pid = parent;
    }
    false
}

/// What an ancestor with command line `argv` says about `inherited_identity`; `None` when its own ancestors have to say. Pure.
fn inherited_from(argv: &[String]) -> Option<bool> {
    let program = argv.first().map(|first| first.rsplit('/').next().unwrap_or(first)).unwrap_or_default();
    if program == "tmux" || program.starts_with("tmux:") {
        return Some(!argv.iter().any(|arg| arg.contains("omnigent-terminal-")));
    }
    (program == "mh" && argv.get(1).is_some_and(|arg| arg == "serve")).then_some(false)
}

/// Print to the request's output, or to standard output; a reader that went away does not fail the action.
pub fn say(text: &str) {
    let captured = OUT.with_borrow_mut(|out| match out {
        Some(out) => {
            out.push_str(text);
            true
        }
        None => false,
    });
    if !captured {
        let _ = std::io::stdout().write_all(text.as_bytes());
    }
}

/// Run `work` as the request with `env` (only `ALLOWED` names kept), `args` and `cwd`, returning what it printed to standard output and to standard error.
pub fn serve<T>(
    env: &BTreeMap<String, String>,
    args: &[String],
    cwd: &std::path::Path,
    work: impl FnOnce() -> T,
) -> (T, String, String) {
    let kept = env
        .iter()
        .filter(|(name, _)| ALLOWED.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    ENV.set(Some(kept));
    OUT.set(Some(String::new()));
    ERR.set(Some(String::new()));
    ARGS.set(Some(args.to_vec()));
    CWD.set(Some(cwd.to_owned()));
    let result = work();
    ENV.set(None);
    ARGS.set(None);
    CWD.set(None);
    let out = OUT.take().unwrap_or_default();
    let err = ERR.take().unwrap_or_default();
    (result, out, err)
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_agent_of_meta_harness_keeps_its_identity_when_the_service_runs_in_tmux() {
        let says = |argv: &[&str]| super::inherited_from(&argv.iter().map(|&arg| arg.to_owned()).collect::<Vec<_>>());
        assert_eq!(says(&["/home/u/.local/bin/mh", "serve", "60"]), Some(false));
        assert_eq!(says(&["tmux", "new"]), Some(true));
        assert_eq!(says(&["tmux", "-S", "/tmp/omnigent-terminal-x/tmux.sock"]), Some(false));
        assert_eq!(says(&["/bin/bash"]), None);
    }

    #[test]
    fn a_served_request_sees_only_its_allowed_env_and_captures_output() {
        let env = [
            ("OMO_AGENT_TASK_FILE".to_owned(), "a.md".to_owned()),
            ("HOME".to_owned(), "/elsewhere".to_owned()),
        ]
        .into_iter()
        .collect();
        let (seen, out, _) = super::serve(&env, &[], std::path::Path::new("/"), || {
            super::say("hello\n");
            (super::var("OMO_AGENT_TASK_FILE"), super::var("HOME"))
        });
        assert_eq!(seen, (Some("a.md".to_owned()), None));
        assert_eq!(out, "hello\n");
        assert_eq!(
            super::var("OMO_AGENT_TASK_FILE"),
            std::env::var("OMO_AGENT_TASK_FILE").ok()
        );
    }
}
