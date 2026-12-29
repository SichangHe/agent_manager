//! Burn from the proxy's token log. An account reports its use in whole percents only, a tick every hour or two when burn is low; the tokens between ticks say at once how fast it burns.
// A burn fitted over hours of ticks includes busy hours and may be far above the present one: a pause decided on it holds workers back while
// unused quota is lost at the refill.

use crate::shared::{SortShared as _};
use std::path::Path;
use std::rc::Rc;

use rusqlite::{Connection, OpenFlags, params};

use crate::quota_core::Bucket;

/// Percent per token is learned from the ticks of this long.
const LEARN_S: i64 = 48 * 3600;
/// The log is taken as whole only after its last silence longer than this (the collector may have been down).
const GAP_S: i64 = 3600;
/// Least rise, in percent, to learn from.
const LEARN_PCT: f64 = 3.0;
/// Without a sign of life of the collector for this long the log says nothing: all may be idle, or the collector is dead.
const SILENT_S: i64 = 1200;
/// `Log::read` adds only the new requests to the log it is given, until that was read whole this long ago (row numbers can change, e.g. by a `VACUUM`).
const REREAD_S: i64 = 3600;
/// The rate is never surer than this share of itself: token kinds do not weigh exactly as the provider counts them.
const REL_UNCERTAINTY: f64 = 0.15;

struct Row {
    t: i64,
    account: Rc<str>,
    units: f64,
}

/// The log of the proxy's requests.
pub struct Log {
    /// The successful ones of the last `LEARN_S`, by time.
    rows: Vec<Row>,
    /// Since when, and until when, the collector lost nothing (its table `up`). A silence in it is an idle account.
    // With nobody calling, a silent log must not count as a dead one: a pause would then let nobody back and lock itself.
    up: Option<(i64, i64)>,
    /// The number of the last request read, and when the log was last read whole.
    last_row: i64,
    whole_at: i64,
}

