//! A guest's "replace this agent" (替换此智能体) for the agent of the guest's own current topic: off by default (`guest.KEY.replace`).
// 🧑 (via oak_mig_misc.md) "And gradually taught to the guests, the most imp important and useful one is replacement"
// The main manager: "Require an unambiguous command boundary, reject quoted examples and longer word prefixes, deduplicate replayed post IDs
// and recheck exact authorized topic and agent identity before replacement. Verify rate limits under concurrent delivery, unchanged human
// behavior and no tool/model override. Keep default off."

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, Write};
use std::os::unix::io::AsRawFd;
use std::path::Path;

type Settings = BTreeMap<String, String>;

/// What a guest may start a post with; any case for English.
pub const KEYWORDS: &[&str] = &["替换此智能体", "替换智能体", "replace this agent"];
/// One replacement per topic per this many seconds, and `PER_DAY` per guest per day.
pub const TOPIC_GAP_S: i64 = 30 * 60;
pub const PER_DAY: usize = 3;
/// Post IDs remembered against replays.
const SEEN_KEEP: usize = 1000;

/// Whether `content` is the command: its very first line (no quote, no code block, no leading text) is a keyword alone or
/// followed by whitespace or punctuation, never by more letters ("replace this agents", "替换智能体们").
pub fn is_command(content: &str) -> bool {
    let Some(first) = content.lines().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    // Quoted (`>`), fenced (```quote, ```), or indented-code text is an example, not a command.
    if first.starts_with(char::is_whitespace) || first.starts_with('>') || first.starts_with("```") || first.starts_with("~~~") {
        return false;
    }
    let lower = first.to_lowercase();
    KEYWORDS.iter().any(|keyword| {
        lower.strip_prefix(keyword).is_some_and(|rest| {
            rest.chars().next().is_none_or(|c| c.is_whitespace() || (!c.is_alphanumeric() && c != '_' && c != '-'))
        })
    })
}

/// Who and where a post is, as Zulip has it.
#[derive(Debug, Clone)]
pub struct Post<'a> {
    pub id: u64,
    pub sender: Option<u64>,
    pub stream: &'a str,
    pub topic: &'a str,
    pub content: &'a str,
}

/// The topic agent a guest's post may replace, or why not; checks only the guest's settings and the post (see `still_target`).
pub fn target(view: &Settings, post: &Post) -> Result<String, &'static str> {
    if crate::settings::get(view, "guest.replace") != "true" {
        return Err("guest replacement is off for this guest (guest.KEY.replace)");
    }
    if crate::guest::paused(view) {
        return Err("the guest is paused");
    }
    if !is_command(post.content) {
        return Err("the post is not the command");
    }
    let senders: Vec<u64> = crate::settings::get(view, "guest.zulip_senders").split(',').filter_map(|id| id.trim().parse().ok()).collect();
    if !post.sender.is_some_and(|id| senders.contains(&id)) {
        return Err("the sender is not the guest's own Zulip account");
    }
    if !crate::zulip::guest_streams(view).iter().any(|stream| stream == post.stream) {
        return Err("the channel is not this guest's");
    }
    let name = crate::guest::topic_task(view, post.stream, post.topic).ok_or("the lobby has no topic agent to replace")?;
    if name == crate::guest::task_name(view) || name == "guest_admin.md" {
        return Err("only a topic agent can be replaced");
    }
    Ok(name)
}

/// Right before replacing: the task is still exactly that topic's agent in this guest's subtree, active, with a local agent.
pub fn still_target(view: &Settings, post: &Post, task: &crate::tasks::Task, tasks: &[crate::tasks::Task]) -> Result<(), &'static str> {
    if crate::guest::topic_task(view, post.stream, post.topic).as_deref() != Some(task.name.as_str()) {
        return Err("the task is not this topic's agent");
    }
    if !task.is_active() || task.field("agent_stopped") == Some("true") {
        return Err("the topic's task is not active");
    }
    if !task.address().starts_with(crate::omnigent::PREFIX) {
        return Err("the topic's agent is not on this machine");
    }
    let guest = crate::guest::task_name(view);
    if !crate::guest::subtree(&[guest], tasks).contains(&task.name) {
        return Err("the task is not in this guest's subtree");
    }
    Ok(())
}

/// The replacement ledger: post IDs already handled, and when each guest topic was replaced.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ledger {
    pub seen: Vec<u64>,
    pub done: Vec<(String, String, i64)>,
}

