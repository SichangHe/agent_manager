//! Monthly quota of the Claude API keys in the proxy config: use read from the proxy usage store, reset at the end of the UTC month, and a priority that holds the keys back until late in the month. See `docs/internals/quota-manager.md`.

use crate::shared::{GatherExt as _};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::{Datelike, TimeZone, Utc};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};

use crate::settings;

type Settings = std::collections::BTreeMap<String, String>;

/// Priority that keeps a key below every subscription account; set by the proxy agent.
pub const HELD_PRIORITY: i64 = -1;
/// Burn is measured over this long.
const BURN_H: i64 = 6;

/// USD per million tokens `(model, input, output, cache read)`, from https://platform.claude.com/docs/en/about-claude/pricing. Cache writes cost `CACHE_WRITE_5M`/`CACHE_WRITE_1H` times the input price.
const PRICES: &[(&str, f64, f64, f64)] = &[
    ("claude-fable-5-2", 8.0, 40.0, 0.2),
    ("claude-mythos-5-2", 8.0, 40.0, 0.2),
    ("claude-fable-5-1", 10.0, 50.0, 0.25),
    ("claude-mythos-5-1", 10.0, 50.0, 0.25),
    ("claude-fable-5", 10.0, 50.0, 1.0),
    ("claude-mythos-5", 10.0, 50.0, 1.0),
    ("claude-opus-5-6", 4.0, 20.0, 0.2),
    ("claude-opus-5-5", 4.0, 20.0, 0.2),
    ("claude-opus-5", 5.0, 25.0, 0.5),
    ("claude-opus-4-8", 5.0, 25.0, 0.5),
    ("claude-opus-4-7", 5.0, 25.0, 0.5),
    ("claude-opus-4-6", 5.0, 25.0, 0.5),
    ("claude-sonnet-5-6", 2.0, 10.0, 0.1),
    ("claude-sonnet-5-5", 2.0, 10.0, 0.1),
    ("claude-sonnet-5", 2.0, 10.0, 0.2),
    ("claude-sonnet-4-6", 3.0, 15.0, 0.3),
    ("claude-haiku-5-5", 0.1, 0.5, 0.01),
    ("claude-haiku-4-5", 1.0, 5.0, 0.1),
];
const CACHE_WRITE_5M: f64 = 1.25;
const CACHE_WRITE_1H: f64 = 2.0;
/// Fast mode (`speed: "fast"`) is 2x on every model that has it.
const FAST_FACTOR: f64 = 2.0;
/// `claude-haiku-5-5` prompts above this many tokens use a 5x rate card.
const HAIKU_55_LONG_PROMPT: i64 = 100_000;
const HAIKU_55_LONG_FACTOR: f64 = 5.0;

/// One usage row, as far as the store records it: tokens by kind (`output` includes reasoning), cache writes with the 1h part split out of `cache_write`, and `speed`.
struct Req {
    model: String,
    uncached: i64,
    cache_read: i64,
    cache_write: i64,
    cache_write_1h: i64,
    output: i64,
    fast: bool,
}

