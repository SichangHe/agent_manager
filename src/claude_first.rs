//! Claude first, with configured manager exceptions and explicit worker choices.
// 🧑 "I want to never talk to Codex unless we are otherwise out of quota, understood?"
// 🧑 "It's just after quota is back we should be back"

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};

use crate::quota_core::{Snapshot, Status};
use crate::{remote, settings, store::Store, tasks::Task, zulip};
use serde_json::{Value, json};

type Settings = BTreeMap<String, String>;

/// A quota snapshot older than this says nothing about now.
const FRESH_S: i64 = 1800;
/// Seconds between automatic switches.
const EVERY_S: i64 = 120;

fn status(snapshot: &Snapshot, now_s: i64) -> Status {
    if (0..FRESH_S).contains(&now_s.saturating_sub(snapshot.generated_at)) {
        return snapshot
            .pools
            .get("claude")
            .map_or(Status::Unknown, |pool| pool.state);
    }
    Status::Unknown
}

const TOPIC: &str = "amh-claude-quota";

fn shared(snapshot: &Snapshot, now_s: i64) -> String {
    json!({"generated_at": snapshot.generated_at, "pools": {
        "claude": {"state": status(snapshot, now_s).name()}
    }})
    .to_string()
}

fn publish(
    settings: &Settings,
    store: &Store,
    snapshot: &Snapshot,
    now_s: i64,
) -> Result<(), String> {
    let content = shared(snapshot, now_s);
    let last = store.record(TOPIC)?;
    if let Some((id, previous)) = last.split_once(' ') {
        if previous == content {
            return Ok(());
        }
        if zulip::api(
            settings,
            "PATCH",
            &format!("messages/{id}"),
            &[("content", content.clone())],
        )
        .is_ok()
        {
            return store.set_record(TOPIC, &format!("{id} {content}"));
        }
    }
    let id = remote::post(settings, TOPIC, &content)?;
    store.set_record(TOPIC, &format!("{id} {content}"))
}

pub fn quota(settings: &Settings, state_dir: &Path, now_s: i64) -> Result<Status, String> {
    let main = settings::get(settings, "zulip.main_bot");
    if remote::is_main(settings) || remote::stream(settings).is_none() {
        return Ok(crate::quota_observer::load_snapshot(state_dir)
            .map_or(Status::Unknown, |snapshot| status(&snapshot, now_s)));
    }
    let narrow = json!([
        {"operator":"channel","operand":remote::stream(settings)},
        {"operator":"topic","operand":TOPIC},
        {"operator":"sender","operand":main}
    ]);
    let found = zulip::api(
        settings,
        "GET",
        "messages",
        &[
            ("narrow", narrow.to_string()),
            ("anchor", "newest".into()),
            ("num_before", "1".into()),
            ("num_after", "0".into()),
            ("apply_markdown", "false".into()),
        ],
    )?;
    Ok(received(&found["messages"][0], main, now_s))
}

fn received(post: &Value, main: &str, now_s: i64) -> Status {
    if post["sender_email"].as_str() != Some(main) {
        return Status::Unknown;
    }
    post["content"]
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok())
        .map_or(Status::Unknown, |v| status(&Snapshot::from_json(&v), now_s))
}

#[derive(PartialEq, Debug)]
enum Policy {
    Normal,
    Temporary,
    Denied,
}

// 🧑 "I see you changing amh source code. That means we are hardcoding too much"
// 🧑 "Complain to amh agent. We should be able to use Codex workers"
fn policy(settings: &Settings, tool: &str, manager: bool, asked: bool) -> Policy {
    if !manager {
        return if tool == "codex" && !asked {
            Policy::Temporary
        } else {
            Policy::Normal
        };
    }
    let listed = |key, default| {
        if settings::get(settings, key).is_empty() {
            default
        } else {
            settings::allows(settings, key, tool)
        }
    };
    if listed("manager.tools", tool == "claude") {
        Policy::Normal
    } else if listed("manager.outage_tools", false) {
        Policy::Temporary
    } else {
        Policy::Denied
    }
}

// 🧑 "Replace this agent with Codex"
pub fn keep_codex(settings: &Settings, name: &str) -> bool {
    settings::get(settings, "manager.keep_codex")
        .split(',')
        .any(|entry| !entry.trim().is_empty() && entry.trim() == name)
}

// 🧑 "Make sure the verus learning agent is Claude and that stays top priority" (oak_main_manager.md: "Exempt oak_verus_learning.md alone from automatic Codex fallback")
/// Tasks in `launch.claude_only` never start on Codex, even when Claude quota is exhausted or someone asks.
pub fn claude_only(settings: &Settings, name: &str) -> bool {
    settings::get(settings, "launch.claude_only")
        .split(',')
        .any(|entry| !entry.trim().is_empty() && entry.trim() == name)
}

