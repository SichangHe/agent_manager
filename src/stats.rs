//! Agent stats: one sample line per minute from the watcher, hourly rollups, a backfill from the action log and events, and the `amh stats` views.
// 🧑 "I want to have stats in the future on how many agents had been running in the past and have some viz etc. Do efficiently"

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::{Local, NaiveDate, TimeZone};
use serde_json::Value;

use crate::tasks::Task;

const HEADER: &str =
    "t,load1,active,busy,sessions,starts,fails,closes,tool,model,account,manager,quota";
/// The breakdowns of a row, in CSV order; `quota` holds used percent, the others agent counts.
pub const DIMS: [&str; 5] = ["tool", "model", "account", "manager", "quota"];
const QUOTA: usize = 4;
const KEEP_MINUTE_DAYS: i64 = 14;
const KEEP_HOUR_DAYS: i64 = 366;
const ACTIVE: [&str; 3] = ["running", "long_running", "blocked"];

/// One sample (a minute) or rollup (an hour). Counters (`starts`, `fails`, `closes`) are sums; the rest are averages, `quota` a maximum.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub t: i64,
    pub load1: Option<f64>,
    pub active: f64,
    pub busy: Option<f64>,
    pub sessions: Option<f64>,
    pub starts: f64,
    pub fails: f64,
    pub closes: f64,
    pub by: [BTreeMap<String, f64>; 5],
}

fn num(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn key(text: &str) -> String {
    text.replace([',', '|', ':', '\n'], "_")
}

impl Row {
    pub fn line(&self) -> String {
        let maybe = |value: Option<f64>| value.map(num).unwrap_or_default();
        let maps = self.by.iter().map(|map| {
            let pairs: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}:{}", key(k), num(*v)))
                .collect();
            pairs.join("|")
        });
        let fields = [
            self.t.to_string(),
            maybe(self.load1),
            num(self.active),
            maybe(self.busy),
            maybe(self.sessions),
            num(self.starts),
            num(self.fails),
            num(self.closes),
        ];
        fields.into_iter().chain(maps).collect::<Vec<_>>().join(",")
    }

    pub fn parse(line: &str) -> Option<Self> {
        let fields: Vec<&str> = line.split(',').collect();
        if fields.len() != 13 {
            return None;
        }
        let maybe = |text: &str| text.parse::<f64>().ok();
        let mut row = Self {
            t: fields[0].parse().ok()?,
            load1: maybe(fields[1]),
            active: maybe(fields[2])?,
            busy: maybe(fields[3]),
            sessions: maybe(fields[4]),
            starts: maybe(fields[5])?,
            fails: maybe(fields[6])?,
            closes: maybe(fields[7])?,
            by: Default::default(),
        };
        for (map, text) in row.by.iter_mut().zip(&fields[8..]) {
            for pair in text.split('|').filter(|pair| !pair.is_empty()) {
                let (k, v) = pair.rsplit_once(':')?;
                map.insert(k.to_owned(), v.parse().ok()?);
            }
        }
        Some(row)
    }
}

/// Merge rows into one row per `span_s`: counters summed, gauges averaged over the rows, `quota` maximal.
pub fn rollup(rows: &[Row], span_s: i64) -> Vec<Row> {
    let mut groups: BTreeMap<i64, Vec<&Row>> = BTreeMap::new();
    for row in rows {
        groups
            .entry(row.t.div_euclid(span_s) * span_s)
            .or_default()
            .push(row);
    }
    let merge = |t: i64, group: &[&Row]| {
        let n = group.len() as f64;
        let mean = |pick: fn(&Row) -> Option<f64>| {
            let seen: Vec<f64> = group.iter().filter_map(|row| pick(row)).collect();
            (!seen.is_empty()).then(|| seen.iter().sum::<f64>() / seen.len() as f64)
        };
        let mut merged = Row {
            t,
            load1: mean(|row| row.load1),
            active: group.iter().map(|row| row.active).sum::<f64>() / n,
            busy: mean(|row| row.busy),
            sessions: mean(|row| row.sessions),
            starts: group.iter().map(|row| row.starts).sum(),
            fails: group.iter().map(|row| row.fails).sum(),
            closes: group.iter().map(|row| row.closes).sum(),
            by: Default::default(),
        };
        for row in group {
            for (dim, map) in row.by.iter().enumerate() {
                for (k, v) in map {
                    let slot = merged.by[dim].entry(k.clone()).or_default();
                    *slot = if dim == QUOTA {
                        slot.max(*v)
                    } else {
                        *slot + v
                    };
                }
            }
        }
        for map in &mut merged.by[..QUOTA] {
            map.values_mut().for_each(|v| *v /= n);
        }
        merged
    };
    groups.iter().map(|(t, group)| merge(*t, group)).collect()
}

