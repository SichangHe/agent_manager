//! Request records stored alongside the compatible open-item list in task frontmatter.

use crate::shared::{GatherExt as _, AddAll as _, SortShared as _};
use std::collections::BTreeMap;

use crate::taskfile::HUMAN_MARK;
use crate::tasks::Task;
use serde_json::{Value, json};

pub const KEY: &str = "request_records";

// There are only three stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Added,
    Requested,
    Resolved,
}

impl Stage {
    pub fn text(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Requested => "resolution requested",
            Self::Resolved => "resolved",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub id: String,
    pub text: String,
    pub creator: String,
    pub source: String,
    pub stage: Stage,
    pub blockers: Vec<String>,
    pub evidence: String,
    pub resolved_at: Option<String>,
    /// When it was added (RFC 3339); legacy records get it from the event log or the first maintenance pass.
    pub added_at: Option<String>,
}

/// Open items that can progress; legacy items without request records remain ready.
// Blocking is per item, not per agent.
pub fn ready_items(task: &Task) -> Vec<&str> {
    let records = read(task).unwrap_or_default();
    task.items
        .iter()
        .filter(|item| {
            !records.iter().any(|r| {
                r.text == **item
                    && r.stage != Stage::Resolved
                    && (r.stage == Stage::Requested || !r.blockers.is_empty())
            })
        })
        .map(String::as_str)
        .gather()
}

/// Read records without silently discarding corrupt metadata.
pub fn read(task: &Task) -> Result<Vec<Request>, String> {
    let Some(raw) = task.field(KEY) else {
        return Ok(Vec::new());
    };
    let records: Value = serde_json::from_str(raw)
        .map_err(|e| format!("amh: {} has invalid {KEY}: {e}", task.name))?;
    let records = records
        .as_array()
        .ok_or_else(|| format!("amh: {} {KEY} is not an array", task.name))?;
    records
        .iter()
        .map(|record| {
            let text = |key: &str| {
                record[key]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("amh: {} request lacks {key}", task.name))
            };
            let stage = match text("stage")?.as_str() {
                "added" => Stage::Added,
                "resolution requested" => Stage::Requested,
                "resolved" => Stage::Resolved,
                other => return Err(format!("amh: invalid request stage {other}")),
            };
            let blockers = record["blockers"]
                .as_array()
                .ok_or("amh: request blockers is not an array")?
                .iter()
                .map(|id| {
                    id.as_str()
                        .map(str::to_owned)
                        .ok_or("amh: invalid blocker ID".to_owned())
                })
                .gather::<Result<_, _>>()?;
            Ok(Request {
                id: text("id")?,
                text: text("text")?,
                creator: text("creator")?,
                source: text("source")?,
                stage,
                blockers,
                evidence: text("evidence")?,
                resolved_at: record["resolved_at"].as_str().map(str::to_owned),
                added_at: record["added_at"].as_str().map(str::to_owned),
            })
        })
        .gather()
}

pub fn write(task: &mut Task, requests: &[Request]) {
    let records: Vec<Value> = requests.iter().map(|r| json!({"id": r.id, "text": r.text, "creator": r.creator, "source": r.source, "stage": r.stage.text(), "blockers": r.blockers, "evidence": r.evidence, "resolved_at":r.resolved_at, "added_at": r.added_at})).gather();
    task.fields.retain(|(key, _)| key != KEY);
    task.fields
        .push((KEY.to_owned(), json!(records).to_string()));
}

/// Make `to` the creator of unresolved request `id` in `task`, so it approves the request instead of the old creator; returns the old creator.
pub fn recreate(task: &mut Task, id: &str, to: &str) -> Result<String, String> {
    let mut records = sync(task)?;
    let request = records
        .iter_mut()
        .find(|r| r.id == id)
        .ok_or("amh: no such request")?;
    if request.stage == Stage::Resolved {
        return Err(format!("amh: {id} is already resolved"));
    }
    if request.creator == "human" {
        return Err(format!(
            "amh: {id} is the human's request; its creator stays the human"
        ));
    }
    let old = std::mem::replace(&mut request.creator, to.to_owned());
    write(task, &records);
    Ok(old)
}

/// Adopt legacy open items without changing their text or inferring external provenance.
pub fn sync(task: &mut Task) -> Result<Vec<Request>, String> {
    let mut records = read(task)?;
    for text in &task.items {
        if records
            .iter()
            .any(|r| r.stage != Stage::Resolved && r.text == *text)
        {
            continue;
        }
        let n = records
            .iter()
            .filter_map(|r| {
                r.id.strip_prefix(&format!("{}#", task.name))?
                    .parse::<u64>()
                    .ok()
            })
            .max()
            .unwrap_or(0)
            .max(
                task.field("request_next")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0),
            )
            + 1;
        task.fields.retain(|(key, _)| key != "request_next");
        task.fields.push(("request_next".to_owned(), n.to_string()));
        records.push(Request {
            id: format!("{}#{n}", task.name),
            text: text.clone(),
            creator: if text.starts_with(HUMAN_MARK) {
                "human".to_owned()
            } else {
                task.name.clone()
            },
            source: "legacy pending_task_items; original source unknown".to_owned(),
            stage: Stage::Added,
            blockers: Vec::new(),
            evidence: String::new(),
            resolved_at: None,
            added_at: Some(chrono::Utc::now().to_rfc3339()),
        });
    }
    write(task, &records);
    Ok(records)
}

pub fn register(task: &mut Task, text: &str, creator: &str, source: &str) -> Result<(), String> {
    let mut records = sync(task)?;
    let request = records
        .iter_mut()
        .find(|r| r.text == text && r.stage != Stage::Resolved)
        .ok_or("amh: added item has no request")?;
    request.creator = creator.to_owned();
    request.source = source.to_owned();
    write(task, &records);
    Ok(())
}