// 🧑 (Verus learning) "If quota runs out, it doesn't make sense. I don't think we should have this kind of design."
/// Workers in `launch.outage_codex` move to Codex while Claude quota is exhausted and back to Claude once it returns.
pub fn outage_codex(settings: &Settings, name: &str) -> bool {
    settings::get(settings, "launch.outage_codex")
        .split(',')
        .any(|entry| !entry.trim().is_empty() && entry.trim() == name)
}

/// Why a quota switch replaces an agent; a switch to Codex for this reason is temporary, not a request for Codex.
pub const TO_CODEX: &str = "temporary switch to Codex: Claude quota exhausted; return to Claude when quota recovers";

pub fn allowed(
    settings: &Settings,
    state_dir: &Path,
    tool: &str,
    manager: bool,
    asked: bool,
) -> bool {
    match policy(settings, tool, manager, asked) {
        Policy::Normal => true,
        Policy::Temporary => matches!(
            quota(settings, state_dir, chrono::Utc::now().timestamp()),
            Ok(Status::Exhausted)
        ),
        Policy::Denied => false,
    }
}

// 🧑 "amh should switch main managers automatically when out of quota"
fn target(settings: &Settings, task: &Task, state: Status) -> Option<&'static str> {
    let tool = task.field("tool")?;
    let manager = task.field("is_manager") == Some("true");
    let asked = task.field(crate::agents::CODEX_ASKED) == Some("true");
    match state {
        Status::Exhausted
            if !manager && tool == "claude" && outage_codex(settings, &task.name) && !claude_only(settings, &task.name) =>
        {
            Some("codex")
        }
        Status::Exhausted
            if !claude_only(settings, &task.name)
                && manager
                && tool == "claude"
                && task.address() == settings::get(settings, "main_manager")
                && policy(settings, "codex", true, false) == Policy::Temporary =>
        {
            Some("codex")
        }
        Status::Available
            if !(manager && tool == "codex" && keep_codex(settings, &task.name))
                && policy(settings, tool, manager, asked) == Policy::Temporary
                && policy(settings, "claude", manager, false) == Policy::Normal =>
        {
            Some("claude")
        }
        _ => None,
    }
}

