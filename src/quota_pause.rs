//! Priority pausing: when a provider's quota is predicted to run dry, its lowest-priority workers wait. See `docs/quota-manager.md`.
// 🧑 "We just need some priority of tasks plus estimation of whether we'd run out"
// 🧑 (Dec 21, on bringing it back after 539af82 removed it) "Of course we need priority pausing. No need to move Codex agents"

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};

use crate::store::Store;
use crate::{omnigent, quota_core as core, quota_pace, settings, tasks, work};

type Settings = BTreeMap<String, String>;

const FILE: &str = "quota-pause.json";
/// The watcher rewrites the file every pass while the quota snapshot is fresh; an older file (dead watcher or observer) pauses nobody.
const PAUSE_TTL_S: i64 = 900;
/// Least time before more workers are paused, so each cut is judged on burn measured since the last change.
const STEP_S: i64 = 3600;
/// Least time before more workers are let back, when the token log shows burn at once (else `STEP_S`).
const BACK_S: i64 = 1200;
/// Workers let back at a time: each start costs memory and a burst of tokens.
// oak_main_manager.md, 2026-12-23: "let workers go a few at a time, lowest priority number first, so that they do not all start at once (memory, disk, and burn)"
const BACK_N: usize = 3;
/// Burn now is measured over this long.
const NOW_S: i64 = 3600;
/// Nobody is let back either while burn over this long is too high: those let back last show here first.
const LATEST_S: i64 = 1200;
/// While Claude burns less than this share of its ceiling, `QUICK_N` workers come back every `QUICK_S`.
// oak_main_manager.md, 2026-12-23: "Release faster while use is far below the affordable rate: e.g. 5 workers every 10 minutes while the last hour is under 0.5 %/h, then back to 3 per 20 minutes" (affordable was 0.82); "Codex ... stays slow"
const QUICK_SHARE: f64 = 0.6;
const QUICK_N: usize = 5;
const QUICK_S: i64 = 600;
/// A worker let back that has not worked this long after has nothing to do: the next one gets its place.
const SETTLE_S: i64 = 180;
/// The main manager is told when burn stays under this share of the ceiling, or unknown, while workers wait: for `NOW_S`, as the rate covers it, and `LOW_S` on.
// oak_main_manager.md, 2026-12-23: "Alert me if use stays under half of the affordable rate for 1 hour while workers wait."
const LOW_SHARE: f64 = 0.5;
const LOW_S: i64 = 1800;

/// One provider's burn, all in % of one account per hour.
#[derive(Clone, Copy, Debug)]
struct Burn {
    rate: f64,
    uncertainty: f64,
    /// The most it can burn without running dry before a refill.
    ceiling: f64,
}

impl Burn {
    fn over(&self) -> bool {
        self.rate - self.uncertainty > self.ceiling
    }

    fn under(&self) -> bool {
        self.rate + self.uncertainty <= self.ceiling
    }
}

/// How many workers may run next, highest priority first, given how many may now (`None` = all). Pure.
///
/// `busy`: for each worker in that order, whether it has something to do; only those count, as the others burn nothing.
/// `recent`: burn of the last hour; `since`: burn since the last change. Both clearly over the ceiling: cut in proportion. Else `back` more may run.
fn next_keep(keep: Option<usize>, busy: &[bool], recent: Burn, since: Burn, age_s: i64, back: usize) -> Option<usize> {
    let n = busy.len();
    let now = keep.unwrap_or(n).min(n);
    // Where the first `count` busy ones after `from` end.
    let past = |from: usize, count: usize| (from..n).filter(|i| busy[*i]).nth(count - 1).map(|i| i + 1);
    if recent.over() && since.over() && age_s >= STEP_S {
        let running = busy[..now].iter().filter(|b| **b).count();
        let fit = (running as f64 * (recent.ceiling / recent.rate).clamp(0.0, 1.0)).floor() as usize;
        // The first of several always stays for one more step: from "all" straight to "none", priority would decide nothing.
        let least = usize::from(running > 1 && recent.ceiling > 0.0);
        return Some(match fit.max(least).min(running.saturating_sub(1)) {
            0 => 0,
            fit => past(0, fit).unwrap_or(now),
        });
    }
    let keep = keep?;
    if back == 0 {
        return Some(keep);
    }
    past(now, back).filter(|more| *more < n)
}