/// The ID of the open item on the human's task that `given` names: its ID, or its text with or without the "(asked by TASK)" that `ask_human` adds.
pub fn human_item(task: &Task, given: &str) -> Result<Option<String>, String> {
    let bare = |s: &str| s.trim().strip_prefix(HUMAN_MARK).unwrap_or(s).trim().to_owned();
    let given = bare(given);
    let open: Vec<Request> = read(task)?.into_iter().filter(|r| r.stage == Stage::Added).gather();
    if let Some(exact) = open.iter().find(|r| r.id == given || bare(&r.text) == given) {
        return Ok(Some(exact.id.clone()));
    }
    let asked: Vec<&Request> = open.iter().filter(|r| bare(&r.text).strip_suffix(&format!("(asked by {})", r.creator)).is_some_and(|text| text.trim_end() == given)).gather();
    match asked[..] {
        [] => Ok(None),
        [one] => Ok(Some(one.id.clone())),
        _ => Err(format!("amh: several tasks asked for that; give one ID: {}", asked.iter().map(|r| r.id.as_str()).gather::<Vec<_>>().join(", "))),
    }
}

/// Resolve human requests directly; agent requests wait for their creator's decision.
// Only the human's requests need the human's approval; agent requests need the approval of the task that made them.
pub fn finish(task: &mut Task, given: &str, evidence: &str) -> Result<Request, String> {
    let mut records = sync(task)?;
    let bare = |s: &str| s.strip_prefix(HUMAN_MARK).unwrap_or(s).trim().to_owned();
    let request = records
        .iter_mut()
        .find(|r| r.stage != Stage::Resolved && (r.id == given || bare(&r.text) == bare(given)))
        .ok_or("amh: no such open request; copy its ID or text from `amh todo list`")?;
    if request.stage != Stage::Added {
        return Err("amh: resolution already requested; wait for the creator".to_owned());
    }
    // Closing early is free of friction: a wait on a date or in words never stops it; only waits on other items do.
    request.blockers.retain(|b| !b.starts_with(DATE) && !b.starts_with(EXTERNAL) && b != LONG_RUNNING);
    if !request.blockers.is_empty() {
        return Err(format!(
            "amh: request still waits for {}; resolve those first, or drop a wrong one with `amh todo wait {} --clear-for ID`",
            request.blockers.join(", "),
            request.id
        ));
    }
    request.evidence = evidence.to_owned();
    // Items on the human's own task are the human's to resolve, whoever asked.
    // An item the task gave itself needs no approval.
    request.stage = if request.creator == "human"
        || task.name == crate::tasks::HUMAN_TASK
        || request.creator == task.name
    {
        Stage::Resolved
    } else {
        Stage::Requested
    };
    request.resolved_at =
        (request.stage == Stage::Resolved).then(|| chrono::Utc::now().to_rfc3339());
    let result = request.clone();
    if result.stage == Stage::Resolved {
        crate::tasks::remove_item(task, &result.text, evidence)?;
    }
    write(task, &records);
    Ok(result)
}

pub fn decide(
    task: &mut Task,
    id: &str,
    creator: &str,
    approve: bool,
    reason: &str,
    // Whether `creator` decides for a creator that is gone; the caller checked it.
    in_place: bool,
) -> Result<Request, String> {
    let mut records = sync(task)?;
    let request = records
        .iter_mut()
        .find(|r| r.id == id)
        .ok_or("amh: no such request")?;
    let in_place = in_place && approve && request.creator != creator;
    if request.creator != creator && !in_place {
        return Err(format!(
            "amh: only {} may decide this request; the main manager may withdraw it once that agent is gone, and `amh todo creator ID --to TASK.md` hands it to a successor",
            request.creator
        ));
    }
    // The creator may also approve a request its owner never finished, which withdraws it; else a creator whose worker is gone could never close.
    if request.stage == Stage::Resolved || (!approve && request.stage != Stage::Requested) {
        return Err("amh: request is not awaiting a resolution decision".to_owned());
    }
    let withdrawn = request.stage == Stage::Added;
    request.evidence = match (withdrawn, in_place) {
        (true, true) => format!("withdrawn by {creator}, because its creator {} is gone", request.creator),
        (true, false) if !reason.trim().is_empty() => format!("closed by its creator: {}", reason.trim()),
        (true, false) => "closed by its creator: answered, or no longer needed".to_owned(),
        (false, true) => format!("{}; approved by {creator}, because its creator {} is gone", request.evidence, request.creator),
        (false, false) => request.evidence.clone(),
    };
    if !approve && reason.trim().is_empty() {
        return Err("amh: rejection needs --reason".to_owned());
    }
    request.stage = if approve {
        Stage::Resolved
    } else {
        Stage::Added
    };
    request.resolved_at = approve.then(|| chrono::Utc::now().to_rfc3339());
    if !approve {
        request.evidence = reason.to_owned();
    }
    let result = request.clone();
    if approve {
        crate::tasks::remove_item(task, &result.text, &result.evidence)?;
    }
    write(task, &records);
    Ok(result)
}

/// How a human's item is recorded: who typed it, and the human's latest message to that agent, which its words most likely come from.
pub fn typed_by(who: &str, latest: Option<&str>) -> String {
    match latest {
        Some(name) => format!("typed by {who}{LATEST}{name}"),
        None => format!("typed by {who}"),
    }
}
const LATEST: &str = "; the human's latest message then: ";

pub fn listed(task: &mut Task) -> Result<String, String> {
    Ok(sync(task)?
        .iter()
        .filter(|r| r.stage != Stage::Resolved)
        .map(|r| {
            format!(
                "{} [{}] {}{}{}\n",
                r.id,
                r.stage.text(),
                r.text,
                match r.source.split_once(LATEST) {
                    Some((_, name)) => format!(" (an agent typed this after the human's message {name})"),
                    None => String::new(),
                },
                if r.blockers.is_empty() {
                    String::new()
                } else {
                    format!(" (waits for {})", r.blockers.join(", ")).replace(&format!("waits for {LONG_RUNNING})"), &format!("{LONG_RUNNING})"))
                }
            )
        })
        .gather())
}