/// USD of one request, or `None` if the model is not in `PRICES` (a trailing `-YYYYMMDD` is ignored).
fn cost_usd(r: &Req) -> Option<f64> {
    let model = r.model.rsplit_once('-').map_or(&*r.model, |(head, tail)| {
        if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) {
            head
        } else {
            &r.model
        }
    });
    let &(_, input, output, read) = PRICES.iter().find(|p| p.0 == model)?;
    let long = model == "claude-haiku-5-5"
        && r.uncached + r.cache_read + r.cache_write > HAIKU_55_LONG_PROMPT;
    let factor =
        if long { HAIKU_55_LONG_FACTOR } else { 1.0 } * if r.fast { FAST_FACTOR } else { 1.0 };
    let write_5m = r.cache_write - r.cache_write_1h;
    let usd_micro = r.uncached as f64 * input
        + r.cache_read as f64 * read
        + write_5m as f64 * input * CACHE_WRITE_5M
        + r.cache_write_1h as f64 * input * CACHE_WRITE_1H
        + r.output as f64 * output;
    Some(usd_micro * factor / 1e6)
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyUse {
    pub name: String,
    /// Position in the proxy's `claude-api-key` list, which is how the management API addresses a key.
    pub index: usize,
    pub auth_index: String,
    pub priority: i64,
    /// Used this UTC month, in the unit of `limit`: USD when `usd`, else tokens (`total` of the usage store).
    pub used: f64,
    /// `limit` and `used` are USD (`monthly_usd` is set), not tokens.
    pub usd: bool,
    /// Models seen this month that `PRICES` lacks, with request counts; their spend is missing from `used`.
    pub unpriced: Vec<String>,
    /// Days of this month on which the store recorded nothing, so `used` is a lower bound.
    pub unrecorded_days: i64,
    pub burn_per_h: f64,
    /// The monthly limit, from `quota.apikey.<name>.monthly_usd` (preferred) or `.monthly_tokens`: neither the proxy nor the Anthropic API exposes it.
    pub limit: Option<f64>,
    pub resets_at: i64,
    /// When the key's newest request failed with a client error (e.g. Anthropic's "Your credit balance is too low"), within `FAIL_HOLD_H`: the key is held back so requests do not try it first.
    pub failing_since: Option<i64>,
    /// That request was refused because the key's account has no credit.
    pub no_credit: bool,
    /// When the key's newest request was refused because the key's account has no credit, however long ago; a request that works clears it.
    pub no_credit_since: Option<i64>,
    /// When the usage store was last read for this key; 0: never.
    pub read_at: i64,
    /// The models the proxy does not use this key for.
    pub excluded: Vec<String>,
}

/// How long a key whose newest request failed with a client error stays held before amh lets the proxy try it first again.
/// While it is tried first, each Claude request fails on it and falls back to a subscription, which makes it slower.
pub const FAIL_HOLD_H: i64 = 6;

/// What amh excludes from a key without credit. A low priority is not enough: once every subscription is out, the proxy tries the key anyway, and the agent gets its "credit balance is too low", which ends its turn.
const EVERY_MODEL: &str = "claude-*";

/// One Claude API key as the proxy lists it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listed {
    pub auth_index: String,
    pub priority: i64,
    pub excluded: Vec<String>,
}

/// The first instant of the next UTC month.
pub fn month_end(now: i64) -> i64 {
    let at = Utc.timestamp_opt(now, 0).single().unwrap_or_default();
    let (year, month) = if at.month() == 12 {
        (at.year() + 1, 1)
    } else {
        (at.year(), at.month() + 1)
    };
    Utc.with_ymd_and_hms(year, month, 1, 0, 0, 0)
        .single()
        .map_or(now, |end| end.timestamp())
}

fn month_start(now: i64) -> i64 {
    let at = Utc.timestamp_opt(now, 0).single().unwrap_or_default();
    Utc.with_ymd_and_hms(at.year(), at.month(), 1, 0, 0, 0)
        .single()
        .map_or(now, |start| start.timestamp())
}

impl KeyUse {
    pub fn left(&self) -> Option<f64> {
        self.limit.map(|l| (l - self.used).max(0.0))
    }

    fn hours_left(&self, now: i64) -> f64 {
        (self.resets_at - now) as f64 / 3600.0
    }

    /// Units (USD or tokens) per hour that use the key up exactly at the month end.
    pub fn need_per_h(&self, now: i64) -> Option<f64> {
        self.left().map(|left| left / self.hours_left(now).max(1.0))
    }

    /// The name a key is ranked under among the Claude subscriptions.
    pub fn rank_name(&self) -> String {
        format!("apikey:{}", self.name)
    }

    /// Whether the key may take traffic: its last request was not refused and quota is left.
    pub fn usable(&self) -> bool {
        self.failing_since.is_none() && self.left().is_none_or(|left| left > 0.0)
    }

