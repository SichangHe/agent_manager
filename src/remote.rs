//! Agents on several machines: each machine is known by its Zulip bot, and a message for an agent that is not on this machine goes through the agents' Zulip channel.
//!
//! Settings: `zulip.agent_stream` (the channel) and `zulip.main_bot` (the main machine's bot email) live in the shared `config.toml`; each machine's own bot login (`zulip.env_file`) lives in its `env.toml`.
// 🧑 "There should be a built-in command for AMH to send stuff to another computer. Maybe we need to change the task metadata to include which machine it runs on ... based on which bot it has inside the configuration or state of AMH. After that, the agents would send messages just like they are on a same machine. But, AMH would figure out whether they go through Zulip or not."

use std::collections::BTreeMap;

type Settings = BTreeMap<String, String>;

/// The agents' channel, or `None` when cross-machine messaging is off.
pub fn stream(settings: &Settings) -> Option<&str> {
    Some(crate::settings::get(settings, "zulip.agent_stream")).filter(|name| !name.is_empty())
}

/// This machine's bot email: its identity among machines.
pub fn me(settings: &Settings) -> Result<String, String> {
    crate::zulip::bot_email(settings)
}

/// This machine's name for task files: its bot email without `-bot@SITE`; `None` when cross-machine messaging is off.
pub fn machine(settings: &Settings) -> Option<String> {
    stream(settings)?;
    let email = me(settings).ok()?;
    let user = email.split('@').next().unwrap_or(&email);
    Some(user.strip_suffix("-bot").unwrap_or(user).to_owned())
}

/// Whether task `task` runs on another machine: its `machine:` names a machine other than this one.
/// Work logs shared on one branch hold every machine's tasks, so having the task file does not make it local.
// 🧑 "amh should deliver based on which machine the agent is on"
pub fn task_elsewhere(settings: &Settings, task: &crate::tasks::Task) -> bool {
    match (machine(settings), task.field("machine")) {
        (Some(me), Some(theirs)) => !theirs.is_empty() && theirs != me && !retired(settings, theirs),
        _ => false,
    }
}

/// What to say of a task on another machine instead of a state this machine cannot know.
pub fn where_it_runs(task: &crate::tasks::Task) -> String {
    format!(
        "it belongs to machine {}, and only amh there knows whether it runs; its address here may be old. Do not replace it from here. `amh tell agent {}` reaches it",
        task.field("machine").unwrap_or_default(),
        task.name
    )
}

/// Whether machine `name` is listed in `zulip.retired_machines` (comma-separated): its agents are gone for good.
// 🧑 "Shut down all activities on exxact after the next reboot" / "Assume all agents on exxact is permanently dead"
pub fn retired(settings: &Settings, name: &str) -> bool {
    crate::settings::get(settings, "zulip.retired_machines").split(',').any(|listed| listed.trim() == name)
}

/// Whether task `task` ran on a retired machine: its agent is gone, so its messages go to its manager and nobody revives it.
pub fn task_retired(settings: &Settings, task: &crate::tasks::Task) -> bool {
    task.field("machine").is_some_and(|name| !name.is_empty() && retired(settings, name))
}

/// Whether task `tag`, whose file names machine `at`, moved to machine `me`: `me` took it over as `ME_TAG` (`oak_tt_steer` on `oak-amh`,
/// `machine_of` gives that task's machine), or `zulip.moved_threads` (`listed`, comma-separated) names it, for a successor of another name. Pure.
// 🧑 (Dec 25) "A thread should only be retired if we explicitly retire it. Or explicitly close that agent, and obviously. For the threads, we retire for the migration across machines. They should be close."
pub fn moved_here(me: &str, tag: &str, at: &str, listed: &str, machine_of: impl Fn(&str) -> Option<String>) -> bool {
    if at.is_empty() || at == me {
        return false;
    }
    let prefix = me.strip_suffix("-amh").unwrap_or(me);
    listed.split(',').any(|name| name.trim().trim_end_matches(".md") == tag) || machine_of(&format!("{prefix}_{tag}")).is_some_and(|its| its == me)
}

/// Whether machine `name` reads the human's messages in its own tasks' threads itself (every live machine unless listed in `zulip.forwarded_machines`),
/// so the main machine leaves those threads to it instead of forwarding them through the agents' channel.
// 🧑 "Why does my message to through oak to reach you? Shouldn't each machine subscribe to their own amh threads?"
// 🧑 "Unacceptable. That should be part of the amh setup": every machine does this by default; `zulip.forwarded_machines` lists any that still need the main machine to forward (an amh older than d1c45f5).
pub fn reads_own_threads(settings: &Settings, name: &str) -> bool {
    let listed = |key: &str| crate::settings::get(settings, key).split(',').any(|listed| listed.trim() == name);
    !name.is_empty() && !retired(settings, name) && !listed("zulip.forwarded_machines")
}