impl Log {
    /// The log as of `now`; `kept` is the one read before, if any. Reading it whole takes much I/O, mostly for their `raw`.
    pub fn read(usage_db: &Path, now: i64, kept: Option<Self>) -> Result<Self, String> {
        let error = |e: rusqlite::Error| format!("token log {}: {e}", usage_db.display());
        let db = Connection::open_with_flags(usage_db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(error)?;
        db.busy_timeout(std::time::Duration::from_secs(5)).map_err(error)?;
        // One snapshot for all reads, so no request is missed or taken twice.
        let db = rusqlite::Transaction::new_unchecked(&db, rusqlite::TransactionBehavior::Deferred).map_err(error)?;
        let last_row: i64 = db.query_row("SELECT coalesce(max(rowid), 0) FROM req", [], |r| r.get(0)).map_err(error)?;
        let mut log = kept
            .filter(|log| (0..REREAD_S).contains(&(now - log.whole_at)) && log.last_row <= last_row)
            .unwrap_or(Self { rows: Vec::new(), up: None, last_row: 0, whole_at: now });
        // `ts` is text, in UTC or with an offset: the text comparison only narrows (a day of slack), the parsed time decides.
        let rough = chrono::DateTime::from_timestamp(now - LEARN_S - 86400, 0).unwrap_or_default().format("%Y-%m-%dT%H").to_string();
        let mut query = db
            .prepare(
                "SELECT CAST(strftime('%s', ts) AS INTEGER) AS t, account,
                    coalesce(input_uncached, 0) + 0.1 * coalesce(cache_read, 0) + 1.25 * coalesce(cache_write, 0) + 0.75 * coalesce(json_extract(raw, '$.tokens.cache_creation_1h_tokens'), 0) + 5.0 * coalesce(output, 0)
                 FROM req WHERE ts >= ?1 AND failed = 0 AND account IS NOT NULL AND t >= ?2 AND rowid > ?3 ORDER BY t",
            )
            .map_err(error)?;
        log.rows.retain(|row| row.t >= now - LEARN_S);
        let mut accounts: Vec<Rc<str>> = Vec::new();
        for row in &log.rows {
            if !accounts.contains(&row.account) {
                accounts.push(row.account.clone());
            }
        }
        // Also those dated after `now` (another clock): they would never be read later.
        let mut new = query.query(params![rough, now - LEARN_S, log.last_row]).map_err(error)?;
        while let Some(row) = new.next().map_err(error)? {
            let name: String = row.get(1).map_err(error)?;
            let account = accounts.iter().find(|known| ***known == *name).cloned().unwrap_or_else(|| {
                accounts.push(name.into());
                accounts[accounts.len() - 1].clone()
            });
            log.rows.push(Row { t: row.get(0).map_err(error)?, account, units: row.get(2).map_err(error)? });
        }
        // A long request is logged after shorter ones that began later.
        log.rows.shared_sort_by_key(|row| row.t);
        log.last_row = last_row;
        // An older collector does not keep it.
        log.up = db.query_row("SELECT since, until FROM up ORDER BY until DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).ok();
        Ok(log)
    }

    /// Units that `of` used after `from` and up to `to`.
    fn units(&self, of: &[&str], from: i64, to: i64) -> f64 {
        self.rows.iter().filter(|r| r.t > from && r.t <= to && of.contains(&&*r.account)).map(|r| r.units).sum()
    }

    /// When the stretch without a silence began.
    fn whole_since(&self) -> Option<i64> {
        let first = self.rows.first()?.t;
        if let Some((since, _)) = self.up {
            return Some(since.max(first));
        }
        Some(self.rows.windows(2).filter(|w| w[1].t - w[0].t > GAP_S).map(|w| w[1].t).next_back().unwrap_or(first))
    }

    /// The account of the log that `bucket`'s credential belongs to.
    fn account(&self, bucket: &Bucket) -> Option<&str> {
        let name = |r: &&Row| !r.account.is_empty() && bucket.creds.iter().any(|c| c.contains(&*r.account));
        self.rows.iter().find(name).map(|r| &*r.account)
    }

    /// Burn of these buckets (one provider's) over the last `window_s`, with its uncertainty, in % of one account per hour.
    /// `samples` gives a bucket's (time, used %) readings since a time, oldest first. `None` when the log cannot tell.
    pub fn burn(&self, buckets: &[&Bucket], now: i64, window_s: i64, samples: impl Fn(&Bucket, i64) -> Vec<(i64, f64)>) -> Option<(f64, f64)> {
        if self.up.map_or(self.rows.last()?.t, |up| up.1) < now - SILENT_S {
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
        // `+ 0.0`: an empty sum is -0.0.
        let rate = self.units(&accounts, now - window_s, now) * pct / units / (window_s as f64 / 3600.0) + 0.0;
        Some((rate, rate * REL_UNCERTAINTY.max(1.0 / pct)))
    }
}

#[cfg(test)]
mod tests {
    use crate::shared::{GatherExt as _};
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
        let rows = (0..hours * 60).rev().map(|m| Row { t: NOW - m * 60, account: "a@x.org".into(), units: if m < 60 { last } else { 1.0 } });
        Log { rows: rows.gather(), up: None, last_row: 0, whole_at: NOW }
    }

    /// 1 % per 60 units, read every 5 min in whole percents.
    fn ticks(_: &Bucket, since: i64) -> Vec<(i64, f64)> {
        (0..=60).map(|i| NOW - 3600 - (60 - i) * 300).filter(|t| *t >= since).map(|t| (t, 50.0 + ((t - (NOW - 40 * 3600)) / 3600) as f64)).gather()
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
        dead.rows.retain(|r| r.t < NOW - SILENT_S);
        assert!(dead.burn(&[&b], NOW, 3600, ticks).is_none(), "a dead collector is not an idle account");
        let mut gap = log(8, 1.0);
        gap.rows.retain(|r| r.t < NOW - 6000 || r.t > NOW - 2000);
        assert!(gap.burn(&[&b], NOW, 3600, ticks).is_none(), "a hole in the log inside the window");
    }

    #[test]
    fn a_log_read_in_steps_is_the_log_read_at_once() -> Result<(), Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!("amh-token-log-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Connection::open(&path)?;
        db.execute_batch("CREATE TABLE req(request_id TEXT PRIMARY KEY, ts TEXT, account TEXT, failed INT, input_uncached INT, cache_read INT, cache_write INT, output INT, raw TEXT);
            CREATE INDEX req_ts ON req(ts); CREATE TABLE up(since INT, until INT)")?;
        let add = |id: i64, t: i64, account: Option<&str>, failed: bool| {
            let ts = chrono::DateTime::from_timestamp(t, 0).unwrap_or_default().to_rfc3339();
            db.execute("INSERT INTO req VALUES (?1, ?2, ?3, ?4, ?1, 10, 2, 3, '{\"tokens\":{\"cache_creation_1h_tokens\":4}}')", params![id, ts, account, failed])
        };
        let shown = |log: &Log| log.rows.iter().map(|r| (r.t, r.account.to_string(), r.units)).gather::<Vec<_>>();
        for i in 0..200 {
            add(i, NOW - LEARN_S - 300 + i * 60, [Some("a@x.org"), Some("b@x.org"), None][i as usize % 3], i % 7 == 0)?;
        }
        add(3000, NOW + 90, Some("a@x.org"), false)?;
        let mut kept = Log::read(&path, NOW, None)?;
        for step in 1..5 {
            let now = NOW + step * 60;
            // The second began long before those already read.
            add(1000 + step, now - 5, Some("c@x.org"), false)?;
            add(2000 + step, NOW - 7000 * step, Some("a@x.org"), false)?;
            db.execute("INSERT INTO up VALUES (?1, ?2)", [NOW - 9000, now])?;
            kept = Log::read(&path, now, Some(kept))?;
            let whole = Log::read(&path, now, None)?;
            assert_eq!(shown(&kept), shown(&whole));
            assert_eq!((kept.up, kept.whole_at), (whole.up, NOW), "read in steps");
        }
        let later = NOW + REREAD_S;
        assert_eq!(Log::read(&path, later, Some(kept))?.whole_at, later);
        std::fs::remove_file(&path)?;
        Ok(())
    }

    #[test]
    fn silence_while_the_collector_runs_is_no_burn() {
        let b = bucket("claude-1-a@x.org.json");
        let mut idle = log(12, 1.0);
        idle.rows.retain(|r| r.t < NOW - 2 * 3600);
        idle.up = Some((NOW - 12 * 3600, NOW - 60));
        assert_eq!(idle.burn(&[&b], NOW, 3600, ticks).unwrap().0, 0.0);
        idle.rows.push(Row { t: NOW, account: "a@x.org".into(), units: 6.0 });
        let (rate, _) = idle.burn(&[&b], NOW, 3600, ticks).unwrap();
        assert!(rate > 0.0 && rate < 0.2, "work after a long silence is measured at once: {rate}");
        idle.up = Some((NOW - 12 * 3600, NOW - SILENT_S - 1));
        assert!(idle.burn(&[&b], NOW, 3600, ticks).is_none(), "the collector died");
        idle.up = Some((NOW - 1800, NOW));
        assert!(idle.burn(&[&b], NOW, 3600, ticks).is_none(), "it lost requests half an hour ago");
    }

    /// Reads this machine's real log: `cargo test live_burn -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads the live token log"]
    fn live_burn() {
        let settings = crate::settings::load().unwrap();
        let state = crate::settings::state_dir();
        let now = chrono::Utc::now().timestamp();
        let log = Log::read(&crate::quota_apikey::usage_db_path(&settings), now, None).unwrap();
        let snapshot = std::fs::read_to_string(state.join("quota-snapshot.json")).unwrap();
        let snapshot = crate::quota_core::Snapshot::from_json(&serde_json::from_str(&snapshot).unwrap());
        for pool in crate::quota_core::POOLS {
            let mine: Vec<&Bucket> = snapshot.buckets.iter().filter(|b| b.pool == pool).gather();
            for h in [1, 2, 4, 6] {
                println!("{pool} last {h} h: {:?}", log.burn(&mine, now, h * 3600, |b, since| crate::quota_pace::readings(&state, &b.principal, since)));
            }
        }
    }

    #[test]
    fn a_refill_is_no_burn() {
        let b = bucket("claude-1-a@x.org.json");
        let refilled = |b: &Bucket, since: i64| ticks(b, since).into_iter().map(|(t, u)| (t, if t > NOW - 3 * 3600 { u - 80.0 } else { u })).gather::<Vec<_>>();
        let (rate, _) = log(8, 1.0).burn(&[&b], NOW, 3600, refilled).unwrap();
        assert!((rate - 1.0).abs() < 0.1, "{rate}");
    }
}