/// Admit one replacement or say why not, and record it; pure.
pub fn admit(ledger: &mut Ledger, guest: &str, topic_task: &str, post: u64, now: i64) -> Result<(), String> {
    if ledger.seen.contains(&post) {
        return Err(format!("post {post} was already handled"));
    }
    ledger.seen.push(post);
    if ledger.seen.len() > SEEN_KEEP {
        let extra = ledger.seen.len() - SEEN_KEEP;
        ledger.seen.drain(..extra);
    }
    ledger.done.retain(|(_, _, at)| now - at < 86_400);
    if ledger.done.iter().any(|(g, t, at)| g == guest && t == topic_task && now - at < TOPIC_GAP_S) {
        return Err(format!("{topic_task} was replaced less than {} minutes ago", TOPIC_GAP_S / 60));
    }
    if ledger.done.iter().filter(|(g, _, _)| g == guest).count() >= PER_DAY {
        return Err(format!("{guest} already had {PER_DAY} replacements in a day"));
    }
    ledger.done.push((guest.to_owned(), topic_task.to_owned(), now));
    Ok(())
}

fn parse(text: &str) -> Ledger {
    let json: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
    Ledger {
        seen: json["seen"].as_array().into_iter().flatten().filter_map(serde_json::Value::as_u64).collect(),
        done: json["done"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| Some((row[0].as_str()?.to_owned(), row[1].as_str()?.to_owned(), row[2].as_i64()?)))
            .collect(),
    }
}