/// Whether this machine takes in the human's messages: the main machine does, and so does one that reads its own threads.
pub fn takes_in_human(settings: &Settings) -> bool {
    is_main(settings) || machine(settings).is_some_and(|me| reads_own_threads(settings, &me))
}

/// Whether task file `name` exists here and runs on this machine.
pub fn here(settings: &Settings, store: &crate::store::Store, name: &str) -> Result<bool, String> {
    Ok(store.contains(name)? && !task_elsewhere(settings, &store.load(name)?))
}

/// Whether `task` is a machine's main manager: this machine's own, or one listed in `main_managers`. A main manager reports to the human; its `managerat` is history.
pub fn is_main_manager(settings: &Settings, task: &crate::tasks::Task) -> bool {
    task.address() == crate::settings::get(settings, "main_manager")
        || crate::settings::main_managers(settings).iter().any(|name| *name == task.name)
}

/// The task whose agent is the human manager: `human_manager`, else this machine's main manager; none when set to `none`, and none off the main machine.
/// All else about the role is in that agent's instructions; amh only sends it the human's changed items and the reminder to reorder threads, and names it in `amh agent org`.
// 🧑 "Currently, the main manager. On Oak also acts as the human manager, and AMH needs to track which. Agent has this thing, in some way that is not intrusive to the rest of the system."
pub fn human_manager(settings: &Settings) -> Option<String> {
    let get = |key| crate::settings::get(settings, key);
    let named = match get("human_manager") {
        "" => get("main_manager_task"),
        named => named,
    };
    (!named.is_empty() && named != "none" && is_main(settings)).then(|| crate::work::task_name(named))
}

/// Where a message to this machine's main manager at `recipient` goes when it cannot be delivered here: another machine's main manager, picked by `pick`.
/// None when `recipient` is not this machine's main manager, or no other main manager is listed.
// 🧑 "if one of them fails, it would just randomly forward that message to another main manager"
pub fn failover_manager(settings: &Settings, recipient: &str, pick: usize) -> Option<String> {
    let own = crate::settings::get(settings, "main_manager");
    if own.is_empty() || recipient != own {
        return None;
    }
    let own_task = crate::settings::get(settings, "main_manager_task");
    let others: Vec<String> = crate::settings::main_managers(settings)
        .into_iter()
        .filter(|name| name != own_task && name != own)
        .collect();
    (!others.is_empty()).then(|| others[pick % others.len()].clone())
}

/// Whether this machine is the main one: it takes the human's messages and email, and posts no task here claims.
/// With no `zulip.main_bot`, every machine is (one machine alone).
pub fn is_main(settings: &Settings) -> bool {
    match crate::settings::get(settings, "zulip.main_bot") {
        "" => true,
        main => me(settings).is_ok_and(|email| email == main),
    }
}

/// The topic for task file `who` when this machine has no such task and the agents' channel is on: the task's tag.
pub fn topic_for(settings: &Settings, store: &crate::store::Store, who: &str) -> Result<Option<String>, String> {
    if stream(settings).is_none() || !who.ends_with(".md") || here(settings, store, who)? {
        return Ok(None);
    }
    Ok(Some(who.trim_end_matches(".md").to_owned()))
}

/// Whether a failed lookup of `address` in this machine's Omnigent means the agent lives elsewhere:
/// Omnigent does not know the session, or, on a machine other than the main one, there is no Omnigent here.
pub fn elsewhere(settings: &Settings, lookup_error: &str) -> bool {
    stream(settings).is_some()
        && (lookup_error.contains("answered 404")
            || (!is_main(settings) && lookup_error.starts_with("Omnigent is unreachable") && no_omnigent_here(lookup_error)))
}

/// Whether an unreachable Omnigent means none runs on this machine (the connection was refused),
/// rather than a slow or busy one, whose agents are still here and whose messages must wait, not go elsewhere.
// (via mac_main_manager.md) ruby1's watcher reposted messages for its own ruby1_manager.md while ruby1's Omnigent answered in 2-11 s.
fn no_omnigent_here(lookup_error: &str) -> bool {
    let lower = lookup_error.to_lowercase();
    lower.contains("connection refused") || lower.contains("os error 111") || lower.contains("os error 61")
}

/// How a request to start a task on another machine begins in the agents' channel; JSON follows.
pub const START_MARK: &str = "amh start request\n";

/// Post a request to start a task on the machine that runs task `beside`; that machine's watcher starts it.
// 🧑 "We need abilities to regularly spawn agents on different machines" / "Not --machine HOST maybe pass in an existing agent on that machine instead"
pub fn request_start(settings: &Settings, beside_topic: &str, request: &serde_json::Value) -> Result<u64, String> {
    post(settings, beside_topic, &format!("{START_MARK}{request}"))
}

