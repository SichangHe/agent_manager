//! Claude first, with configured manager exceptions and explicit worker choices.
// 🧑 "I want to never talk to Codex unless we are otherwise out of quota, understood?"
// 🧑 "It's just after quota is back we should be back"

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};

use crate::quota_core::{Snapshot, Status};
use crate::{settings, store::Store};

type Settings = BTreeMap<String, String>;

/// A quota snapshot older than this says nothing about now.
const FRESH_S: i64 = 1800;
/// Seconds between passes that move a Codex agent back.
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

fn quota(state_dir: &Path, now_s: i64) -> Status {
    crate::quota_observer::load_snapshot(state_dir)
        .map_or(Status::Unknown, |snapshot| status(&snapshot, now_s))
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

pub fn allowed(
    settings: &Settings,
    state_dir: &Path,
    tool: &str,
    manager: bool,
    asked: bool,
) -> bool {
    match policy(settings, tool, manager, asked) {
        Policy::Normal => true,
        Policy::Temporary => quota(state_dir, chrono::Utc::now().timestamp()) == Status::Exhausted,
        Policy::Denied => false,
    }
}

/// While Claude has quota, return one idle temporary agent per pass to Claude.
pub fn pass(settings: &Settings, store: &Store, now_s: i64) -> Vec<String> {
    static LAST: AtomicI64 = AtomicI64::new(0);
    if now_s - LAST.load(Ordering::Relaxed) < EVERY_S
        || quota(&store.state_dir, now_s) != Status::Available
    {
        return Vec::new();
    }
    LAST.store(now_s, Ordering::Relaxed);
    let Ok(tasks) = store.all() else {
        return Vec::new();
    };
    let Some(task) = tasks.iter().find(|task| {
        let tool = task.field("tool").unwrap_or_default();
        let manager = task.field("is_manager") == Some("true");
        let asked = task.field(crate::agents::CODEX_ASKED) == Some("true");
        task.status() != "done"
            && policy(settings, tool, manager, asked) == Policy::Temporary
            && policy(settings, "claude", manager, false) == Policy::Normal
            && !crate::remote::task_elsewhere(settings, task)
            && task.address().starts_with(crate::omnigent::PREFIX)
            && crate::omnigent::status(settings, task.address()).0 == "ready"
    }) else {
        return Vec::new();
    };
    let why = "back on Claude: Claude has quota again";
    vec![match crate::agents::replace(
        settings,
        store,
        &task.name,
        why,
        Some(("claude", "", "")),
        why,
    ) {
        Ok(new) => format!("{}: {why}; now at {new}", task.name),
        Err(error) => format!(
            "{}: moving back to Claude failed, retried later: {error}",
            task.name
        ),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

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