/// Workers let back together, and which of them have worked since.
#[derive(Clone, Debug, Default, PartialEq)]
struct Step {
    at: i64,
    /// When the last of them were let back.
    topped_at: i64,
    released: BTreeSet<String>,
    worked: BTreeSet<String>,
}

impl Step {
    fn from_json(v: &Value) -> Self {
        let set = |key: &str| v[key].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_owned)).collect();
        Self { at: v["at"].as_i64().unwrap_or(0), topped_at: v["topped_at"].as_i64().unwrap_or(0), released: set("released"), worked: set("worked") }
    }

    fn to_json(&self) -> Value {
        json!({"at": self.at, "topped_at": self.topped_at, "released": self.released, "worked": self.worked})
    }

    /// How many to let back now, at `size` working ones per `every_s`, and whether they begin a new step. Pure.
    fn due(&self, now: i64, size: usize, every_s: i64) -> (usize, bool) {
        if now - self.at >= every_s {
            return (size, true);
        }
        let settled = !self.released.is_empty() && now - self.topped_at >= SETTLE_S;
        (if settled { size.saturating_sub(self.worked.len()) } else { 0 }, false)
    }
}

/// Whether the agent at `address` works now, a turn or a background command, as last read.
fn works(address: &str) -> bool {
    omnigent::live(address).is_some_and(|live| live.online && (!live.ended || !live.jobs.is_empty()))
}

/// The burn of `pool` in a pace report, when it is known.
fn burn_of(report: &Value, pool: &str) -> Option<Burn> {
    let p = &report["providers"][pool];
    (p["verdict"] != "unknown").then_some(())?;
    Some(Burn {
        rate: p["rate_pct_per_h"].as_f64()?,
        uncertainty: p["rate_uncertainty"].as_f64()?,
        ceiling: p["ceiling_pct_per_h"].as_f64()?,
    })
}