/// What amh did, as read from one line of `amh-actions.log`.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Start {
        t: i64,
        task: String,
        ok: bool,
        tool: String,
        model: String,
        account: String,
        manager: String,
    },
    Close {
        t: i64,
        task: String,
    },
    Status {
        t: i64,
        task: String,
        address: String,
        active: bool,
    },
}

impl Act {
    fn t(&self) -> i64 {
        match self {
            Self::Start { t, .. } | Self::Close { t, .. } | Self::Status { t, .. } => *t,
        }
    }
}

fn local_epoch(text: &str) -> Option<i64> {
    let naive = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").ok()?;
    Some(naive.and_local_timezone(Local).earliest()?.timestamp())
}

/// A start, replace, rotate, or close from a line `DATE TIME ACTOR OUTCOME JSON`; `None` for anything else, including `detached` (its child logs the exit).
pub fn parse_action(line: &str) -> Option<Act> {
    if !line.contains("\"action\":\"start\"")
        && !line.contains("\"action\":\"close\"")
        && !line.contains("\"action\":\"replace\"")
        && !line.contains("\"action\":\"rotate\"")
    {
        return None;
    }
    let mut parts = line.splitn(5, ' ');
    let (date, time, _actor, outcome) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let code = outcome.strip_prefix("exit=")?;
    let values: Value = serde_json::from_str(parts.next()?).ok()?;
    let t = local_epoch(&format!("{date} {time}"))?;
    let text = |key: &str| {
        values[key]
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let task = text("task").or_else(|| text("who"))?;
    match (values["group"].as_str()?, values["action"].as_str()?) {
        ("task", "start") | ("agent", "replace") | ("manager", "rotate") => Some(Act::Start {
            t,
            task,
            ok: code == "0",
            tool: text("tool").unwrap_or_else(|| "default".into()),
            model: text("model").unwrap_or_else(|| "default".into()),
            account: text("account").unwrap_or_else(|| "default".into()),
            manager: text("manager").unwrap_or_default(),
        }),
        ("task", "close") if code == "0" => Some(Act::Close { t, task }),
        _ => None,
    }
}

/// An `agent record changed` event: its RFC 3339 time, task, and data JSON.
pub fn parse_status(time: &str, task: &str, data: &str) -> Option<Act> {
    let data: Value = serde_json::from_str(data).ok()?;
    Some(Act::Status {
        t: chrono::DateTime::parse_from_rfc3339(time).ok()?.timestamp(),
        task: task.to_owned(),
        address: data["address"].as_str().unwrap_or_default().to_owned(),
        active: ACTIVE.contains(&data["status"].as_str()?),
    })
}

#[derive(Clone, Default)]
struct Attrs {
    tool: String,
    model: String,
    account: String,
    manager: String,
}

/// The history replayed in time order: which tasks are active and what each last ran with.
#[derive(Default)]
pub struct Replay {
    attrs: BTreeMap<String, Attrs>,
    active: BTreeSet<String>,
    names: BTreeMap<String, String>,
}

impl Replay {
    fn apply(&mut self, act: &Act, row: &mut Row) {
        match act {
            Act::Start { ok: false, .. } => row.fails += 1.0,
            Act::Start {
                task,
                tool,
                model,
                account,
                manager,
                ..
            } => {
                row.starts += 1.0;
                self.active.insert(task.clone());
                let attrs = Attrs {
                    tool: tool.clone(),
                    model: model.clone(),
                    account: account.clone(),
                    manager: manager.clone(),
                };
                self.attrs.insert(task.clone(), attrs);
            }
            Act::Close { task, .. } => {
                row.closes += 1.0;
                self.active.remove(task);
            }
            Act::Status {
                task,
                address,
                active,
                ..
            } => {
                if !address.is_empty() {
                    self.names.insert(address.clone(), task.clone());
                }
                if *active {
                    self.active.insert(task.clone());
                } else {
                    self.active.remove(task);
                }
            }
        }
    }

    fn manager_name(&self, address: &str) -> String {
        match self.names.get(address) {
            Some(name) => name.strip_suffix(".md").unwrap_or(name).to_owned(),
            None if address.is_empty() => "none".to_owned(),
            None => address
                .rsplit('/')
                .next()
                .unwrap_or(address)
                .chars()
                .take(8)
                .collect(),
        }
    }

    fn model(&self, task: &str) -> String {
        self.attrs
            .get(task)
            .map_or_else(|| "default".to_owned(), |attrs| attrs.model.clone())
    }

    fn snapshot(&self, t: i64) -> Row {
        let mut row = Row {
            t,
            active: self.active.len() as f64,
            ..Row::default()
        };
        for task in &self.active {
            let attrs = self.attrs.get(task).cloned().unwrap_or_default();
            let values = [
                attrs.tool,
                attrs.model,
                attrs.account,
                self.manager_name(&attrs.manager),
            ];
            for (dim, value) in values.into_iter().enumerate() {
                let value = if value.is_empty() {
                    "default".to_owned()
                } else {
                    value
                };
                *row.by[dim].entry(value).or_default() += 1.0;
            }
        }
        row
    }
}

/// Hourly rows replayed from `acts` (sorted by time) and per-hour quota maxima, for `[from_t, to_t)`; minutes before `from_t` only build state.
pub fn backfill_rows(
    acts: &[Act],
    quota: &BTreeMap<i64, BTreeMap<String, f64>>,
    from_t: i64,
    to_t: i64,
) -> Vec<Row> {
    let mut replay = Replay::default();
    let mut minutes = Vec::new();
    let mut next = acts.iter().peekable();
    let Some(first) = acts.first() else {
        return Vec::new();
    };
    let mut minute = first.t().div_euclid(60) * 60;
    while minute < to_t {
        let mut counted = Row::default();
        while let Some(act) = next.next_if(|act| act.t() < minute + 60) {
            replay.apply(act, &mut counted);
        }
        if minute >= from_t {
            minutes.push(Row {
                starts: counted.starts,
                fails: counted.fails,
                closes: counted.closes,
                ..replay.snapshot(minute)
            });
        }
        minute += 60;
    }
    let mut hours = rollup(&minutes, 3600);
    for row in &mut hours {
        if let Some(used) = quota.get(&row.t) {
            row.by[QUOTA] = used.clone();
        }
    }
    hours
}

/// Per principal, the largest used percent over its windows in one quota sample; `None` without windows.
pub fn quota_used(sample: &Value) -> Option<(String, f64)> {
    let used = sample["windows"]
        .as_array()?
        .iter()
        .filter_map(|window| window["used_pct"].as_f64())
        .reduce(f64::max)?;
    let principal = sample["principal"].as_str()?;
    let short = principal.split('@').next().unwrap_or(principal);
    Some((short.trim_end_matches(".json").to_owned(), used))
}

fn day_of(t: i64) -> Option<NaiveDate> {
    Local
        .timestamp_opt(t, 0)
        .earliest()
        .map(|at| at.date_naive())
}

fn day_start(day: NaiveDate) -> i64 {
    day.and_hms_opt(0, 0, 0)
        .and_then(|at| at.and_local_timezone(Local).earliest())
        .map_or(0, |at| at.timestamp())
}

fn file(dir: &Path, kind: &str, day: NaiveDate) -> PathBuf {
    dir.join(format!("{kind}-{day}.csv"))
}

fn write_rows(path: &Path, rows: &[Row]) -> Result<(), String> {
    let text: String = std::iter::once(HEADER.to_owned())
        .chain(rows.iter().map(Row::line))
        .map(|line| line + "\n")
        .collect();
    fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn read_rows(path: &Path) -> Vec<Row> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(Row::parse)
        .collect()
}

/// The days that have a file of `kind` in `dir`.
fn days(dir: &Path, kind: &str) -> BTreeSet<NaiveDate> {
    let names = fs::read_dir(dir).into_iter().flatten().flatten();
    names
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let day = name
                .strip_prefix(kind)?
                .strip_prefix('-')?
                .strip_suffix(".csv")?;
            NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()
        })
        .collect()
}

