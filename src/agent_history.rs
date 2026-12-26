//! How many agents were at work over time: a 5-minute sample the watcher keeps, plus daily counts read from amh's events since October.
// 🧑 "Also, I want to have stats in the future on how many agents had been running in the past and have some viz etc. Do efficiently"
use chrono::{DateTime, Duration, NaiveDate, Utc};
use chrono_tz::{America::Los_Angeles as ZONE, Tz};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Write},
    ops::Range,
    path::{Path, PathBuf},
};

const SAMPLES: &str = "agent-samples.jsonl";
const EVERY_S: i64 = 300;
/// The collector was off from Dec 11 13:00 to Dec 22 16:11 Pacific, 2026: these whole days have no tokens recorded.
const UNRECORDED: (NaiveDate, NaiveDate) = (NaiveDate::from_ymd_opt(2026, 12, 12).unwrap(), NaiveDate::from_ymd_opt(2026, 12, 21).unwrap());
/// The hour in which the collector came back (Unix time / 3600), and the minutes of it that were recorded.
const RESUMED: (i64, f64) = (1_797_984_000 / 3600, 49.0);
/// How far back velocity and the lists of agents and models go.
const RECENT_DAYS: i64 = 7;

/// The human's day and hour, not UTC's. A day has 23 or 25 hours when the clock changes; hours are counted by Unix time, so none merge.
fn local(at_s: i64) -> Option<DateTime<Tz>> {
    DateTime::<Utc>::from_timestamp(at_s, 0).map(|at| at.with_timezone(&ZONE))
}

/// Append `{"t", "running", "agents"}` when the last sample is 5 minutes old: agents in the middle of a turn, and agents with a live session. About 5 MB a year.
pub fn sample<'a>(state_dir: &Path, states: impl Iterator<Item = &'a str>, now_s: i64) -> std::io::Result<()> {
    let path = state_dir.join(SAMPLES);
    let last = fs::metadata(&path).and_then(|m| m.modified()).ok().map(|at| DateTime::<Utc>::from(at).timestamp());
    // A little early is fine: the scan's own period must not turn 5 minutes into 5 and a half.
    if last.is_some_and(|last| (0..EVERY_S - 10).contains(&(now_s - last))) {
        return Ok(());
    }
    let (mut running, mut agents) = (0, 0);
    for state in states.filter(|state| *state != "missing") {
        agents += 1;
        running += usize::from(state == "running");
    }
    let mut file = fs::OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{}", json!({"t": now_s, "running": running, "agents": agents}))
}

/// One day: distinct agents that ran an amh command or received a message, the same for the busiest hour, and the samples' mean and highest running count.
#[derive(Default, Debug, PartialEq)]
pub struct Day {
    pub agents: usize,
    pub busiest_hour: usize,
    pub running: Option<(f64, u64)>,
}

/// The agent an event shows at work: who ran the command, or who got the message.
fn agents_of(event: &Value) -> impl Iterator<Item = &str> {
    let to = (event["kind"] == "message delivered").then(|| event["data"]["to"].as_str()).flatten();
    [event["actor"].as_str(), to].into_iter().flatten().filter(|who| who.starts_with("omnigent://"))
}

/// Days from `since` on, from the exported events (live and archived) and the samples.
pub fn days(root: &Path, state_dir: &Path, since: NaiveDate) -> BTreeMap<NaiveDate, Day> {
    // The day folder is the event's UTC date, never before the Pacific one.
    let mut files: Vec<PathBuf> = [root.join("archive"), state_dir.join("archive")]
        .iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .filter(|dir| dir.file_name().to_str().and_then(|n| n.parse::<NaiveDate>().ok()).is_some_and(|day| day >= since))
        .map(|dir| dir.path().join("events.md"))
        .collect();
    files.push(root.join("amh_views/events.md"));
    let mut hours: BTreeMap<(NaiveDate, i64), BTreeSet<String>> = BTreeMap::new();
    for file in files.iter().filter_map(|path| fs::File::open(path).ok()) {
        for line in BufReader::new(file).lines().map_while(Result::ok).filter(|line| line.starts_with('{')) {
            let Ok(event) = serde_json::from_str::<Value>(&line) else { continue };
            let Some(at) = event["time"].as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok()) else { continue };
            let (day, hour) = (at.with_timezone(&ZONE).date_naive(), at.timestamp() / 3600);
            if day < since {
                continue;
            }
            for who in agents_of(&event) {
                let seen = hours.entry((day, hour)).or_default();
                if !seen.contains(who) {
                    seen.insert(who.to_owned());
                }
            }
        }
    }
    let mut out: BTreeMap<NaiveDate, Day> = BTreeMap::new();
    let mut whole: BTreeMap<NaiveDate, BTreeSet<&String>> = BTreeMap::new();
    for ((day, _), who) in &hours {
        whole.entry(*day).or_default().extend(who);
        let day = out.entry(*day).or_default();
        day.busiest_hour = day.busiest_hour.max(who.len());
    }
    for (day, who) in whole {
        out.entry(day).or_default().agents = who.len();
    }
    let mut samples: BTreeMap<NaiveDate, Vec<u64>> = BTreeMap::new();
    for line in fs::read_to_string(state_dir.join(SAMPLES)).unwrap_or_default().lines() {
        let Ok(sample) = serde_json::from_str::<Value>(line) else { continue };
        let at = sample["t"].as_i64().and_then(local);
        if let (Some(at), Some(running)) = (at, sample["running"].as_u64())
            && at.date_naive() >= since
        {
            samples.entry(at.date_naive()).or_default().push(running);
        }
    }
    for (day, counts) in samples {
        #[allow(clippy::cast_precision_loss)]
        let mean = counts.iter().sum::<u64>() as f64 / counts.len() as f64;
        out.entry(day).or_default().running = Some((mean, counts.into_iter().max().unwrap_or(0)));
    }
    out
}

