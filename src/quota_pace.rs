//! Quota pace: usage samples per account in SQLite, and whether each provider burns its quota fast enough to use it by each reset without running dry before.
// 🧑 "I think we are using quota only half speed or so to run out? Are you keeping track? How do you keep track, is it scientific? We need to delicately balance this to run out in time too"

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use crate::quota_core::{Bucket, Kind, Status, WinState};

/// The conservative target leaves this much of each account's quota (in %) for the last hours before its reset, where burning faster is always possible.
// 🧑 "We can always burn quota faster near the end if needed, so being a bit conservative is nice"
pub const MARGIN_PCT: f64 = 5.0;
/// A reading older than this, with no auth error, means the account had no traffic since: idle.
const IDLE_AFTER_S: i64 = 900;
const WEEK_S: i64 = 7 * 24 * 3600;
/// Hours of samples the burn rate is fitted over, by default.
pub const WINDOW_H: f64 = 6.0;
/// The shortest stretch of samples a rate is fitted from.
const MIN_SPAN_H: f64 = 0.5;
/// Reset times within this many seconds belong to one quota period (providers move them slightly).
const SAME_RESET_S: i64 = 900;

fn open(state_dir: &Path) -> Result<Connection, String> {
    let db = Connection::open(state_dir.join("quota-usage.sqlite3"))
        .map_err(|e| format!("amh: quota usage store: {e}"))?;
    db.busy_timeout(std::time::Duration::from_secs(10))
        .map_err(|e| format!("amh: quota usage store: {e}"))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS samples (
             principal TEXT NOT NULL, pool TEXT NOT NULL, account TEXT NOT NULL, t INTEGER NOT NULL,
             status TEXT NOT NULL, h5 REAL, h5_reset INTEGER, d7 REAL, d7_reset INTEGER,
             PRIMARY KEY (principal, t));
         CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )
    .map_err(|e| format!("amh: quota usage store: {e}"))?;
    Ok(db)
}

fn window(b: &Bucket, kind: Kind) -> (Option<f64>, Option<i64>) {
    b.windows
        .iter()
        .find(|w| w.kind == kind && w.state == WinState::Active)
        .map_or((None, None), |w| (Some(w.used_pct), w.resets_at))
}

fn insert(db: &Connection, b: &Bucket) -> Result<(), String> {
    let Some(t) = b.observed_at else {
        return Ok(());
    };
    let (h5, h5_reset) = window(b, Kind::H5);
    let (d7, d7_reset) = window(b, Kind::D7);
    if h5.is_none() && d7.is_none() && b.status != Status::Exhausted {
        return Ok(());
    }
    let account = b.creds.first().map_or("?", |c| c.trim_end_matches(".json"));
    db.execute(
        "INSERT OR IGNORE INTO samples VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            b.principal,
            b.pool,
            account,
            t,
            b.status.name(),
            h5,
            h5_reset,
            d7,
            d7_reset
        ],
    )
    .map_err(|e| format!("amh: quota usage store: {e}"))?;
    Ok(())
}

/// Keep one sample per account and proxy reading; the first call also takes in the samples `quota-events.jsonl` already holds.
pub fn record(state_dir: &Path, buckets: &[Bucket]) -> Result<(), String> {
    let mut db = open(state_dir)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("amh: {e}"))?;
    let backfilled: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'backfilled')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("amh: {e}"))?;
    if !backfilled {
        let text =
            std::fs::read_to_string(state_dir.join("quota-events.jsonl")).unwrap_or_default();
        for line in text.lines().filter(|l| l.contains("\"sample\"")) {
            if let Some(b) = serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|v| Bucket::from_json(&v["sample"]))
            {
                // A bad old row is skipped, never retried.
                let _ = insert(&tx, &b);
            }
        }
        tx.execute("INSERT OR IGNORE INTO meta VALUES ('backfilled', '1')", [])
            .map_err(|e| format!("amh: {e}"))?;
    }
    for b in buckets {
        insert(&tx, b)?;
    }
    tx.commit().map_err(|e| format!("amh: {e}"))
}

