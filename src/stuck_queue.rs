//! Tells a main manager once about each task whose oldest message has waited `STUCK_S`. See docs/internals/zulip.md.
// A blocked queue must be reported within a day, not weeks later: one missing file can hold all of the human's messages to a task.
use crate::shared::{GatherExt as _, AddAll as _, SortShared as _};
use crate::store::Store;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

type Settings = BTreeMap<String, String>;

const RECORD: &str = "amh-stuck-queue.json";
const STUCK_S: i64 = 12 * 3600;

/// The oldest waiting message of a task: its ID, since when it has been seen waiting, and whether a manager was told.
type Seen = (i64, i64, bool);

/// What `seen` becomes with the oldest waiting message of each task in `oldest`, and the tasks to report now. Pure.
fn step(seen: &BTreeMap<String, Seen>, oldest: &BTreeMap<String, i64>, now_s: i64) -> (BTreeMap<String, Seen>, Vec<String>) {
    let next: BTreeMap<String, Seen> = oldest
        .iter()
        .map(|(name, id)| {
            let known = seen.get(name).filter(|known| known.0 == *id).copied();
            (name.clone(), known.unwrap_or((*id, now_s, false)))
        })
        .gather();
    let stuck = next.iter().filter(|(_, (_, since_s, told))| !told && now_s - since_s >= STUCK_S).map(|(name, _)| name.clone()).gather();
    (next, stuck)
}

/// One pass of the watcher; returns log lines. A paused guest's messages wait on purpose.
pub fn check(settings: &Settings, store: &Store, now_s: i64) -> Result<Vec<String>, String> {
    let Some(database) = store.database()? else { return Ok(Vec::new()) };
    let mut queued = database.pending_messages("human")?;
    queued.add_all(database.pending_messages("block")?);
    let paused: BTreeSet<String> = crate::guest::paused_tasks(settings, store)?;
    let mut by_task: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for message in &queued {
        if let Some(name) = message["target"].as_str().filter(|name| !paused.contains(*name)) {
            by_task.entry(name.to_owned()).or_default().push(message);
        }
    }
    for waiting in by_task.values_mut() {
        waiting.shared_sort_by_key(|message| message["id"].as_i64());
    }
    let oldest = by_task.iter().filter_map(|(name, waiting)| Some((name.clone(), waiting[0]["id"].as_i64()?))).gather();
    let record = store.record(RECORD)?;
    let seen = serde_json::from_str(&record).unwrap_or_default();
    let (mut next, stuck) = step(&seen, &oldest, now_s);
    let mut logs = Vec::new();
    for name in stuck {
        let waiting = &by_task[&name];
        let why: String = waiting[0]["last_error"].as_str().unwrap_or_default().chars().take(200).gather();
        let hours = (now_s - next[&name].1) / 3600;
        let text = format!(
            "{} message(s) to {name} are not delivered; the oldest has waited {hours} h or more (last error: {}). Find out what holds them (`amh log {name}`), and see that the human's words reach someone.",
            waiting.len(),
            if why.is_empty() { "none recorded" } else { &why },
        );
        match crate::revive::tell_main_manager(settings, store, &BTreeSet::new(), &crate::work::envelope("amh", &text)) {
            Ok(to) => {
                logs.push(format!("{name}: messages stuck for {hours} h; told {to}"));
                next.entry(name).and_modify(|one| one.2 = true);
            }
            Err(error) => logs.push(format!("{name}: messages stuck for {hours} h; telling a main manager failed: {error}")),
        }
    }
    let text = serde_json::to_string(&next).map_err(|error| error.to_string())?;
    if text != record {
        store.set_record(RECORD, &text)?;
    }
    Ok(logs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_that_waits_half_a_day_is_reported_once() {
        let at = |id: i64| BTreeMap::from([("t.md".to_owned(), id)]);
        let (mut seen, stuck) = step(&BTreeMap::new(), &at(7), 1000);
        assert!(stuck.is_empty());
        assert!(step(&seen, &at(7), 1000 + STUCK_S - 1).1.is_empty());
        assert_eq!(step(&seen, &at(7), 1000 + STUCK_S).1, ["t.md"]);
        // The queue moves on: the next message has its own half day.
        assert!(step(&seen, &at(8), 1000 + STUCK_S).1.is_empty());
        seen.get_mut("t.md").unwrap().2 = true;
        assert!(step(&seen, &at(7), 1000 + 9 * STUCK_S).1.is_empty(), "told already");
        assert!(step(&seen, &BTreeMap::new(), 2000).0.is_empty(), "delivered: forgotten");
    }
}