/// Tokens the proxy's requests used, from the store its collector fills (`stats.usage_db`).
// 🧑 "I would also like to see token usage and "velocity" viz'd, perhaps straight in the proxy"
#[derive(Default, Debug, PartialEq)]
pub struct Tokens {
    /// Per Pacific day: (Claude, Codex) tokens, all kinds, cached input included.
    pub days: BTreeMap<NaiveDate, (f64, f64)>,
    /// Tokens per minute in each full hour (Unix time of its start) of the last `RECENT_DAYS`.
    pub hours: BTreeMap<i64, f64>,
    /// The last `RECENT_DAYS`, most first: tokens by agent (`None`: not known which) and by model.
    pub agents: Vec<(Option<String>, f64)>,
    pub models: Vec<(String, f64)>,
    /// The part of the last `RECENT_DAYS` that was read from the providers' caches, 0 to 1.
    pub cached: f64,
}

/// Where the collector writes, unless `stats.usage_db` says otherwise.
pub fn usage_db(settings: &BTreeMap<String, String>) -> PathBuf {
    match crate::settings::get(settings, "stats.usage_db") {
        "" => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state/proxy-usage/requests.sqlite"),
        path => PathBuf::from(path),
    }
}

/// `None` where no collector runs (only the machine with the proxy has one).
pub fn tokens(db: &Path, since: NaiveDate, now_s: i64) -> Result<Option<Tokens>, String> {
    if !db.exists() {
        return Ok(None);
    }
    let fail = |e: rusqlite::Error| format!("amh: {}: {e}", db.display());
    let db = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(fail)?;
    db.busy_timeout(std::time::Duration::from_secs(10)).map_err(fail)?;
    // A long read kept the collector from writing on Dec 23 2026, and it lost records; its write-ahead log now prevents that, where it is on.
    // Still, each query covers one day of `ts` text, through its index, and lets go. `ts` carries an offset; strftime turns it into UTC.
    let (first, last): (Option<String>, Option<String>) =
        db.query_row("SELECT (SELECT MIN(ts) FROM req), (SELECT MAX(ts) FROM req)", [], |row| Ok((row.get(0)?, row.get(1)?))).map_err(fail)?;
    let day_of = |ts: Option<String>| ts.and_then(|ts| ts.get(..10)?.parse::<NaiveDate>().ok());
    let (Some(first), Some(last)) = (day_of(first), day_of(last)) else { return Ok(Some(Tokens::default())) };
    let mut out = Tokens::default();
    let mut query = db
        .prepare("SELECT CAST(strftime('%s', ts) AS INTEGER) / 3600 AS hour, provider = 'claude', CAST(SUM(COALESCE(total, 0)) AS REAL) FROM req WHERE ts >= ?1 AND ts < ?2 AND hour IS NOT NULL GROUP BY 1, 2")
        .map_err(fail)?;
    let mut rows: Vec<(i64, Option<bool>, f64)> = Vec::new();
    // The date in the text is never before the Pacific one.
    for day in first.max(since).iter_days().take_while(|day| *day <= last) {
        let part = query.query_map([day.to_string(), (day + Duration::days(1)).to_string()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)));
        rows.extend(part.and_then(Iterator::collect::<Result<Vec<_>, _>>).map_err(fail)?);
    }
    for (hour, claude, total) in rows {
        let claude = claude.unwrap_or(false);
        let Some(at) = local(hour * 3600) else { continue };
        if at.date_naive() >= since {
            let day = out.days.entry(at.date_naive()).or_default();
            *(if claude { &mut day.0 } else { &mut day.1 }) += total;
        }
        // The hour now running is not over, so it has no rate yet.
        if hour * 3600 > now_s - RECENT_DAYS * 86400 && hour < now_s / 3600 {
            *out.hours.entry(hour * 3600).or_default() += total / if hour == RESUMED.0 { RESUMED.1 } else { 60.0 };
        }
    }
    // proxy-usage's `by_agent.py save` fills `agent_of`; a proxy without it has no names.
    let named = db.table_exists(None, "agent_of").map_err(fail)?;
    let agent = if named { "(SELECT agent FROM agent_of WHERE agent_of.session_id = req.session_id)" } else { "NULL" };
    let mut query = db
        .prepare(&format!("SELECT COALESCE(NULLIF(model, ''), '?'), {agent}, CAST(SUM(COALESCE(total, 0)) AS REAL), CAST(SUM(COALESCE(cache_read, 0)) AS REAL) FROM req WHERE ts >= ?1 AND ts < ?2 AND CAST(strftime('%s', ts) AS INTEGER) > ?3 GROUP BY 1, 2"))
        .map_err(fail)?;
    let from_s = now_s - RECENT_DAYS * 86400;
    let from = DateTime::<Utc>::from_timestamp(from_s, 0).map_or(first, |at| at.date_naive() - Duration::days(1));
    let (mut agents, mut models) = (BTreeMap::<Option<String>, f64>::new(), BTreeMap::<String, f64>::new());
    let mut cached = 0.0;
    for day in first.max(from).iter_days().take_while(|day| *day <= last) {
        let part = query.query_map(rusqlite::params![day.to_string(), (day + Duration::days(1)).to_string(), from_s], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)));
        let part: Vec<(String, Option<String>, f64, f64)> = part.and_then(Iterator::collect).map_err(fail)?;
        for (model, agent, total, cache) in part {
            *models.entry(model).or_default() += total;
            *agents.entry(agent).or_default() += total;
            cached += cache;
        }
    }
    out.cached = cached / models.values().sum::<f64>().max(1.0);
    out.models = most_first(models);
    if named {
        out.agents = most_first(agents);
    }
    Ok(Some(out))
}