/// The account's 7-day readings since `since`: (time, used %), oldest first.
pub fn readings(state_dir: &Path, principal: &str, since: i64) -> Vec<(i64, f64)> {
    let read = || -> Result<Vec<(i64, f64)>, rusqlite::Error> {
        let db = Connection::open(state_dir.join("quota-usage.sqlite3"))?;
        db.busy_timeout(std::time::Duration::from_secs(10))?;
        let mut query = db.prepare("SELECT t, d7 FROM samples WHERE principal = ?1 AND t >= ?2 AND d7 IS NOT NULL ORDER BY t")?;
        query.query_map(params![principal, since], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    };
    read().unwrap_or_default()
}

struct Sample {
    t: i64,
    used: f64,
    reset: Option<i64>,
}

/// Least-squares slope in %/h of `used` over time, with its uncertainty: the larger of the fit's standard error and the integer rounding of the readings (±0.5 % at each end, so ±1 % over the span).
pub fn fit(points: &[(f64, f64)]) -> Option<(f64, f64, f64)> {
    let n = points.len() as f64;
    let span = points.iter().map(|p| p.0).fold(f64::MIN, f64::max)
        - points.iter().map(|p| p.0).fold(f64::MAX, f64::min);
    if points.len() < 2 || span < MIN_SPAN_H {
        return None;
    }
    let mx = points.iter().map(|p| p.0).sum::<f64>() / n;
    let my = points.iter().map(|p| p.1).sum::<f64>() / n;
    let sxx: f64 = points.iter().map(|p| (p.0 - mx).powi(2)).sum();
    let sxy: f64 = points.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    let slope = sxy / sxx;
    let se = if points.len() > 2 {
        let rss: f64 = points
            .iter()
            .map(|p| (p.1 - my - slope * (p.0 - mx)).powi(2))
            .sum();
        (rss / (n - 2.0) / sxx).sqrt()
    } else {
        0.0
    };
    Some((slope, se.max(1.0 / span), span))
}

/// One account's pace on one window: fitted burn, the burn that uses the rest exactly by the reset, and when it would run dry.
fn account_pace(
    samples: &[Sample],
    used: f64,
    reset: Option<i64>,
    exhausted: bool,
    now: i64,
) -> Value {
    let hours_left = reset.map(|r| ((r - now) as f64 / 3600.0).max(0.0));
    // A reset credit empties the window without moving its end (Dec 23 2026): start after the last fall, else the burn comes out negative.
    let refilled = samples.windows(2).rposition(|pair| pair[1].used < pair[0].used - 1.0).map_or(0, |at| at + 1);
    // Only this quota period: samples whose reset matches the current one, so a reset's drop to 0 is never fitted.
    let points: Vec<(f64, f64)> = samples[refilled..]
        .iter()
        .filter(|s| match (s.reset, reset) {
            (Some(a), Some(b)) => (a - b).abs() <= SAME_RESET_S,
            (None, Some(_)) => false,
            _ => true,
        })
        .map(|s| ((s.t - now) as f64 / 3600.0, s.used))
        .collect();
    let rate = fit(&points);
    let needed = match hours_left {
        _ if exhausted => Some(0.0),
        Some(h) if h > 0.0 => Some((100.0 - used).max(0.0) / h),
        _ => None,
    };
    let dry_in_h = match rate {
        Some((r, _, _)) if r > 0.0 && !exhausted => Some((100.0 - used).max(0.0) / r),
        _ => None,
    };
    json!({
        "used_pct": used, "resets_in_h": hours_left, "resets_at": reset, "exhausted": exhausted,
        "target_conservative_pct_per_h": match hours_left {
            _ if exhausted => Some(0.0),
            Some(h) if h > 0.0 => Some((100.0 - used - MARGIN_PCT).max(0.0) / h),
            _ => None,
        },
        "rate_pct_per_h": rate.map(|r| r.0), "rate_uncertainty": rate.map(|r| r.1), "fit_span_h": rate.map(|r| r.2),
        "n_samples": points.len(),
        "needed_pct_per_h": needed,
        "factor": match (rate, needed) { (Some(r), Some(n)) if n > 0.0 => Some(r.0 / n), _ => None },
        "runs_dry_before_reset": match (dry_in_h, hours_left) { (Some(d), Some(h)) => d < h, _ => false },
        "dry_in_h": dry_in_h,
    })
}

/// under, on, or over pace: whether the rate's uncertainty interval lies below, around, or above the needed rate.
#[cfg(test)]
fn verdict(rate: f64, unc: f64, needed: f64) -> &'static str {
    if needed <= 0.0 {
        return "nothing left to use";
    }
    if rate + unc < needed {
        "under"
    } else if rate - unc > needed {
        "over"
    } else {
        "on"
    }
}