// The task that takes an item over transfers it to itself explicitly.
pub fn transfer(source: &mut Task, to: &mut Task, id: &str) -> Result<(), String> {
    if source.name == to.name || to.status() == "done" {
        return Err("amh: destination is done or already owns the request".to_owned());
    }
    let mut from = sync(source)?;
    let at = from
        .iter()
        .position(|r| r.id == id)
        .ok_or("amh: no such request")?;
    if from[at].stage != Stage::Added {
        return Err("amh: only added requests may change owner".to_owned());
    }
    if to.items.contains(&from[at].text) {
        return Err("amh: destination already has the same open item".to_owned());
    }
    let request = from.remove(at);
    let mut target = sync(to)?;
    source.items.retain(|item| item != &request.text);
    to.items.push(request.text.clone());
    target.push(request);
    write(source, &from);
    write(to, &target);
    Ok(())
}

/// Whether the human gave this task a request themselves; only then do automatic notices about the task go to the human.
// Automatic notices, worker acknowledgements and agent failures of other tasks go to the manager only, not to the human.
pub fn from_human(task: &Task) -> bool {
    read(task).is_ok_and(|records| records.iter().any(|request| request.creator == "human"))
}

pub fn can_close(task: &Task, all: &[Task]) -> Result<(), String> {
    can_close_among(task, &unresolved(all)?)
}

/// Every unresolved request with the task that has it, for `can_close_among`: read once for many tasks to close.
pub fn unresolved(all: &[Task]) -> Result<Vec<(String, Request)>, String> {
    let mut open = Vec::new();
    for owner in all {
        let mut owner = owner.clone();
        open.add_all(sync(&mut owner)?.into_iter().filter(|r| r.stage != Stage::Resolved).map(|r| (owner.name.clone(), r)));
    }
    Ok(open)
}

pub fn can_close_among(task: &Task, open: &[(String, Request)]) -> Result<(), String> {
    let Some((owner, request)) = open.iter().find(|(owner, request)| *owner == task.name || request.creator == task.name) else {
        return Ok(());
    };
    // Open items for the human must not be lost by closing threads: only what is done is closed, so never suggest withdrawing them to close.
    if owner == crate::tasks::HUMAN_TASK {
        return Err(format!(
            "amh: {} still waits on the human ({}: {}), so it is not done: do not close it, and do not withdraw that item to close it. Withdraw it only if it is truly no longer needed.",
            task.name, request.id, request.text
        ));
    }
    Err(format!(
        "amh: {} must stay alive for unresolved request {}; {} resolves it with `amh todo done`, then {} with `amh todo approve`, which also works alone to withdraw it",
        task.name, request.id, owner, request.creator
    ))
}

/// Reject missing blockers and cycles before recording any edge.
pub fn wait(task: &mut Task, id: &str, blockers: &[String], all: &[Task]) -> Result<(), String> {
    let mut graph = Vec::new();
    for owner in all {
        let mut owner = owner.clone();
        graph.add_all(sync(&mut owner)?);
    }
    let mut records = sync(task)?;
    let request = records
        .iter_mut()
        .find(|r| r.id == id)
        .ok_or("amh: no such request")?;
    if request.stage != Stage::Added {
        return Err("amh: only added requests may change dependencies".to_owned());
    }
    let mut pending = Vec::new();
    for blocker in blockers {
        let found = graph
            .iter()
            .find(|r| r.id == *blocker)
            .ok_or_else(|| format!("amh: no blocker request {blocker}"))?;
        let mut frontier = vec![blocker.clone()];
        let mut seen = Vec::new();
        while let Some(next) = frontier.pop() {
            if next == id {
                return Err("amh: dependency would create a cycle".to_owned());
            }
            if seen.contains(&next) {
                continue;
            }
            if let Some(r) = graph.iter().find(|r| r.id == next) {
                frontier.add_all(r.blockers.clone());
            }
            seen.push(next);
        }
        if found.stage != Stage::Resolved && !pending.contains(blocker) {
            pending.push(blocker.clone());
        }
    }
    pending.add_all(
        request
            .blockers
            .iter()
            .filter(|b| b.starts_with(EXTERNAL) || b.starts_with(DATE) || *b == LONG_RUNNING)
            .cloned(),
    );
    request.blockers = pending;
    write(task, &records);
    Ok(())
}

/// Drop the item dependencies `drop` of one added request; waits in words and dates stay.
// Wrong dependency links can be removed.
pub fn unwait(task: &mut Task, id: &str, drop: &[String]) -> Result<(), String> {
    let mut records = sync(task)?;
    let request = records
        .iter_mut()
        .find(|r| r.id == id)
        .ok_or("amh: no such request")?;
    if request.stage != Stage::Added {
        return Err("amh: only added requests may change dependencies".to_owned());
    }
    if let Some(missing) = drop.iter().find(|d| !request.blockers.contains(d)) {
        return Err(format!("amh: {id} does not wait for {missing}"));
    }
    request.blockers.retain(|b| !drop.contains(b));
    write(task, &records);
    Ok(())
}

/// Record messages in markdown before delivery, so an interrupted action can retry them.
pub fn queue(task: &mut Task, to: &str, message: &str) -> Result<(), String> {
    // The human's items have no agent to tell: such notices would only be queued and dropped.
    if to == crate::tasks::HUMAN_TASK {
        return Ok(());
    }
    let mut queued = notifications(task)?;
    queued.push(json!({"to": to, "text": message}));
    set_notifications(task, queued);
    Ok(())
}

const DATE_CAME: &str = "The date these items waited for has come:\n- ";

/// Whether `text` tells `task` that the date of items came, and none of them is still open, ready and worded so:
/// such a notice may have waited hours, e.g. for quota.
pub fn outdated(task: &Task, text: &str) -> bool {
    let ready = ready_items(task);
    text.starts_with(DATE_CAME)
        && read(task).is_ok_and(|records| {
            !records.iter().any(|r| ready.contains(&r.text.as_str()) && text.contains(&format!("- {}: {}", r.id, r.text)))
        })
}

pub fn notifications(task: &Task) -> Result<Vec<Value>, String> {
    match task.field("request_notifications") {
        None => Ok(Vec::new()),
        Some(raw) => serde_json::from_str(raw)
            .map_err(|e| format!("amh: invalid request notifications: {e}")),
    }
}