    pub fn to_json(&self) -> Value {
        json!({"name": self.name, "index": self.index, "auth_index": self.auth_index, "priority": self.priority,
            "used": self.used, "usd": self.usd, "unpriced": self.unpriced, "unrecorded_days": self.unrecorded_days, "burn_per_h": self.burn_per_h, "limit": self.limit, "resets_at": self.resets_at, "failing_since": self.failing_since, "no_credit": self.no_credit, "no_credit_since": self.no_credit_since, "read_at": self.read_at, "excluded": self.excluded})
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            name: v["name"].as_str()?.to_owned(),
            index: v["index"].as_u64()? as usize,
            auth_index: v["auth_index"].as_str().unwrap_or_default().to_owned(),
            priority: v["priority"].as_i64()?,
            used: v["used"].as_f64()?,
            usd: v["usd"].as_bool().unwrap_or_default(),
            unpriced: v["unpriced"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|m| m.as_str().map(str::to_owned))
                        .gather()
                })
                .unwrap_or_default(),
            unrecorded_days: v["unrecorded_days"].as_i64().unwrap_or_default(),
            burn_per_h: v["burn_per_h"].as_f64().unwrap_or_default(),
            limit: v["limit"].as_f64(),
            resets_at: v["resets_at"].as_i64()?,
            failing_since: v["failing_since"].as_i64(),
            no_credit: v["no_credit"].as_bool().unwrap_or_default(),
            no_credit_since: v["no_credit_since"].as_i64(),
            read_at: v["read_at"].as_i64().unwrap_or_default(),
            excluded: v["excluded"].as_array().into_iter().flatten().filter_map(|m| m.as_str().map(str::to_owned)).gather(),
        })
    }
}

/// The store the charts read too, unless `quota.usage_db` names another.
pub fn usage_db_path(settings: &Settings) -> PathBuf {
    match settings::get(settings, "quota.usage_db") {
        "" => crate::agent_history::usage_db(settings),
        path => PathBuf::from(path),
    }
}

/// Whole UTC days of `[since, now]` with no request at all: the collector was off, so spend is counted too low.
fn days_unrecorded(db: &Connection, since: i64, now: i64) -> Result<i64, String> {
    let fail = |e| format!("proxy usage store: {e}");
    let recorded: i64 = db
        .query_row(
            "SELECT COUNT(DISTINCT CAST(strftime('%s', ts) AS INTEGER) / 86400) FROM req
             WHERE ts >= date(?1, 'unixepoch', '-1 day') AND CAST(strftime('%s', ts) AS INTEGER) >= ?1 AND CAST(strftime('%s', ts) AS INTEGER) < ?2",
            params![since, now - now.rem_euclid(86400)],
            |row| row.get(0),
        )
        .map_err(fail)?;
    Ok((now.div_euclid(86400) - since.div_euclid(86400) - recorded).max(0))
}

/// What `auth_index` used in `[since, now]`: USD if `usd` (requests of models missing from `PRICES` count as 0 and are listed in the second value), else tokens. The store holds RFC 3339 `ts` with a local offset, so the index on `ts` narrows by day and `strftime` decides.
fn usage_since(
    db: &Connection,
    auth_index: &str,
    since: i64,
    usd: bool,
) -> Result<(f64, Vec<String>), String> {
    let mut stmt = db
        .prepare(
            "SELECT model, input_uncached, cache_read, cache_write, output, total,
                    COALESCE(json_extract(raw, '$.tokens.cache_creation_1h_tokens'), 0),
                    json_extract(raw, '$.speed') = 'fast'
             FROM req
             WHERE ts >= date(?1, 'unixepoch', '-1 day') AND CAST(strftime('%s', ts) AS INTEGER) >= ?1
               AND json_extract(raw, '$.auth_index') = ?2",
        )
        .map_err(|e| format!("proxy usage store: {e}"))?;
    let rows = stmt
        .query_map(params![since, auth_index], |row| {
            let get = |i| row.get::<_, Option<i64>>(i).map(Option::unwrap_or_default);
            Ok((
                Req {
                    model: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    uncached: get(1)?,
                    cache_read: get(2)?,
                    cache_write: get(3)?,
                    output: get(4)?,
                    cache_write_1h: get(6)?,
                    fast: get(7)? != 0,
                },
                get(5)?,
            ))
        })
        .map_err(|e| format!("proxy usage store: {e}"))?;
    let (mut sum, mut missing) = (0.0, std::collections::BTreeMap::<String, u64>::new());
    for row in rows {
        let (req, total) = row.map_err(|e| format!("proxy usage store: {e}"))?;
        if !usd {
            sum += total as f64;
        } else if let Some(c) = cost_usd(&req) {
            sum += c;
        } else if total > 0 {
            *missing.entry(req.model).or_default() += 1;
        }
    }
    Ok((
        sum,
        missing
            .into_iter()
            .map(|(m, n)| format!("{m} ({n} requests)"))
            .gather(),
    ))
}