fn most_first<K>(sums: BTreeMap<K, f64>) -> Vec<(K, f64)> {
    let mut sums: Vec<(K, f64)> = sums.into_iter().collect();
    sums.sort_by(|a, b| b.1.total_cmp(&a.1));
    sums
}

/// 1234567 as "1.2 M".
fn short(value: f64) -> String {
    let (value, unit) = [(1e9, " B"), (1e6, " M"), (1e3, " k")].into_iter().find(|(size, _)| value >= *size).map_or((value, ""), |(size, unit)| (value / size, unit));
    if value.fract() == 0.0 { format!("{value}{unit}") } else { format!("{value:.1}{unit}") }
}

/// The table with a bar per day.
pub fn table(days: &BTreeMap<NaiveDate, Day>, tokens: Option<&Tokens>) -> String {
    let most = days.values().map(|day| day.agents).max().unwrap_or(0).max(1);
    let mut out = String::from("day         agents  busiest hour  running at once (mean, max)  tokens Claude    Codex\n");
    for (date, day) in days {
        let running = day.running.map_or("-".to_owned(), |(mean, max)| format!("{mean:.1}, {max}"));
        let used = |pick: fn(&(f64, f64)) -> f64| tokens.and_then(|t| t.days.get(date)).map(pick).filter(|n| *n > 0.0).map_or("-".to_owned(), short);
        let line = format!("{date}  {:>6}  {:>12}  {running:<27}  {:>13}  {:>7}  {}", day.agents, day.busiest_hour, used(|t| t.0), used(|t| t.1), "█".repeat((day.agents * 40).div_ceil(most)));
        out += line.trim_end();
        out += "\n";
    }
    out + "\nDays are Pacific.\nagents: distinct agents that ran an amh command or received a message that day. busiest hour: the same, within one hour.\nrunning at once: agents in the middle of a turn on this machine, sampled every 5 minutes (since Dec 22 2026); - means no samples.\ntokens: all requests through the proxy, cached input included; - means none were recorded: before Nov 16, and from Dec 11 13:00 to Dec 22 16:11, 2026.\n"
}