/// The pace report: per provider and per account, from samples of the last `window_h` hours.
pub fn report(
    state_dir: &Path,
    buckets: &[Bucket],
    now: i64,
    window_h: f64,
) -> Result<Value, String> {
    // Takes in the samples quota-events.jsonl holds when the observer has not yet.
    record(state_dir, &[])?;
    let db = open(state_dir)?;
    let since = now - (window_h * 3600.0) as i64;
    let mut providers: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for b in buckets {
        let account = b
            .creds
            .first()
            .map_or("?", |c| c.trim_end_matches(".json"))
            .to_owned();
        let exhausted = b.status == Status::Exhausted;
        let mut per_window = serde_json::Map::new();
        for (kind, name, used_col, reset_col) in [
            (Kind::D7, "7d", "d7", "d7_reset"),
            (Kind::H5, "5h", "h5", "h5_reset"),
        ] {
            let (used, reset) = window(b, kind);
            let Some(mut used) = used.or(if exhausted { Some(100.0) } else { None }) else {
                continue;
            };
            let mut reset = reset;
            // A stale reading whose window has reset since: a 7d window starts again at 0 % with its next reset a week on; a 5h window's next start is unknown.
            if let Some(at) = reset.filter(|at| *at <= now) {
                if kind == Kind::H5 {
                    continue;
                }
                used = 0.0;
                reset = Some(at + ((now - at) / WEEK_S + 1) * WEEK_S);
            }
            let mut query = db
                .prepare(&format!("SELECT t, {used_col}, {reset_col} FROM samples WHERE principal = ?1 AND t >= ?2 AND {used_col} IS NOT NULL ORDER BY t"))
                .map_err(|e| format!("amh: {e}"))?;
            let samples: Vec<Sample> = query
                .query_map(params![b.principal, since], |r| {
                    Ok(Sample {
                        t: r.get(0)?,
                        used: r.get(1)?,
                        reset: r.get(2)?,
                    })
                })
                .map_err(|e| format!("amh: {e}"))?
                .collect::<Result<_, _>>()
                .map_err(|e| format!("amh: {e}"))?;
            // No reading for a while, and no auth error: the account is idle, not unknown (readings come only with traffic). Its last reading carries forward to now, so the fit sees the flat stretch (burn near 0 since then).
            let last_read = db
                .query_row(
                    &format!("SELECT t, {used_col}, {reset_col} FROM samples WHERE principal = ?1 AND {used_col} IS NOT NULL ORDER BY t DESC LIMIT 1"),
                    params![b.principal],
                    |r| Ok(Sample { t: r.get(0)?, used: r.get(1)?, reset: r.get(2)? }),
                )
                .ok();
            let idle_h = match &last_read {
                Some(last)
                    if now - last.t > IDLE_AFTER_S && b.auth_error.is_none() && !exhausted =>
                {
                    Some((now - last.t) as f64 / 3600.0)
                }
                _ => None,
            };
            let mut pace = account_pace(&samples, used, reset, exhausted && used >= 99.5, now);
            if let Some(idle) = idle_h {
                // Burning nothing now. The ± is one integer step of the next reading over the idle stretch: small after a long idle, large right after the last reading.
                pace["rate_pct_per_h"] = json!(0.0);
                pace["rate_uncertainty"] = json!(1.0 / idle.max(0.25));
                pace["fit_span_h"] = json!(idle);
                pace["factor"] = json!(0.0);
                pace["dry_in_h"] = Value::Null;
                pace["runs_dry_before_reset"] = json!(false);
            }
            pace["assumed_idle_for_h"] = json!(idle_h);
            per_window.insert(name.to_owned(), pace);
        }
        if per_window.is_empty() {
            continue;
        }
        // The binding budget is the longest window the account reports: 7d when present, else 5h.
        let binding = if per_window.contains_key("7d") {
            "7d"
        } else {
            "5h"
        };
        providers.entry(b.pool.clone()).or_default().push(json!({
            "account": account, "provider": b.pool, "status": b.status.name(), "binding": binding, "windows": per_window,
        }));
    }
    let mut out = serde_json::Map::new();
    for (pool, accounts) in providers {
        let mut rate = 0.0;
        let mut unc2 = 0.0;
        let mut unknown = 0;
        let mut absorbing = 0;
        let mut exhausted = Vec::new();
        let mut dry = Vec::new();
        let mut periods = Vec::new();
        let mut five_hour_only = Vec::new();
        let mut blocked = Vec::new();
        for a in &accounts {
            // An account with only a 5h window renews every 5 h: it does not fit the band of 7d periods and is listed apart.
            if a["binding"] == "5h" {
                five_hour_only.push(a["account"].clone());
                continue;
            }
            let w = &a["windows"]["7d"];
            // A reset already past (stale reading) is unknown until the next read; it adds nothing to the band.
            if let Some(reset_h) = w["resets_in_h"].as_f64().filter(|h| *h > 0.0) {
                let left = if w["exhausted"] == true {
                    0.0
                } else {
                    100.0 - w["used_pct"].as_f64().unwrap_or(100.0)
                };
                periods.push((left.max(0.0), reset_h));
            }
            if w["exhausted"] == true {
                exhausted.push(json!({"account": a["account"], "resets_in_h": w["resets_in_h"]}));
                continue;
            }
            // Exhausted on its 5h window: its 7d quota stays in the band, but it takes no load until the 5h reset.
            if a["status"] == "exhausted" {
                blocked.push(json!({"account": a["account"], "until_in_h": a["windows"]["5h"]["resets_in_h"]}));
            } else {
                absorbing += 1;
            }
            match w["rate_pct_per_h"].as_f64() {
                Some(r) => {
                    rate += r;
                    unc2 += w["rate_uncertainty"].as_f64().unwrap_or(0.0).powi(2);
                }
                None => unknown += 1,
            }
            if w["runs_dry_before_reset"] == true {
                dry.push(json!({"account": a["account"], "dry_in_h": w["dry_in_h"], "resets_in_h": w["resets_in_h"]}));
            }
        }
        let unc = unc2.sqrt();
        let (needed, ceiling) = band(&periods);
        let ceiling = ceiling.filter(|c| c.is_finite());
        let known = unknown < absorbing;
        let factor = (needed > 0.0 && known).then(|| rate / needed);
        let pool_verdict = if !known {
            "unknown"
        } else if rate + unc < needed {
            "under"
        } else if ceiling.is_some_and(|c| rate - unc > c) {
            "over"
        } else {
            "on"
        };
        let aim = rate
            .max(needed)
            .min(ceiling.unwrap_or(f64::INFINITY).max(needed));
        out.insert(
            pool,
            json!({
                "rate_pct_per_h": rate, "rate_uncertainty": unc, "needed_pct_per_h": needed,
                "ceiling_pct_per_h": ceiling,
                "target_conservative_pct_per_h": band(&periods.iter().map(|(left, t)| ((left - MARGIN_PCT).max(0.0), *t)).collect::<Vec<_>>()).0,
                "headroom": {
                    "left_now_pct": periods.iter().map(|p| p.0).sum::<f64>(),
                    "refills": periods.iter().filter(|p| p.1 > 0.0).map(|p| json!({"in_h": p.1, "left_before_pct": p.0})).collect::<Vec<_>>(),
                },
                "factor": factor,
                "factor_low": factor.map(|_| (rate - unc).max(0.0) / needed),
                "factor_high": factor.map(|_| (rate + unc) / needed),
                "verdict": pool_verdict,
                "scale_concurrency_by": (known && rate > 0.0).then(|| aim / rate),
                "scale_reason": if !known { "no burn measured yet" } else if rate <= 0.0 && needed > 0.0 { "no burn now: increase" } else if aim > rate { "below the floor" } else if aim < rate { "above the ceiling" } else { "inside the band" },
                "partial": unknown > 0,
                "accounts_absorbing": absorbing, "accounts_without_rate": unknown,
                "blocked_on_5h": blocked, "five_hour_only": five_hour_only,
                "exhausted": exhausted, "runs_dry_before_reset": dry,
                "accounts": accounts,
            }),
        );
    }
    Ok(json!({"generated_at": now, "window_h": window_h, "providers": out}))
}