/// `auth_index`'s newest request since `since` (or up to 2 days before): its time, whether it failed with a client error (400-403), and
/// whether that was for lack of credit. Reads all rows since then.
fn newest(db: &Connection, auth_index: &str, since: i64) -> Result<Option<(i64, bool, bool)>, String> {
    let newest = db
        .query_row(
            "SELECT CAST(strftime('%s', ts) AS INTEGER), failed, status, COALESCE(json_extract(raw, '$.fail') LIKE '%credit balance is too low%', 0) FROM req
             WHERE ts >= date(?1, 'unixepoch', '-1 day') AND json_extract(raw, '$.auth_index') = ?2
             ORDER BY CAST(strftime('%s', ts) AS INTEGER) DESC LIMIT 1",
            params![since, auth_index],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            },
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            e => Err(format!("proxy usage store: {e}")),
        })?;
    Ok(newest.map(|(at, failed, status, no_credit)| {
        let refused = failed.unwrap_or_default() != 0 && status.is_some_and(|s| (400..=403).contains(&s));
        (at, refused, refused && no_credit)
    }))
}

/// The keys as the proxy lists them (in config order, from `GET claude-api-key`), named by `quota.apikeys` in the same order, with their usage this month.
/// `before`: the keys as last read, which say of a key without a request this month whether its account had credit.
pub fn read(
    settings: &Settings,
    listed: &[Listed],
    before: &[KeyUse],
    now: i64,
) -> Result<Vec<KeyUse>, String> {
    let names: Vec<&str> = settings::get(settings, "quota.apikeys")
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .gather();
    if names.is_empty() {
        return Ok(Vec::new());
    }
    if names.len() != listed.len() {
        return Err(format!(
            "`quota.apikeys` names {} keys but the proxy lists {}",
            names.len(),
            listed.len()
        ));
    }
    let path = usage_db_path(settings);
    let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("cannot open the proxy usage store {}: {e}", path.display()))?;
    let unrecorded_days = days_unrecorded(&db, month_start(now), now)?;
    names
        .iter()
        .zip(listed)
        .enumerate()
        .map(|(index, (name, Listed { auth_index, priority, excluded }))| {
            let get = |unit| {
                settings::get(settings, &format!("quota.apikey.{name}.{unit}"))
                    .parse::<f64>()
                    .ok()
            };
            let usd_limit = get("monthly_usd");
            let usd = usd_limit.is_some();
            let last = before.iter().find(|k| k.auth_index == *auth_index);
            let since = last.map_or(0, |k| k.read_at).max(month_start(now)).min(now - FAIL_HOLD_H * 3600);
            let newest = newest(&db, auth_index, since)?;
            let failing = newest.filter(|(at, refused, _)| *refused && now - at < FAIL_HOLD_H * 3600);
            let no_credit_since = match newest {
                Some((at, _, no_credit)) => no_credit.then_some(at),
                None => last.and_then(|k| k.no_credit_since),
            };
            let (used, unpriced) = usage_since(&db, auth_index, month_start(now), usd)?;
            Ok(KeyUse {
                name: (*name).to_owned(),
                index,
                auth_index: auth_index.clone(),
                priority: *priority,
                used,
                usd,
                unpriced,
                unrecorded_days,
                burn_per_h: usage_since(&db, auth_index, now - BURN_H * 3600, usd)?.0
                    / BURN_H as f64,
                limit: usd_limit.or_else(|| get("monthly_tokens")),
                resets_at: month_end(now),
                failing_since: failing.map(|(at, ..)| at),
                no_credit: failing.is_some_and(|(.., no_credit)| no_credit),
                no_credit_since,
                read_at: now,
                excluded: excluded.clone(),
            })
        })
        .gather()
}

/// Usable keys `(rank name, reset time)`, to be ranked with the subscriptions by reset time.
pub fn rankable(keys: &[KeyUse]) -> Vec<(String, i64)> {
    keys.iter()
        .filter(|k| k.usable())
        .map(|k| (k.rank_name(), k.resets_at))
        .gather()
}

