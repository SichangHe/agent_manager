//! Tells a main manager when `job_watch`, which reports failed timers and cron jobs, has itself gone silent. See docs/scheduled-jobs.md.
// tidy_projects.md, Dec 24 2026: "Would you want amh-watch to check that job_watch itself is alive? Today only its own OnFailure does that."; that says nothing when its timer is stopped.
use crate::store::Store;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

type Settings = BTreeMap<String, String>;

/// The time of the last sign of life that a manager was told about.
const RECORD: &str = "amh-job-watch-told.txt";
/// It runs every 5 minutes.
const SILENT_S: i64 = 30 * 60;

/// Whether to report the silence since `alive_s`: long enough, also counted from the machine's start, and not `told` yet. Pure.
fn silent(alive_s: i64, booted_s: i64, told: Option<i64>, now_s: i64) -> bool {
    now_s - alive_s.max(booted_s) > SILENT_S && told != Some(alive_s)
}

/// One pass of the watcher; returns a log line. A machine without the file does not use `job_watch`.
pub fn check(settings: &Settings, store: &Store, booted_s: i64, now_s: i64) -> Result<Option<String>, String> {
    let file = Path::new(&std::env::var_os("HOME").unwrap_or_default()).join(".local/state/job_watch/alive");
    let alive_s = match std::fs::metadata(&file).and_then(|meta| meta.modified()) {
        Ok(at) => at.duration_since(std::time::UNIX_EPOCH).map_or(0, |age| age.as_secs() as i64),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read {}: {error}", file.display())),
    };
    if !silent(alive_s, booted_s, store.record(RECORD)?.trim().parse().ok(), now_s) {
        return Ok(None);
    }
    let minutes = (now_s - alive_s) / 60;
    let text = format!(
        "job_watch has not finished a pass for {minutes} min (it runs every 5), so failed timers and cron jobs on this machine go unreported. Look at `systemctl --user list-timers --all` and its log. If it was switched off on purpose, delete {}.",
        file.display()
    );
    let to = crate::revive::tell_main_manager(settings, store, &BTreeSet::new(), &crate::work::envelope("amh", &text))?;
    store.set_record(RECORD, &alive_s.to_string())?;
    Ok(Some(format!("job_watch silent for {minutes} min; told {to}")))
}

#[cfg(test)]
mod tests {
    use super::{SILENT_S, silent};

    #[test]
    fn a_silence_is_reported_once_and_not_right_after_a_start() {
        let late = 1000 + SILENT_S + 1;
        assert!(!silent(1000, 0, None, late - 1));
        assert!(silent(1000, 0, None, late));
        assert!(!silent(1000, 0, Some(1000), late), "told already");
        assert!(silent(2000, 0, Some(1000), late + 1000), "it ran again and stopped again");
        assert!(!silent(1000, late - 60, None, late), "the machine was off");
    }
}