/// The band a provider's total burn should stay in, in % of one account per hour, from each account's quota left and its reset (hours from now; exhausted accounts have 0 left).
/// Floor: by each reset, at least the quota expiring at or before it must be used, or it is lost: max over resets of expiring / hours.
/// Ceiling: by each reset, at most the quota available before it (all left now plus the full refills of accounts that reset earlier) can be used, or the provider runs dry and waits: min over resets of available / hours.
/// Load can move between accounts, so the provider is treated as one pool of equal-sized accounts.
pub fn band(periods: &[(f64, f64)]) -> (f64, Option<f64>) {
    // A reset under an hour away would demand an absurd burn to use what is left; that remainder is lost either way.
    let mut resets: Vec<f64> = periods.iter().map(|p| p.1).filter(|t| *t >= 1.0).collect();
    resets.sort_by(f64::total_cmp);
    let left: f64 = periods.iter().filter(|p| p.1 >= 1.0).map(|p| p.0).sum();
    let mut floor: f64 = 0.0;
    let mut ceiling: Option<f64> = None;
    for t in resets {
        let expiring: f64 = periods
            .iter()
            .filter(|p| p.1 >= 1.0 && p.1 <= t)
            .map(|p| p.0)
            .sum();
        let refilled = 100.0 * periods.iter().filter(|p| p.1 < t).count() as f64;
        floor = floor.max(expiring / t);
        let here = (left + refilled) / t;
        ceiling = Some(ceiling.map_or(here, |c: f64| c.min(here)));
    }
    (floor, ceiling)
}