/// Start the task a request from another machine asks for, with this machine's own `amh task start`;
/// returns what to tell the requester: the new agent's address, or the error.
pub fn start_requested(request: &str) -> String {
    let parsed: serde_json::Value = match serde_json::from_str(request.trim()) {
        Ok(value) => value,
        Err(error) => return format!("amh: bad start request: {error}"),
    };
    let field = |key: &str| parsed[key].as_str().unwrap_or_default().to_owned();
    let task = field("task");
    let dir = std::env::temp_dir().join(format!("amh-start-{}", std::process::id()));
    if let Err(error) = std::fs::create_dir_all(&dir) {
        return format!("amh: cannot make a folder for the prompt: {error}");
    }
    let prompt = dir.join(format!("{}.prompt", task.trim_end_matches(".md")));
    if let Err(error) = std::fs::write(&prompt, field("goal")) {
        return format!("amh: cannot write the prompt: {error}");
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| "amh".into());
    let mut command = std::process::Command::new(exe);
    command.args(["task", "start", &task, "--dir", &field("dir"), "--manager", &field("manager")]);
    command.arg("--prompt").arg(&prompt);
    for key in ["tool", "model", "effort", "account"] {
        let value = field(key);
        if !value.is_empty() {
            command.arg(format!("--{key}")).arg(value);
        }
    }
    if parsed["as_manager"] == true {
        command.arg("--as-manager");
    }
    let answer = match command.output() {
        Ok(output) => {
            let said = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            match output.status.success() {
                true => format!("started {task} on {}: {}", machine_name(), said.trim()),
                false => format!("could not start {task} on {}: {}", machine_name(), said.trim()),
            }
        }
        Err(error) => format!("could not start {task} on {}: {error}", machine_name()),
    };
    let _ = std::fs::remove_dir_all(&dir);
    answer
}