fn read(state_dir: &Path) -> Value {
    std::fs::read_to_string(state_dir.join(FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null)
}

fn waiting_in(file: &Value, address: &str, now: i64) -> Option<String> {
    let fresh = file["at"].as_i64().is_some_and(|at| (0..=PAUSE_TTL_S).contains(&(now - at)));
    fresh.then(|| file["waiting"][address].as_str().map(str::to_owned))?
}

/// Why the agent at `address` waits for quota, if it does. It gets only messages with the human's words meanwhile (`decide::quotes_human`), and those before them; a turn already running goes on.
pub fn waiting(address: &str) -> Option<String> {
    waiting_in(&read(&settings::state_dir()), address, chrono::Utc::now().timestamp())
}

/// The addresses of all agents that wait for quota now.
pub fn all_waiting(state_dir: &Path) -> BTreeSet<String> {
    let (file, now) = (read(state_dir), chrono::Utc::now().timestamp());
    let all = file["waiting"].as_object().into_iter().flatten().map(|(address, _)| address);
    all.filter(|address| waiting_in(&file, address, now).is_some()).cloned().collect()
}

/// Whether task `name` never waits: a guest's agent, or listed in `hold.never` (task files, `prefix*` allowed).
fn never(settings: &Settings, name: &str) -> bool {
    // Topic agents are named after the guest (`guest::topic_task`).
    let guests = format!("{}_*", crate::guest::name(settings).chars().take(5).collect::<String>());
    settings::get(settings, "hold.never")
        .split(',')
        .chain(["guest_*", guests.as_str()])
        .map(str::trim)
        .any(|rule| rule.strip_suffix('*').map_or(rule == name, |prefix| name.starts_with(prefix)))
}

/// A task that may have to wait.
struct Worker {
    tag: String,
    address: String,
    /// It works, or has a ready item or an undelivered message; without any, letting it back starts nothing.
    busy: bool,
}

/// Each provider's workers, highest priority first, in the order of `amh task priorities`.
/// Codex workers on a model that an account of the pool `codex-other` serves are left out too.
/// Managers, the tasks of `hold.never` (intake, watchers) and `launch.priority_tasks`, guests and other machines' tasks never wait, so they are not listed.
fn workers(settings: &Settings, store: &Store, buckets: &[core::Bucket]) -> Result<BTreeMap<String, Vec<Worker>>, String> {
    let active = store.active()?;
    let main = omnigent::launch_default(settings, "codex", false).map(|(model, _)| model).unwrap_or_default();
    let other = buckets.iter().any(|b| b.pool == core::CODEX_OTHER && b.status == core::Status::Available);
    let awaited = store.awaited()?;
    // oak_main_manager.md, 2026-12-26: "Pinned tasks should be exempt."
    let pinned: BTreeSet<&str> = settings::priority_tasks(settings).collect();
    let mut able: BTreeMap<String, (String, Worker)> = active
        .iter()
        .filter(|task| {
            work::expects_agent(task)
                && task.address().starts_with(omnigent::PREFIX)
                && task.field("is_manager") != Some("true")
                && !crate::remote::is_main_manager(settings, task)
                && !crate::remote::task_elsewhere(settings, task)
                && !crate::remote::task_retired(settings, task)
                && !never(settings, &task.name)
                && !pinned.contains(task.tag())
                && omnigent::held(task.address()).is_none()
        })
        .filter_map(|task| {
            let pool = task.field("tool").filter(|tool| core::POOLS.contains(tool))?;
            // A worker on a model that another account serves does not burn this quota.
            if pool == "codex" && other && omnigent::live(task.address()).and_then(|l| l.model).is_some_and(|m| m != main) {
                return None;
            }
            let (tag, address) = (task.tag().to_owned(), task.address().to_owned());
            let busy = works(&address) || awaited.contains(&task.name) || awaited.contains(&address) || !crate::requests::ready_items(task).is_empty();
            Some((tag.clone(), (pool.to_owned(), Worker { tag, address, busy })))
        })
        .collect();
    let mut out: BTreeMap<String, Vec<Worker>> = BTreeMap::new();
    for (tag, _) in tasks::by_priority(active, &crate::urgent::tags(store), &[]) {
        if let Some((pool, worker)) = able.remove(&tag) {
            out.entry(pool).or_default().push(worker);
        }
    }
    Ok(out)
}

/// The watcher's pass: decide which workers wait and write it down. Returns log lines.
///
/// `quota.priority_pause = "false"` turns it off.
pub fn pass(settings: &Settings, store: &Store, buckets: &[core::Bucket], now: i64) -> Vec<String> {
    decide(settings, store, buckets, now).unwrap_or_else(|error| vec![format!("quota pause: {error}")])
}

thread_local! {
    /// The token log as the last pass read it, so that the next reads only new requests; ~2 MB.
    static TOKENS: std::cell::Cell<Option<crate::quota_tokens::Log>> = const { std::cell::Cell::new(None) };
}

fn decide(settings: &Settings, store: &Store, buckets: &[core::Bucket], now: i64) -> Result<Vec<String>, String> {
    let old = read(&store.state_dir);
    let mut lines = Vec::new();
    let mut state = serde_json::Map::new();
    let mut waiting = serde_json::Map::new();
    let off = settings::get(settings, "quota.priority_pause") == "false";
    let log = match crate::quota_tokens::Log::read(&crate::quota_apikey::usage_db_path(settings), now, TOKENS.take()) {
        Ok(log) => Some(log),
        Err(_) => None,
    };
    for (pool, ranked) in if off { BTreeMap::new() } else { workers(settings, store, buckets)? } {
        let before = &old["pools"][&pool];
        let keep = before["keep"].as_u64().map(|k| k as usize);
        let changed_at = before["changed_at"].as_i64();
        let age = changed_at.map_or(i64::MAX, |at| now - at);
        let mut entry = json!({"keep": keep, "changed_at": changed_at, "why": before["why"], "step": before["step"], "low_since": before["low_since"], "low_told": before["low_told"]});
        let window_h = (age as f64 / 3600.0).clamp(1.0, quota_pace::WINDOW_H);
        let report = quota_pace::report(&store.state_dir, buckets, now, window_h)?;
        let mine: Vec<&core::Bucket> = buckets.iter().filter(|b| b.pool == pool).collect();
        let ceiling = report["providers"][&pool]["ceiling_pct_per_h"].as_f64();
        let by_tokens = |window_s: i64| {
            let readings = |b: &core::Bucket, since: i64| quota_pace::readings(&store.state_dir, &b.principal, since);
            let (rate, uncertainty) = log.as_ref()?.burn(&mine, now, window_s, readings)?;
            Some(Burn { rate, uncertainty, ceiling: ceiling? })
        };
        let mut step = Step::from_json(&before["step"]);
        let at_work: Vec<String> = step.released.iter().filter(|a| works(a)).cloned().collect();
        step.worked.extend(at_work);
        let fast = by_tokens(NOW_S);
        // Without the token log: the account's own percentages, which need the whole time since the last change to show anything.
        let judged = match fast {
            Some(recent) => {
                let latest = by_tokens(LATEST_S).unwrap_or(recent);
                let quick = pool == "claude" && recent.rate < QUICK_SHARE * recent.ceiling;
                let (size, every_s) = if quick { (QUICK_N, QUICK_S) } else { (BACK_N, BACK_S) };
                let due = if recent.under() && latest.under() { step.due(now, size, every_s) } else { (0, false) };
                Some((recent, by_tokens((window_h * 3600.0) as i64).unwrap_or(recent), due))
            }
            None if age >= STEP_S => burn_of(&report, &pool).map(|burn| (burn, burn, (if burn.under() { BACK_N } else { 0 }, true))),
            None => None,
        };
        if let Some((recent, since, (back, new_step))) = judged {
            let busy: Vec<bool> = ranked.iter().map(|w| w.busy).collect();
            let next = next_keep(keep, &busy, recent, since, age, back);
            // Kept current also without a change: it is what `amh quota status` and refused senders are told.
            let why = format!(
                "{pool} burns {:.2} ± {:.2} %/h and runs dry before a refill above {:.2}",
                recent.rate, recent.uncertainty, recent.ceiling
            );
            entry["why"] = json!(why);
            if next != keep {
                let kept = |k: Option<usize>| k.unwrap_or(ranked.len()).min(ranked.len());
                let count = |k: Option<usize>| ranked.len() - kept(k);
                lines.push(format!("quota pause {pool}: {} -> {} of {} workers wait ({why}); {} of the {} let back last have worked", count(keep), count(next), ranked.len(), step.worked.len(), step.released.len()));
                if keep.is_none() || next.is_none() {
                    let text = match next {
                        Some(_) => format!("amh quota: {why}. {} of {} {pool} workers now wait, lowest `amh task priorities` first; the human's messages, and those quoting them, still reach them. See `amh quota status`; to change who waits: `amh task priority TASK N` (lower first).", count(next), ranked.len()),
                        None => format!("amh quota: {pool} no longer runs dry before a refill; nobody waits for it now."),
                    };
                    if let Err(error) = omnigent::send(settings, settings::get(settings, "main_manager"), &text) {
                        lines.push(format!("quota pause notice failed: {error}"));
                    }
                }
                if new_step || kept(next) < kept(keep) {
                    step = Step { at: now, ..Step::default() };
                }
                step.topped_at = now;
                let back: Vec<&str> = ranked.iter().take(kept(next)).skip(kept(keep)).filter(|w| w.busy).map(|w| w.tag.as_str()).collect();
                if !back.is_empty() {
                    lines.push(format!("quota pause {pool}: let back, with something to do: {}", back.join(", ")));
                }
                step.released.extend(ranked.iter().take(kept(next)).skip(kept(keep)).filter(|w| w.busy).map(|w| w.address.clone()));
                entry["keep"] = json!(next);
                entry["changed_at"] = json!(now);
            }
        }
        entry["step"] = step.to_json();
        let waits = entry["keep"].as_u64().map_or(0, |k| ranked.len().saturating_sub(k as usize));
        let low = waits > 0 && fast.is_none_or(|b| b.rate < LOW_SHARE * b.ceiling);
        let since = before["low_since"].as_i64().filter(|_| low).or(low.then_some(now));
        entry["low_since"] = json!(since);
        entry["low_told"] = json!(low && before["low_told"] == true);
        // An unknown rate covers no hour itself.
        let long = if fast.is_some() { LOW_S } else { NOW_S };
        if since.is_some_and(|at| now - at >= long) && entry["low_told"] != true {
            let burn = fast.map_or("burn is unknown (no usable token log)".to_owned(), |b| format!("only {:.2} %/h was used in the last hour, of {:.2} affordable", b.rate, b.ceiling));
            let text = format!("amh quota: {pool} quota may expire unused: {burn}, while {waits} of {} {pool} workers wait. Of the {} let back last, {} have worked. See `amh quota status`. Told once until use rises.", ranked.len(), step.released.len(), step.worked.len());
            match omnigent::send(settings, settings::get(settings, "main_manager"), &text) {
                Ok(_) => entry["low_told"] = json!(true),
                Err(error) => lines.push(format!("quota pause notice failed: {error}")),
            }
        }
        if let Some(keep) = entry["keep"].as_u64() {
            let why = entry["why"].as_str().unwrap_or("quota is short").to_owned();
            for worker in ranked.iter().skip(keep as usize) {
                waiting.insert(worker.address.clone(), json!(why));
            }
        }
        state.insert(pool, entry);
    }
    TOKENS.set(log);
    let text = json!({"at": now, "pools": state, "waiting": waiting}).to_string();
    crate::taskfile::write(&store.state_dir.join(FILE), &text).map_err(|error| format!("cannot write {FILE}: {error}"))?;
    Ok(lines)
}

/// One line per provider with waiting workers, for `amh quota status`.
pub fn status_lines(state_dir: &Path, now: i64) -> String {
    let file = read(state_dir);
    let waiting: BTreeSet<&String> = file["waiting"].as_object().into_iter().flatten().map(|(address, _)| address).collect();
    let live = waiting.iter().filter(|address| waiting_in(&file, address, now).is_some()).count();
    if live == 0 {
        return "priority pause: nobody waits\n".to_owned();
    }
    let pools = file["pools"].as_object().into_iter().flatten();
    let why: Vec<&str> = pools.filter(|(_, p)| p["keep"].is_u64()).filter_map(|(_, p)| p["why"].as_str()).collect();
    format!("priority pause: {live} workers wait, lowest `amh task priorities` first: {}\n", why.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn burn(rate: f64, uncertainty: f64, ceiling: f64) -> Burn {
        Burn { rate, uncertainty, ceiling }
    }

    fn next(keep: Option<usize>, n: usize, b: Burn) -> Option<usize> {
        next_keep(keep, &vec![true; n], b, b, STEP_S, if b.under() { BACK_N } else { 0 })
    }

    #[test]
    fn workers_wait_only_when_burn_is_clearly_over_the_ceiling() {
        assert_eq!(next(None, 10, burn(0.6, 0.2, 1.1)), None);
        assert_eq!(next(None, 10, burn(1.2, 0.2, 1.1)), None, "within the uncertainty");
        assert_eq!(next(None, 10, burn(2.0, 0.2, 1.0)), Some(5));
        assert_eq!(next(None, 10, burn(1.05, 0.01, 1.0)), Some(9), "at least one waits");
        assert_eq!(next(Some(5), 10, burn(1.0, 0.2, 1.1)), Some(5), "unclear: no change");
        assert_eq!(next(Some(5), 80, burn(0.2, 0.1, 1.0)), Some(5 + BACK_N), "a few at a time, however much room");
        assert_eq!(next(Some(8), 10, burn(0.4, 0.1, 1.0)), None, "all are back");
        assert_eq!(next(Some(0), 10, burn(0.0, 0.1, 1.0)), Some(BACK_N));
        assert_eq!(next(None, 10, burn(1.0, 0.1, 0.0)), Some(0), "nothing left");
        assert_eq!(next(Some(0), 0, burn(0.0, 0.0, 1.0)), None);
    }

    #[test]
    fn a_busy_hour_long_ago_holds_nobody_and_a_burst_cuts_nobody() {
        let (busy, quiet) = (burn(1.26, 0.2, 0.8), burn(0.33, 0.05, 0.8));
        assert_eq!(next_keep(Some(5), &[true; 86], quiet, busy, 16_000, BACK_N), Some(8));
        assert_eq!(next_keep(Some(5), &[true; 86], quiet, busy, 100, 0), Some(5), "none is due");
        assert_eq!(next_keep(Some(30), &[true; 86], busy, quiet, 16_000, 0), Some(30));
        assert_eq!(next_keep(Some(30), &[true; 86], busy, busy, STEP_S - 1, 0), Some(30));
        assert_eq!(next_keep(Some(30), &[true; 86], busy, busy, STEP_S, 0), Some(19));
    }

    #[test]
    fn only_workers_with_something_to_do_count() {
        let (quiet, over) = (burn(0.1, 0.0, 1.0), burn(2.0, 0.1, 1.0));
        let busy = [true, false, false, true, false, true, true, false];
        assert_eq!(next_keep(Some(1), &busy, quiet, quiet, 0, 2), Some(6));
        assert_eq!(next_keep(Some(1), &busy, quiet, quiet, 0, 5), None, "no more busy ones than that wait");
        assert_eq!(next_keep(None, &busy, over, over, STEP_S, 0), Some(4), "two of four busy ones");
        assert_eq!(next_keep(Some(3), &[false; 8], over, over, STEP_S, 0), Some(0));
    }

    #[test]
    fn workers_with_nothing_to_do_give_their_place_to_the_next() {
        let set = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<BTreeSet<_>>();
        let mut step = Step { at: 1000, topped_at: 1000, released: set(&["a", "b", "c", "d", "e"]), worked: set(&["a", "b"]) };
        assert_eq!(step.due(1000 + SETTLE_S - 1, 5, QUICK_S), (0, false), "they get time to begin");
        assert_eq!(step.due(1000 + SETTLE_S, 5, QUICK_S), (3, false));
        step.worked = step.released.clone();
        assert_eq!(step.due(1000 + SETTLE_S, 5, QUICK_S), (0, false), "all work: wait for the next step");
        assert_eq!(step.due(1000 + QUICK_S, 5, QUICK_S), (5, true));
        assert_eq!(Step::default().due(1_798_000_000, 3, BACK_S), (3, true), "a file of an older amh");
        assert_eq!(Step::from_json(&step.to_json()), step);
    }

    /// Workers burning equally: the pause settles with burn under the ceiling, and ends once the ceiling rises.
    #[test]
    fn the_pause_settles_and_ends() {
        let mut keep = None;
        let rate = |keep: Option<usize>| 0.1 * keep.unwrap_or(40) as f64;
        for _ in 0..10 {
            keep = next(keep, 40, burn(rate(keep), 0.1, 1.5));
        }
        assert!(rate(keep) <= 1.6 && rate(keep) >= 1.0, "{keep:?}");
        for _ in 0..10 {
            keep = next(keep, 40, burn(rate(keep), 0.1, 9.0));
        }
        assert_eq!(keep, None);
    }

    #[test]
    fn a_stale_file_pauses_nobody() {
        let file = json!({"at": 1000, "waiting": {"omnigent://a": "short"}});
        assert_eq!(waiting_in(&file, "omnigent://a", 1000 + PAUSE_TTL_S).as_deref(), Some("short"));
        assert_eq!(waiting_in(&file, "omnigent://a", 1001 + PAUSE_TTL_S), None);
        assert_eq!(waiting_in(&file, "omnigent://b", 1000), None);
    }

    #[test]
    fn the_lowest_priority_workers_are_listed_last_and_managers_never() {
        let dir = std::env::temp_dir().join(format!("amh-priority-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        for (name, extra) in [
            ("low.md", "priority: 5000\n"),
            ("high.md", "priority: 10\n"),
            ("unset.md", ""),
            ("boss.md", "is_manager: true\n"),
            ("guest_x.md", ""),
            ("disk_watch.md", ""),
            ("pinned.md", "priority: 9000\n"),
        ] {
            let tag = name.trim_end_matches(".md");
            std::fs::write(dir.join("logs").join(name), format!("---\nstatus: running\nrunat: omnigent://{tag}\ntool: codex\n{extra}---\n")).unwrap();
        }
        let store = Store { root: dir.join("logs"), state_dir: dir.clone() };
        let settings = Settings::from([
            ("hold.never".to_owned(), "disk_*,watch.md".to_owned()),
            ("launch.priority_tasks".to_owned(), "pinned.md".to_owned()),
        ]);
        let ranked = workers(&settings, &store, &[]).unwrap();
        let tags: Vec<&str> = ranked["codex"].iter().map(|w| w.tag.as_str()).collect();
        assert_eq!(tags, ["high", "low", "unset"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