pub fn validate(task: &Task) -> Result<(), String> {
    let records = read(task)?;
    for (at, request) in records.iter().enumerate() {
        if records[..at].iter().any(|r| r.id == request.id) {
            return Err(format!(
                "amh: {} repeats request ID {}",
                task.name, request.id
            ));
        }
        if request.stage != Stage::Resolved && !task.items.contains(&request.text) {
            return Err(format!(
                "amh: {} request {} has no matching pending_task_items entry; resolve it with amh",
                task.name, request.id
            ));
        }
    }
    Ok(())
}

pub fn set_notifications(task: &mut Task, queued: Vec<Value>) {
    task.fields
        .retain(|(key, _)| key != "request_notifications");
    if !queued.is_empty() {
        task.fields.push((
            "request_notifications".to_owned(),
            json!(queued).to_string(),
        ));
    }
}

/// How an external reason is stored among a request's blockers; it never matches a request ID, so only its owner clears it.
pub const EXTERNAL: &str = "on: ";

/// How a wait for a date is stored among a request's blockers: `until: RFC3339`; the watcher drops it once the date passes.
pub const DATE: &str = "until: ";

/// A date or time: `2026-11-20`, `2026-11-20 14:00` (local time), or RFC 3339.
// Tasks can wait on other items or a date, anything else brings reminders; waiting on a person is not a kind of its own.
pub fn parse_date(text: &str) -> Result<chrono::DateTime<chrono::Utc>, String> {
    use chrono::TimeZone;
    let text = text.trim();
    if let Ok(at) = chrono::DateTime::parse_from_rfc3339(text) {
        return Ok(at.with_timezone(&chrono::Utc));
    }
    let local = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
        .or_else(|_| {
            chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .map(|day| day.and_hms_opt(0, 0, 0).unwrap_or_default())
        })
        .map_err(|_| {
            format!("amh: say a date like 2026-11-20 or 2026-11-20 14:00, not `{text}`")
        })?;
    chrono::Local
        .from_local_datetime(&local)
        .earliest()
        .map(|at| at.with_timezone(&chrono::Utc))
        .ok_or_else(|| format!("amh: `{text}` is no valid local time"))
}

