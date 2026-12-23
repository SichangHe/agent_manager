//! Posts in the agents' channel to a task this machine does not know: another machine's, one that has not started yet, or a wrong name.
// oak_main_manager.md, 2026-12-23: exxact_lion_bench.md wrote to three workers 30 s after their start was requested; no machine had them yet, so the posts reached the main manager of another machine and never the workers.
// Now every machine remembers such posts and delivers them when the task starts there; when no machine took a post in, the main machine tells its sender.

use serde_json::{Value, json};

use crate::handoff::{WAIT_S, mark_picked, picked};
use crate::store::Store;
use crate::{omnigent, settings};

type Settings = std::collections::BTreeMap<String, String>;

const RECORD: &str = "amh-agent-posts-unclaimed.json";
/// A post older than this is no longer delivered to a task that starts.
const KEEP_S: i64 = 24 * 3600;

#[derive(Debug, Clone, PartialEq)]
pub struct Post {
    pub id: u64,
    pub topic: String,
    /// Unix seconds when it was sent.
    pub at: i64,
    /// Its sender (or, for a sender that is no agent, the main manager) knows that no machine took it.
    pub told: bool,
}

fn parse(text: &str) -> Vec<Post> {
    let all: Vec<Value> = serde_json::from_str(text).unwrap_or_default();
    all.iter()
        .filter_map(|p| {
            Some(Post {
                id: p["id"].as_u64()?,
                topic: p["topic"].as_str()?.to_owned(),
                at: p["at"].as_i64()?,
                told: p["told"] == true,
            })
        })
        .collect()
}

fn render(posts: &[Post]) -> String {
    let all: Vec<Value> = posts.iter().map(|p| json!({"id": p.id, "topic": p.topic, "at": p.at, "told": p.told})).collect();
    Value::from(all).to_string()
}