/// A round axis step giving at most 5 lines up to `most`.
fn step(most: f64) -> f64 {
    let mut unit = 1.0;
    loop {
        for times in [1.0, 2.0, 5.0] {
            if most / (unit * times) <= 5.0 {
                return unit * times;
            }
        }
        unit *= 10.0;
    }
}

/// One bar chart, drawn for wide screens and for phones; `STYLE` shows the one that fits.
// A play test on Dec 23 2026: one drawing scaled down to a phone had axis labels 5 px high.
fn bars(title: &str, note: &str, dates: &[(String, String)], values: &[Option<f64>], unrecorded: &[Range<usize>], most: Option<f64>) -> String {
    let [wide, phone] = [("wide", 960.0), ("phone", 360.0)].map(|(class, width)| drawing(class, width, title, dates, values, unrecorded, most));
    format!("<h2>{title}</h2><p>{note}</p>{wide}{phone}")
}

/// One drawing of a bar chart, `w` wide: a bar per slot, named by `(axis label, hover label)`; slots without a value stay empty.
/// `unrecorded` slots get a grey band, so that no record does not read as no use. `most` fits the axis to another chart's highest bar too.
#[allow(clippy::cast_precision_loss)]
fn drawing(class: &str, w: f64, title: &str, dates: &[(String, String)], values: &[Option<f64>], unrecorded: &[Range<usize>], most: Option<f64>) -> String {
    const H: f64 = 260.0;
    const LEFT: f64 = 48.0;
    const TOP: f64 = 20.0;
    const BOTTOM: f64 = 28.0;
    let most = values.iter().flatten().copied().chain(most).fold(1.0_f64, f64::max);
    let step = step(most);
    let top = (most / step).ceil() * step;
    let y = |v: f64| TOP + (H - TOP - BOTTOM) * (1.0 - v / top);
    let slot = (w - LEFT) / dates.len().max(1) as f64;
    let bar = (slot - 2.0).max(slot * 0.7).min(24.0);
    let mut svg = String::new();
    for days in unrecorded {
        let (x, width) = (LEFT + slot * days.start as f64, slot * days.len() as f64);
        svg += &format!("<rect class=\"off\" x=\"{x:.1}\" y=\"{TOP}\" width=\"{width:.1}\" height=\"{:.1}\"/>", H - TOP - BOTTOM);
        // Two lines, so that it fits a 10-day band on a phone.
        for (word, y) in [("not", 120.0), ("recorded", 134.0)] {
            svg += &format!("<text x=\"{:.1}\" y=\"{y}\" text-anchor=\"middle\">{word}</text>\n", x + width / 2.0);
        }
    }
    let mut line = 0.0;
    while line <= top {
        svg += &format!("<line class=\"{}\" x1=\"{LEFT}\" x2=\"{w}\" y1=\"{1:.1}\" y2=\"{1:.1}\"/><text x=\"{2}\" y=\"{3:.1}\" text-anchor=\"end\">{4}</text>\n", if line == 0.0 { "base" } else { "grid" }, y(line), LEFT - 6.0, y(line) + 4.0, short(line));
        line += step;
    }
    let peak = values.iter().flatten().copied().fold(f64::MIN, f64::max);
    let mut labelled = false;
    // Labels with a time of day are wider: fewer of them, and none cut off at the right edge.
    let wide = dates.iter().any(|(axis, _)| axis.len() > 7);
    let every = dates.len().div_ceil(match (wide, w < 600.0) {
        (true, false) => 7,
        (false, false) => 11,
        (true, true) => 3,
        (false, true) => 5,
    }).max(1);
    for (i, ((axis, hover), value)) in dates.iter().zip(values).enumerate() {
        let x = LEFT + slot * i as f64 + (slot - bar) / 2.0;
        if i % every == 0 && !(wide && x > w - 50.0) {
            // A label centred on the last bars would be cut off at the edge.
            let at_end = x + bar / 2.0 > w - 24.0;
            svg += &format!("<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"{}\">{axis}</text>\n", if at_end { w } else { x + bar / 2.0 }, H - 8.0, if at_end { "end" } else { "middle" });
        }
        let Some(value) = value.filter(|v| *v > 0.0) else { continue };
        let (high, r) = (y(value), (bar / 2.0).min(4.0).min(y(0.0) - y(value)));
        let shown = short(value);
        svg += &format!(
            "<g class=\"day\"><rect class=\"hit\" x=\"{:.1}\" y=\"{TOP}\" width=\"{slot:.1}\" height=\"{:.1}\"/><path d=\"M{x:.1} {:.1}V{:.1}q0 -{r:.1} {r:.1} -{r:.1}h{:.1}q{r:.1} 0 {r:.1} {r:.1}V{:.1}z\"/><title>{hover}: {shown}</title></g>\n",
            LEFT + slot * i as f64, H - TOP - BOTTOM, y(0.0), high + r, bar - 2.0 * r, y(0.0)
        );
        if value >= peak && !labelled {
            labelled = true;
            let at_end = x + bar / 2.0 > w - 4.0 * shown.len() as f64;
            svg += &format!("<text class=\"peak\" x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"{}\">{shown}</text>\n", if at_end { w } else { x + bar / 2.0 }, high - 4.0, if at_end { "end" } else { "middle" });
        }
    }
    format!("<svg class=\"{class}\" viewBox=\"0 0 {w} {H}\" role=\"img\" aria-label=\"{title}\">{svg}</svg>\n")
}