/// Roll finished minute files up into hour files, then drop minute files older than 14 days and hour files older than a year.
pub fn maintain(dir: &Path, today: NaiveDate) -> Result<(), String> {
    let hours = days(dir, "hour");
    for day in days(dir, "min") {
        let age = (today - day).num_days();
        if day < today && !hours.contains(&day) {
            write_rows(
                &file(dir, "hour", day),
                &rollup(&read_rows(&file(dir, "min", day)), 3600),
            )?;
        }
        if age > KEEP_MINUTE_DAYS {
            fs::remove_file(file(dir, "min", day)).map_err(|e| e.to_string())?;
        }
    }
    for day in hours
        .into_iter()
        .filter(|day| (today - *day).num_days() > KEEP_HOUR_DAYS)
    {
        fs::remove_file(file(dir, "hour", day)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Rows of `[from_t, to_t)`: hour files where present, else minute files, rolled up per hour when `hourly`.
pub fn load(dir: &Path, from_t: i64, to_t: i64, hourly: bool) -> Vec<Row> {
    let (Some(first), Some(last)) = (day_of(from_t), day_of(to_t)) else {
        return Vec::new();
    };
    let hours = days(dir, "hour");
    let mut rows = Vec::new();
    for day in first.iter_days().take_while(|day| *day <= last) {
        let minutes = file(dir, "min", day);
        let day_rows = match (hourly, hours.contains(&day)) {
            (true, true) => read_rows(&file(dir, "hour", day)),
            (true, false) => rollup(&read_rows(&minutes), 3600),
            (false, _) if minutes.exists() => read_rows(&minutes),
            (false, true) => read_rows(&file(dir, "hour", day)),
            (false, false) => Vec::new(),
        };
        rows.extend(
            day_rows
                .into_iter()
                .filter(|row| (from_t..to_t).contains(&row.t)),
        );
    }
    rows
}

/// The watcher's sampler: follows `amh-actions.log` for starts, failures, closes, and each task's model, and writes one row a minute.
pub struct Sampler {
    state_dir: PathBuf,
    dir: PathBuf,
    offset: u64,
    replay: Replay,
    counted: Row,
    day: Option<NaiveDate>,
    html_at: i64,
    spent_ms: f64,
    n_samples: u32,
}

fn read_acts(path: &Path, offset: u64) -> (Vec<Act>, u64) {
    let Ok(mut log) = fs::File::open(path) else {
        return (Vec::new(), offset);
    };
    let len = log.metadata().map_or(0, |meta| meta.len());
    let from = if len < offset { 0 } else { offset };
    let mut bytes = Vec::new();
    if log
        .seek(SeekFrom::Start(from))
        .and_then(|_| log.read_to_end(&mut bytes))
        .is_err()
    {
        return (Vec::new(), offset);
    }
    let whole = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    let text = String::from_utf8_lossy(&bytes[..whole]);
    (
        text.lines().filter_map(parse_action).collect(),
        from + whole as u64,
    )
}

fn read_events(state_dir: &Path) -> Vec<Act> {
    let jsonl = fs::read_to_string(state_dir.join("amh-events.jsonl")).unwrap_or_default();
    let mut acts: Vec<Act> = jsonl
        .lines()
        .filter(|line| line.contains("agent record changed"))
        .filter_map(|line| {
            let event: Value = serde_json::from_str(line).ok()?;
            parse_status(
                event["time"].as_str()?,
                event["subject"].as_str()?,
                &event["data"].to_string(),
            )
        })
        .collect();
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    if let Ok(db) = rusqlite::Connection::open_with_flags(state_dir.join("amh.sqlite3"), flags) {
        let query = "SELECT time, subject, data FROM events WHERE kind = 'agent record changed'";
        if let Ok(mut statement) = db.prepare(query) {
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            });
            acts.extend(
                rows.into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|(time, task, data)| parse_status(&time, &task, &data)),
            );
        }
    }
    acts
}

