//! How many agents were at work over time: a 5-minute sample the watcher keeps, plus daily counts read from amh's events since October.
// 🧑 "Also, I want to have stats in the future on how many agents had been running in the past and have some viz etc. Do efficiently"
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
};

const SAMPLES: &str = "agent-samples.jsonl";
const EVERY_S: i64 = 300;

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
    // The day folder is the event's UTC date.
    let mut files: Vec<PathBuf> = fs::read_dir(root.join("archive"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|dir| dir.file_name().to_str().and_then(|n| n.parse::<NaiveDate>().ok()).is_some_and(|day| day >= since))
        .map(|dir| dir.path().join("events.md"))
        .collect();
    files.push(root.join("amh_views/events.md"));
    let mut hours: BTreeMap<(NaiveDate, u32), BTreeSet<String>> = BTreeMap::new();
    for file in files.iter().filter_map(|path| fs::File::open(path).ok()) {
        for line in BufReader::new(file).lines().map_while(Result::ok).filter(|line| line.starts_with('{')) {
            let Ok(event) = serde_json::from_str::<Value>(&line) else { continue };
            let Some(at) = event["time"].as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok()) else { continue };
            let at = at.with_timezone(&Utc);
            if at.date_naive() < since {
                continue;
            }
            for who in agents_of(&event) {
                let seen = hours.entry((at.date_naive(), chrono::Timelike::hour(&at))).or_default();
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
        let at = sample["t"].as_i64().and_then(|t| DateTime::<Utc>::from_timestamp(t, 0));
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
    /// Per UTC day: (Claude, Codex) tokens, all kinds, cached input included.
    pub days: BTreeMap<NaiveDate, (f64, f64)>,
    /// Tokens per minute in each hour (Unix time of its start) of the last 14 days.
    pub hours: BTreeMap<i64, f64>,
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
    // `ts` carries a local offset; strftime turns it into UTC.
    let mut query = db
        .prepare("SELECT CAST(strftime('%s', ts) AS INTEGER) / 3600 AS hour, provider = 'claude', CAST(SUM(COALESCE(total, 0)) AS REAL) FROM req WHERE hour IS NOT NULL GROUP BY 1, 2")
        .map_err(fail)?;
    let rows = query
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<bool>>(1)?.unwrap_or(false), row.get::<_, f64>(2)?)))
        .map_err(fail)?;
    let mut out = Tokens::default();
    for row in rows {
        let (hour, claude, total) = row.map_err(fail)?;
        let Some(at) = DateTime::<Utc>::from_timestamp(hour * 3600, 0) else { continue };
        if at.date_naive() >= since {
            let day = out.days.entry(at.date_naive()).or_default();
            *(if claude { &mut day.0 } else { &mut day.1 }) += total;
        }
        // The hour now running is not over, so it has no rate yet.
        if hour * 3600 > now_s - 14 * 86400 && hour < now_s / 3600 {
            *out.hours.entry(hour * 3600).or_default() += total / 60.0;
        }
    }
    Ok(Some(out))
}

/// 1234567 as "1.2 M".
fn short(value: f64) -> String {
    let (value, unit) = [(1e9, " B"), (1e6, " M"), (1e3, " k")].into_iter().find(|(size, _)| value >= *size).map_or((value, ""), |(size, unit)| (value / size, unit));
    if value.fract() == 0.0 { format!("{value}{unit}") } else { format!("{value:.1}{unit}") }
}