/// This machine's name: its Zulip machine name when cross-machine messaging is on, else the host name (Linux and macOS).
fn machine_name() -> String {
    std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "another machine".to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_thread_moved_only_with_a_successor_here_or_when_listed() {
        let machine_of = |tag: &str| match tag {
            "oak_steer" => Some("oak-amh".to_owned()),
            "oak_lab" => Some("lab".to_owned()),
            _ => None,
        };
        let moved = |tag: &str, at: &str| super::moved_here("oak-amh", tag, at, "news.md, oak_old", machine_of);
        assert!(moved("steer", "a") && moved("news", "a"));
        assert!(!moved("exxact_main_manager", "a"), "it has no successor");
        assert!(!moved("lab", "a"), "that successor is elsewhere");
        assert!(!moved("steer", "oak-amh") && !moved("news", ""), "it is here");
    }

    #[test]
    fn only_a_refused_connection_means_no_omnigent_here() {
        assert!(super::no_omnigent_here("Omnigent is unreachable at http://127.0.0.1:6767/v1/x: io: Connection refused (os error 111)"));
        assert!(!super::no_omnigent_here("Omnigent is unreachable at http://127.0.0.1:6767/v1/x: timeout: global"));
    }

    fn settings(pairs: &[(&str, &str)]) -> super::Settings {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn the_human_manager_is_the_main_manager_unless_named() {
        let named = |set: &[(&str, &str)]| super::human_manager(&settings(&[&[("main_manager_task", "main.md")], set].concat()));
        assert_eq!(named(&[]).as_deref(), Some("main.md"));
        assert_eq!(named(&[("human_manager", "hm")]).as_deref(), Some("hm.md"));
        assert_eq!(named(&[("human_manager", "none")]), None);
        assert_eq!(named(&[("zulip.main_bot", "other@example.invalid"), ("zulip.env_file", "/nonexistent")]), None, "another machine is the main one");
        assert_eq!(super::human_manager(&settings(&[])), None);
    }

    #[test]
    fn every_machine_main_manager_is_top_level_and_takes_the_others_failover() {
        let here = settings(&[
            ("main_manager", "omnigent://oak"),
            ("main_manager_task", "oak_main_manager.md"),
            ("main_managers", "mac_main_manager.md, oak_main_manager.md,exxact_main_manager.md"),
        ]);
        assert_eq!(
            crate::settings::main_managers(&here),
            ["oak_main_manager.md", "mac_main_manager.md", "exxact_main_manager.md"]
        );
        let task = |name: &str, at: &str| crate::work::tests::task(name, &[("runat", at), ("managerat", "omnigent://retired")], &[], "");
        assert!(super::is_main_manager(&here, &task("oak_main_manager.md", "omnigent://oak")));
        assert!(super::is_main_manager(&here, &task("mac_main_manager.md", "zulip:mac")));
        assert!(!super::is_main_manager(&here, &task("worker.md", "omnigent://w")));
        // Only this machine's main manager fails over, and never to itself.
        assert_eq!(super::failover_manager(&here, "omnigent://w", 0), None);
        assert_eq!(super::failover_manager(&here, "omnigent://oak", 0).as_deref(), Some("mac_main_manager.md"));
        assert_eq!(super::failover_manager(&here, "omnigent://oak", 1).as_deref(), Some("exxact_main_manager.md"));
        // One machine alone has nobody to fail over to.
        let alone = settings(&[("main_manager", "omnigent://oak"), ("main_manager_task", "oak_main_manager.md")]);
        assert_eq!(super::failover_manager(&alone, "omnigent://oak", 0), None);
    }
}

/// Post `text` in the agents' channel under `topic` (a task tag or an agent address); returns the message ID.
pub fn post(settings: &Settings, topic: &str, text: &str) -> Result<u64, String> {
    let stream = stream(settings).ok_or("zulip.agent_stream is not set")?;
    crate::zulip::post(settings, stream, topic, text)
}

/// Whether the human's thread `tag` belongs to a task on another machine: this machine has no such task, and
/// either another machine's bot posted in that thread of the human's channel (the task's own updates),
/// or agents here already sent to it through the agents' channel (a post under topic `tag`).
// 🧑 (via main_manager.md) the human wrote in the mac_main_manager thread, "but amh found no task for that thread and sent it to me (fix that routing)"
// (via main_manager.md) "the human keeps replying in the yabai_fast thread (a Mac task) and every message lands at main_manager.md ... Threads of tasks started on other machines should reach their machine even if no exxact agent messaged them first."
pub fn thread_elsewhere(settings: &Settings, store: &crate::store::Store, tag: &str) -> Result<bool, String> {
    let Some(stream) = stream(settings) else {
        return Ok(false);
    };
    let name = format!("{tag}.md");
    if store.contains(&name)? {
        return Ok(task_elsewhere(settings, &store.load(&name)?));
    }
    let latest = |channel: serde_json::Value, count: &str| -> Result<Vec<serde_json::Value>, String> {
        let narrow = serde_json::json!([{"operator":"stream","operand":channel},{"operator":"topic","operand":tag}]);
        let found = crate::zulip::api(
            settings,
            "GET",
            "messages",
            &[
                ("anchor", "newest".to_owned()),
                ("num_before", count.to_owned()),
                ("num_after", "0".to_owned()),
                ("narrow", narrow.to_string()),
            ],
        )?;
        Ok(found["messages"].as_array().cloned().unwrap_or_default())
    };
    let own = me(settings)?;
    let human = crate::settings::get(settings, "zulip.human_id");
    if let Ok(id) = crate::settings::get(settings, "zulip.stream_id").parse::<u64>() {
        let other_bot = latest(serde_json::json!(id), "50")?.iter().any(|message| {
            let sender = message["sender_email"].as_str().unwrap_or_default();
            sender != own && message["sender_id"].to_string() != human && sender.contains("-bot@")
        });
        if other_bot {
            return Ok(true);
        }
    }
    Ok(!latest(serde_json::json!(stream), "1")?.is_empty())
}

/// Whether the human's thread `tag`, of a task this machine has no file for, belongs to a machine that reads its own threads:
/// a bot of a machine that reads its own threads posted among its latest 50 messages.
// 🧑 about the M1 agents: "They haven't messaged me. I can't message them." (nslm1 keeps its work logs on its own branch, so oak has no task file for its threads)
pub fn thread_of_own_reader(settings: &Settings, tag: &str) -> Result<bool, String> {
    thread_posters(settings, tag, |name| reads_own_threads(settings, name))
}

/// Whether this machine's bot posted among the latest 50 messages of the human's thread `tag`.
pub fn own_bot_posted(settings: &Settings, tag: &str) -> Result<bool, String> {
    let Some(me) = machine(settings) else { return Ok(false) };
    thread_posters(settings, tag, |name| name == me)
}

/// Whether a machine bot whose name passes `wanted` posted among the latest 50 messages of the human's thread `tag`.
fn thread_posters(settings: &Settings, tag: &str, wanted: impl Fn(&str) -> bool) -> Result<bool, String> {
    let Ok(id) = crate::settings::get(settings, "zulip.stream_id").parse::<u64>() else {
        return Ok(false);
    };
    let narrow = serde_json::json!([{"operator":"stream","operand":id},{"operator":"topic","operand":tag}]);
    let found = crate::zulip::api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", "newest".to_owned()),
            ("num_before", "50".to_owned()),
            ("num_after", "0".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?;
    Ok(found["messages"].as_array().into_iter().flatten().any(|message| {
        let sender = message["sender_email"].as_str().unwrap_or_default();
        let user = sender.split('@').next().unwrap_or_default();
        user.strip_suffix("-bot").is_some_and(&wanted)
    }))
}