fn read_quota(state_dir: &Path) -> BTreeMap<i64, BTreeMap<String, f64>> {
    let mut hours: BTreeMap<i64, BTreeMap<String, f64>> = BTreeMap::new();
    let text = fs::read_to_string(state_dir.join("quota-events.jsonl")).unwrap_or_default();
    for line in text.lines().filter(|line| line.starts_with("{\"sample\"")) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let (Some(t), Some((who, used))) = (event["t"].as_i64(), quota_used(&event["sample"])) {
            let slot = hours
                .entry(t.div_euclid(3600) * 3600)
                .or_default()
                .entry(who)
                .or_default();
            *slot = slot.max(used);
        }
    }
    hours
}

fn load1() -> Option<f64> {
    fs::read_to_string("/proc/loadavg")
        .ok()?
        .split(' ')
        .next()?
        .parse()
        .ok()
}

impl Sampler {
    /// Read the whole action log once for each task's model, and backfill hour files for days before the first minute file.
    pub fn open(state_dir: &Path) -> Result<Self, String> {
        let dir = state_dir.join("stats");
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let (mut acts, offset) = read_acts(&state_dir.join("amh-actions.log"), 0);
        acts.extend(read_events(state_dir));
        acts.sort_by_key(Act::t);
        let mut replay = Replay::default();
        for act in &acts {
            replay.apply(act, &mut Row::default());
        }
        let sampled = days(&dir, "min")
            .into_iter()
            .next()
            .or_else(|| day_of(chrono::Utc::now().timestamp()));
        if let (Some(first_sampled), Some(first)) =
            (sampled, acts.first().and_then(|act| day_of(act.t())))
        {
            let done = days(&dir, "hour");
            let missing: Vec<NaiveDate> = first
                .iter_days()
                .take_while(|day| *day < first_sampled)
                .filter(|day| !done.contains(day))
                .collect();
            if let (Some(from), Some(to)) = (missing.first(), missing.last()) {
                let rows = backfill_rows(
                    &acts,
                    &read_quota(state_dir),
                    day_start(*from),
                    day_start(*to + chrono::Days::new(1)),
                );
                for day in missing {
                    let day_rows: Vec<Row> = rows
                        .iter()
                        .filter(|row| day_of(row.t) == Some(day))
                        .cloned()
                        .collect();
                    write_rows(&file(&dir, "hour", day), &day_rows)?;
                }
            }
        }
        Ok(Self {
            state_dir: state_dir.to_owned(),
            dir,
            offset,
            replay,
            counted: Row::default(),
            day: None,
            html_at: 0,
            spent_ms: 0.0,
            n_samples: 0,
        })
    }