/// Names with a bar each, as text that wraps, so one version fits every screen.
fn list(title: &str, note: &str, rows: &[(String, f64)]) -> String {
    let most = rows.iter().map(|(_, value)| *value).fold(1.0, f64::max);
    let rows: String = rows
        .iter()
        .map(|(name, value)| format!("<tr><td>{}</td><td class=\"num\">{}</td><td class=\"track\"><div style=\"width:{:.1}%\"></div></td></tr>\n", escape(name), short(*value), value * 100.0 / most))
        .collect();
    format!("<h2>{title}</h2><p>{note}</p><table>{rows}</table>\n")
}

/// Model names come from requests, so they are not trusted as HTML.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The 10 agents that used most, then the other named agents together, then what no name is known for.
fn top_agents(agents: &[(Option<String>, f64)]) -> Vec<(String, f64)> {
    let named: Vec<(String, f64)> = agents.iter().filter_map(|(name, used)| Some((name.as_deref()?.trim_end_matches(".md").to_owned(), *used))).collect();
    let (top, rest) = named.split_at(named.len().min(10));
    let unknown = agents.iter().filter(|(name, _)| name.is_none()).map(|(_, used)| used).sum();
    let sums = [(format!("{} other agents", rest.len()), rest.iter().map(|(_, used)| used).sum()), ("not known which".to_owned(), unknown)];
    top.iter().cloned().chain(sums.into_iter().filter(|(_, used)| *used > 0.0)).collect()
}

const STYLE: &str = ":root{color-scheme:light dark;--bg:#fcfcfb;--ink:#0b0b0b;--soft:#52514e;--grid:#e1e0d9;--base:#c3c2b7;--bar:#2a78d6}@media(prefers-color-scheme:dark){:root{--bg:#1a1a19;--ink:#fff;--soft:#c3c2b7;--grid:#2c2c2a;--base:#383835;--bar:#3987e5}}body{background:var(--bg);color:var(--ink);font:15px/1.5 system-ui,sans-serif;max-width:960px;margin:24px auto;padding:0 16px}h1{font-size:22px;margin:0}h2{font-size:16px;margin:28px 0 0}p{color:var(--soft);margin:2px 0 8px}svg{width:100%;height:auto}.phone{display:none}@media(max-width:600px){.wide{display:none}.phone{display:block}}svg text{font-size:12px;fill:var(--soft)}svg .peak{fill:var(--ink);font-weight:600}.off{fill:var(--grid);opacity:.6}table{border-collapse:collapse;width:100%;font-size:14px}td{padding:3px 12px 3px 0;overflow-wrap:anywhere}.num{white-space:nowrap;text-align:right}.track{width:55%;padding-right:0}.track div{background:var(--bar);height:14px;border-radius:0 4px 4px 0}.grid{stroke:var(--grid)}.base{stroke:var(--base)}.day path{fill:var(--bar)}.hit{fill:transparent}.day:hover path{opacity:.7}pre{overflow-x:auto;font-size:12px}";

