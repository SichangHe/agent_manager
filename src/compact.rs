//! `amh agent compact`: an agent's context is shortened to a summary, on its own request or its manager's.
//!
//! Claude keeps a `/compact` that comes during a turn until the turn ends. Codex does not: Omnigent types it into Codex's terminal, which drops it while a turn runs
//! and yet reports success (tried Dec 25 2026 with Codex 0.178). So a request for a busy Codex agent waits in a file until the watcher sees the turn ended.
// 🧑 (Dec 25) "I think AMH should provide a command for compressing. Or compacting the agent's own context window."

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{fs, io};

use crate::omnigent;

type Settings = BTreeMap<String, String>;

/// A turn that has not ended this long after the request is not waited for any longer.
const EXPIRY_S: i64 = 12 * 3600;

/// One file for each waiting agent, named by its session, with the time of the request.
fn folder(state_dir: &Path) -> PathBuf {
    state_dir.join("amh-compact")
}

/// Compact the agent at `address`, now or once its turn ends.
pub fn ask(settings: &Settings, state_dir: &Path, address: &str) -> Result<(), String> {
    match omnigent::send(settings, address, omnigent::COMPACT) {
        Err(error) if error == omnigent::IN_TURN => {}
        sent => return sent,
    }
    let id = omnigent::session(address)?;
    if id.contains('/') {
        return Err(format!("{address} names no session"));
    }
    let wait = || -> io::Result<()> {
        fs::create_dir_all(folder(state_dir))?;
        fs::write(folder(state_dir).join(id), crate::replies::now_s().to_string())
    };
    wait().map_err(|error| format!("cannot keep the request to compact {address}: {error}"))
}

/// One pass of the watcher: compact each waiting agent whose turn has ended. Returns log lines.
pub fn pass(settings: &Settings, state_dir: &Path, now_s: i64) -> Vec<String> {
    pass_with(state_dir, now_s, |address| omnigent::send(settings, address, omnigent::COMPACT))
}

fn pass_with(state_dir: &Path, now_s: i64, compact: impl Fn(&str) -> Result<(), String>) -> Vec<String> {
    let mut log = Vec::new();
    for entry in fs::read_dir(folder(state_dir)).into_iter().flatten().flatten() {
        let address = format!("{}{}", omnigent::PREFIX, entry.file_name().to_string_lossy());
        let asked_s = fs::read_to_string(entry.path()).ok().and_then(|text| text.trim().parse::<i64>().ok()).unwrap_or(0);
        let line = match compact(&address) {
            Ok(()) => format!("{address}: compacting, as asked"),
            Err(error) if now_s - asked_s > EXPIRY_S => format!("{address}: not compacted within 12 h, dropped: {error}"),
            Err(_) => continue,
        };
        if let Err(error) = fs::remove_file(entry.path()) {
            log.push(format!("cannot remove {}: {error}", entry.path().display()));
        }
        log.push(line);
    }
    log
}

/// Which agents compacted while idle, by address: the context's size and the time of the last turn then.
const IDLE_RECORD: &str = "amh-compact-idle.json";
/// The provider keeps a context for an hour. A compaction must have read it before that.
const CACHE_MIN: i64 = 60;
const MARGIN_MIN: i64 = 2;
/// Below this a compaction costs about what it saves (3 days of all agents on Oak, Dec 2026).
const IDLE_TOKENS: i64 = 100_000;

/// Whether an idle agent compacts now: a large context, silent for `idle_min` minutes but not yet so long that the provider forgot it, nobody waiting for
/// its answer, and not compacted since its last turn (`done`). Pure.
fn idle_due(live: &omnigent::Live, done: Option<(i64, i64)>, idle_min: i64, least_tokens: i64, now_s: i64) -> bool {
    let (Some(tokens), Some(acted_s)) = (live.tokens, live.acted_s) else {
        return false;
    };
    let silent_s = now_s - acted_s;
    live.ended
        && !live.asked
        && tokens >= least_tokens
        && silent_s >= idle_min * 60
        && silent_s < (CACHE_MIN - MARGIN_MIN) * 60
        // Omnigent may show the old size until the next turn.
        && done.is_none_or(|(then, _)| then != tokens)
}

