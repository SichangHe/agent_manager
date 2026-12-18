//! A read-only record of a guest's own topics: the guest's and the guest agent's posts, in a time window, into the guest's work directory.
// The main manager (#114): "Provide guest_g7890.md a supported read-only AMH history export ... Scope to authenticated guest manager only for
// cross-topic access, own channel, exact topics, guest and A replies. Preserve topic agent boundaries. Paginate, deduplicate by ID, order
// chronologically, use [Dec 17 16:00 UTC, Dec 18 16:00 UTC), mark incomplete days. Private guest workdir only. No credential sharing,
// content in logs, posts or direct key handling by guest agents."

use chrono::{DateTime, Duration, NaiveTime, TimeZone, Utc};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Posts read per request, and requests per topic at most; a topic that needs more is marked incomplete.
pub const PAGE: usize = 1000;
pub const MAX_PAGES: usize = 50;

/// Who may export which topics: the guest agent any of its guest's topics; a topic's own agent only its own topic.
pub fn may_export(caller: &str, guest_agent: &str, topics: &[String], topic_agent: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    if topics.is_empty() {
        return Err("name at least one topic".to_owned());
    }
    if caller == guest_agent {
        return Ok(());
    }
    match topics {
        [only] if topic_agent(only).as_deref() == Some(caller) => Ok(()),
        [_] => Err(format!("{caller} is not the agent of that topic")),
        _ => Err(format!("only the guest agent ({guest_agent}) exports several topics; a topic agent exports its own topic alone")),
    }
}

/// One post in the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: u64,
    pub time: i64,
    pub topic: String,
    pub speaker: Speaker,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    Guest,
    Agent,
}

/// What a selection left out, by count only.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Left {
    pub other_speakers: usize,
    pub other_place: usize,
}

/// The posts of `messages` in `stream`, with a topic exactly one of `topics`, sent at `[from, until)` by the guest (`guests`, Zulip user
/// IDs) or by the guest agent's bot (`agent_bot`), each once, oldest first (by time, then ID).
pub fn select(messages: &[serde_json::Value], stream: &str, topics: &[String], guests: &[u64], agent_bot: u64, from: i64, until: i64) -> (Vec<Entry>, Left) {
    let mut by_id: BTreeMap<u64, Entry> = BTreeMap::new();
    let mut left = Left::default();
    let mut seen = std::collections::BTreeSet::new();
    for message in messages {
        let Some(id) = message["id"].as_u64() else { continue };
        if !seen.insert(id) {
            continue;
        }
        let time = message["timestamp"].as_i64().unwrap_or(i64::MIN);
        if time < from || time >= until {
            continue;
        }
        let topic = message["subject"].as_str().unwrap_or_default();
        // Zulip matches topics without regard to case; only the exact topic counts.
        if message["display_recipient"].as_str() != Some(stream) || !topics.iter().any(|t| t == topic) {
            left.other_place += 1;
            continue;
        }
        let sender = message["sender_id"].as_u64();
        let speaker = match sender {
            Some(id) if guests.contains(&id) => Speaker::Guest,
            Some(id) if id == agent_bot => Speaker::Agent,
            _ => {
                left.other_speakers += 1;
                continue;
            }
        };
        by_id.insert(id, Entry { id, time, topic: topic.to_owned(), speaker, text: message["content"].as_str().unwrap_or_default().to_owned() });
    }
    let mut entries: Vec<Entry> = by_id.into_values().collect();
    entries.sort_by_key(|entry| (entry.time, entry.id));
    (entries, left)
}

/// Read one topic's posts back from newest until older than `from`, a page at a time; `fetch(anchor, include_anchor)` returns
/// (posts, found_oldest). `true` with the posts when complete; `false` when `MAX_PAGES` ran out first.
pub fn paginate(from: i64, fetch: &mut dyn FnMut(&str, bool) -> Result<(Vec<serde_json::Value>, bool), String>) -> Result<(Vec<serde_json::Value>, bool), String> {
    let mut all = Vec::new();
    let mut anchor = "newest".to_owned();
    let mut include = true;
    for _ in 0..MAX_PAGES {
        let (page, found_oldest) = fetch(&anchor, include)?;
        let oldest = page.iter().filter_map(|m| m["id"].as_u64()).min();
        let reached = page.iter().filter_map(|m| m["timestamp"].as_i64()).min().is_some_and(|t| t < from);
        all.extend(page);
        match oldest {
            Some(oldest) if !found_oldest && !reached => {
                anchor = oldest.to_string();
                include = false;
            }
            _ => return Ok((all, true)),
        }
    }
    Ok((all, false))
}