/// A page with the charts and the table, needing no network.
pub fn page(days: &BTreeMap<NaiveDate, Day>, tokens: Option<&Tokens>) -> String {
    let (Some(first), Some(last)) = (days.keys().next(), days.keys().last()) else {
        return "<!doctype html><title>Agents and tokens over time</title><p>No events or samples yet.</p>".to_owned();
    };
    let dates: Vec<NaiveDate> = first.iter_days().take_while(|day| day <= last).collect();
    let names: Vec<(String, String)> = dates.iter().map(|day| (day.format("%b %-d").to_string(), day.format("%a %b %-d").to_string())).collect();
    #[allow(clippy::cast_precision_loss)]
    let of = |pick: &dyn Fn(&Day) -> Option<f64>| dates.iter().map(|date| days.get(date).and_then(pick)).collect::<Vec<_>>();
    #[allow(clippy::cast_precision_loss)]
    let mut charts = bars("Agents at work per day", "Different agents that did something that day: sent or got a message, or updated their task.", &names, &of(&|day| Some(day.agents as f64)), &[], None)
        + &bars("Agents at work in the day's busiest hour", "The same count within one hour: more than ran at the same moment, but the closest the records before Dec 22 come to it.", &names, &of(&|day| Some(day.busiest_hour as f64)), &[], None);
    // One sampled day is no chart; the table has it.
    if days.values().filter(|day| day.running.is_some()).count() > 1 {
        #[allow(clippy::cast_precision_loss)]
        let highest = of(&|day| day.running.map(|(_, max)| max as f64));
        let before = dates.iter().position(|date| days.get(date).is_some_and(|day| day.running.is_some())).unwrap_or(0);
        charts += &bars("Most agents running at the same moment", "Agents in the middle of an answer on Oak, counted every 5 minutes.", &names, &highest, std::slice::from_ref(&(0..before)), None);
    }
    if let Some(tokens) = tokens {
        let of = |pick: fn(&(f64, f64)) -> f64| dates.iter().map(|day| tokens.days.get(day).map(pick)).collect::<Vec<_>>();
        let most = tokens.days.values().map(|(claude, codex)| claude.max(*codex)).fold(1.0, f64::max);
        let before = tokens.days.keys().next().map_or(dates.len(), |day| dates.partition_point(|date| date < day));
        let gap = dates.partition_point(|date| *date < UNRECORDED.0)..dates.partition_point(|date| *date <= UNRECORDED.1);
        let off: Vec<Range<usize>> = [0..before, gap].into_iter().filter(|slots| !slots.is_empty()).collect();
        let note = "Everything sent and received through the proxy. Nov 16, Dec 11 and Dec 22 were recorded only in part. Both charts have the same scale.";
        charts += &bars("Claude tokens per day", note, &names, &of(|t| t.0), &off, Some(most));
        charts += &bars("Codex tokens per day", note, &names, &of(|t| t.1), &off, Some(most));
        // Until 7 days are recorded, start at the first recorded hour instead of drawing empty days.
        if let (Some(first), Some(last)) = (tokens.hours.keys().next(), tokens.hours.keys().last()) {
            let hours: Vec<i64> = (*first..=*last).step_by(3600).collect();
            let name = |hour: &i64, how: &str| local(*hour).map(|at| at.format(how).to_string()).unwrap_or_default();
            let names: Vec<(String, String)> = hours.iter().map(|hour| (name(hour, "%b %-d %H:00"), name(hour, "%a %b %-d %H:00"))).collect();
            let values: Vec<Option<f64>> = hours.iter().map(|hour| tokens.hours.get(hour).copied()).collect();
            let since = format!("Since {}.", name(first, "%b %-d %H:00"));
            charts += &bars("Velocity: tokens per minute, by hour", &format!("Claude and Codex together. {since}"), &names, &values, &[], None);
            if !tokens.agents.is_empty() {
                charts += &list("Tokens by agent", &format!("{since} The helpers an agent starts count for that agent."), &top_agents(&tokens.agents));
            }
            charts += &list("Tokens by model", &format!("{since} {:.0}% of all tokens were earlier text of a conversation, read again from the provider's cache.", tokens.cached * 100.0), &tokens.models);
        }
    }
    let now = Utc::now().with_timezone(&ZONE).format("%b %-d %H:%M");
    format!("<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Agents and tokens over time</title><style>{STYLE}</style><h1>Agents and tokens over time</h1><p>{} to {}. Pacific time; the last day is not over. Written {now}.</p>{charts}<details><summary>Table</summary><pre>{}</pre></details></html>\n", first.format("%b %-d %Y"), last.format("%b %-d %Y"), table(days, tokens))
}

