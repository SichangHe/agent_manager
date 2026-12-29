//! The human's command-line view of an agent: its live terminal, opened in the caller's terminal.
//! An agent of Meta Harness has none: the Neovim UI `mh-ui` takes its place, else its conversation followed as text.
// The view is in the terminal, not a browser: connect from tmux, and disconnect while the agent keeps running.

use crate::shared::{GatherExt as _};
use std::collections::BTreeMap;
use std::fs;
use std::io::{IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::process::Command;

use crate::tasks::Task;
use crate::{omnigent, settings};

/// Replace this process with a view of the agent named by a task file or an address. Returns only on failure, or for an agent of
/// Meta Harness: with the end of its conversation when nobody watches a terminal, or when the service ends while following.
pub fn open(who: &str, read_only: bool) -> Result<String, String> {
    if let Ok((id, values)) = agent_id(who)
        && let Some(page) = crate::meta_harness::history(&values, &id, 50)
    {
        let page = page.map_err(|error| format!("amh: {error}"))?;
        return match std::io::stdout().is_terminal() {
            false => Ok(conversation(&page)),
            true => watch(&values, &id, read_only, &page),
        };
    }
    Err(match terminal(who) {
        Ok((socket, target)) => {
            let mut attach = Command::new("tmux");
            // The agent's terminal lives on its own tmux server, so the caller's `TMUX` must not apply.
            attach
                .env_remove("TMUX")
                .args(["-S", &socket])
                // Omnigent's tmux has no prefix key, so nothing would detach. `;` separates tmux commands.
                .args(["bind-key", "-n", "C-q", "detach-client", ";", "set-option", "-g", "display-time", "4000", ";", "attach-session", "-t", &target]);
            if read_only {
                attach.arg("-r");
            }
            attach.args([";", "display-message", "Ctrl-Q leaves; the agent goes on"]);
            format!("amh: cannot start tmux: {}", attach.exec())
        }
        Err(message) => format!("amh: {message}"),
    })
}

/// The ID of the agent named by a task file or an address, and the settings.
fn agent_id(who: &str) -> Result<(String, std::collections::BTreeMap<String, String>), String> {
    let values = settings::load()?;
    let address = if who.ends_with(".md") {
        let text = fs::read_to_string(settings::work_logs(&values).join(who))
            .map_err(|_| format!("no task file {who} in the work-log root"))?;
        Task::parse(who, &text)?.address().to_owned()
    } else {
        who.to_owned()
    };
    let id = address.strip_prefix(omnigent::PREFIX).ok_or_else(|| format!("{address} is not an agent's address"))?;
    Ok((id.to_owned(), values))
}

/// Open the conversation with the `meta_harness.view` command; without it, or to only watch, print it as it goes on until Ctrl-C.
fn watch(values: &BTreeMap<String, String>, id: &str, read_only: bool, page: &serde_json::Value) -> Result<String, String> {
    if !read_only && let Ok(mut view) = settings::command(values, "meta_harness.view") {
        let done = view.arg(id).env("MH_DIR", crate::meta_harness::dir(values)).status();
        // The settings are shared by all machines, and this one may lack the program (127).
        match done.map_err(|error| format!("amh: cannot start a shell: {error}"))?.code() {
            Some(127) => {}
            Some(0) => return Ok(String::new()),
            code => return Err(format!("amh: `meta_harness.view` ended with {}", code.map_or("a signal".to_owned(), |code| format!("exit code {code}")))),
        }
    }
    let print = |text: &str| {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{text}").and_then(|()| out.flush());
    };
    print(&conversation(page));
    eprintln!("amh: following the conversation; Ctrl-C leaves, the agent goes on");
    crate::meta_harness::follow(values, id, page["end"].as_u64(), |news| {
        if news["new"] == true {
            print("== the conversation was cleared");
        }
        let text = conversation(news);
        if !text.is_empty() {
            print(&text);
        }
    })
    .map(|()| String::new())
    .map_err(|error| format!("amh: {error}"))
}

/// Entries of a conversation of an agent that has no terminal.
fn conversation(page: &serde_json::Value) -> String {
    let items = page["items"].as_array().into_iter().flatten();
    let shown = items.map(|item| {
        let text = |name: &str| item[name].as_str().unwrap_or_default();
        format!("== {} {}\n{}", text("kind"), text("name"), text("text"))
    });
    shown.gather::<Vec<_>>().join("\n")
}

/// Find the tmux socket and target of the agent's running terminal.
fn terminal(who: &str) -> Result<(String, String), String> {
    let (session, values) = agent_id(who)?;
    let address = format!("{}{session}", omnigent::PREFIX);
    let parked = format!(
        "{address} has no running terminal; Omnigent parks idle agents. Message it to wake it (`amh tell agent`), then view it again"
    );
    let resources = omnigent::api(
        &values,
        "GET",
        &format!("/v1/sessions/{session}/resources"),
        None,
    )
    .map_err(|error| format!("{parked} ({error})"))?;
    let running = resources["data"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|resource| resource["type"] == "terminal" && resource["metadata"]["running"] == true);
    let text = |value: &serde_json::Value| value.as_str().map(str::to_owned);
    running
        .and_then(|resource| {
            Some((
                text(&resource["metadata"]["tmux_socket"])?,
                text(&resource["metadata"]["tmux_target"])?,
            ))
        })
        .ok_or(parked)
}
