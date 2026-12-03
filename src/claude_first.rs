//! Claude first: Codex only while Claude is out of quota, and back to Claude once it returns.
// 🧑 "I want to never talk to Codex unless we are otherwise out of quota, understood?"
// 🧑 "It's just after quota is back we should be back"

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};

use crate::store::Store;

type Settings = BTreeMap<String, String>;

/// A quota snapshot older than this says nothing about now.
const FRESH_S: i64 = 1800;
/// Seconds between passes that move a Codex agent back.
const EVERY_S: i64 = 120;

/// Whether the quota observer last saw Claude with quota left; unknown (no or stale snapshot) counts as available.
pub fn claude_available(state_dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(crate::quota_observer::snapshot_path(state_dir)) else {
        return true;
    };
    let Ok(snapshot) = serde_json::from_str::<serde_json::Value>(&text) else {
        return true;
    };
    let now = chrono::Utc::now().timestamp();
    let fresh = snapshot["generated_at"].as_f64().is_some_and(|at| now - (at as i64) < FRESH_S);
    available_in(&snapshot) || !fresh
}

fn available_in(snapshot: &serde_json::Value) -> bool {
    !matches!(snapshot["pools"]["claude"]["state"].as_str(), Some(state) if state != "available")
}

/// The watcher's pass: while Claude has quota, replace one idle Codex agent per pass with a Claude one.
pub fn pass(settings: &Settings, store: &Store, now_s: i64) -> Vec<String> {
    static LAST: AtomicI64 = AtomicI64::new(0);
    if now_s - LAST.load(Ordering::Relaxed) < EVERY_S || !claude_available(&store.state_dir) {
        return Vec::new();
    }
    LAST.store(now_s, Ordering::Relaxed);
    let Ok(tasks) = store.all() else { return Vec::new() };
    let Some(task) = tasks.iter().find(|task| {
        task.status() != "done"
            && task.field("tool") == Some("codex")
            && task.field(crate::agents::CODEX_ASKED) != Some("true")
            && task.address().starts_with(crate::omnigent::PREFIX)
            && crate::omnigent::status(settings, task.address()).0 == "ready"
    }) else {
        return Vec::new();
    };
    let why = "back on Claude: Claude has quota again, and the human wants Codex only while Claude is out of quota";
    vec![match crate::agents::replace(settings, store, &task.name, why, Some(("claude", "", "")), why) {
        Ok(new) => format!("{}: {why}; now at {new}", task.name),
        Err(error) => format!("{}: moving back to Claude failed, retried later: {error}", task.name),
    }]
}

#[cfg(test)]
mod tests {
    #[test]
    fn claude_state_decides() {
        let at = |state: &str| serde_json::json!({"pools": {"claude": {"state": state}}});
        assert!(super::available_in(&at("available")));
        assert!(!super::available_in(&at("exhausted")));
        assert!(super::available_in(&serde_json::json!({})));
    }
}
