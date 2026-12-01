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
    if stream(settings).is_none() || !who.ends_with(".md") || store.contains(who)? {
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

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_refused_connection_means_no_omnigent_here() {
        assert!(super::no_omnigent_here("Omnigent is unreachable at http://127.0.0.1:6767/v1/x: io: Connection refused (os error 111)"));
        assert!(!super::no_omnigent_here("Omnigent is unreachable at http://127.0.0.1:6767/v1/x: timeout: global"));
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
    if store.contains(&format!("{tag}.md"))? {
        return Ok(false);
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