fn h(x: &Value) -> String {
    match x.as_f64() {
        Some(v) if v >= 48.0 => format!("{:.1}d", v / 24.0),
        Some(v) => format!("{v:.1}h"),
        None => "?".to_owned(),
    }
}

fn f(x: &Value) -> String {
    x.as_f64().map_or("?".to_owned(), |v| format!("{v:.2}"))
}

/// One line per provider, for `amh quota status`.
pub fn summary_lines(report: &Value) -> String {
    let mut out = String::new();
    for (pool, p) in report["providers"].as_object().into_iter().flatten() {
        out.push_str(&format!(
            "pace {pool}: {} pace, burning {} %/h; use at least {} %/h (else quota expires unused) and at most {} (else it runs dry before a refill) (x{}, {}–{}) over {} live account(s){}{}\n",
            p["verdict"].as_str().unwrap_or("?"),
            f(&p["rate_pct_per_h"]),
            f(&p["needed_pct_per_h"]),
            f(&p["ceiling_pct_per_h"]),
            f(&p["factor"]),
            f(&p["factor_low"]),
            f(&p["factor_high"]),
            p["accounts_absorbing"],
            match p["exhausted"].as_array().map_or(0, Vec::len) {
                0 => String::new(),
                n => format!(", {n} exhausted"),
            },
            match p["runs_dry_before_reset"].as_array().map_or(0, Vec::len) {
                0 => String::new(),
                n => format!(", {n} would run dry before reset"),
            },
        ));
    }
    out
}