/// Switch at most one agent per pass, leaving active turns and deliberate holds alone.
pub fn pass(settings: &Settings, store: &Store, now_s: i64) -> Vec<String> {
    static LAST: AtomicI64 = AtomicI64::new(0);
    if now_s - LAST.load(Ordering::Relaxed) < EVERY_S {
        return Vec::new();
    }
    LAST.store(now_s, Ordering::Relaxed);
    let mut lines = Vec::new();
    let state = if remote::is_main(settings) {
        let Some(snapshot) = crate::quota_observer::load_snapshot(&store.state_dir) else {
            return lines;
        };
        if remote::stream(settings).is_some()
            && !settings::get(settings, "zulip.main_bot").is_empty()
            && let Err(error) = publish(settings, store, &snapshot, now_s)
        {
            lines.push(format!("cannot share Claude quota: {error}"));
        }
        status(&snapshot, now_s)
    } else {
        match quota(settings, &store.state_dir, now_s) {
            Ok(state) => state,
            Err(error) => return vec![format!("cannot read shared Claude quota: {error}")],
        }
    };
    if state == Status::Unknown {
        return lines;
    }
    let Ok(tasks) = store.not_done() else { return lines };
    for task in tasks {
        let Some(tool) = target(settings, &task, state) else {
            continue;
        };
        if task.status() == "done"
            || task.field("agent_stopped") == Some("true")
            || remote::task_elsewhere(settings, &task)
            || !task.address().starts_with(crate::omnigent::PREFIX)
            || crate::omnigent::held(task.address()).is_some()
        {
            continue;
        }
        let (session, detail) = crate::omnigent::fetched_status(settings, task.address());
        if session != "ready"
            && session != "error"
            && !(session == "paused" && detail.starts_with("provider session quota"))
        {
            continue;
        }
        if !store
            .load(&task.name)
            .is_ok_and(|current| current.address() == task.address())
        {
            continue;
        }
        let why = if tool == "codex" {
            TO_CODEX
        } else {
            "back on Claude: Claude has quota again"
        };
        lines.push(
            match crate::agents::replace(
                settings,
                store,
                &task.name,
                why,
                Some((tool, "", "")),
                why,
            ) {
                Ok(new) => format!("{}: {why}; now at {new}", task.name),
                Err(error) => format!(
                    "{}: switch to {tool} failed, retrying later: {error}",
                    task.name
                ),
            },
        );
        break;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outage_codex_workers_switch_both_ways() {
        let mut settings = Settings::new();
        let mut task = crate::work::tests::task("v.md", &[("runat", "omnigent://v"), ("tool", "claude")], &[], "");
        assert_eq!(target(&settings, &task, Status::Exhausted), None);
        settings.insert("launch.outage_codex".into(), "v.md".into());
        assert_eq!(target(&settings, &task, Status::Exhausted), Some("codex"));
        assert_eq!(target(&settings, &task, Status::Available), None);
        crate::work::record_start(&mut task, &[], "omnigent://t", "codex", "");
        assert_eq!(target(&settings, &task, Status::Exhausted), None);
        assert_eq!(target(&settings, &task, Status::Available), Some("claude"));
        let other = crate::work::tests::task("w.md", &[("runat", "omnigent://w"), ("tool", "claude")], &[], "");
        assert_eq!(target(&settings, &other, Status::Exhausted), None);
    }

    #[test]
    fn claude_only_tasks_never_switch_to_codex() {
        let mut settings = Settings::new();
        settings.insert("manager.outage_tools".into(), "codex".into());
        settings.insert("launch.claude_only".into(), "v.md, main.md".into());
        let task = crate::work::tests::task(
            "main.md",
            &[("runat", "omnigent://main"), ("tool", "claude"), ("is_manager", "true")],
            &[],
            "",
        );
        settings.insert("main_manager".into(), task.address().into());
        assert!(claude_only(&settings, "v.md") && !claude_only(&settings, "w.md"));
        assert_eq!(target(&settings, &task, Status::Exhausted), None);
        settings.remove("launch.claude_only");
        assert_eq!(target(&settings, &task, Status::Exhausted), Some("codex"));
    }

    #[test]
    fn only_the_local_main_manager_switches_on_exhaustion() {
        let mut settings = Settings::new();
        settings.insert("manager.outage_tools".into(), "codex".into());
        let mut task = crate::work::tests::task(
            "manager.md",
            &[
                ("runat", "omnigent://main"),
                ("tool", "claude"),
                ("is_manager", "true"),
            ],
            &[],
            "",
        );
        assert_eq!(target(&settings, &task, Status::Exhausted), None);
        settings.insert("main_manager".into(), task.address().into());
        assert_eq!(target(&settings, &task, Status::Unknown), None);
        assert_eq!(target(&settings, &task, Status::Exhausted), Some("codex"));
        crate::work::record_start(&mut task, &[], "omnigent://temporary", "codex", "");
        assert_eq!(target(&settings, &task, Status::Exhausted), None);
        assert_eq!(target(&settings, &task, Status::Available), Some("claude"));
        settings.insert("manager.keep_codex".into(), "manager.md".into());
        assert_eq!(target(&settings, &task, Status::Available), None);
        task.fields
            .push((crate::agents::CODEX_ASKED.into(), "true".into()));
        assert_eq!(target(&settings, &task, Status::Available), None);
        task.name = "other_manager.md".into();
        assert_eq!(target(&settings, &task, Status::Available), Some("claude"));
    }

    #[test]
    fn sharing_preserves_observation_time_and_requires_the_main_bot() {
        let snapshot = Snapshot::from_json(&json!({
            "generated_at": 100, "pools": {"claude": {"state": "exhausted"}},
            "seen": ["private"]
        }));
        let content = shared(&snapshot, 110);
        assert!(!content.contains("private"));
        let post = json!({"sender_email":"main", "content": content});
        assert_eq!(received(&post, "main", 120), Status::Exhausted);
        assert_eq!(received(&post, "other", 120), Status::Unknown);
        assert_eq!(received(&post, "main", 100 + FRESH_S), Status::Unknown);
    }

    #[test]
    fn only_fresh_quota_decides() {
        let snapshot = Snapshot::from_json(&serde_json::json!({
            "generated_at": 100, "pools": {"claude": {"state": "exhausted"}}
        }));
        assert_eq!(status(&snapshot, 100), Status::Exhausted);
        assert_eq!(status(&snapshot, 99), Status::Unknown);
        assert_eq!(status(&snapshot, 100 + FRESH_S), Status::Unknown);
    }

    #[test]
    fn manager_exception_requires_permission_and_exhaustion() -> std::io::Result<()> {
        let mut settings = Settings::new();
        let dir = std::env::temp_dir().join(format!("amh-manager-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let manager = |settings: &Settings| allowed(settings, &dir, "codex", true, true);
        assert!(allowed(&settings, &dir, "codex", false, true));
        let snapshot = |state| {
            serde_json::json!({
            "generated_at": chrono::Utc::now().timestamp(), "pools": {"claude": {"state": state}}
        }).to_string()
        };
        let path = crate::quota_observer::snapshot_path(&dir);
        std::fs::write(&path, snapshot("exhausted"))?;
        assert!(!manager(&settings));
        settings.insert("manager.outage_tools".into(), "codex".into());
        assert!(manager(&settings));
        assert_eq!(policy(&settings, "codex", true, true), Policy::Temporary);
        assert_eq!(policy(&settings, "codex", false, true), Policy::Normal);
        assert_eq!(policy(&settings, "cursor", true, false), Policy::Denied);
        assert_eq!(policy(&settings, "claude", true, false), Policy::Normal);
        std::fs::write(&path, snapshot("available"))?;
        assert!(!manager(&settings));
        std::fs::remove_dir_all(&dir)?;
        assert!(!manager(&settings));
        Ok(())
    }
}