/// `amh agent history`: the last `count` days (all when `None`); with `html`, write the page there too.
pub fn report(root: &Path, state_dir: &Path, usage: &Path, count: Option<i64>, html: Option<&Path>) -> Result<String, String> {
    let since = count.map_or(NaiveDate::MIN, |n| Utc::now().with_timezone(&ZONE).date_naive() - Duration::days(n.clamp(1, 100_000) - 1));
    let mut days = days(root, state_dir, since);
    let tokens = tokens(usage, since, Utc::now().timestamp())?;
    // A day may have tokens and no agent event; the page and the table show it both.
    for day in tokens.iter().flat_map(|tokens| tokens.days.keys()) {
        days.entry(*day).or_default();
    }
    let mut out = table(&days, tokens.as_ref());
    if let Some(path) = html {
        fs::write(path, page(&days, tokens.as_ref())).map_err(|e| format!("amh: cannot write {}: {e}", path.display()))?;
        out += &format!("chart: {}\n", path.display());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peak_on_the_last_day_is_not_cut_and_phones_get_their_own_drawing() {
        let names: Vec<(String, String)> = (1..=40).map(|d| (format!("D {d}"), format!("Day {d}"))).collect();
        let values: Vec<Option<f64>> = (1..=40).map(|d| Some(f64::from(d))).collect();
        let html = bars("T", "n", &names, &values, &[], None);
        for (class, width) in [("wide", 960), ("phone", 360)] {
            let svg = html.split("<svg ").find(|part| part.starts_with(&format!("class=\"{class}\""))).unwrap();
            assert!(svg.contains(&format!("viewBox=\"0 0 {width} 260\"")));
            let peak = svg.lines().find(|line| line.contains("class=\"peak\"")).unwrap();
            let x: f64 = peak.split("x=\"").nth(1).unwrap().split('"').next().unwrap().parse().unwrap();
            let right = if peak.contains("\"end\"") { x } else { x + 4.0 * 2.0 };
            assert!(right <= f64::from(width), "{peak}");
        }
        let long = bars("T", "n", &names, &values.iter().map(|v| v.map(|v| v * 1.234e6)).collect::<Vec<_>>(), &[], None);
        for peak in long.lines().filter(|line| line.contains("class=\"peak\"")) {
            assert!(peak.contains("text-anchor=\"end\""), "{peak}");
        }
    }

    #[test]
    fn agents_after_the_tenth_are_one_bar() {
        let agents: Vec<(Option<String>, f64)> = (0..12).map(|n| (Some(format!("t{n}.md")), f64::from(20 - n))).collect();
        let rows = top_agents(&agents);
        assert_eq!(rows.len(), 11);
        assert_eq!(rows[10], ("2 other agents".to_owned(), 10.0 + 9.0));
    }

    #[test]
    fn days_without_records_get_a_band() {
        let day = |text: &str| text.parse::<NaiveDate>().unwrap();
        let days = BTreeMap::from([(day("2026-11-01"), Day { agents: 1, ..Day::default() }), (day("2026-12-23"), Day { agents: 1, ..Day::default() })]);
        let used = Tokens { days: BTreeMap::from([(day("2026-11-16"), (5.0, 1.0)), (day("2026-12-22"), (5.0, 1.0))]), ..Tokens::default() };
        // 2 bands in each of 2 charts, each drawn twice; none where the agents are counted.
        assert_eq!(page(&days, Some(&used)).matches("class=\"off\"").count(), 2 * 2 * 2);
        assert_eq!(page(&days, None).matches("class=\"off\"").count(), 0);
    }

    #[test]
    fn counts_agents_per_day_and_keeps_samples() {
        let root = std::env::temp_dir().join(format!("amh-agent-history-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["archive/2026-11-01", "archive/2026-10-01", "amh_views"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let event = |time: &str, actor: &str, to: &str| format!("{}\n", json!({"time": time, "actor": actor, "kind": "message delivered", "data": {"to": to}}));
        fs::write(root.join("archive/2026-10-01/events.md"), event("2026-10-01T10:00:00Z", "omnigent://old", "")).unwrap();
        fs::write(
            root.join("archive/2026-11-01/events.md"),
            "# AMH events\n".to_owned()
                + &event("2026-11-01T10:05:00Z", "user:x", "omnigent://a")
                + &event("2026-11-01T10:50:00Z", "omnigent://a", "omnigent://b")
                + &event("2026-11-01T12:00:00Z", "omnigent://c", "retired")
                // The clock went back this night: these two hours are both 01:00 in California.
                + &event("2026-11-01T08:30:00Z", "omnigent://d", "omnigent://e")
                + &event("2026-11-01T09:30:00Z", "omnigent://f", "omnigent://g"),
        )
        .unwrap();
        // 04:00 UTC is still the day before in California.
        fs::write(root.join("amh_views/events.md"), event("2026-11-02T04:00:00Z", "omnigent://a", "") + &event("2026-11-02T00:30:00-08:00", "omnigent://a", "")).unwrap();
        let now = Utc::now().timestamp();
        sample(&root, ["running", "ready", "missing", "running"].into_iter(), now).unwrap();
        sample(&root, ["running"].into_iter(), now + 60).unwrap();
        assert_eq!(fs::read_to_string(root.join(SAMPLES)).unwrap().lines().count(), 1, "one sample per 5 minutes");
        sample(&root, ["ready"].into_iter(), now + 300).unwrap();
        fs::write(root.join(SAMPLES), "{\"t\":1793534400,\"running\":2}\nbroken\n{\"t\":1793534700,\"running\":5}\n").unwrap();
        let days = days(&root, &root, "2026-11-01".parse().unwrap());
        assert_eq!(days.len(), 2);
        assert_eq!(days[&"2026-11-01".parse().unwrap()], Day { agents: 7, busiest_hour: 2, running: Some((3.5, 5)) });
        assert_eq!(days[&"2026-11-02".parse().unwrap()], Day { agents: 1, busiest_hour: 1, running: None });
        let file = root.join("usage.sqlite");
        assert_eq!(tokens(&file, NaiveDate::MIN, 0), Ok(None));
        let db = rusqlite::Connection::open(&file).unwrap();
        db.execute_batch(
            "CREATE TABLE req(ts TEXT, provider TEXT, total INT, model TEXT, session_id TEXT, cache_read INT);
            INSERT INTO req VALUES ('2026-10-10T10:00:00Z', 'claude', 9, 'old', 's1', 9),
                ('2026-11-01T17:30:00.123456789-08:00', 'claude', 6000, 'opus', 's1', 3000), ('2026-11-02T01:40:00Z', 'codex', 1500000, 'gpt', 's2', 0),
                ('2026-11-02T02:10:00Z', 'claude', NULL, 'opus', 's1', NULL), ('2026-11-02T03:00:00Z', 'claude', 60, 'a<b', '', 0);",
        )
        .unwrap();
        // Now is 03:30: the hour 03 is still running.
        let used = tokens(&file, "2026-11-01".parse().unwrap(), 1_793_590_200).unwrap().unwrap();
        assert_eq!(used.days, BTreeMap::from([("2026-11-01".parse().unwrap(), (6060.0, 1_500_000.0))]), "03:00 UTC is still Nov 1 in California");
        assert_eq!(used.hours, BTreeMap::from([(1_793_581_200, 25100.0), (1_793_584_800, 0.0)]));
        assert_eq!(used.models, [("gpt".to_owned(), 1_500_000.0), ("opus".to_owned(), 6000.0), ("a<b".to_owned(), 60.0)]);
        assert_eq!(used.cached, 3000.0 / 1_506_060.0);
        assert_eq!(tokens(&file, NaiveDate::MIN, 1_793_590_200).unwrap().unwrap().days.len(), 2, "all days, from the first record on");
        db.execute_batch("INSERT INTO req VALUES ('2026-12-23T00:20:00Z', 'claude', 4900, 'opus', 's1', 0), ('2026-12-23T01:20:00Z', 'claude', 6000, 'opus', 's1', 0)").unwrap();
        let later = tokens(&file, "2026-12-01".parse().unwrap(), 1_798_000_000).unwrap().unwrap();
        assert_eq!(later.hours, BTreeMap::from([(1_797_984_000, 100.0), (1_797_987_600, 100.0)]), "the hour the collector came back had 49 minutes");
        assert!(report(&root, &root, &file, None, None).unwrap().contains("\n2026-12-22  "), "a day with tokens and no agent event has a row");
        db.execute_batch("DELETE FROM req WHERE ts > '2026-12'").unwrap();
        assert_eq!(used.agents, [], "no names are kept here");
        assert!(!page(&days, Some(&used)).contains("Tokens by agent"));
        db.execute_batch("CREATE TABLE agent_of(session_id TEXT PRIMARY KEY, agent TEXT, at INT); INSERT INTO agent_of VALUES ('s1', 'a.md', 0);").unwrap();
        let used = tokens(&file, "2026-11-01".parse().unwrap(), 1_793_590_200).unwrap().unwrap();
        assert_eq!(used.agents, [(None, 1_500_060.0), (Some("a.md".to_owned()), 6000.0)]);
        assert_eq!(top_agents(&used.agents), [("a".to_owned(), 6000.0), ("not known which".to_owned(), 1_500_060.0)]);
        assert!(page(&days, Some(&used)).contains("a&lt;b"));
        assert_eq!(page(&days, None).matches("<path").count(), 2 * 4);
        assert_eq!(page(&days, Some(&used)).matches("<path").count(), 2 * 7);
        assert!(table(&days, Some(&used)).contains("6.1 k    1.5 M"));
        assert!(page(&BTreeMap::new(), None).contains("No events"));
        fs::remove_dir_all(&root).unwrap();
    }
}