    /// Append the sample at `t` for the active `tasks`, with `status` of an address from the watcher's scan; roll up on a new day and redraw the page every 15 min. Returns a line to log once an hour.
    pub fn sample(
        &mut self,
        t: i64,
        tasks: &[Task],
        status: impl Fn(&str) -> &'static str,
    ) -> Result<Option<String>, String> {
        let began = std::time::Instant::now();
        let (acts, offset) = read_acts(&self.state_dir.join("amh-actions.log"), self.offset);
        self.offset = offset;
        for act in &acts {
            self.replay.apply(act, &mut self.counted);
        }
        let names: BTreeMap<&str, &str> = tasks
            .iter()
            .map(|task| (task.address(), task.tag()))
            .collect();
        let mut row = Row {
            t,
            load1: load1(),
            active: tasks.len() as f64,
            busy: Some(0.0),
            sessions: Some(0.0),
            ..std::mem::take(&mut self.counted)
        };
        for task in tasks {
            let state = status(task.address());
            *row.busy.get_or_insert(0.0) += f64::from(u8::from(state == "running"));
            *row.sessions.get_or_insert(0.0) += f64::from(u8::from(state != "missing"));
            let manager = task.field("managerat").unwrap_or_default();
            let values = [
                task.field("tool").unwrap_or("default").to_owned(),
                self.replay.model(&task.name),
                task.field("account").unwrap_or("default").to_owned(),
                names.get(manager).map_or_else(
                    || self.replay.manager_name(manager),
                    |name| (*name).to_owned(),
                ),
            ];
            for (dim, value) in values.into_iter().enumerate() {
                *row.by[dim].entry(value).or_default() += 1.0;
            }
        }
        if let Ok(text) = fs::read_to_string(self.state_dir.join("quota-snapshot.json"))
            && let Ok(snapshot) = serde_json::from_str::<Value>(&text)
        {
            row.by[QUOTA] = snapshot["buckets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(quota_used)
                .collect();
        }
        let today = day_of(t).ok_or("bad sample time")?;
        let path = file(&self.dir, "min", today);
        let mut out = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        let header = if out.metadata().map_or(0, |meta| meta.len()) == 0 {
            format!("{HEADER}\n")
        } else {
            String::new()
        };
        out.write_all(format!("{header}{}\n", row.line()).as_bytes())
            .map_err(|e| e.to_string())?;
        if self.day != Some(today) {
            maintain(&self.dir, today)?;
            self.day = Some(today);
        }
        if t - self.html_at >= 900 {
            self.html_at = t;
            let html = html(
                &load(&self.dir, t - 14 * 86400, t + 60, true),
                "last 14 days, hourly",
            );
            fs::write(self.dir.join("stats.html"), html).map_err(|e| e.to_string())?;
        }
        self.spent_ms += began.elapsed().as_secs_f64() * 1000.0;
        self.n_samples += 1;
        let report = (self.n_samples >= 60).then(|| {
            format!(
                "stats: {} samples took {:.0} ms in all",
                self.n_samples, self.spent_ms
            )
        });
        if report.is_some() {
            (self.spent_ms, self.n_samples) = (0.0, 0);
        }
        Ok(report)
    }
}

const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// `values` squeezed into at most `width` buckets (bucket means), drawn with block characters scaled to the maximum.
pub fn sparkline(values: &[f64], width: usize) -> String {
    let per = values.len().div_ceil(width.max(1)).max(1);
    let means: Vec<f64> = values
        .chunks(per)
        .map(|chunk| chunk.iter().sum::<f64>() / chunk.len() as f64)
        .collect();
    let top = means.iter().copied().fold(0.0, f64::max);
    let bar = |value: f64| {
        if top <= 0.0 {
            BARS[0]
        } else {
            BARS[((value / top) * 7.0).round() as usize]
        }
    };
    means.into_iter().map(bar).collect()
}

/// Keys of dimension `dim` ordered by their average over `rows`, largest first.
fn ranked(rows: &[Row], dim: usize) -> Vec<(String, f64)> {
    let mut sums: BTreeMap<&str, f64> = BTreeMap::new();
    for row in rows {
        for (k, v) in &row.by[dim] {
            let slot = sums.entry(k).or_default();
            *slot = if dim == QUOTA { *v } else { *slot + v };
        }
    }
    let n = if dim == QUOTA {
        1.0
    } else {
        rows.len().max(1) as f64
    };
    let mut ranked: Vec<(String, f64)> = sums
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v / n))
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    ranked
}