/// `(key name, index, priority)` changes: a usable key takes its rank from `ranks`, any other is held at `HELD_PRIORITY`.
pub fn changes(keys: &[KeyUse], ranks: &BTreeMap<String, i64>) -> Vec<(String, usize, i64)> {
    keys.iter()
        .map(|k| {
            let want = ranks
                .get(&k.rank_name())
                .copied()
                .filter(|_| k.usable())
                .unwrap_or(HELD_PRIORITY);
            (k, want)
        })
        .filter(|(k, want)| k.priority != *want)
        .map(|(k, want)| (k.name.clone(), k.index, want))
        .gather()
}

/// `(key name, index, excluded models)` changes. A key refused for lack of credit gets no Claude request during its hold. After that it is tried again, but only while a subscription is `available`: one request then finds out whether there is credit and falls back, where during an outage every agent would fail on it, so it is closed again then. `ours`: the keys amh excluded, by rank name; an exclusion by anyone else stays.
pub fn exclusions(keys: &[KeyUse], ours: &BTreeSet<String>, available: bool) -> Vec<(String, usize, Vec<String>)> {
    keys.iter()
        .filter_map(|k| {
            let excluded = k.excluded.iter().any(|m| m == EVERY_MODEL);
            let others = k.excluded.iter().filter(|m| *m != EVERY_MODEL).cloned();
            let want: Vec<String> = match (k.no_credit || !available && k.no_credit_since.is_some(), excluded) {
                (true, false) => others.chain([EVERY_MODEL.to_owned()]).gather(),
                (false, true) if available && ours.contains(&k.rank_name()) => others.gather(),
                _ => return None,
            };
            Some((k.name.clone(), k.index, want))
        })
        .gather()
}

fn span_h(h: f64) -> String {
    if h >= 48.0 {
        format!("{:.1}d", h / 24.0)
    } else {
        format!("{h:.1}h")
    }
}

