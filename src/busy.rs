//! Notice an agent that works for hours without a sign of progress: no message sent, no change to its items. A trial: it only writes to the watcher's log. See `docs/internals/busy-agents.md`.
// An Orca user's worker looped for 6.5 hours (2,105 turns) and nobody was told: https://github.com/stablyai/orca/issues/51212

use crate::shared::{GatherExt as _};
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::store::Store;
use crate::{omnigent, remote, work};

const RECORD: &str = "amh-busy.json";
/// Working this long without an event of its own is rare enough to note.
const LONG_S: i64 = 2 * 3600;
/// Not seen working for this long: the next work is a new stretch. A minute scan may miss a restart of the watcher, but not this.
const PAUSE_S: i64 = 600;

/// One agent's present stretch of work without progress.
#[derive(Clone, Debug, PartialEq)]
struct Stretch {
    since_s: i64,
    seen_s: i64,
    noted: bool,
}

/// Update the stretches with who is `working` now and who `acted` since the last pass; returns the addresses to note, and those noted earlier that acted now, with the length of the stretch. Pure.
fn step(stretches: &mut BTreeMap<String, Stretch>, working: &BTreeSet<String>, acted: &BTreeSet<String>, now_s: i64) -> (Vec<(String, i64)>, Vec<(String, i64)>) {
    let mut over = Vec::new();
    stretches.retain(|address, stretch| {
        let ends = acted.contains(address) || now_s - stretch.seen_s > PAUSE_S;
        if ends && stretch.noted {
            over.push((address.clone(), stretch.seen_s - stretch.since_s));
        }
        !ends
    });
    let mut long = Vec::new();
    for address in working {
        let stretch = stretches.entry(address.clone()).or_insert(Stretch { since_s: now_s, seen_s: now_s, noted: false });
        stretch.seen_s = now_s;
        if !stretch.noted && now_s - stretch.since_s >= LONG_S {
            stretch.noted = true;
            long.push((address.clone(), now_s - stretch.since_s));
        }
    }
    (long, over)
}

/// One pass of the watcher's scan, whose agent states are at hand: the lines to log.
pub fn pass(settings: &BTreeMap<String, String>, store: &Store, now_s: i64) -> Result<Vec<String>, String> {
    let Some(database) = store.database()? else {
        return Ok(Vec::new());
    };
    let before = store.record(RECORD).unwrap_or_default();
    let kept: Value = serde_json::from_str(&before).unwrap_or(Value::Null);
    let mut stretches: BTreeMap<String, Stretch> = kept["agents"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(address, s)| Some((address.clone(), Stretch { since_s: s["since_s"].as_i64()?, seen_s: s["seen_s"].as_i64()?, noted: s["noted"] == true })))
        .gather();
    let through = database.latest_event_id()?;
    let acted = database.actors_since(kept["event"].as_i64().unwrap_or(through))?;
    let mut names = BTreeMap::new();
    for task in store.active()? {
        if work::expects_agent(&task) && !remote::task_elsewhere(settings, &task) && omnigent::status(settings, task.address()).0 == "running" {
            names.insert(task.address().to_owned(), task.name);
        }
    }
    let (long, over) = step(&mut stretches, &names.keys().cloned().gather(), &acted, now_s);
    let name = |address: &String| names.get(address).cloned().unwrap_or_else(|| address.clone());
    let hours = |seconds: i64| seconds as f64 / 3600.0;
    let lines = long
        .iter()
        .map(|(address, s)| format!("busy without progress: {} has worked for {:.1} h without a message or a change to its items (log only)", name(address), hours(*s)))
        .chain(over.iter().map(|(address, s)| format!("busy without progress: {} is over after {:.1} h", name(address), hours(*s))))
        .gather();
    let agents: serde_json::Map<String, Value> = stretches.into_iter().map(|(address, s)| (address, json!({"since_s": s.since_s, "seen_s": s.seen_s, "noted": s.noted}))).gather();
    store.set_record(RECORD, &json!({"event": through, "agents": agents}).to_string())?;
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use crate::shared::{AddAll as _};
    use super::*;

    #[test]
    fn only_long_work_without_an_own_event_is_noted_and_once() {
        let set = |names: &[&str]| names.iter().map(|&n| n.to_owned()).gather::<BTreeSet<String>>();
        let mut stretches = BTreeMap::new();
        let mut noted = Vec::new();
        for minute in 0..=200 {
            // `b` sends a message at minute 100; `c` stops between minutes 60 and 80; `a` acts at the end.
            let working = if (60..80).contains(&minute) { set(&["a", "b"]) } else { set(&["a", "b", "c"]) };
            let acted = match minute { 100 => set(&["b"]), 200 => set(&["a"]), _ => set(&[]) };
            let (long, over) = step(&mut stretches, &working, &acted, minute * 60);
            noted.add_all(long.into_iter().map(|(who, _)| (minute, who, "long")));
            noted.add_all(over.into_iter().map(|(who, _)| (minute, who, "over")));
        }
        assert_eq!(noted, [(120, "a".to_owned(), "long"), (200, "c".to_owned(), "long"), (200, "a".to_owned(), "over")]);
    }
}
