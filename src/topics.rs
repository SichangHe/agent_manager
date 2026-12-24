//! A Zulip topic for every agent, also one that never wrote to the human. See docs/zulip.md.
// 🧑 "AMH should create the Zulip channel, even if. The agent is not sending the human any messages. This way, the human can actually talk to that agent"
use crate::settings;
use crate::store::Store;
use crate::zulip;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

type Settings = BTreeMap<String, String>;

/// The tags known to have a topic, one per line, so a pass with no new agent asks Zulip nothing.
const KNOWN: &str = "amh-zulip-topics.txt";
/// Topic of the agents' channel where an opening post waits for its move; watchers skip posts under it.
pub const STAGING: &str = "amh-topics";
/// Opened per pass, for Zulip's rate limit; the rest follow a minute later.
const PER_PASS: usize = 10;

fn text(tag: &str) -> String {
    format!("[{tag}] Thread opened\n\nWrite here to message this agent.")
}

/// Open topic `tag` in the human's channel without an unread message for the human:
/// the post is made in the agents' channel, which the human does not follow, then moved, and Zulip marks a moved-in message read.
pub fn open(settings: &Settings, tag: &str) -> Result<(), String> {
    let main = settings::get(settings, "zulip.stream_id");
    let Some(staging) = crate::remote::stream(settings) else {
        return zulip::post(settings, main, tag, &text(tag)).map(|_| ());
    };
    let id = zulip::post(settings, staging, STAGING, &text(tag))?;
    let path = format!("messages/{id}");
    let fields = [
        ("stream_id", main.to_owned()),
        ("topic", tag.to_owned()),
        ("propagate_mode", "change_one".to_owned()),
        ("send_notification_to_old_thread", "false".to_owned()),
        ("send_notification_to_new_thread", "false".to_owned()),
    ];
    zulip::api(settings, "PATCH", &path, &fields).map(|_| ()).map_err(|error| {
        let left = zulip::api(settings, "DELETE", &path, &[]).err().map(|error| format!("; its post {id} is left there: {error}"));
        format!("cannot move the opening post of {tag}: {error}{}", left.unwrap_or_default())
    })
}

/// The `wanted` tags without a topic among `existing`; Zulip ignores case and marks a resolved topic with "✔ ".
fn missing(wanted: &[String], existing: &[&str]) -> Vec<String> {
    let have: HashSet<String> = existing.iter().map(|name| name.trim_start_matches("✔ ").to_lowercase()).collect();
    wanted.iter().filter(|tag| !have.contains(&tag.to_lowercase())).cloned().collect()
}

/// Open the topics that this machine's open tasks lack; returns their tags. Guests' agents and tasks with their own channel are left out.
pub fn open_missing(settings: &Settings, store: &Store) -> Result<Vec<String>, String> {
    let stream = settings::get(settings, "zulip.stream_id");
    if stream.is_empty() || !zulip::enabled(settings) {
        return Ok(Vec::new());
    }
    let active = store.active()?;
    let guests = crate::guest::guest_tasks(settings, &active);
    let wanted: Vec<String> = active
        .iter()
        .filter(|task| task.address().starts_with(crate::omnigent::PREFIX) && !guests.contains(&task.name) && !crate::remote::task_elsewhere(settings, task))
        .map(|task| task.tag().to_owned())
        .filter(|tag| tag != "human" && zulip::task_stream(settings, tag).is_none())
        .collect();
    let record = store.record(KNOWN)?;
    let known: HashSet<&str> = record.lines().collect();
    if wanted.iter().all(|tag| known.contains(tag.as_str())) {
        return Ok(Vec::new());
    }
    let topics = zulip::api(settings, "GET", &format!("users/me/{stream}/topics"), &[])?;
    let existing: Vec<&str> = topics["topics"].as_array().ok_or("Zulip gave no topics")?.iter().filter_map(|topic: &Value| topic["name"].as_str()).collect();
    let mut left = missing(&wanted, &existing);
    let (mut opened, mut failed) = (Vec::new(), None);
    for tag in left.iter().take(PER_PASS) {
        match open(settings, tag) {
            Ok(()) => opened.push(tag.clone()),
            Err(error) => {
                failed = Some(error);
                break;
            }
        }
    }
    left.retain(|tag| !opened.contains(tag));
    // Only open tasks are remembered: a closed one's topic may be cleaned up before the task is opened again.
    let have: Vec<String> = wanted.into_iter().filter(|tag| !left.contains(tag)).collect();
    store.set_record(KNOWN, &have.join("\n"))?;
    failed.map_or(Ok(opened), Err)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_topic_is_missing_whatever_its_case_or_mark() {
        let wanted = ["quiet", "Loud", "done"].map(str::to_owned);
        assert_eq!(super::missing(&wanted, &["loud", "✔ done", "quiet_two"]), ["quiet"]);
    }
}
