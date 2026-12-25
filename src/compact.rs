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

#[cfg(test)]
mod tests {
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