/// The full text report of `amh quota pace`.
pub fn text(report: &Value) -> String {
    let mut out = format!("fitted over the last {} h of samples\n", report["window_h"]);
    out += &summary_lines(report);
    for (pool, p) in report["providers"].as_object().into_iter().flatten() {
        for a in p["accounts"].as_array().into_iter().flatten() {
            for (name, w) in a["windows"].as_object().into_iter().flatten() {
                let mark = if a["binding"] == name.as_str() {
                    "*"
                } else {
                    " "
                };
                out.push_str(&format!(
                    "  {pool} {}{mark} {name}: {:.0}% used, reset in {}; ",
                    a["account"].as_str().unwrap_or("?"),
                    w["used_pct"].as_f64().unwrap_or(0.0),
                    h(&w["resets_in_h"]),
                ));
                if w["exhausted"] == true {
                    out.push_str("exhausted, absorbs nothing until the reset\n");
                    continue;
                }
                out.push_str(&format!(
                    "burn {} ± {} %/h ({} samples over {}), need {} %/h, x{}",
                    f(&w["rate_pct_per_h"]),
                    f(&w["rate_uncertainty"]),
                    w["n_samples"],
                    h(&w["fit_span_h"]),
                    f(&w["needed_pct_per_h"]),
                    f(&w["factor"]),
                ));
                if w["runs_dry_before_reset"] == true {
                    out.push_str(&format!(", runs dry in {}", h(&w["dry_in_h"])));
                }
                out.push('\n');
            }
        }
    }
    out + "(* the window the verdict uses; x = burn / floor; the --json scale_concurrency_by brings the burn into [floor, ceiling])\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_recovers_a_slope_and_bounds_it_by_integer_rounding() {
        // 2 %/h over 5 h, read as integers.
        let points: Vec<(f64, f64)> = (0..=60)
            .map(|i| {
                (
                    i as f64 / 12.0 - 5.0,
                    (10.0 + 2.0 * i as f64 / 12.0).round(),
                )
            })
            .collect();
        let (slope, unc, span) = fit(&points).expect("fit");
        assert!((slope - 2.0).abs() < 0.1, "{slope}");
        assert!((unc - 0.2).abs() < 1e-9 && (span - 5.0).abs() < 1e-9);
        assert!(fit(&[(0.0, 1.0), (0.1, 2.0)]).is_none());
    }

    #[test]
    fn pace_ignores_samples_from_before_a_reset_and_flags_running_dry() {
        let now = 1_000_000;
        let reset = now + 10 * 3600;
        let mut samples = vec![Sample {
            t: now - 5 * 3600,
            used: 90.0,
            reset: Some(now - 4 * 3600),
        }];
        samples.extend((0..=36).map(|i| Sample {
            t: now - 3 * 3600 + i * 300,
            used: (60.0 + 10.0 * i as f64 / 12.0).round(),
            reset: Some(reset),
        }));
        let p = account_pace(&samples, 90.0, Some(reset), false, now);
        assert!((p["rate_pct_per_h"].as_f64().unwrap() - 10.0).abs() < 0.5);
        assert!((p["needed_pct_per_h"].as_f64().unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(p["runs_dry_before_reset"], true);
        assert_eq!(verdict(10.0, 0.3, 1.0), "over");
        assert_eq!(verdict(0.5, 0.3, 1.0), "under");
        assert_eq!(verdict(0.9, 0.3, 1.0), "on");
        let mut refilled = vec![Sample { t: now - 3 * 3600 - 300, used: 99.0, reset: Some(reset) }];
        refilled.append(&mut samples);
        let p = account_pace(&refilled, 90.0, Some(reset), false, now);
        assert!((p["rate_pct_per_h"].as_f64().unwrap() - 10.0).abs() < 0.5, "a reset credit left the window's end where it was");
        let mut samples = refilled;
        samples.remove(0);
        let gone = account_pace(&samples, 100.0, Some(reset), true, now);
        assert_eq!(gone["needed_pct_per_h"], 0.0);
    }
}

#[cfg(test)]
mod band_tests {
    #[test]
    fn staggered_resets_set_a_floor_and_a_ceiling() {
        // One live account with 81 % left resetting in 154 h; one exhausted account refilling in 41.5 h.
        let (floor, ceiling) = super::band(&[(81.0, 154.0), (0.0, 41.5)]);
        assert!((floor - 81.0 / 154.0).abs() < 1e-9);
        // Before the refill at 41.5 h only 81 % is there (at most 81/41.5 %/h).
        // After it, 181 % over 154 h is the tighter limit.
        assert!((ceiling.unwrap() - 181.0 / 154.0).abs() < 1e-9);
        // An account about to reset with much left raises the floor.
        let (floor, _) = super::band(&[(50.0, 10.0), (90.0, 100.0)]);
        assert!((floor - 5.0).abs() < 1e-9);
    }
}

#[cfg(test)]
mod idle_tests {
    use crate::quota_core::{Bucket, Kind, Status, WinState, Window};

    fn bucket(used: f64, read_at: i64, reset: i64, status: Status) -> Bucket {
        Bucket {
            principal: "claude:x".into(),
            pool: "claude".into(),
            creds: vec!["claude-x.json".into()],
            windows: vec![Window {
                kind: Kind::D7,
                state: WinState::Active,
                used_pct: used,
                resets_at: Some(reset),
            }],
            observed_at: Some(read_at),
            status,
            since: read_at,
            streak: 0,
            next_reset: Some(reset),
            auth_error: None,
        }
    }

    #[test]
    fn an_account_without_new_readings_is_idle_and_under_pace_not_unknown() -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!("amh-pace-idle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let now = 2_000_000_000;
        let reset = now + 100 * 3600;
        // Burned 20 % over the 4 h before its last reading, 3 h ago; nothing read since.
        let readings: Vec<_> = (0..=16)
            .map(|i| {
                bucket(
                    20.0 + 20.0 * i as f64 / 16.0,
                    now - 7 * 3600 + i * 900,
                    reset,
                    Status::Available,
                )
            })
            .collect();
        super::record(&dir, &readings)?;
        let stale = bucket(40.0, now - 3 * 3600, reset, Status::Unknown);
        let report = super::report(&dir, &[stale], now, super::WINDOW_H)?;
        let p = &report["providers"]["claude"];
        let w = &p["accounts"][0]["windows"]["7d"];
        assert_eq!(w["rate_pct_per_h"], 0.0);
        assert!((w["assumed_idle_for_h"].as_f64().unwrap() - 3.0).abs() < 1e-9);
        assert_eq!(p["verdict"], "under");
        assert!(
            p["scale_concurrency_by"].is_null() && p["scale_reason"] == "no burn now: increase"
        );
        std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())
    }
}