/// Whether `topic` can be a task's name; `main_manager` always means the main machine's main manager.
pub fn names_a_task(topic: &str) -> bool {
    topic != "main_manager" && !topic.is_empty() && topic.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

pub fn remember(store: &Store, id: u64, topic: &str, at: i64) -> Result<(), String> {
    let mut all = parse(&store.record(RECORD)?);
    if all.iter().any(|p| p.id == id) {
        return Ok(());
    }
    all.push(Post { id, topic: topic.to_owned(), at, told: false });
    store.set_record(RECORD, &render(&all))
}

#[derive(Debug, PartialEq)]
enum Step {
    Drop,
    Wait,
    /// Its task runs here now.
    Deliver,
    /// Nobody may have it: ask Zulip, then tell the sender.
    Tell,
}

/// `known`: this machine has the task (`Some`), and whether its agent has started.
fn step(post: &Post, known: Option<bool>, main: bool, now: i64) -> Step {
    match known {
        _ if now - post.at >= KEEP_S => Step::Drop,
        Some(true) => Step::Deliver,
        Some(false) => Step::Wait,
        None if main && !post.told && now - post.at >= WAIT_S => Step::Tell,
        None => Step::Wait,
    }
}

/// Whether a missing :check: means that nobody took the post: `earlier` posts of its topic had one, or there are none, so the name is new.
/// With earlier posts and never a :check:, the task's machine runs an amh that does not react yet.
fn silence_counts(earlier: &[Value], human_id: &str) -> bool {
    earlier.is_empty() || earlier.iter().any(|m| picked(m, human_id))
}

/// Posts of the same topic before `post`.
fn earlier(settings: &Settings, post: &Post) -> Result<Vec<Value>, String> {
    let narrow = json!([{"operator": "channel", "operand": settings::get(settings, "zulip.agent_stream")}, {"operator": "topic", "operand": post.topic}]);
    let fields = [
        ("anchor", post.id.to_string()),
        ("num_before", "20".to_owned()),
        ("num_after", "0".to_owned()),
        ("include_anchor", "false".to_owned()),
        ("narrow", narrow.to_string()),
    ];
    let found = crate::zulip::api(settings, "GET", "messages", &fields)?;
    // Posts of the same burst say nothing about whether the name is known.
    let old = |m: &Value| m["timestamp"].as_i64().is_some_and(|at| at < post.at - WAIT_S);
    Ok(found["messages"].as_array().into_iter().flatten().filter(|m| old(m)).cloned().collect())
}

/// The agent address in a post's envelope.
fn sender(text: &str) -> Option<&str> {
    let from = text.strip_prefix("<agent_message from=\"")?.split('"').next()?;
    from.starts_with(omnigent::PREFIX).then_some(from)
}

/// Deliver what has a task here by now; on the main machine, tell the senders of what nobody took.
/// `text_of` turns a Zulip message into the text an agent gets.
pub fn check(settings: &Settings, store: &Store, now: i64, text_of: &dyn Fn(&Value) -> String) -> Result<(), String> {
    let before = parse(&store.record(RECORD)?);
    let main = crate::remote::is_main(settings);
    let mut keep = Vec::new();
    for mut post in before.clone() {
        let name = format!("{}.md", post.topic);
        let task = match store.contains(&name)? {
            true => Some(store.load(&name)?),
            false => None,
        };
        // Its own machine's to deliver, or already closed.
        if task.as_ref().is_some_and(|t| crate::remote::task_elsewhere(settings, t) || t.status() == "done") {
            continue;
        }
        let known = task.as_ref().map(|t| t.address().starts_with(omnigent::PREFIX));
        let what = step(&post, known, main, now);
        if matches!(what, Step::Drop) {
            continue;
        }
        if matches!(what, Step::Wait) {
            keep.push(post);
            continue;
        }
        let path = format!("messages/{}", post.id);
        let message = match crate::zulip::api(settings, "GET", &path, &[("apply_markdown", "false".to_owned())]) {
            Ok(found) => found["message"].clone(),
            Err(error) if error.contains("Invalid message") => continue,
            Err(error) => {
                crate::watch::log_line(&format!("Zulip agent post {}: unclaimed check failed, retried: {error}", post.id));
                keep.push(post);
                continue;
            }
        };
        if picked(&message, settings::get(settings, "zulip.human_id")) {
            continue;
        }
        let sent_at = chrono::DateTime::from_timestamp(post.at, 0).map(|t| t.format("%H:%M UTC").to_string()).unwrap_or_default();
        if let (Step::Deliver, Some(task)) = (&what, &task) {
            match omnigent::send(settings, task.address(), &text_of(&message)) {
                Ok(()) => {
                    mark_picked(settings, post.id);
                    crate::watch::log_line(&format!("Zulip agent post {} -> {name} (sent before the task started)", post.id));
                }
                Err(_) => keep.push(post),
            }
            continue;
        }
        match earlier(settings, &post).map(|all| silence_counts(&all, settings::get(settings, "zulip.human_id"))) {
            Ok(true) => {}
            Ok(false) => {
                crate::watch::log_line(&format!("Zulip agent post {} for {name}: not confirmed, as every post there so far (its machine's amh does not react yet?)", post.id));
                post.told = true;
                keep.push(post);
                continue;
            }
            Err(error) => {
                crate::watch::log_line(&format!("Zulip agent post {}: unclaimed check failed, retried: {error}", post.id));
                keep.push(post);
                continue;
            }
        }
        let body = message["content"].as_str().unwrap_or_default();
        let (to, text) = match sender(body) {
            Some(from) => (
                from.to_owned(),
                format!(
                    "No machine has confirmed your message of {sent_at} to {name} (zulip:{}): it may still have arrived, because a machine with an older amh cannot confirm. If you know that the agent runs, or it has answered, ignore this. Otherwise the task may not have started, or the name is wrong: if a task of that name starts by this time tomorrow, it gets the message then, so do not send it again; if it needs the message sooner, ask whoever starts it.",
                    post.id
                ),
            ),
            None => (
                settings::get(settings, "main_manager").to_owned(),
                format!("No machine has confirmed this post of {sent_at} to {name} (zulip:{}), whose sender is no agent; a machine with an older amh cannot confirm, so it may have arrived:\n{body}", post.id),
            ),
        };
        match omnigent::send(settings, &to, &crate::work::envelope("amh", &text)) {
            Ok(()) => {
                post.told = true;
                crate::watch::log_line(&format!("Zulip agent post {} for {name}: no machine took it; told {to}", post.id));
            }
            Err(error) => crate::watch::log_line(&format!("Zulip agent post {} for {name}: cannot tell {to}, retried: {error}", post.id)),
        }
        keep.push(post);
    }
    if keep != before {
        store.set_record(RECORD, &render(&keep))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_post_waits_for_its_task_and_its_sender_is_told_once_by_the_main_machine() {
        let mut p = Post { id: 7, topic: "new_worker".into(), at: 1000, told: false };
        assert_eq!(parse(&render(std::slice::from_ref(&p))), vec![p.clone()]);
        assert_eq!(step(&p, None, true, 1000 + WAIT_S - 1), Step::Wait);
        assert_eq!(step(&p, None, true, 1000 + WAIT_S), Step::Tell);
        assert_eq!(step(&p, None, false, 1000 + WAIT_S), Step::Wait, "only the main machine tells");
        assert_eq!(step(&p, Some(false), true, 1000 + WAIT_S), Step::Wait, "its agent is starting");
        assert_eq!(step(&p, Some(true), false, 1030), Step::Deliver);
        p.told = true;
        assert_eq!(step(&p, None, true, 1000 + 2 * WAIT_S), Step::Wait);
        assert_eq!(step(&p, Some(true), true, 1000 + 2 * WAIT_S), Step::Deliver);
        assert_eq!(step(&p, Some(true), true, 1000 + KEEP_S), Step::Drop);
    }

    #[test]
    fn a_machine_that_never_confirms_causes_no_notice() {
        let post = |reactions: Value| json!({"reactions": reactions});
        let check = json!([{"emoji_name": crate::handoff::PICKED, "user_id": 5}]);
        assert!(silence_counts(&[], "1"), "a new name");
        assert!(!silence_counts(&[post(json!([]))], "1"));
        assert!(silence_counts(&[post(json!([])), post(check)], "1"));
    }

    #[test]
    fn senders_and_names() {
        assert_eq!(sender("<agent_message from=\"omnigent://ab\">\nhi"), Some("omnigent://ab"));
        assert_eq!(sender("<agent_message from=\"mac_wechat\">\nhi"), None);
        assert!(names_a_task("exxact_lion_parity") && !names_a_task("main_manager") && !names_a_task("omnigent://ab") && !names_a_task("a topic"));
    }
}