/// `admit` on the ledger file at `path`, under an exclusive lock, so concurrent deliveries never both pass.
pub fn admit_in_file(path: &Path, guest: &str, topic_task: &str, post: u64, now: i64) -> Result<(), String> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    // SAFETY: flock on an open descriptor we own; released when `file` closes.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(format!("cannot lock {}", path.display()));
    }
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(|e| e.to_string())?;
    let mut ledger = parse(&text);
    let admitted = admit(&mut ledger, guest, topic_task, post, now);
    let json = serde_json::json!({"seen": ledger.seen, "done": ledger.done.iter().map(|(g, t, at)| serde_json::json!([g, t, at])).collect::<Vec<_>>()});
    file.set_len(0).map_err(|e| e.to_string())?;
    file.rewind().map_err(|e| e.to_string())?;
    file.write_all(json.to_string().as_bytes()).map_err(|e| e.to_string())?;
    admitted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unambiguous_command_at_the_very_start_counts() {
        for yes in ["替换此智能体", "替换智能体，它卡住了", "替换此智能体\n原因：重复", "Replace this agent", "replace this agent, please", "替换智能体 用 codex", "replace this agent!"] {
            assert!(is_command(yes), "{yes}");
        }
        for no in [
            "> 替换此智能体",
            "```quote\n替换此智能体\n```",
            "```\nreplace this agent\n```",
            "    replace this agent",
            "请替换此智能体",
            "如何替换此智能体？",
            "replace this agents",
            "replace this agent_x",
            "replace this agentic thing",
            "替换智能体们",
            "替换此助手",
            "e.g. replace this agent",
            "",
        ] {
            assert!(!is_command(no), "{no}");
        }
    }

    fn view(on: bool) -> Settings {
        let mut s = Settings::new();
        s.insert("guest.name".into(), "demo".into());
        s.insert("guest.agent".into(), "guest_g7890.md".into());
        s.insert("guest.zulip_streams".into(), "guest-1234567890".into());
        s.insert("guest.zulip_senders".into(), "1246522".into());
        if on {
            s.insert("guest.replace".into(), "true".into());
        }
        s
    }

    fn post<'a>(sender: u64, stream: &'a str, topic: &'a str, content: &'a str) -> Post<'a> {
        Post { id: 1, sender: Some(sender), stream, topic, content }
    }

    #[test]
    fn only_the_guest_s_own_account_in_its_own_topic_with_the_flag_on() {
        let ok = post(1246522, "guest-1234567890", "书", "替换此智能体");
        let name = target(&view(true), &ok).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(Some(name), crate::guest::topic_task(&view(true), "guest-1234567890", "书"));
        assert!(target(&view(false), &ok).unwrap_err().contains("off"), "default off");
        let mut paused = view(true);
        paused.insert("guest.paused".into(), "true".into());
        assert!(target(&paused, &ok).is_err());
        assert!(target(&view(true), &post(1212497, "guest-1234567890", "书", "替换此智能体")).is_err(), "the human or anyone else");
        assert!(target(&view(true), &post(1246522, "guest-1234561111", "书", "替换此智能体")).is_err(), "another guest's channel");
        assert!(target(&view(true), &post(1246522, "guest-1234567890", "聊天", "替换此智能体")).is_err(), "the lobby");
        assert!(target(&view(true), &post(1246522, "guest-1234567890", "书", "> 替换此智能体")).is_err());
        assert!(target(&view(true), &Post { sender: None, ..ok.clone() }).is_err());
    }

    #[test]
    fn the_target_is_rechecked_by_exact_topic_identity_and_subtree() {
        let v = view(true);
        let ok = post(1246522, "guest-1234567890", "书", "替换此智能体");
        let name = crate::guest::topic_task(&v, "guest-1234567890", "书").unwrap_or_default();
        let t = |name: &str, fields: &[(&str, &str)]| crate::work::tests::task(name, fields, &[], "");
        let guest = t("guest_g7890.md", &[("runat", "omnigent://guest")]);
        let topic = t(&name, &[("status", "running"), ("runat", "omnigent://topic"), ("managerat", "omnigent://guest")]);
        let tasks = vec![guest.clone(), topic.clone()];
        assert_eq!(still_target(&v, &ok, &topic, &tasks), Ok(()));
        // another topic's agent, a task outside the guest's subtree, a remote or stopped agent: refused
        let other = post(1246522, "guest-1234567890", "书2", "替换此智能体");
        assert!(still_target(&v, &other, &topic, &tasks).is_err());
        let stray = t(&name, &[("status", "running"), ("runat", "omnigent://topic"), ("managerat", "omnigent://someone")]);
        assert!(still_target(&v, &ok, &stray, &[guest.clone(), stray.clone()]).is_err());
        let remote = t(&name, &[("status", "running"), ("runat", "zulip:mac"), ("managerat", "omnigent://guest")]);
        assert!(still_target(&v, &ok, &remote, &[guest.clone(), remote.clone()]).is_err());
        let stopped = t(&name, &[("status", "running"), ("runat", "omnigent://topic"), ("managerat", "omnigent://guest"), ("agent_stopped", "true")]);
        assert!(still_target(&v, &ok, &stopped, &[guest, stopped.clone()]).is_err());
    }

    #[test]
    fn replays_topic_gap_and_daily_cap() {
        let mut ledger = Ledger::default();
        assert!(admit(&mut ledger, "g", "t1", 1, 0).is_ok());
        assert!(admit(&mut ledger, "g", "t1", 1, 99_999).unwrap_err().contains("already handled"), "replayed ID");
        assert!(admit(&mut ledger, "g", "t1", 2, TOPIC_GAP_S - 1).is_err(), "same topic too soon");
        assert!(admit(&mut ledger, "g", "t1", 3, TOPIC_GAP_S).is_ok());
        assert!(admit(&mut ledger, "g", "t2", 4, TOPIC_GAP_S).is_ok());
        assert!(admit(&mut ledger, "g", "t3", 5, TOPIC_GAP_S).unwrap_err().contains("in a day"));
        assert!(admit(&mut ledger, "other", "t3", 6, TOPIC_GAP_S).is_ok(), "another guest's own cap");
        assert!(admit(&mut ledger, "g", "t3", 7, 86_400).is_ok(), "a day later");
    }

    #[test]
    fn concurrent_deliveries_admit_one_per_topic() {
        let path = std::env::temp_dir().join(format!("amh-gr-{}.json", std::process::id()));
        let _ = fs::remove_file(&path);
        let admitted: usize = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16u64)
                .map(|i| {
                    let path = path.clone();
                    // 16 posts to one topic, 8 of them replays of the same ID
                    scope.spawn(move || admit_in_file(&path, "g", "t1", if i % 2 == 0 { 100 } else { 200 + i }, 1000).is_ok())
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap_or(false)).filter(|ok| *ok).count()
        });
        assert_eq!(admitted, 1);
        let ledger = parse(&fs::read_to_string(&path).unwrap_or_default());
        assert_eq!(ledger.done.len(), 1);
        assert_eq!(ledger.seen.len(), 9, "each distinct ID once");
        let _ = fs::remove_file(&path);
    }
}