/// Make one added request wait until `at`, replacing an earlier date wait.
pub fn wait_until(
    task: &mut Task,
    id: &str,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<(), String> {
    let mut records = sync(task)?;
    let request = records
        .iter_mut()
        .find(|r| r.id == id)
        .ok_or("amh: no such request")?;
    if request.stage != Stage::Added {
        return Err("amh: only added requests may change dependencies".to_owned());
    }
    request.blockers.retain(|b| !b.starts_with(DATE));
    request.blockers.push(format!(
        "{DATE}{}",
        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    ));
    write(task, &records);
    Ok(())
}

/// The mark, among the blockers, of an item that stays open for good: it keeps its agent and brings no reminders.
// The task is what runs for long, not the agent, and it must not be flooded with reminders.
const LONG_RUNNING: &str = "long-running";

/// Make the open request `id` a lasting duty.
pub fn set_long_running(task: &mut Task, id: &str) -> Result<(), String> {
    let mut records = sync(task)?;
    let request = records.iter_mut().find(|r| r.id == id && r.stage == Stage::Added).ok_or("amh: no such open request")?;
    request.blockers = vec![LONG_RUNNING.to_owned()];
    write(task, &records);
    Ok(())
}

/// Replace the outside wait of request `id` with a dependency on `human_item`, the human's item made from it.
pub fn wait_to_item(task: &mut Task, id: &str, human_item: &str) -> Result<(), String> {
    let mut records = sync(task)?;
    let request = records
        .iter_mut()
        .find(|r| r.id == id)
        .ok_or("amh: no such request")?;
    request.blockers.retain(|b| !b.starts_with(EXTERNAL));
    request.blockers.push(human_item.to_owned());
    write(task, &records);
    Ok(())
}

/// How the next reminder of an outside wait is written after its reason: `[remind RFC3339 #N]`, N reminders so far.
const REMIND: &str = " [remind ";

// Waits on something other than items are reminded about rarely, with exponential backoff.
/// The first reminder of a wait comes this long after it starts.
pub const REMIND_FIRST_S: f64 = 3600.0;
/// Each later reminder waits this many times longer than the one before.
pub const REMIND_BASE: f64 = 1.5;

/// When the reminder after `n` earlier ones is due, counted from `from`.
pub fn next_reminder(from: chrono::DateTime<chrono::Utc>, n: i32) -> chrono::DateTime<chrono::Utc> {
    from + chrono::Duration::seconds((REMIND_FIRST_S * REMIND_BASE.powi(n)) as i64)
}

/// An outside wait's reason, its next reminder time and how many reminders came before; `None` for a blocker without a schedule.
pub fn wait_schedule(blocker: &str) -> (&str, Option<(chrono::DateTime<chrono::Utc>, i32)>) {
    let reason = blocker.strip_prefix(EXTERNAL).unwrap_or(blocker);
    // An end ` [until ...]` that an older build wrote is dropped.
    let reason = match reason.rsplit_once(" [until ") {
        Some((kept, end)) if end.ends_with(']') && !end.contains(REMIND.trim()) => kept,
        _ => reason,
    };
    let parsed = reason
        .rsplit_once(REMIND)
        .and_then(|(reason, rest)| Some((reason, parse_schedule(rest.strip_suffix(']')?)?)));
    match parsed {
        Some((reason, schedule)) => (reason, Some(schedule)),
        None => (reason, None),
    }
}

/// A reminder schedule as text: `RFC3339 #N`.
pub fn schedule_text(at: chrono::DateTime<chrono::Utc>, n: i32) -> String {
    format!(
        "{} #{n}",
        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    )
}

pub fn parse_schedule(text: &str) -> Option<(chrono::DateTime<chrono::Utc>, i32)> {
    let (at, n) = text.split_once(" #")?;
    let at = chrono::DateTime::parse_from_rfc3339(at).ok()?;
    Some((at.with_timezone(&chrono::Utc), n.parse().ok()?))
}

fn scheduled(reason: &str, at: chrono::DateTime<chrono::Utc>, n: i32) -> String {
    format!("{EXTERNAL}{reason}{REMIND}{}]", schedule_text(at, n))
}

/// Make one added request wait for something outside amh, `reason`, starting at `now`, or clear that wait with `None`; its request-ID dependencies stay.
// Waiting is per item, not per agent.
pub fn wait_on(
    task: &mut Task,
    id: &str,
    reason: Option<(&str, chrono::DateTime<chrono::Utc>)>,
) -> Result<(), String> {
    let mut records = sync(task)?;
    let request = records
        .iter_mut()
        .find(|r| r.id == id)
        .ok_or("amh: no such request")?;
    if request.stage != Stage::Added {
        return Err("amh: only added requests may change dependencies".to_owned());
    }
    // Clearing drops a date wait too, so a wrong date can be fixed and the item finished early.
    request
        .blockers
        .retain(|b| !b.starts_with(EXTERNAL) && (reason.is_some() || !b.starts_with(DATE)));
    if let Some((reason, now)) = reason {
        let reason = reason.trim();
        if reason.is_empty() || reason.contains(REMIND.trim()) {
            return Err("amh: say what the request waits for, without `[remind`".to_owned());
        }
        request
            .blockers
            .push(scheduled(reason, next_reminder(now, 0), 0));
    }
    write(task, &records);
    Ok(())
}

/// Remind about outside waits that are due, with backoff, and date records that lack `added_at` with `added(id)` or `now`; true when anything changed.
///
/// A wait without a schedule (made before reminders) gets its first reminder `REMIND_FIRST_S` from `now`.
pub fn remind_waits(
    task: &mut Task,
    now: chrono::DateTime<chrono::Utc>,
    added: impl Fn(&str) -> Option<String>,
) -> Result<bool, String> {
    let known = read(task)?.len();
    let mut records = sync(task)?;
    let mut changed = records.len() != known;
    let mut due = Vec::new();
    let mut ended = Vec::new();
    for request in records.iter_mut().filter(|r| r.stage != Stage::Resolved) {
        if request.added_at.is_none() {
            request.added_at = Some(added(&request.id).unwrap_or_else(|| now.to_rfc3339()));
            changed = true;
        }
        let before = request.blockers.len();
        request.blockers.retain(|blocker| {
            let passed = blocker
                .strip_prefix(DATE)
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .is_some_and(|at| at <= now);
            if passed {
                ended.push(format!("{}: {}", request.id, request.text));
            }
            !passed
        });
        changed |= request.blockers.len() != before;
        for blocker in request
            .blockers
            .iter_mut()
            .filter(|b| b.starts_with(EXTERNAL))
        {
            let (reason, schedule) = wait_schedule(blocker);
            let next = match schedule {
                None => scheduled(reason, next_reminder(now, 0), 0),
                Some((at, n)) if at <= now => {
                    due.push(format!(
                        "{}: {} (waits on: {reason})",
                        request.id, request.text
                    ));
                    scheduled(reason, next_reminder(now, n + 1), n + 1)
                }
                Some(_) => continue,
            };
            *blocker = next;
            changed = true;
        }
    }
    write(task, &records);
    if !ended.is_empty() {
        let text = format!(
            "{DATE_CAME}{}",
            ended.join("\n- ")
        );
        queue(task, &task.name.clone(), &text)?;
    }
    if !due.is_empty() {
        queue(
            task,
            &task.name.clone(),
            &format!(
                "These items still wait:\n- {}\nIf a wait is over, clear it (`amh todo wait ID --clear-on`) and do the item; if it waits on the human, make it the human's item (`amh todo wait ID --ask-human`); if the item is finished or no longer wanted, resolve it (`amh todo done`). A remark about the moment is no item: resolve it. Write the human's words into instructions only if they asked for a lasting change to them. Otherwise nothing is needed; the next reminder comes later.",
                due.join("\n- ")
            ),
        )?;
    }
    Ok(changed)
}

/// Ready open requests older than `OLD_S`, oldest first, with their age in days; and the number of open items.
pub fn stale(
    task: &Task,
    now: chrono::DateTime<chrono::Utc>,
) -> (usize, Vec<(String, String, i64)>) {
    let ready = ready_items(task);
    let mut old: Vec<(String, String, i64)> = read(task)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.stage == Stage::Added && ready.contains(&r.text.as_str()))
        .filter_map(|r| {
            let added = chrono::DateTime::parse_from_rfc3339(r.added_at.as_deref()?).ok()?;
            let age_s = (now - added.with_timezone(&chrono::Utc)).num_seconds();
            (age_s >= OLD_S).then_some((r.id, r.text, age_s / 86400))
        })
        .gather();
    old.shared_sort_by_key(|(_, _, days)| std::cmp::Reverse(*days));
    (task.items.len(), old)
}

/// An open item this old is flagged and reminded about with the choice to finish, wait with an end, or make it a rule.
pub const OLD_S: i64 = 7 * 86400;
/// A list with more open items than this is flagged.
pub const LONG_LIST: usize = 15;