/// The local calendar days `[from, until)` covers in `zone`, each with whether it is complete: it ended by `now`
/// and no topic ran out of pages.
pub fn days(zone: chrono_tz::Tz, from: i64, until: i64, now: i64, all_read: bool) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let Some(start) = Utc.timestamp_opt(from, 0).single() else { return out };
    let mut day = start.with_timezone(&zone).date_naive();
    loop {
        let Some(begin) = zone.from_local_datetime(&day.and_time(NaiveTime::MIN)).earliest() else { break };
        if begin.timestamp() >= until {
            break;
        }
        let end = begin + Duration::days(1);
        let whole = begin.timestamp() >= from && end.timestamp() <= until;
        out.push((day.to_string(), whole && end.timestamp() <= now && all_read));
        day = day.succ_opt().unwrap_or(day);
        if out.len() > 366 {
            break;
        }
    }
    out
}

/// The record as Markdown: a header with the window, topics and each day's completeness, then one section per post.
pub fn render(entries: &[Entry], zone: chrono_tz::Tz, stream: &str, topics: &[String], from: i64, until: i64, days: &[(String, bool)], agent_name: &str) -> String {
    let at = |t: i64| DateTime::<Utc>::from_timestamp(t, 0).map(|t| t.with_timezone(&zone).format("%Y-%m-%d %H:%M:%S %:z").to_string()).unwrap_or_default();
    let mut out = format!("# Guest record\n\nChannel: {stream}\nTopics: {}\nWindow: [{}, {}) ({zone})\n", topics.join(", "), at(from), at(until));
    for (day, complete) in days {
        out += &format!("Day {day}: {}\n", if *complete { "complete" } else { "INCOMPLETE (the day is not over or not all posts could be read)" });
    }
    out += &format!("Posts: {}\n", entries.len());
    for entry in entries {
        let speaker = match entry.speaker {
            Speaker::Guest => "guest",
            Speaker::Agent => agent_name,
        };
        out += &format!("\n## {} · {} · {speaker} · #{}\n\n{}\n", at(entry.time), entry.topic, entry.id, entry.text.trim_end());
    }
    out
}