/// One pass of the watcher's scan: compact idle Claude agents shortly before the provider forgets their context, so that the next message does not pay for all of it.
///
/// Off unless `compact.idle_min` is set; `compact.idle_agents` names the tasks (`*`: all).
// 🧑 (Dec 26) "if it's above thirty k or something, and we just like Claude at fifty five minutes"; the limit of 100k comes from the measurement.
pub fn idle_pass(settings: &Settings, store: &crate::store::Store, now_s: i64) -> Result<Vec<String>, String> {
    let whole = |key: &str| crate::settings::get(settings, key).parse::<i64>().ok().filter(|n| *n > 0);
    let Some(idle_min) = whole("compact.idle_min") else {
        return Ok(Vec::new());
    };
    let least_tokens = whole("compact.idle_tokens").unwrap_or(IDLE_TOKENS);
    let entries: Vec<&str> = crate::settings::get(settings, "compact.idle_agents").split(',').map(str::trim).filter(|entry| !entry.is_empty()).collect();
    let before = store.record(IDLE_RECORD)?;
    let mut done: BTreeMap<String, (i64, i64)> = serde_json::from_str(&before).unwrap_or_default();
    let awaited = store.database()?.map(|database| database.awaited()).transpose()?.unwrap_or_default();
    let mut log = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for task in store.active()? {
        let address = task.address();
        if !entries.iter().any(|entry| crate::roles::fits(entry, &task.name))
            || task.field("tool") != Some("claude")
            || !crate::work::expects_agent(&task)
            || crate::remote::task_elsewhere(settings, &task)
            || omnigent::status(settings, address).0 != "ready"
            || awaited.contains(address)
            || awaited.contains(&task.name)
        {
            continue;
        }
        seen.insert(address.to_owned());
        let Some(live) = omnigent::live(address).filter(|live| idle_due(live, done.get(address).copied(), idle_min, least_tokens, now_s)) else {
            continue;
        };
        let (tokens, acted_s) = (live.tokens.unwrap_or_default(), live.acted_s.unwrap_or_default());
        match omnigent::send(settings, address, omnigent::COMPACT) {
            Ok(()) => {
                log.push(format!("{}: compacting, idle for {} min with {tokens} tokens", task.name, (now_s - acted_s) / 60));
                done.insert(address.to_owned(), (tokens, acted_s));
            }
            Err(error) => log.push(format!("{}: idle, not compacted: {error}", task.name)),
        }
    }
    done.retain(|address, (_, acted_s)| seen.contains(address) || now_s - *acted_s < 86400);
    let new = serde_json::to_string(&done).map_err(|error| error.to_string())?;
    if new != before {
        store.set_record(IDLE_RECORD, &new)?;
    }
    Ok(log)
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_idle_agent_compacts_once_before_its_cache_expires() {
        let live = |tokens: i64, ended: bool, asked: bool| crate::omnigent::Live {
            online: false,
            runner: String::new(),
            ended,
            jobs: Vec::new(),
            model: None,
            tokens: Some(tokens),
            acted_s: Some(0),
            asked,
        };
        let due = |live: &crate::omnigent::Live, done: Option<(i64, i64)>, minute: i64| super::idle_due(live, done, 50, 100_000, minute * 60);
        let large = live(150_000, true, false);
        let minutes: Vec<i64> = (0..120).filter(|minute| due(&large, None, *minute)).collect();
        assert_eq!((minutes[0], minutes[minutes.len() - 1]), (50, 57));
        assert!(!due(&live(99_999, true, false), None, 55), "a small context");
        assert!(!due(&live(150_000, false, false), None, 55), "in a turn");
        assert!(!due(&live(150_000, true, true), None, 55), "somebody waits");
        assert!(!due(&large, Some((150_000, 0)), 55), "compacted already, the size not yet updated");
        assert!(due(&large, Some((120_000, 0)), 55), "it grew again");
    }

    #[test]
    fn a_waiting_request_goes_out_once_the_turn_ended() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("amh-compact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(super::pass_with(&dir, 0, |_| Ok(())).is_empty(), "nothing waits");
        std::fs::create_dir_all(super::folder(&dir))?;
        for id in ["busy", "done"] {
            std::fs::write(super::folder(&dir).join(id), "100")?;
        }
        let compact = |at: &str| if at == "omnigent://done" { Ok(()) } else { Err("in a turn".to_owned()) };
        assert_eq!(super::pass_with(&dir, 200, compact), ["omnigent://done: compacting, as asked"]);
        assert!(super::pass_with(&dir, 300, compact).is_empty(), "sent once; the busy one waits");
        let late = super::pass_with(&dir, 200 + super::EXPIRY_S, compact);
        assert!(late.len() == 1 && late[0].contains("busy: not compacted within 12 h"), "{late:?}");
        assert_eq!(std::fs::read_dir(super::folder(&dir))?.count(), 0);
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