/// The `amh stats` text: sparklines of the totals and the largest keys of each breakdown.
pub fn summary(rows: &[Row], span: &str) -> String {
    let Some(last) = rows.last() else {
        return format!("no stats for {span} yet\n");
    };
    let mut out = format!("agents, {span}, {} points\n", rows.len());
    type Pick = fn(&Row) -> Option<f64>;
    let series: [(&str, bool, Pick); 7] = [
        ("active", false, |row| Some(row.active)),
        ("busy", false, |row| row.busy),
        ("sessions", false, |row| row.sessions),
        ("starts", true, |row| Some(row.starts)),
        ("fails", true, |row| Some(row.fails)),
        ("closes", true, |row| Some(row.closes)),
        ("load1", false, |row| row.load1),
    ];
    for (name, counter, pick) in series {
        let values: Vec<f64> = rows.iter().map(|row| pick(row).unwrap_or(0.0)).collect();
        let (max, total) = (
            values.iter().copied().fold(0.0, f64::max),
            values.iter().sum::<f64>(),
        );
        let tail = if counter {
            format!("total {}", num(total))
        } else {
            format!(
                "now {} max {}",
                pick(last).map_or("-".into(), num),
                num(max)
            )
        };
        out += &format!("{name:<8} {} {tail}\n", sparkline(&values, 60));
    }
    for (dim, name) in DIMS.iter().enumerate() {
        let top: Vec<String> = ranked(rows, dim)
            .into_iter()
            .take(8)
            .map(|(k, v)| format!("{k} {}", num(v)))
            .collect();
        let what = if dim == QUOTA {
            "latest used %"
        } else {
            "mean agents"
        };
        out += &format!("{name} ({what}): {}\n", top.join(", "));
    }
    out
}

const COLORS: [&str; 8] = [
    "#2a6fdb", "#e0782b", "#2e9d5b", "#c43d5a", "#8a5cd1", "#1f9fb0", "#b8902a", "#7a7f87",
];

fn chart(title: &str, ts: &[i64], series: &[(String, Vec<f64>)]) -> String {
    let (w, h, pad) = (900.0, 220.0, 36.0);
    let (t0, t1) = (
        ts.first().copied().unwrap_or(0),
        ts.last()
            .copied()
            .unwrap_or(1)
            .max(ts.first().copied().unwrap_or(0) + 1),
    );
    let top = series
        .iter()
        .flat_map(|(_, values)| values.iter().copied())
        .fold(1.0, f64::max);
    let x = |t: i64| pad + (t - t0) as f64 / (t1 - t0) as f64 * (w - 2.0 * pad);
    let y = |v: f64| h - pad - v / top * (h - 2.0 * pad);
    let mut svg = format!(
        "<h2>{title}</h2><svg viewBox=\"0 0 {w} {h}\" role=\"img\"><line x1=\"{pad}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" class=\"axis\"/><text x=\"2\" y=\"{}\">{}</text><text x=\"2\" y=\"{}\">0</text>",
        h - pad,
        w - pad,
        h - pad,
        pad,
        num(top),
        h - pad
    );
    for (at, align) in [(t0, "start"), (t1, "end")] {
        let when = Local
            .timestamp_opt(at, 0)
            .earliest()
            .map(|at| at.format("%m-%d %H:%M").to_string())
            .unwrap_or_default();
        svg += &format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"{align}\">{when}</text>",
            x(at),
            h - 8.0
        );
    }
    let mut legend = String::new();
    for ((name, values), color) in series.iter().zip(COLORS.iter().cycle()) {
        let points: Vec<String> = ts
            .iter()
            .zip(values)
            .map(|(t, v)| format!("{:.1},{:.1}", x(*t), y(*v)))
            .collect();
        svg += &format!(
            "<polyline fill=\"none\" stroke=\"{color}\" stroke-width=\"1.6\" points=\"{}\"><title>{name}</title></polyline>",
            points.join(" ")
        );
        legend += &format!("<span><i style=\"background:{color}\"></i>{name}</span>");
    }
    format!("{svg}</svg><div class=\"legend\">{legend}</div>")
}

