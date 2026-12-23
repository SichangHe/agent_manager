//! Burn from the proxy's token log. An account reports its use in whole percents only, a tick every hour or two when burn is low; the tokens between ticks say at once how fast it burns.
// oak_main_manager.md, 2026-12-23: the priority pause held 126 workers on a burn fitted over 4.5 h of ticks, busy hours included, while the tokens showed a third of it; unused quota is lost at the refill.

use std::path::Path;

use rusqlite::{Connection, OpenFlags, params};

use crate::quota_core::Bucket;

/// Percent per token is learned from the ticks of this long.
const LEARN_S: i64 = 48 * 3600;
/// The log is taken as whole only after its last silence longer than this (the collector may have been down).
const GAP_S: i64 = 3600;
/// Least rise, in percent, to learn from.
const LEARN_PCT: f64 = 3.0;
/// With no request logged for this long the log says nothing: all may be idle, or the collector is dead.
const SILENT_S: i64 = 1200;
/// The rate is never surer than this share of itself: token kinds do not weigh exactly as the provider counts them.
const REL_UNCERTAINTY: f64 = 0.15;

struct Row {
    t: i64,
    account: String,
    units: f64,
}

/// The successful requests of the last `LEARN_S`, by time.
pub struct Log(Vec<Row>);

impl Log {
    pub fn read(usage_db: &Path, now: i64) -> Result<Self, String> {
        let error = |e: rusqlite::Error| format!("token log {}: {e}", usage_db.display());
        let db = Connection::open_with_flags(usage_db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(error)?;
        db.busy_timeout(std::time::Duration::from_secs(5)).map_err(error)?;
        // `ts` is text, in UTC or with an offset: the text comparison only narrows (a day of slack), the parsed time decides.
        let rough = chrono::DateTime::from_timestamp(now - LEARN_S - 86400, 0).unwrap_or_default().format("%Y-%m-%dT%H").to_string();
        let mut query = db
            .prepare(
                "SELECT CAST(strftime('%s', ts) AS INTEGER) AS t, account,
                    coalesce(input_uncached, 0) + 0.1 * coalesce(cache_read, 0) + 1.25 * coalesce(cache_write, 0) + 5.0 * coalesce(output, 0)
                 FROM req WHERE ts >= ?1 AND failed = 0 AND account IS NOT NULL AND t BETWEEN ?2 AND ?3 ORDER BY t",
            )
            .map_err(error)?;
        let rows = query
            .query_map(params![rough, now - LEARN_S, now], |r| Ok(Row { t: r.get(0)?, account: r.get(1)?, units: r.get(2)? }))
            .map_err(error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        Ok(Self(rows))
    }

    /// Units that `of` used after `from` and up to `to`.
    fn units(&self, of: &[&str], from: i64, to: i64) -> f64 {
        self.0.iter().filter(|r| r.t > from && r.t <= to && of.contains(&r.account.as_str())).map(|r| r.units).sum()
    }

    /// When the stretch without a silence began.
    fn whole_since(&self) -> Option<i64> {
        let first = self.0.first()?.t;
        Some(self.0.windows(2).filter(|w| w[1].t - w[0].t > GAP_S).map(|w| w[1].t).next_back().unwrap_or(first))
    }

    /// The account of the log that `bucket`'s credential belongs to.
    fn account(&self, bucket: &Bucket) -> Option<&str> {
        let name = |r: &&Row| !r.account.is_empty() && bucket.creds.iter().any(|c| c.contains(&r.account));
        self.0.iter().find(name).map(|r| r.account.as_str())
    }

    /// Burn of these buckets (one provider's) over the last `window_s`, with its uncertainty, in % of one account per hour.
    /// `samples` gives a bucket's (time, used %) readings since a time, oldest first. `None` when the log cannot tell.
    pub fn burn(&self, buckets: &[&Bucket], now: i64, window_s: i64, samples: impl Fn(&Bucket, i64) -> Vec<(i64, f64)>) -> Option<(f64, f64)> {
        if self.0.last()?.t < now - SILENT_S {
            return None;
        }
        let whole = self.whole_since()?;
        if whole > now - window_s {
            return None;
        }
        let mut accounts: Vec<&str> = Vec::new();
        let (mut pct, mut units) = (0.0, 0.0);
        for bucket in buckets {
            let Some(account) = self.account(bucket) else {
                continue;
            };
            // Two credentials with one email are two quotas, and the log does not tell them apart.
            if accounts.contains(&account) {
                return None;
            }
            accounts.push(account);
            // From tick to tick: only there is the true percentage known. A fall is a refill.
            let mut tick: Option<(i64, f64)> = None;
            let mut last: Option<f64> = None;
            for (t, used) in samples(bucket, whole) {
                if last.is_some_and(|l| used < l) {
                    tick = None;
                } else if last.is_some_and(|l| used > l) {
                    if let Some((from, before)) = tick {
                        pct += used - before;
                        units += self.units(&[account], from, t);
                    }
                    tick = Some((t, used));
                }
                last = Some(used);
            }
        }
        if pct < LEARN_PCT || units <= 0.0 {
            return None;
        }
        let rate = self.units(&accounts, now - window_s, now) * pct / units / (window_s as f64 / 3600.0);
        Some((rate, rate * REL_UNCERTAINTY.max(1.0 / pct)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota_core::Status;

    const NOW: i64 = 1_798_000_000;

    fn bucket(cred: &str) -> Bucket {
        Bucket {
            principal: cred.to_owned(),
            pool: "claude".into(),
            creds: vec![cred.to_owned()],
            windows: vec![],
            observed_at: Some(NOW),
            status: Status::Available,
            since: 0,
            streak: 0,
            next_reset: None,
            auth_error: None,
        }
    }

    /// One request a minute for `hours` before `NOW`: 1 unit each, but `last` in the last hour.
    fn log(hours: i64, last: f64) -> Log {
        Log((0..hours * 60).rev().map(|m| Row { t: NOW - m * 60, account: "a@x.org".into(), units: if m < 60 { last } else { 1.0 } }).collect())
    }

    /// 1 % per 60 units, read every 5 min in whole percents.
    fn ticks(_: &Bucket, since: i64) -> Vec<(i64, f64)> {
        (0..=60).map(|i| NOW - 3600 - (60 - i) * 300).filter(|t| *t >= since).map(|t| (t, 50.0 + ((t - (NOW - 40 * 3600)) / 3600) as f64)).collect()
    }

    #[test]
    fn the_rate_follows_the_tokens_between_ticks() {
        let b = bucket("claude-1-a@x.org.json");
        let (rate, unc) = log(8, 1.0).burn(&[&b], NOW, 3600, ticks).unwrap();
        assert!((rate - 1.0).abs() < 0.1 && unc < 0.4, "{rate} {unc}");
        let (rate, _) = log(8, 0.2).burn(&[&b], NOW, 3600, ticks).unwrap();
        assert!((rate - 0.2).abs() < 0.05, "no tick since, yet the fall shows: {rate}");
    }

    #[test]
    fn a_log_that_cannot_tell_gives_no_rate() {
        let b = bucket("claude-1-a@x.org.json");
        assert!(log(2, 1.0).burn(&[&b], NOW, 3600, ticks).is_none(), "too few ticks");
        assert!(log(8, 1.0).burn(&[&b, &bucket("claude-2-a@x.org.json")], NOW, 3600, ticks).is_none(), "one email, two quotas");
        assert!(log(8, 1.0).burn(&[&bucket("claude-3-b@x.org.json")], NOW, 3600, ticks).is_none(), "an account not in the log");
        let mut dead = log(8, 1.0);
        dead.0.retain(|r| r.t < NOW - SILENT_S);
        assert!(dead.burn(&[&b], NOW, 3600, ticks).is_none(), "a dead collector is not an idle account");
        let mut gap = log(8, 1.0);
        gap.0.retain(|r| r.t < NOW - 6000 || r.t > NOW - 2000);
        assert!(gap.burn(&[&b], NOW, 3600, ticks).is_none(), "a hole in the log inside the window");
    }

    /// Reads this machine's real log: `cargo test live_burn -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads the live token log"]
    fn live_burn() {
        let settings = crate::settings::load().unwrap();
        let state = crate::settings::state_dir();
        let now = chrono::Utc::now().timestamp();
        let log = Log::read(&crate::quota_apikey::usage_db_path(&settings), now).unwrap();
        let snapshot = std::fs::read_to_string(state.join("quota-snapshot.json")).unwrap();
        let snapshot = crate::quota_core::Snapshot::from_json(&serde_json::from_str(&snapshot).unwrap());
        for pool in crate::quota_core::POOLS {
            let mine: Vec<&Bucket> = snapshot.buckets.iter().filter(|b| b.pool == pool).collect();
            for h in [1, 2, 4, 6] {
                println!("{pool} last {h} h: {:?}", log.burn(&mine, now, h * 3600, |b, since| crate::quota_pace::readings(&state, &b.principal, since)));
            }
        }
    }

    #[test]
    fn a_refill_is_no_burn() {
        let b = bucket("claude-1-a@x.org.json");
        let refilled = |b: &Bucket, since: i64| ticks(b, since).into_iter().map(|(t, u)| (t, if t > NOW - 3 * 3600 { u - 80.0 } else { u })).collect::<Vec<_>>();
        let (rate, _) = log(8, 1.0).burn(&[&b], NOW, 3600, refilled).unwrap();
        assert!((rate - 1.0).abs() < 0.1, "{rate}");
    }
}