/// One line per key for `amh quota status` and `amh quota pace`.
pub fn lines(keys: &[KeyUse], now: i64) -> String {
    keys.iter()
        .map(|k| {
            let (unit, per_h, n) = if k.usd { ("USD", "USD/h", 2) } else { ("tokens", "tokens/h", 0) };
            // A key without credit must not read as unused quota.
            if let Some(at) = k.no_credit_since {
                return format!(
                    "api key {}: NO CREDIT, nothing left to use: Anthropic refused its last request {} ago (\"credit balance is too low\"); {:.n$} {unit} used this month\n",
                    k.name, span_h((now - at) as f64 / 3600.0), k.used
                );
            }
            let quota = match (k.limit, k.need_per_h(now)) {
                (Some(limit), Some(need)) => format!(
                    "{:.n$} of {limit:.n$} {unit} used ({:.0}%), need {need:.n$} {per_h} to use it up, burning {:.n$}/h ({} pace)",
                    k.used,
                    100.0 * k.used / limit,
                    k.burn_per_h,
                    if k.burn_per_h < need { "under" } else { "on" }
                ),
                _ => format!(
                    "{used:.n$} {unit} used, limit unknown (set `quota.apikey.{name}.monthly_usd` or `.monthly_tokens`), burning {burn:.n$}/h",
                    used = k.used, name = k.name, burn = k.burn_per_h
                ),
            };
            let unpriced = if k.unpriced.is_empty() {
                String::new()
            } else {
                format!("; UNPRICED, missing from spend: {}", k.unpriced.join(", "))
            };
            let unrecorded = match k.unrecorded_days {
                0 => String::new(),
                days => format!("; at least this much: use was not recorded on {days} days this month"),
            };
            let failing = k.failing_since.map_or(String::new(), |at| {
                format!("; FAILING: its last request was refused {} ago, so it is held back", span_h((now - at) as f64 / 3600.0))
            }) + if k.excluded.iter().any(|m| m == EVERY_MODEL) { "; gets no Claude requests" } else { "" };
            format!(
                "api key {}: {quota}; monthly, resets in {}; priority {}{unpriced}{unrecorded}{failing}\n",
                k.name,
                span_h(k.hours_left(now)),
                k.priority
            )
        })
        .gather()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(used: f64, limit: Option<f64>, priority: i64) -> KeyUse {
        KeyUse {
            name: "claude-1".into(),
            index: 0,
            auth_index: "a".into(),
            priority,
            used,
            usd: false,
            unpriced: Vec::new(),
            unrecorded_days: 0,
            burn_per_h: 0.0,
            limit,
            failing_since: None,
            no_credit: false,
            no_credit_since: None,
            read_at: 0,
            excluded: Vec::new(),
            resets_at: month_end(
                Utc.with_ymd_and_hms(2026, 11, 21, 6, 0, 0)
                    .unwrap()
                    .timestamp(),
            ),
        }
    }

    #[test]
    fn days_without_any_request_are_counted() -> Result<(), Box<dyn std::error::Error>> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE req(ts TEXT)")?;
        for ts in ["2026-12-01T00:00:02.4-08:00", "2026-12-02T09:00:00Z", "2026-12-04T10:00:00.123456789Z"] {
            db.execute("INSERT INTO req VALUES (?1)", params![ts])?;
        }
        let at = |day, hour| Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap().timestamp();
        assert_eq!(days_unrecorded(&db, at(1, 0), at(5, 6))?, 1, "only Dec 3");
        assert_eq!(days_unrecorded(&db, at(1, 0), at(1, 6))?, 0, "today is not over");
        Ok(())
    }

    #[test]
    fn month_end_rolls_over_december() {
        let dec = Utc
            .with_ymd_and_hms(2026, 12, 31, 23, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(
            month_end(dec),
            Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0)
                .unwrap()
                .timestamp()
        );
    }

    #[test]
    fn usable_keys_take_their_rank_others_are_held() {
        let k = key(0.0, Some(100.0), -1);
        let ranks = BTreeMap::from([(k.rank_name(), 3)]);
        assert_eq!(rankable(&[k.clone()]), vec![(k.rank_name(), k.resets_at)]);
        assert_eq!(
            changes(&[k.clone()], &ranks),
            vec![("claude-1".to_owned(), 0, 3)]
        );
        let spent = key(100.0, Some(100.0), 3);
        assert!(
            rankable(&[spent.clone()]).is_empty(),
            "a used-up key is not queued"
        );
        assert_eq!(
            changes(&[spent], &ranks),
            vec![("claude-1".to_owned(), 0, HELD_PRIORITY)]
        );
        // A key whose requests are refused is held back.
        let refused = KeyUse {
            failing_since: Some(1),
            ..key(0.0, None, 2)
        };
        assert!(rankable(&[refused.clone()]).is_empty());
        assert_eq!(
            changes(&[refused], &ranks),
            vec![("claude-1".to_owned(), 0, HELD_PRIORITY)]
        );
    }

    #[test]
    fn a_key_without_credit_gets_no_requests_until_a_subscription_can_catch_the_next_try() {
        let all = || vec![EVERY_MODEL.to_owned()];
        let (none, ours) = (BTreeSet::new(), BTreeSet::from(["apikey:claude-1".to_owned()]));
        let refused = KeyUse { failing_since: Some(1), no_credit: true, excluded: vec!["x".into()], ..key(0.0, None, -1) };
        assert_eq!(exclusions(&[refused.clone()], &none, false), [("claude-1".to_owned(), 0, vec!["x".to_owned(), EVERY_MODEL.to_owned()])]);
        assert_eq!(exclusions(&[KeyUse { excluded: all(), ..refused.clone() }], &ours, true), [], "done already");
        assert_eq!(exclusions(&[KeyUse { no_credit: false, ..refused }], &none, true), [], "refused for another reason");
        let over = KeyUse { excluded: all(), ..key(0.0, None, -1) };
        assert_eq!(exclusions(&[over.clone()], &ours, false), [], "the subscriptions are out");
        assert_eq!(exclusions(&[over.clone()], &ours, true), [("claude-1".to_owned(), 0, vec![])]);
        assert_eq!(exclusions(&[over], &none, true), [], "someone else excluded it");
        let drained = KeyUse { no_credit_since: Some(1), ..key(0.0, None, -1) };
        assert_eq!(exclusions(&[drained.clone()], &ours, true), [], "a subscription catches the next try");
        assert_eq!(exclusions(&[drained], &ours, false), [("claude-1".to_owned(), 0, all())]);
    }

    #[test]
    fn a_refusal_for_lack_of_credit_is_told_from_others() -> Result<(), Box<dyn std::error::Error>> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE req(ts TEXT, failed INT, status INT, raw TEXT)")?;
        for (auth, body) in [("a", json!("Your credit balance is too low to access")), ("b", json!({"error": "prompt is too long"})), ("c", Value::Null)] {
            let raw = json!({"auth_index": auth, "fail": {"status_code": 400, "body": body.to_string()}}).to_string();
            db.execute("INSERT INTO req VALUES ('2026-12-23T20:42:01.7Z', 1, 400, ?1)", params![raw])?;
        }
        let at = Utc.with_ymd_and_hms(2026, 12, 23, 20, 42, 1).unwrap().timestamp();
        assert_eq!(newest(&db, "a", at - 60)?, Some((at, true, true)));
        assert_eq!(newest(&db, "b", at - 60)?, Some((at, true, false)));
        assert_eq!(newest(&db, "c", at - 60)?, Some((at, true, false)));
        assert_eq!(newest(&db, "a", at + 3 * 86400)?, None, "nothing new: the last reading tells");
        db.execute("INSERT INTO req VALUES ('2026-12-24T01:00:00Z', 0, 200, ?1)", params![json!({"auth_index": "a"}).to_string()])?;
        assert!(newest(&db, "a", at)?.is_some_and(|(_, refused, no_credit)| !refused && !no_credit));
        let shown = lines(&[KeyUse { no_credit_since: Some(at), ..key(8.0, Some(100.0), 1) }], at + 5 * 86400);
        assert!(shown.contains("NO CREDIT") && !shown.contains("to use it up"), "{shown}");
        Ok(())
    }

    #[test]
    fn reads_use_per_auth_index_this_month() -> Result<(), Box<dyn std::error::Error>> {
        let path =
            std::env::temp_dir().join(format!("amh-apikey-test-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Connection::open(&path)?;
        db.execute_batch(
            "CREATE TABLE req(ts TEXT, model TEXT, input_uncached INT, cache_read INT, cache_write INT, output INT, total INT, raw TEXT); CREATE INDEX req_ts ON req(ts);",
        )?;
        for (ts, total, auth) in [
            ("2026-11-20T23:30:00.5-08:00", 10, "k1"), // 07:30 UTC on the 21st: this month
            ("2026-10-31T16:30:00-08:00", 99, "k1"),   // 00:30 UTC on Nov 1: this month
            ("2026-10-31T16:30:00-07:00", 77, "k1"),   // 23:30 UTC on Oct 31: last month
            ("2026-11-20T23:30:00-08:00", 5, "k2"),
        ] {
            db.execute(
                "INSERT INTO req (ts, total, raw) VALUES (?1, ?2, ?3)",
                params![ts, total, json!({"auth_index": auth}).to_string()],
            )?;
        }
        let start = Utc
            .with_ymd_and_hms(2026, 11, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(usage_since(&db, "k1", start, false)?.0, 109.0);
        // sonnet-5-5: 1M uncached $2 + 1M read $0.1 + 1M 5m write $2.5 + 1M 1h write $4 + 1M output $10.
        db.execute(
            "INSERT INTO req VALUES ('2026-11-20T23:30:00-08:00', 'claude-sonnet-5-5-20261101', 1000000, 1000000, 2000000, 1000000, 4000000, ?1)",
            params![json!({"auth_index": "k3", "tokens": {"cache_creation_1h_tokens": 1000000}}).to_string()],
        )?;
        db.execute(
            "INSERT INTO req VALUES ('2026-11-20T23:30:00-08:00', 'mystery-1', 1, 1, 1, 1, 4, ?1)",
            params![json!({"auth_index": "k3"}).to_string()],
        )?;
        let (usd, unpriced) = usage_since(&db, "k3", start, true)?;
        assert!((usd - 18.6).abs() < 1e-9, "{usd}");
        assert_eq!(unpriced, ["mystery-1 (1 requests)"]);
        std::fs::remove_file(&path)?;
        Ok(())
    }
}