/// Write `text` as a new private file (mode 600) at `name` inside `dir`; never overwrites.
pub fn write_private(dir: &Path, name: &str, text: &str) -> Result<PathBuf, String> {
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return Err(format!("{name:?} is not a plain file name"));
    }
    let path = dir.join(name);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("cannot create {} (it must not exist yet): {e}", path.display()))?;
    file.write_all(text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn post(id: u64, time: i64, stream: &str, topic: &str, sender: u64) -> serde_json::Value {
        json!({"id": id, "timestamp": time, "display_recipient": stream, "subject": topic, "sender_id": sender, "content": format!("m{id}")})
    }

    #[test]
    fn only_the_guest_agent_exports_several_topics_and_a_topic_agent_only_its_own() {
        let topics = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let agent_of = |topic: &str| Some(format!("demo_{topic}.md"));
        assert!(may_export("guest_g7890.md", "guest_g7890.md", &topics(&["书", "书2"]), &agent_of).is_ok());
        assert!(may_export("demo_书.md", "guest_g7890.md", &topics(&["书"]), &agent_of).is_ok());
        assert!(may_export("demo_书.md", "guest_g7890.md", &topics(&["书2"]), &agent_of).is_err());
        assert!(may_export("demo_书.md", "guest_g7890.md", &topics(&["书", "书2"]), &agent_of).is_err());
        assert!(may_export("guest_g1111.md", "guest_g7890.md", &topics(&["书"]), &agent_of).is_err());
        assert!(may_export("guest_g7890.md", "guest_g7890.md", &[], &agent_of).is_err());
    }

    #[test]
    fn selection_keeps_exact_topics_window_and_speakers_once_in_order() {
        let (from, until) = (1000, 2000);
        let topics = vec!["书".to_owned(), "书2".to_owned()];
        let messages = vec![
            post(5, 1500, "guest-1", "书2", 9),
            post(3, 1500, "guest-1", "书", 7),
            post(3, 1500, "guest-1", "书", 7),      // duplicate page overlap
            post(1, 999, "guest-1", "书", 7),       // before the window
            post(2, 2000, "guest-1", "书", 7),      // the window's end is excluded
            post(4, 1200, "guest-1", "书", 1212497), // the human, not a speaker here
            post(6, 1300, "guest-1", "书3", 7),     // another topic
            post(7, 1300, "guest-1", "Book", 7),
            post(8, 1300, "guest-2", "书", 7),      // another guest's channel
            post(9, 1100, "guest-1", "书", 9),
        ];
        let (entries, left) = select(&messages, "guest-1", &topics, &[7], 9, from, until);
        let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
        assert_eq!(ids, [9, 3, 5]);
        assert_eq!(entries[1].speaker, Speaker::Guest);
        assert_eq!(entries[0].speaker, Speaker::Agent);
        assert_eq!(left, Left { other_speakers: 1, other_place: 3 });
        // a topic that differs only in case is not the topic
        let (entries, _) = select(&[post(1, 1500, "guest-1", "book", 7)], "guest-1", &["Book".to_owned()], &[7], 9, from, until);
        assert!(entries.is_empty());
    }

    #[test]
    fn pagination_reads_back_until_the_window_and_marks_a_cut_off_topic() -> Result<(), String> {
        // ids 1..=2500, timestamps = id; window starts at 600
        let mut calls = Vec::new();
        let mut fetch = |anchor: &str, include: bool| {
            calls.push((anchor.to_owned(), include));
            let top = if anchor == "newest" { 2500 } else { anchor.parse::<u64>().map_err(|e| e.to_string())? - 1 };
            let low = top.saturating_sub(PAGE as u64 - 1).max(1);
            let page = (low..=top).map(|i| post(i, i as i64, "g", "t", 7)).collect();
            Ok((page, low == 1))
        };
        let (all, complete) = paginate(600, &mut fetch)?;
        assert!(complete);
        // the second page reaches back before the window (id 501 < 600): no third request
        assert_eq!(calls, [("newest".to_owned(), true), ("1501".to_owned(), false)]);
        assert_eq!(all.len(), 2000);
        let mut endless = |_: &str, _| Ok((vec![post(9_999, 9_999, "g", "t", 7)], false));
        let (_, complete) = paginate(0, &mut endless)?;
        assert!(!complete);
        Ok(())
    }

    #[test]
    fn days_are_complete_only_when_over_and_fully_read() {
        let zone: chrono_tz::Tz = "Asia/Shanghai".parse().unwrap_or(chrono_tz::UTC);
        // [2026-12-17T16:00Z, 2026-12-18T16:00Z) is 2026-12-18 in Beijing
        let from = 1_797_523_200;
        let until = from + 86_400;
        assert_eq!(days(zone, from, until, until, true), [("2026-12-18".to_owned(), true)]);
        assert_eq!(days(zone, from, until, until - 1, true), [("2026-12-18".to_owned(), false)]);
        assert_eq!(days(zone, from, until, until, false), [("2026-12-18".to_owned(), false)]);
        // a window that starts mid-day leaves that day incomplete
        assert_eq!(days(zone, from + 3600, until, until, true), [("2026-12-18".to_owned(), false)]);
    }

    #[test]
    fn the_record_is_a_new_private_file_inside_the_folder() -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("amh-gh-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = write_private(&dir, "r.md", "x")?;
        assert_eq!(fs::metadata(&path).map_err(|e| e.to_string())?.permissions().mode() & 0o777, 0o600);
        assert!(write_private(&dir, "r.md", "y").is_err(), "no overwrite");
        assert!(write_private(&dir, "../r.md", "y").is_err());
        assert!(write_private(&dir, ".hidden", "y").is_err());
        let zone: chrono_tz::Tz = chrono_tz::UTC;
        let text = render(
            &[Entry { id: 3, time: 0, topic: "书".into(), speaker: Speaker::Guest, text: "hi".into() }],
            zone, "guest-1", &["书".to_owned()], 0, 86_400, &[("1970-01-01".to_owned(), false)], "阿福",
        );
        assert!(text.contains("## 1970-01-01 00:00:00 +00:00 · 书 · guest · #3\n\nhi"));
        assert!(text.contains("INCOMPLETE"));
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