/// A self-contained page of line charts (inline SVG): totals, starts and failures, each breakdown's top keys, quota, and load.
pub fn html(rows: &[Row], span: &str) -> String {
    let ts: Vec<i64> = rows.iter().map(|row| row.t).collect();
    let pick = |name: &str, f: &dyn Fn(&Row) -> f64| {
        (name.to_owned(), rows.iter().map(f).collect::<Vec<f64>>())
    };
    let mut body = chart(
        "Agents",
        &ts,
        &[
            pick("active", &|row| row.active),
            pick("busy", &|row| row.busy.unwrap_or(0.0)),
            pick("sessions", &|row| row.sessions.unwrap_or(0.0)),
        ],
    );
    body += &chart(
        "Starts and failures",
        &ts,
        &[
            pick("starts", &|row| row.starts),
            pick("fails", &|row| row.fails),
            pick("closes", &|row| row.closes),
        ],
    );
    for (dim, name) in DIMS.iter().enumerate() {
        let top: Vec<(String, Vec<f64>)> = ranked(rows, dim)
            .into_iter()
            .take(8)
            .map(|(k, _)| pick(&k, &|row| row.by[dim].get(&k).copied().unwrap_or(0.0)))
            .collect();
        body += &chart(
            &if dim == QUOTA {
                "Quota used %".to_owned()
            } else {
                format!("Agents by {name}")
            },
            &ts,
            &top,
        );
    }
    body += &chart(
        "Load average (1 min)",
        &ts,
        &[pick("load1", &|row| row.load1.unwrap_or(0.0))],
    );
    let made = Local::now().format("%Y-%m-%d %H:%M");
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>amh agent stats</title><style>\
:root{{--bg:#fff;--fg:#222;--muted:#777}}@media (prefers-color-scheme:dark){{:root{{--bg:#16181c;--fg:#ddd;--muted:#888}}}}\
body{{background:var(--bg);color:var(--fg);font:14px system-ui,sans-serif;max-width:940px;margin:0 auto;padding:16px}}\
svg{{width:100%;height:auto}}svg text{{fill:var(--muted);font-size:11px}}.axis{{stroke:var(--muted)}}h2{{font-size:15px;margin:22px 0 4px}}\
.legend span{{margin-right:12px;white-space:nowrap}}.legend i{{display:inline-block;width:10px;height:10px;margin-right:4px}}</style></head>\
<body><h1>amh agent stats</h1><p>{span}; {} points; made {made}</p>{body}</body></html>\n",
        rows.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("amh-stats-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    const LOG: &str = "\
2026-10-04 13:00:10 omnigent://m exit=0 {\"action\":\"start\",\"group\":\"task\",\"manager\":\"omnigent://m\",\"model\":\"opus\",\"task\":\"a.md\",\"tool\":\"claude\"}
2026-10-04 13:00:20 omnigent://m detached {\"action\":\"start\",\"group\":\"task\",\"task\":\"b.md\",\"tool\":\"codex\"}
2026-10-04 13:01:00 omnigent://m exit=1 {\"action\":\"start\",\"group\":\"task\",\"task\":\"b.md\",\"tool\":\"codex\"}
2026-10-04 13:30:00 omnigent://m exit=0 {\"action\":\"start\",\"account\":\"x\",\"group\":\"task\",\"model\":null,\"task\":\"b.md\",\"tool\":\"codex\"}
2026-10-04 13:30:00 omnigent://m exit=0 {\"action\":\"status\",\"group\":\"agent\",\"who\":\"b.md\"}
2026-10-04 14:00:00 omnigent://m exit=0 {\"action\":\"close\",\"group\":\"task\",\"task\":\"a.md\"}
2026-10-04 14:10:00 terminal:1 exit=0 {\"action\":\"rotate\",\"group\":\"manager\",\"model\":null,\"tool\":\"codex\",\"who\":\"m.md\"}
";

    #[test]
    fn row_round_trips() {
        let mut row = Row {
            t: 60,
            load1: Some(1.5),
            active: 3.0,
            busy: None,
            sessions: Some(2.0),
            starts: 1.0,
            ..Row::default()
        };
        row.by[1].insert("claude,opus:x".into(), 2.0);
        row.by[QUOTA].insert("acct".into(), 99.5);
        let back = Row::parse(&row.line());
        row.by[1] = BTreeMap::from([("claude_opus_x".into(), 2.0)]);
        assert_eq!(back, Some(row));
        assert_eq!(Row::parse(HEADER), None);
    }

    #[test]
    fn parses_actions_and_replays_hours() {
        let acts: Vec<Act> = LOG.lines().filter_map(parse_action).collect();
        assert_eq!(acts.len(), 5, "{acts:?}");
        assert!(matches!(&acts[1], Act::Start { ok: false, .. }));
        let start = local_epoch("2026-10-04 13:00:00").unwrap_or_default();
        let done = parse_status(
            "2026-10-04T14:30:00-07:00",
            "m.md",
            r#"{"address":"omnigent://m","status":"done"}"#,
        );
        assert!(matches!(&done, Some(Act::Status { active: false, .. })));
        let mut events = acts.clone();
        events.push(Act::Status {
            t: start + 5400,
            task: "m.md".into(),
            address: "omnigent://m".into(),
            active: false,
        });
        events.sort_by_key(Act::t);
        let quota = BTreeMap::from([(start, BTreeMap::from([("acct".to_owned(), 40.0)]))]);
        let hours = backfill_rows(&events, &quota, start, start + 2 * 3600);
        assert_eq!(hours.len(), 2);
        let (first, second) = (&hours[0], &hours[1]);
        assert_eq!((first.starts, first.fails, first.closes), (2.0, 1.0, 0.0));
        assert_eq!(first.by[QUOTA].get("acct"), Some(&40.0));
        assert_eq!(first.by[1].get("opus"), Some(&1.0));
        assert_eq!(first.by[3].get("m"), Some(&1.0));
        assert_eq!(first.by[2].get("x"), Some(&0.5));
        assert_eq!(second.by[0].get("codex"), Some(&(80.0 / 60.0)));
        assert_eq!((second.starts, second.closes), (1.0, 1.0));
    }

    #[test]
    fn sampler_backfills_samples_rolls_up_and_prunes() -> Result<(), String> {
        let state = state_dir("sampler");
        fs::create_dir_all(state.join("stats")).map_err(|e| e.to_string())?;
        fs::write(state.join("amh-actions.log"), LOG).map_err(|e| e.to_string())?;
        fs::write(state.join("quota-snapshot.json"), r#"{"buckets":[{"principal":"claude:claude-1-me@x.json","windows":[{"used_pct":30.0},{"used_pct":70.0}]},{"principal":"codex:q","windows":[]}]}"#).map_err(|e| e.to_string())?;
        let today = day_of(chrono::Utc::now().timestamp()).ok_or("no day")?;
        let old = today - chrono::Days::new(20);
        let dir = state.join("stats");
        write_rows(
            &file(&dir, "min", old),
            &[Row {
                t: day_start(old) + 60,
                active: 2.0,
                ..Row::default()
            }],
        )?;
        let mut sampler = Sampler::open(&state)?;
        assert!(
            file(
                &dir,
                "hour",
                NaiveDate::from_ymd_opt(2026, 10, 4).ok_or("date")?
            )
            .exists()
        );
        assert!(
            !file(&dir, "hour", old).exists(),
            "backfill stops before the first minute file"
        );
        let text = "---\nversion: v1.0.0\nstatus: running\nrunat: omnigent://b\ntool: codex\naccount: x\nmanagerat: omnigent://m\n---\n";
        let task = Task::parse("b.md", text)?;
        fs::write(state.join("amh-actions.log"), format!("{LOG}2026-11-01 10:00:00 omnigent://m exit=0 {{\"action\":\"start\",\"group\":\"task\",\"model\":\"luna\",\"task\":\"b.md\",\"tool\":\"codex\"}}\n")).map_err(|e| e.to_string())?;
        let now = chrono::Utc::now().timestamp();
        sampler.sample(now, std::slice::from_ref(&task), |_| "running")?;
        let rows = read_rows(&file(&dir, "min", today));
        let row = rows.last().ok_or("no sample")?;
        assert_eq!(
            (row.active, row.busy, row.sessions, row.starts),
            (1.0, Some(1.0), Some(1.0), 1.0)
        );
        assert_eq!(row.by[1].get("luna"), Some(&1.0));
        assert_eq!(row.by[3].get("m"), Some(&1.0));
        assert_eq!(row.by[QUOTA].get("claude_claude-1-me"), Some(&70.0));
        assert!(
            file(&dir, "hour", old).exists() && !file(&dir, "min", old).exists(),
            "old minutes rolled up then pruned"
        );
        let page = fs::read_to_string(dir.join("stats.html")).map_err(|e| e.to_string())?;
        assert!(page.contains("<svg") && page.contains("luna"));
        assert!(
            summary(&load(&dir, now - 3600, now + 60, false), "last hour")
                .contains("model (mean agents): luna 1")
        );
        let _ = fs::remove_dir_all(&state);
        Ok(())
    }

    #[test]
    fn sparkline_scales_to_max() {
        assert_eq!(sparkline(&[0.0, 1.0, 2.0, 4.0], 4), "▁▃▅█");
        assert_eq!(sparkline(&[1.0, 3.0, 0.0, 0.0], 2), "█▁");
        assert_eq!(sparkline(&[0.0, 0.0], 10), "▁▁");
    }
}
