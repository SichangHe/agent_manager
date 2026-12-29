//! Tells a main manager when systemd had to start this machine's Omnigent host again: it was killed or crashed, and its agents with it. See docs/internals/revive.md.
// A main manager must hear at once of a killed host, or the kills go unnoticed.
use crate::store::Store;
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

type Settings = BTreeMap<String, String>;

/// systemd's count of automatic restarts at the last look.
const RECORD: &str = "amh-host-restarts.txt";

/// The new automatic restarts since the count `before`. A restart by hand or a boot sets systemd's count back to 0; the first look has nothing to compare with. Pure.
fn new_restarts(before: Option<u64>, now: u64) -> u64 {
    before.map_or(0, |before| if now >= before { now - before } else { now })
}

/// The last end of the main process in the journal text, e.g. `code=killed, status=9/KILL`. Pure.
fn last_end(journal: &str) -> Option<&str> {
    journal.lines().rev().find_map(|line| line.split_once("Main process exited, ").map(|(_, end)| end.trim()))
}

fn output(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program).args(args).output().map_err(|error| format!("cannot run {program}: {error}"))?;
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        false => Err(format!("{program} failed: {}", String::from_utf8_lossy(&out.stderr).trim())),
    }
}

/// One pass of the watcher; returns a log line. A message that could not be sent is tried again at the next pass. Does nothing on a Mac, which has no systemd.
pub fn check(settings: &Settings, store: &Store) -> Result<Option<String>, String> {
    if cfg!(target_os = "macos") {
        return Ok(None);
    }
    let unit = settings.get("omnigent.host_unit").map_or("omnigent-host.service", String::as_str);
    let shown = output("systemctl", &["--user", "show", unit, "-p", "NRestarts", "--value"])?;
    let now: u64 = shown.trim().parse().map_err(|_| format!("no restart count of {unit}: {}", shown.trim()))?;
    let before = store.record(RECORD)?.trim().parse().ok();
    if before == Some(now) {
        return Ok(None);
    }
    let new = new_restarts(before, now);
    let mut line = None;
    if new > 0 {
        let journal = output("journalctl", &["--user", "-u", unit, "-n", "2000", "-o", "short-iso", "--no-pager"]).unwrap_or_default();
        let end = last_end(&journal).unwrap_or("not in the journal");
        let machine = crate::remote::machine(settings).unwrap_or_else(|| "this machine".to_owned());
        let text = format!(
            "{unit} on {machine} ended by itself and systemd started it again ({new} new, {now} since it was last started by hand). Last end: {end}. The agents there were stopped with it; amh resumes them. `code=killed, status=9/KILL` means that something killed it: out of memory (`journalctl -k`), or security software."
        );
        let to = crate::revive::tell_main_manager(settings, store, &BTreeSet::new(), &crate::work::envelope("amh", &text))?;
        line = Some(format!("{unit} restarted by itself ({end}); told {to}"));
    }
    store.set_record(RECORD, &now.to_string())?;
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::{last_end, new_restarts};

    #[test]
    fn only_automatic_restarts_since_the_last_look_count() {
        assert_eq!(new_restarts(None, 4), 0, "first look");
        assert_eq!(new_restarts(Some(3), 4), 1);
        assert_eq!(new_restarts(Some(4), 0), 0, "restarted by hand");
        assert_eq!(new_restarts(Some(4), 1), 1, "restarted by hand, then killed");
    }

    #[test]
    fn the_last_end_is_read_from_the_journal() {
        let journal = "a: Main process exited, code=exited, status=1/FAILURE\nb: Main process exited, code=killed, status=9/KILL\nb: Scheduled restart job";
        assert_eq!(last_end(journal), Some("code=killed, status=9/KILL"));
        assert_eq!(last_end("started"), None);
    }
}
