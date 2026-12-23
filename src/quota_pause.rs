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
/// Least time between two changes for one provider, so each is judged on burn measured since the last.
const STEP_S: i64 = 3600;

/// One provider's burn, all in % of one account per hour.
#[derive(Clone, Copy, Debug)]
struct Burn {
    rate: f64,
    uncertainty: f64,
    /// The most it can burn without running dry before a refill.
    ceiling: f64,
}

/// How many of `n` workers may run next, highest priority first, given how many may now (`None` = all). Pure.
///
/// Clearly over the ceiling: cut in proportion. Clearly under it: let more back. In between, no change.
fn next_keep(keep: Option<usize>, n: usize, burn: Burn) -> Option<usize> {
    let now = keep.unwrap_or(n).min(n);
    if burn.rate - burn.uncertainty > burn.ceiling {
        let fit = (now as f64 * (burn.ceiling / burn.rate).clamp(0.0, 1.0)).floor() as usize;
        return Some(fit.min(now.saturating_sub(1)));
    }
    let keep = keep?;
    if burn.rate + burn.uncertainty > burn.ceiling {
        return Some(keep);
    }
    let room = (burn.ceiling / (burn.rate + burn.uncertainty).max(0.01)).clamp(1.25, 3.0);
    let more = ((now as f64 * room).ceil() as usize).max(now + 1);
    (more < n).then_some(more)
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

/// Why the agent at `address` waits for quota, if it does. It gets only the human's messages meanwhile; a turn already running goes on.
pub fn waiting(address: &str) -> Option<String> {
    waiting_in(&read(&settings::state_dir()), address, chrono::Utc::now().timestamp())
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

/// Each provider's workers as (tag, address), highest priority first, in the order of `amh task priorities`.
/// Codex workers on a model that an account of the pool `codex-other` serves are left out too.
/// Managers, the tasks of `hold.never` (intake, watchers), guests and other machines' tasks never wait, so they are not listed.
fn workers(settings: &Settings, store: &Store, buckets: &[core::Bucket]) -> Result<BTreeMap<String, Vec<(String, String)>>, String> {
    let active = store.active()?;
    let main = omnigent::launch_default(settings, "codex", false).map(|(model, _)| model).unwrap_or_default();
    let other = buckets.iter().any(|b| b.pool == core::CODEX_OTHER && b.status == core::Status::Available);
    let mut able: BTreeMap<String, (String, String)> = active
        .iter()
        .filter(|task| {
            work::expects_agent(task)
                && task.address().starts_with(omnigent::PREFIX)
                && task.field("is_manager") != Some("true")
                && !crate::remote::is_main_manager(settings, task)
                && !crate::remote::task_elsewhere(settings, task)
                && !crate::remote::task_retired(settings, task)
                && !never(settings, &task.name)
                && omnigent::held(task.address()).is_none()
        })
        .filter_map(|task| {
            let pool = task.field("tool").filter(|tool| core::POOLS.contains(tool))?;
            // A worker on a model that another account serves does not burn this quota.
            if pool == "codex" && other && omnigent::live(task.address()).and_then(|l| l.model).is_some_and(|m| m != main) {
                return None;
            }
            Some((task.tag().to_owned(), (pool.to_owned(), task.address().to_owned())))
        })
        .collect();
    let pinned: Vec<String> = settings::priority_tasks(settings).map(str::to_owned).collect();
    let pinned: Vec<&str> = pinned.iter().map(String::as_str).collect();
    let mut out: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (tag, _) in tasks::by_priority(active, &crate::urgent::tags(store), &pinned) {
        if let Some((pool, address)) = able.remove(&tag) {
            out.entry(pool).or_default().push((tag, address));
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

fn decide(settings: &Settings, store: &Store, buckets: &[core::Bucket], now: i64) -> Result<Vec<String>, String> {
    let old = read(&store.state_dir);
    let mut lines = Vec::new();
    let mut state = serde_json::Map::new();
    let mut waiting = serde_json::Map::new();
    let off = settings::get(settings, "quota.priority_pause") == "false";
    for (pool, ranked) in if off { BTreeMap::new() } else { workers(settings, store, buckets)? } {
        let before = &old["pools"][&pool];
        let keep = before["keep"].as_u64().map(|k| k as usize);
        let changed_at = before["changed_at"].as_i64();
        let age = changed_at.map_or(i64::MAX, |at| now - at);
        let mut entry = json!({"keep": keep, "changed_at": changed_at, "why": before["why"]});
        if age >= STEP_S {
            let window_h = (age as f64 / 3600.0).min(quota_pace::WINDOW_H);
            let report = quota_pace::report(&store.state_dir, buckets, now, window_h)?;
            if let Some(burn) = burn_of(&report, &pool) {
                let next = next_keep(keep, ranked.len(), burn);
                if next != keep {
                    let why = format!(
                        "{pool} burns {:.2} ± {:.2} %/h and runs dry before a refill above {:.2}",
                        burn.rate, burn.uncertainty, burn.ceiling
                    );
                    let count = |k: Option<usize>| ranked.len() - k.unwrap_or(ranked.len()).min(ranked.len());
                    lines.push(format!("quota pause {pool}: {} -> {} of {} workers wait ({why})", count(keep), count(next), ranked.len()));
                    if keep.is_none() || next.is_none() {
                        let text = match next {
                            Some(_) => format!("amh quota: {why}. {} of {} {pool} workers now wait, lowest `amh task priorities` first; the human's messages still reach them. See `amh quota status`; to change who waits: `amh task priority TASK N` (lower first).", count(next), ranked.len()),
                            None => format!("amh quota: {pool} no longer runs dry before a refill; nobody waits for it now."),
                        };
                        if let Err(error) = omnigent::send(settings, settings::get(settings, "main_manager"), &text) {
                            lines.push(format!("quota pause notice failed: {error}"));
                        }
                    }
                    entry = json!({"keep": next, "changed_at": now, "why": why});
                }
            }
        }
        if let Some(keep) = entry["keep"].as_u64() {
            let why = entry["why"].as_str().unwrap_or("quota is short").to_owned();
            for (_, address) in ranked.iter().skip(keep as usize) {
                waiting.insert(address.clone(), json!(why));
            }
        }
        state.insert(pool, entry);
    }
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
    format!("priority pause: {live} low-priority workers wait: {}\n", why.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn burn(rate: f64, uncertainty: f64, ceiling: f64) -> Burn {
        Burn { rate, uncertainty, ceiling }
    }

    #[test]
    fn workers_wait_only_when_burn_is_clearly_over_the_ceiling() {
        assert_eq!(next_keep(None, 10, burn(0.6, 0.2, 1.1)), None);
        assert_eq!(next_keep(None, 10, burn(1.2, 0.2, 1.1)), None, "within the uncertainty");
        assert_eq!(next_keep(None, 10, burn(2.0, 0.2, 1.0)), Some(5));
        assert_eq!(next_keep(None, 10, burn(1.05, 0.01, 1.0)), Some(9), "at least one waits");
        assert_eq!(next_keep(Some(5), 10, burn(1.0, 0.2, 1.1)), Some(5), "unclear: no change");
        assert_eq!(next_keep(Some(5), 10, burn(0.4, 0.1, 1.0)), None, "room for twice as many: all are back");
        assert_eq!(next_keep(Some(0), 10, burn(0.0, 0.1, 1.0)), Some(1));
        assert_eq!(next_keep(None, 10, burn(1.0, 0.1, 0.0)), Some(0), "nothing left");
        assert_eq!(next_keep(Some(0), 0, burn(0.0, 0.0, 1.0)), None);
    }

    /// Workers burning equally: the pause settles with burn under the ceiling, and ends once the ceiling rises.
    #[test]
    fn the_pause_settles_and_ends() {
        let mut keep = None;
        let rate = |keep: Option<usize>| 0.1 * keep.unwrap_or(40) as f64;
        for _ in 0..10 {
            keep = next_keep(keep, 40, burn(rate(keep), 0.1, 1.5));
        }
        assert!(rate(keep) <= 1.6 && rate(keep) >= 1.0, "{keep:?}");
        for _ in 0..10 {
            keep = next_keep(keep, 40, burn(rate(keep), 0.1, 9.0));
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
        let tags: Vec<&str> = ranked["codex"].iter().map(|(tag, _)| tag.as_str()).collect();
        assert_eq!(tags, ["pinned", "high", "low", "unset"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