/// Drop the `resolved` requests from what `task` waits for. Its agent is told once nothing is left to wait for, unless it resolved one of them itself (`own`).
// An agent that resolved the dependency itself needs no notice; it would only cost a turn.
pub fn unblock(task: &mut Task, resolved: &[String], own: &[String], how: &BTreeMap<String, String>) -> Result<bool, String> {
    let mut records = sync(task)?;
    let mut changed = false;
    for request in &mut records {
        let was_blocked = !request.blockers.is_empty();
        let knows = request.blockers.iter().any(|id| own.contains(id));
        // A question its asker withdrew must not read like a yes.
        let closed: String = request.blockers.iter().filter(|id| resolved.contains(id)).map(|id| format!("\n- {id}: {}", how.get(id).map_or("resolved", String::as_str))).gather();
        let n = request.blockers.len();
        request.blockers.retain(|id| !resolved.contains(id));
        if was_blocked && request.blockers.is_empty() && !knows {
            queue(
                task,
                &task.name.clone(),
                &format!("Nothing is left to wait for in {}: {}{closed}\nClosed is not approved: where you need a yes, look for it in the words of whoever had to give it.", request.id, request.text),
            )?;
            changed = true;
        } else if n != request.blockers.len() {
            changed = true;
        }
    }
    write(task, &records);
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(name: &str, human: bool) -> Task {
        let mut task = Task {
            name: name.to_owned(),
            fields: vec![
                ("status".to_owned(), "running".to_owned()),
                ("runat".to_owned(), format!("omnigent://{name}")),
            ],
            items: Vec::new(),
            body: String::new(),
        };
        assert!(crate::tasks::add_item(&mut task, "deliver the requested change", human).is_ok());
        task
    }

    #[test]
    fn a_humans_item_names_the_message_it_was_typed_after() -> Result<(), String> {
        let mut task = Task::parse("t.md", "---\nstatus: running\nrunat: omnigent://a\n---\n")?;
        for (text, latest) in [("one", Some("zulip-7.txt")), ("two", None)] {
            let item = crate::tasks::add_item(&mut task, text, true)?.ok_or("not added")?;
            register(&mut task, &item, "human", &typed_by("t.md", latest))?;
        }
        let shown = listed(&mut task)?;
        assert!(shown.contains("one (an agent typed this after the human's message zulip-7.txt)\n") && shown.contains("two\n"), "{shown}");
        Ok(())
    }

    #[test]
    fn an_agent_is_not_told_that_what_it_resolved_itself_is_resolved() -> Result<(), String> {
        for (own, told) in [(true, 0), (false, 1)] {
            let mut owner = task("owner.md", false);
            let mut dependency = task("dependency.md", true);
            let waiting = sync(&mut owner)?[0].id.clone();
            let blocker = sync(&mut dependency)?[0].id.clone();
            let all = [owner.clone(), dependency];
            wait(&mut owner, &waiting, std::slice::from_ref(&blocker), &all)?;
            let done = [blocker];
            assert!(unblock(&mut owner, &done, if own { &done } else { &[] }, &BTreeMap::from([(done[0].clone(), "closed by its creator: outdated".to_owned())]))?);
            assert_eq!(ready_items(&owner), ["deliver the requested change"]);
            let notes = notifications(&owner)?;
            assert_eq!(notes.len(), told);
            assert!(notes.iter().all(|note| note.to_string().contains("closed by its creator: outdated") && note.to_string().contains("Closed is not approved")));
        }
        Ok(())
    }

    #[test]
    fn a_notice_that_a_date_came_is_outdated_once_none_of_its_items_is_ready_as_worded() -> Result<(), String> {
        let mut owner = task("owner.md", false);
        let first = sync(&mut owner)?.remove(0);
        crate::tasks::add_item(&mut owner, "second", false)?;
        let second = sync(&mut owner)?.remove(1);
        let notice = format!("{DATE_CAME}{}: {}\n- {}: {}", first.id, first.text, second.id, second.text);
        assert!(!outdated(&owner, &notice));
        finish(&mut owner, "second", "done")?;
        assert!(!outdated(&owner, &notice), "the first is still to do");
        let mut records = read(&owner)?;
        records[0].blockers.push(format!("{DATE}2099-01-01T00:00:00Z"));
        write(&mut owner, &records);
        assert!(outdated(&owner, &notice), "it waits again");
        assert!(!outdated(&owner, "Resolution requested for x"));
        Ok(())
    }

    #[test]
    fn reminders_follow_each_request_through_wait_and_release() -> Result<(), String> {
        let mut owner = task("owner.md", false);
        let mut dependency = task("dependency.md", true);
        let waiting = sync(&mut owner)?[0].id.clone();
        let blocker = sync(&mut dependency)?[0].id.clone();
        crate::tasks::add_item(&mut owner, "independent work", false)?;
        let all = [owner.clone(), dependency.clone()];
        wait(&mut owner, &waiting, std::slice::from_ref(&blocker), &all)?;
        crate::tasks::set_status(&mut owner, "long_running", Some("legacy blocker"))?;
        let mut owner = Task::parse(&owner.name, &owner.render())?;
        assert_eq!(owner.status(), "long_running");
        assert_eq!(owner.field("blocked_on"), Some("legacy blocker"));
        assert!(crate::work::expects_agent(&owner));
        assert_eq!(ready_items(&owner), ["independent work"]);
        assert_eq!(
            crate::work::problem_of(&owner, "ready"),
            Some(crate::work::Problem::Idle)
        );
        let found = [(owner.clone(), crate::work::Problem::Idle, String::new())];
        let (nudges, _) = crate::decide::nudges(
            &found,
            &Default::default(),
            &[owner.clone()],
            &Default::default(),
            0,
            |_| 1,
        )
        .ok_or("unexpected unavailable runtime")?;
        assert!(
            matches!(&nudges[..], [crate::decide::Nudge::Remind { text, .. }]
            if text.contains("independent work") && !text.contains("deliver the requested change"))
        );
        let reminded = std::collections::BTreeMap::from([(owner.name.clone(), 0)]);
        let (nudges, _) = crate::decide::nudges(
            &found,
            &Default::default(),
            &[owner.clone()],
            &reminded,
            9,
            |_| 10,
        )
        .ok_or("unexpected unavailable runtime")?;
        assert!(nudges.is_empty());
        let (nudges, _) = crate::decide::nudges(
            &found,
            &Default::default(),
            &[owner.clone()],
            &reminded,
            10,
            |_| 10,
        )
        .ok_or("unexpected unavailable runtime")?;
        assert!(matches!(&nudges[..], [crate::decide::Nudge::Remind { .. }]));
        finish(&mut owner, "independent work", "delivered")?;
        assert!(ready_items(&owner).is_empty());
        assert_eq!(crate::work::problem_of(&owner, "ready"), None);
        let found = [(owner.clone(), crate::work::Problem::Idle, String::new())];
        let (nudges, _) = crate::decide::nudges(
            &found,
            &Default::default(),
            &[owner.clone()],
            &Default::default(),
            0,
            |_| 1,
        )
        .ok_or("unexpected unavailable runtime")?;
        assert!(nudges.is_empty());
        finish(&mut dependency, &blocker, "dependency delivered")?;
        unblock(&mut owner, std::slice::from_ref(&blocker), &[], &BTreeMap::new())?;
        assert_eq!(ready_items(&owner), ["deliver the requested change"]);
        assert_eq!(
            crate::work::problem_of(&owner, "ready"),
            Some(crate::work::Problem::Idle)
        );
        Ok(())
    }

    #[test]
    fn legacy_and_repeated_items_remain_ready() -> Result<(), String> {
        let mut owner = task("owner.md", true);
        assert_eq!(ready_items(&owner), owner.items);
        let text = owner.items[0].clone();
        finish(&mut owner, &text, "finished")?;
        crate::tasks::add_item(&mut owner, &text, false)?;
        sync(&mut owner)?;
        assert_eq!(ready_items(&owner), owner.items);
        owner.fields.push((KEY.to_owned(), "invalid".to_owned()));
        owner
            .fields
            .retain(|(key, value)| key != KEY || value == "invalid");
        assert_eq!(ready_items(&owner), owner.items);
        let found = [(owner.clone(), crate::work::Problem::Idle, String::new())];
        let (nudges, _) = crate::decide::nudges(
            &found,
            &Default::default(),
            &[owner.clone()],
            &Default::default(),
            0,
            |_| 1,
        )
        .ok_or("unexpected unavailable runtime")?;
        assert!(matches!(&nudges[..], [crate::decide::Nudge::Remind { .. }]));
        Ok(())
    }

    #[test]
    fn legacy_whole_task_pause_still_suppresses_reminders_and_reports() -> Result<(), String> {
        let owner = Task::parse(
            "legacy.md",
            "---\nstatus: blocked\nblocked_on: human review\nrunat: omnigent://legacy\npending_task_items:\n  - legacy work\n---\n",
        )?;
        assert!(!crate::work::expects_agent(&owner));
        for (state, problem) in [
            ("ready", crate::work::Problem::Idle),
            ("missing", crate::work::Problem::Missing),
            ("error", crate::work::Problem::Error),
            ("stuck", crate::work::Problem::Stuck),
        ] {
            assert_eq!(crate::work::problem_of(&owner, state), None);
            let (nudges, _) = crate::decide::nudges(
                &[(owner.clone(), problem, String::new())],
                &Default::default(),
                std::slice::from_ref(&owner),
                &Default::default(),
                0,
                |_| 1,
            )
            .ok_or("unexpected unavailable runtime")?;
            assert!(nudges.is_empty());
        }
        let mut owner = owner;
        crate::tasks::set_status(&mut owner, "long_running", Some("legacy wait"))?;
        assert_eq!(ready_items(&owner), ["legacy work"]);
        assert_eq!(
            crate::work::problem_of(&owner, "ready"),
            Some(crate::work::Problem::Idle)
        );
        Ok(())
    }

    #[test]
    fn human_resolution_and_creator_rejection_preserve_the_request() -> Result<(), String> {
        let mut human = task("human.md", true);
        let resolved = finish(
            &mut human,
            "deliver the requested change",
            "real verification",
        )?;
        assert_eq!(resolved.stage, Stage::Resolved);
        assert!(human.items.is_empty());
        let mut worker = task("worker.md", false);
        let text = worker.items[0].clone();
        register(
            &mut worker,
            &text,
            "creator.md",
            "original email: lines 3-8",
        )?;
        let request = finish(&mut worker, &text, "implementation delivered")?;
        assert_eq!(request.stage, Stage::Requested);
        assert_eq!(worker.items, vec![text.clone()]);
        assert!(decide(&mut worker, &request.id, "other.md", true, "", false).is_err());
        let withdrawn = decide(&mut worker.clone(), &request.id, "main_manager.md", true, "", true)?;
        assert_eq!((withdrawn.stage, withdrawn.evidence.as_str()), (Stage::Resolved, "implementation delivered; approved by main_manager.md, because its creator creator.md is gone"));
        assert!(decide(&mut worker.clone(), &request.id, "main_manager.md", false, "no", true).is_err(), "in place of a gone creator it can only be withdrawn");
        decide(
            &mut worker,
            &request.id,
            "creator.md",
            false,
            "missing requested behavior",
            false,
        )?;
        assert_eq!(read(&worker)?[0].stage, Stage::Added);
        finish(&mut worker, &request.id, "missing behavior delivered")?;
        decide(&mut worker, &request.id, "creator.md", true, "", false)?;
        assert!(worker.items.is_empty());
        assert_eq!(
            read(&Task::parse(&worker.name, &worker.render())?)?[0].stage,
            Stage::Resolved
        );
        Ok(())
    }

    /// An item a task gave itself resolves at once; there is no one else to approve it.
    #[test]
    fn an_own_item_resolves_without_approval() -> Result<(), String> {
        let mut worker = task("worker.md", false);
        let text = worker.items[0].clone();
        register(&mut worker, &text, "worker.md", "amh todo add")?;
        assert_eq!(finish(&mut worker, &text, "done")?.stage, Stage::Resolved);
        assert!(worker.items.is_empty());
        Ok(())
    }

    #[test]
    fn external_waits_hold_only_their_item_survive_resolution_and_clear() -> Result<(), String> {
        let mut owner = task("owner.md", false);
        let mut dependency = task("dependency.md", true);
        let waiting = sync(&mut owner)?[0].id.clone();
        let blocker = sync(&mut dependency)?[0].id.clone();
        crate::tasks::add_item(&mut owner, "independent work", false)?;
        let end = chrono::Utc::now();
        wait_on(
            &mut owner,
            &waiting,
            Some(("docs_mgr calling amh mail done", end)),
        )?;
        let item = owner.items[0].clone();
        assert_eq!(ready_items(&owner), ["independent work"]);
        let all = [owner.clone(), dependency.clone()];
        wait(&mut owner, &waiting, std::slice::from_ref(&blocker), &all)?;
        let blockers = &sync(&mut owner)?[0].blockers;
        assert!(blockers.contains(&blocker) && blockers.iter().any(|b| b.starts_with(EXTERNAL)));
        // A resolved request ID never releases an external wait.
        assert!(unblock(&mut owner, std::slice::from_ref(&blocker), &[], &BTreeMap::new())?);
        assert!(!ready_items(&owner).contains(&item.as_str()));
        assert!(wait_on(&mut owner, &waiting, Some(("  ", end))).is_err());
        wait_on(&mut owner, &waiting, None)?;
        assert!(ready_items(&owner).contains(&item.as_str()));
        let owner = Task::parse(&owner.name, &owner.render())?;
        assert_eq!(ready_items(&owner).len(), 2);
        Ok(())
    }

    #[test]
    fn a_wrong_item_dependency_can_be_dropped_keeping_other_waits() -> Result<(), String> {
        let mut owner = task("owner.md", false);
        let mut dependency = task("dependency.md", true);
        let waiting = sync(&mut owner)?[0].id.clone();
        let blocker = sync(&mut dependency)?[0].id.clone();
        let item = owner.items[0].clone();
        let all = [owner.clone(), dependency.clone()];
        wait(&mut owner, &waiting, std::slice::from_ref(&blocker), &all)?;
        wait_on(&mut owner, &waiting, Some(("someone", chrono::Utc::now())))?;
        assert!(unwait(&mut owner, &waiting, &["other.md#9".to_owned()]).is_err());
        unwait(&mut owner, &waiting, std::slice::from_ref(&blocker))?;
        let blockers = &sync(&mut owner)?[0].blockers;
        assert!(!blockers.contains(&blocker) && blockers.iter().any(|b| b.starts_with(EXTERNAL)));
        wait_on(&mut owner, &waiting, None)?;
        assert!(ready_items(&owner).contains(&item.as_str()));
        Ok(())
    }

    #[test]
    fn a_request_s_creator_can_be_moved_but_not_the_human_s() -> Result<(), String> {
        let mut owner = task("owner.md", false);
        let id = sync(&mut owner)?[0].id.clone();
        let mut records = read(&owner)?;
        records[0].creator = "old.md".to_owned();
        write(&mut owner, &records);
        assert_eq!(recreate(&mut owner, &id, "new.md")?, "old.md");
        assert_eq!(read(&owner)?[0].creator, "new.md");
        let mut records = read(&owner)?;
        records[0].creator = "human".to_owned();
        write(&mut owner, &records);
        assert!(recreate(&mut owner, &id, "new.md").is_err());
        Ok(())
    }

    #[test]
    fn outside_waits_are_reminded_with_backoff() -> Result<(), String> {
        let mut owner = task("owner.md", false);
        let id = sync(&mut owner)?[0].id.clone();
        let now =
            chrono::DateTime::from_timestamp(chrono::Utc::now().timestamp(), 0).ok_or("clock")?;
        let hours = |h: f64| chrono::Duration::seconds((h * 3600.0) as i64);
        wait_on(&mut owner, &id, Some(("someone", now)))?;
        remind_waits(&mut owner, now, |_| None)?;
        assert!(read(&owner)?[0].added_at.is_some());
        assert!(notifications(&owner)?.is_empty());
        // Due after 1 h, then 1.5 h after that, then 2.25 h.
        for (n, after_h) in [(1, 1.0), (2, 2.5), (3, 4.75)] {
            assert!(remind_waits(&mut owner, now + hours(after_h), |_| None)?);
            assert_eq!(notifications(&owner)?.len(), n);
            assert!(!remind_waits(
                &mut owner,
                now + hours(after_h + 0.1),
                |_| None
            )?);
        }
        assert!(ready_items(&owner).is_empty());
        assert!(
            notifications(&owner)?[0]["text"]
                .as_str()
                .unwrap_or_default()
                .contains("waits on: someone")
        );
        // A wait made before reminders gets its first one `REMIND_FIRST_S` from now.
        let mut records = read(&owner)?;
        records[0].blockers = vec![format!("{EXTERNAL}human")];
        write(&mut owner, &records);
        assert!(remind_waits(&mut owner, now, |_| None)?);
        let blocker = read(&owner)?[0].blockers[0].clone();
        assert_eq!(
            wait_schedule("on: x [until 2026-11-16T21:01:00Z]"),
            ("x", None)
        );
        assert_eq!(
            wait_schedule(&blocker),
            (
                "human",
                Some((next_reminder(now, 0).with_timezone(&chrono::Utc), 0))
            )
        );
        Ok(())
    }

    #[test]
    fn dependencies_release_only_on_final_resolution_and_notify_once() -> Result<(), String> {
        let mut dependent = task("dependent.md", false);
        let mut blocker = task("blocker.md", false);
        let text = blocker.items[0].clone();
        register(&mut blocker, &text, "creator.md", "amh task give")?;
        let dependent_id = sync(&mut dependent)?[0].id.clone();
        let blocker_id = sync(&mut blocker)?[0].id.clone();
        let all = [dependent.clone(), blocker.clone()];
        wait(
            &mut dependent,
            &dependent_id,
            std::slice::from_ref(&blocker_id),
            &all,
        )?;
        let all = [dependent.clone(), blocker.clone()];
        assert!(
            wait(
                &mut blocker,
                &blocker_id,
                std::slice::from_ref(&dependent_id),
                &all
            )
            .is_err()
        );
        assert!(finish(&mut dependent, &dependent_id, "finished").is_err());
        finish(&mut blocker, &blocker_id, "delivered")?;
        assert!(!unblock(&mut dependent, &[], &[], &BTreeMap::new())?);
        decide(&mut blocker, &blocker_id, "creator.md", true, "", false)?;
        assert!(unblock(&mut dependent, std::slice::from_ref(&blocker_id), &[], &BTreeMap::new())?);
        assert_eq!(notifications(&dependent)?.len(), 1);
        assert!(!unblock(&mut dependent, std::slice::from_ref(&blocker_id), &[], &BTreeMap::new())?);
        assert_eq!(notifications(&dependent)?.len(), 1);
        Ok(())
    }

    #[test]
    fn transferring_keeps_id_creator_and_prevents_id_reuse() -> Result<(), String> {
        let mut source = task("source.md", false);
        let mut to = task("target.md", false);
        to.items.clear();
        let id = sync(&mut source)?[0].id.clone();
        transfer(&mut source, &mut to, &id)?;
        assert_eq!(read(&to)?[0].creator, "source.md");
        assert!(can_close(&source, &[source.clone(), to.clone()]).is_err());
        crate::tasks::add_item(&mut source, "another request", false)?;
        assert_ne!(sync(&mut source)?[0].id, id);
        assert_eq!(read(&to)?[0].id, id);
        Ok(())
    }
}