/// The table with a bar per day.
pub fn table(days: &BTreeMap<NaiveDate, Day>, tokens: Option<&Tokens>) -> String {
    let most = days.values().map(|day| day.agents).max().unwrap_or(0).max(1);
    let mut out = String::from("day (UTC)   agents  busiest hour  running at once (mean, max)  tokens Claude    Codex\n");
    for (date, day) in days {
        let running = day.running.map_or("-".to_owned(), |(mean, max)| format!("{mean:.1}, {max}"));
        let used = |pick: fn(&(f64, f64)) -> f64| tokens.and_then(|t| t.days.get(date)).map(pick).filter(|n| *n > 0.0).map_or("-".to_owned(), short);
        let line = format!("{date}  {:>6}  {:>12}  {running:<27}  {:>13}  {:>7}  {}", day.agents, day.busiest_hour, used(|t| t.0), used(|t| t.1), "█".repeat((day.agents * 40).div_ceil(most)));
        out += line.trim_end();
        out += "\n";
    }
    out + "\nagents: distinct agents that ran an amh command or received a message that day. busiest hour: the same, within one hour.\nrunning at once: agents in the middle of a turn on this machine, sampled every 5 minutes (since Dec 23 2026); - means no samples.\ntokens: all requests through the proxy, cached input included; none were recorded from Dec 11 21:00 to Dec 23 00:11 UTC 2026.\n"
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
fn bars(title: &str, note: &str, dates: &[(String, String)], values: &[Option<f64>]) -> String {
    let [wide, phone] = [("wide", 960.0), ("phone", 360.0)].map(|(class, width)| drawing(class, width, title, dates, values));
    format!("<h2>{title}</h2><p>{note}</p>{wide}{phone}")
}

/// One drawing of a bar chart, `w` wide: a bar per slot, named by `(axis label, hover label)`; slots without a value stay empty.
#[allow(clippy::cast_precision_loss)]
fn drawing(class: &str, w: f64, title: &str, dates: &[(String, String)], values: &[Option<f64>]) -> String {
    const H: f64 = 260.0;
    const LEFT: f64 = 48.0;
    const TOP: f64 = 20.0;
    const BOTTOM: f64 = 28.0;
    let most = values.iter().flatten().fold(1.0_f64, |a, b| a.max(*b));
    let step = step(most);
    let top = (most / step).ceil() * step;
    let y = |v: f64| TOP + (H - TOP - BOTTOM) * (1.0 - v / top);
    let slot = (w - LEFT) / dates.len().max(1) as f64;
    let bar = (slot - 2.0).max(slot * 0.7).min(24.0);
    let mut svg = String::new();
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

const STYLE: &str = ":root{color-scheme:light dark;--bg:#fcfcfb;--ink:#0b0b0b;--soft:#52514e;--grid:#e1e0d9;--base:#c3c2b7;--bar:#2a78d6}@media(prefers-color-scheme:dark){:root{--bg:#1a1a19;--ink:#fff;--soft:#c3c2b7;--grid:#2c2c2a;--base:#383835;--bar:#3987e5}}body{background:var(--bg);color:var(--ink);font:15px/1.5 system-ui,sans-serif;max-width:960px;margin:24px auto;padding:0 16px}h1{font-size:22px;margin:0}h2{font-size:16px;margin:28px 0 0}p{color:var(--soft);margin:2px 0 8px}svg{width:100%;height:auto}.phone{display:none}@media(max-width:600px){.wide{display:none}.phone{display:block}}svg text{font-size:12px;fill:var(--soft)}svg .peak{fill:var(--ink);font-weight:600}.grid{stroke:var(--grid)}.base{stroke:var(--base)}.day path{fill:var(--bar)}.hit{fill:transparent}.day:hover path{opacity:.7}pre{overflow-x:auto;font-size:12px}";

/// A page with the charts and the table, needing no network.
pub fn page(days: &BTreeMap<NaiveDate, Day>, tokens: Option<&Tokens>) -> String {
    let (Some(first), Some(last)) = (days.keys().next(), days.keys().last()) else {
        return "<!doctype html><title>Agents over time</title><p>No events or samples yet.</p>".to_owned();
    };
    let dates: Vec<NaiveDate> = first.iter_days().take_while(|day| day <= last).collect();
    let names: Vec<(String, String)> = dates.iter().map(|day| (day.format("%b %-d").to_string(), day.format("%a %b %-d").to_string())).collect();
    #[allow(clippy::cast_precision_loss)]
    let of = |pick: &dyn Fn(&Day) -> Option<f64>| dates.iter().map(|date| days.get(date).and_then(pick)).collect::<Vec<_>>();
    #[allow(clippy::cast_precision_loss)]
    let mut charts = bars("Agents active per day", "Distinct agents that ran an amh command or received a message. UTC days; the last one is not over.", &names, &of(&|day| Some(day.agents as f64)))
        + &bars("Agents active in the day's busiest hour", "The closest the old records come to how many ran at the same time.", &names, &of(&|day| Some(day.busiest_hour as f64)));
    // One sampled day is no chart; the table has it.
    if days.values().filter(|day| day.running.is_some()).count() > 1 {
        #[allow(clippy::cast_precision_loss)]
        let highest = of(&|day| day.running.map(|(_, max)| max as f64));
        charts += &bars("Most agents running at once", "Agents in the middle of a turn on this machine, sampled every 5 minutes.", &names, &highest);
    }
    if let Some(tokens) = tokens {
        let of = |pick: fn(&(f64, f64)) -> f64| dates.iter().map(|day| tokens.days.get(day).map(pick)).collect::<Vec<_>>();
        let gap = "All requests through the proxy, cached input included. Nothing was recorded from Dec 11 to 22.";
        charts += &bars("Claude tokens per day", gap, &names, &of(|t| t.0));
        charts += &bars("Codex tokens per day", gap, &names, &of(|t| t.1));
        // Until 14 days are recorded, start at the first recorded hour instead of drawing empty days.
        if let (Some(first), Some(last)) = (tokens.hours.keys().next(), tokens.hours.keys().last()) {
            let hours: Vec<i64> = (*first..=*last).step_by(3600).collect();
            let name = |hour: &i64, how: &str| DateTime::<Utc>::from_timestamp(*hour, 0).map(|at| at.format(how).to_string()).unwrap_or_default();
            let names: Vec<(String, String)> = hours.iter().map(|hour| (name(hour, "%b %-d %H:00"), name(hour, "%a %b %-d %H:00"))).collect();
            let values: Vec<Option<f64>> = hours.iter().map(|hour| tokens.hours.get(hour).copied()).collect();
            charts += &bars("Velocity: tokens per minute, by hour", "Claude and Codex together, the last 14 days, UTC. Nothing was recorded from Dec 11 to 22.", &names, &values);
        }
    }
    format!("<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Agents over time</title><style>{STYLE}</style><h1>Agents over time</h1><p>{} to {}</p>{charts}<details><summary>Table</summary><pre>{}</pre></details></html>\n", first.format("%b %-d %Y"), last.format("%b %-d %Y"), table(days, tokens))
}

/// `amh agent history`: the last `count` days (all when `None`); with `html`, write the page there too.
pub fn report(root: &Path, state_dir: &Path, usage: &Path, count: Option<i64>, html: Option<&Path>) -> Result<String, String> {
    let since = count.map_or(NaiveDate::MIN, |n| Utc::now().date_naive() - Duration::days(n.clamp(1, 100_000) - 1));
    let days = days(root, state_dir, since);
    let tokens = tokens(usage, since, Utc::now().timestamp())?;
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
        let html = bars("T", "n", &names, &values);
        for (class, width) in [("wide", 960), ("phone", 360)] {
            let svg = html.split("<svg ").find(|part| part.starts_with(&format!("class=\"{class}\""))).unwrap();
            assert!(svg.contains(&format!("viewBox=\"0 0 {width} 260\"")));
            let peak = svg.lines().find(|line| line.contains("class=\"peak\"")).unwrap();
            let x: f64 = peak.split("x=\"").nth(1).unwrap().split('"').next().unwrap().parse().unwrap();
            let right = if peak.contains("\"end\"") { x } else { x + 4.0 * 2.0 };
            assert!(right <= f64::from(width), "{peak}");
        }
        let long = bars("T", "n", &names, &values.iter().map(|v| v.map(|v| v * 1.234e6)).collect::<Vec<_>>());
        for peak in long.lines().filter(|line| line.contains("class=\"peak\"")) {
            assert!(peak.contains("text-anchor=\"end\""), "{peak}");
        }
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
                + &event("2026-11-01T12:00:00Z", "omnigent://c", "retired"),
        )
        .unwrap();
        // 20:00 in California is the next day in UTC.
        fs::write(root.join("amh_views/events.md"), event("2026-11-01T20:00:00-08:00", "omnigent://a", "")).unwrap();
        let now = Utc::now().timestamp();
        sample(&root, ["running", "ready", "missing", "running"].into_iter(), now).unwrap();
        sample(&root, ["running"].into_iter(), now + 60).unwrap();
        assert_eq!(fs::read_to_string(root.join(SAMPLES)).unwrap().lines().count(), 1, "one sample per 5 minutes");
        sample(&root, ["ready"].into_iter(), now + 300).unwrap();
        fs::write(root.join(SAMPLES), "{\"t\":1793534400,\"running\":2}\nbroken\n{\"t\":1793534700,\"running\":5}\n").unwrap();
        let days = days(&root, &root, "2026-11-01".parse().unwrap());
        assert_eq!(days.len(), 2);
        assert_eq!(days[&"2026-11-01".parse().unwrap()], Day { agents: 3, busiest_hour: 2, running: Some((3.5, 5)) });
        assert_eq!(days[&"2026-11-02".parse().unwrap()], Day { agents: 1, busiest_hour: 1, running: None });
        let file = root.join("usage.sqlite");
        assert_eq!(tokens(&file, NaiveDate::MIN, 0), Ok(None));
        let db = rusqlite::Connection::open(&file).unwrap();
        db.execute_batch("CREATE TABLE req(ts TEXT, provider TEXT, total INT); INSERT INTO req VALUES ('2026-11-01T17:30:00.123456789-08:00', 'claude', 6000), ('2026-11-02T01:40:00Z', 'codex', 1500000), ('2026-11-02T02:10:00Z', 'claude', NULL), ('2026-11-02T03:00:00Z', 'claude', 60);").unwrap();
        // Now is 03:30: the hour 03 is still running.
        let used = tokens(&file, "2026-11-01".parse().unwrap(), 1_793_590_200).unwrap().unwrap();
        assert_eq!(used.days, BTreeMap::from([("2026-11-02".parse().unwrap(), (6060.0, 1_500_000.0))]), "17:30 in California is the next UTC day");
        assert_eq!(used.hours, BTreeMap::from([(1_793_581_200, 25100.0), (1_793_584_800, 0.0)]));
        assert_eq!(page(&days, None).matches("<path").count(), 2 * 4);
        assert_eq!(page(&days, Some(&used)).matches("<path").count(), 2 * 7);
        assert!(table(&days, Some(&used)).contains("6.1 k    1.5 M"));
        assert!(page(&BTreeMap::new(), None).contains("No events"));
        fs::remove_dir_all(&root).unwrap();
    }
}
