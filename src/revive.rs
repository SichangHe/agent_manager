//! Revive agents that failed or went away: first try to resume the session, then replace it if that did not work.
// 🧑 (via human_mgr, relayed by the main manager, 2026-11-11) "Agent should handle all agent resumptions, or maybe just restart those agents if resumption doesn't work"
// Never touches held or quota-paused agents: `omnigent::status` reports them `paused`, so they never reach `found`.

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use crate::omnigent::Live;
use crate::store::Store;
use crate::tasks::Task;
use crate::work::Problem;
use crate::quota_core::Status;
use crate::{agents, claude_first, fallback, omnigent, quota_observer};

type Settings = BTreeMap<String, String>;

/// In an agent's evidence: its runner still runs.
const RUNNING: &str = "runner_online=True";
const RECORD: &str = "amh-revive.json";
/// Seconds a resume gets before the agent is replaced instead.
const RESUME_WAIT_S: i64 = 600;
/// Seconds a runner must be gone before its background commands count as lost, so that a short loss of connection does not.
const GONE_S: i64 = 50;
/// No replacement within this many seconds of the agent's start (no-thrash rule: "not within 30 min").
const MIN_AGE_S: i64 = 1800;
/// Replacements per hour over all agents, so an outage does not restart everything at once.
const MAX_REPLACES_H: usize = 6;
const HOUR_S: i64 = 3600;
/// More agents down at once than this looks like an Omnigent or provider outage, or a reboot.
const MAX_DOWN: usize = 10;
/// During such an outage, runners started per pass (a pass is a minute), at the machine's start rate.
const OUTAGE_STARTS: usize = 2;
/// During such an outage, resumes sent per pass to agents whose runner still runs: they cost only a turn.
const OUTAGE_RESUMES: usize = 10;
/// An outage that lasts this long is treated as over: what is still down is replaced as usual (capped per hour).
// 🧑 "Agent should handle all agent resumptions, or maybe just restart those agents if resumption doesn't work": after the Nov 25 reboot 17-28 agents stayed down for hours because the outage guard did nothing.
const OUTAGE_S: i64 = 1800;

/// Per task: the agent address last seen, when it was first seen failed-or-not, and when it was resumed.
#[derive(Default, Clone, PartialEq, Debug)]
struct Seen {
    at: String,
    seen_s: i64,
    resumed_s: Option<i64>,
    /// Background commands last seen running, and the runner they ran under.
    jobs: Vec<String>,
    runner: String,
    /// When that runner was first seen gone.
    gone_s: Option<i64>,
    /// The runner of the turn that was running when last seen online; empty when the turn had ended.
    turn: String,
    /// When that turn's runner was first seen gone.
    cut_s: Option<i64>,
}

#[derive(Default, Clone, PartialEq, Debug)]
struct State {
    tasks: BTreeMap<String, Seen>,
    replaces_s: Vec<i64>,
    /// When the current stretch of more than `MAX_DOWN` agents down began.
    outage_s: Option<i64>,
    /// When an agent was last seen that the proxy keeps refusing, once a main manager was told.
    refused_s: Option<i64>,
}

impl State {
    fn from_json(value: &Value) -> Self {
        let mut state = Self::default();
        if let Some(tasks) = value["tasks"].as_object() {
            for (name, seen) in tasks {
                state.tasks.insert(
                    name.clone(),
                    Seen {
                        at: seen["at"].as_str().unwrap_or_default().to_owned(),
                        seen_s: seen["seen_s"].as_i64().unwrap_or_default(),
                        resumed_s: seen["resumed_s"].as_i64(),
                        jobs: seen["jobs"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
                        runner: seen["runner"].as_str().unwrap_or_default().to_owned(),
                        gone_s: seen["gone_s"].as_i64(),
                        turn: seen["turn"].as_str().unwrap_or_default().to_owned(),
                        cut_s: seen["cut_s"].as_i64(),
                    },
                );
            }
        }
        state.replaces_s = value["replaces_s"]
            .as_array()
            .map(|all| all.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        state.outage_s = value["outage_s"].as_i64();
        state.refused_s = value["refused_s"].as_i64();
        state
    }

    fn to_json(&self) -> Value {
        let tasks: serde_json::Map<String, Value> = self
            .tasks
            .iter()
            .map(|(name, seen)| {
                (
                    name.clone(),
                    json!({"at": seen.at, "seen_s": seen.seen_s, "resumed_s": seen.resumed_s,
                        "jobs": seen.jobs, "runner": seen.runner, "gone_s": seen.gone_s,
                        "turn": seen.turn, "cut_s": seen.cut_s}),
                )
            })
            .collect();
        json!({"tasks": tasks, "replaces_s": self.replaces_s, "outage_s": self.outage_s, "refused_s": self.refused_s})
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Resume,
    Wait,
    Replace,
    Capped,
}

/// What to do now with a failed or missing agent; pure.
fn step(seen: &Seen, replaces_s: &[i64], now_s: i64) -> Step {
    let Some(resumed_s) = seen.resumed_s else {
        return Step::Resume;
    };
    if now_s < resumed_s + RESUME_WAIT_S || now_s < seen.seen_s + MIN_AGE_S {
        return Step::Wait;
    }
    if replaces_s.iter().filter(|&&s| s > now_s - HOUR_S).count() >= MAX_REPLACES_H {
        return Step::Capped;
    }
    Step::Replace
}

/// Follow an agent's background commands; true when they died with their runner, which the agent cannot know: its turn had ended, and it waits for them.
// exxact_main_manager.md, 2026-12-23: the Omnigent host was killed and restarted without its runners, and "agents idle but waiting on a background job are not noticed".
fn lost_jobs(seen: &mut Seen, live: &Live, now_s: i64) -> bool {
    if live.online && !live.jobs.is_empty() {
        // Commands under a new runner do not bring the old ones back.
        if seen.jobs.is_empty() || seen.runner == live.runner {
            (seen.jobs, seen.runner, seen.gone_s) = (live.jobs.clone(), live.runner.clone(), None);
            return false;
        }
    }
    if seen.jobs.is_empty() {
        return false;
    }
    if live.online && live.runner == seen.runner {
        seen.gone_s = None;
        if live.ended {
            // They finished, and Omnigent woke the agent itself.
            seen.jobs.clear();
        }
        return false;
    }
    if live.runner == seen.runner && live.ended && live.runner.starts_with(crate::meta_harness::RUNNER) {
        // Meta Harness stops an idle agent's program only once its commands finished, and gives another runner ID when they were lost.
        seen.jobs.clear();
        return false;
    }
    now_s >= *seen.gone_s.get_or_insert(now_s) + GONE_S
}

/// Follow an agent's turn; true when its runner went away in the middle of it: Omnigent then shows the agent as idle, and nothing continues the turn.
// omnigent_memory.md, 2026-12-25: after a reboot "an agent that was in the middle of a turn does not go on by itself; it needs a message".
fn cut_turn(seen: &mut Seen, live: &Live, now_s: i64) -> bool {
    if live.online {
        // Also under a new runner: something woke it, and it has its conversation.
        seen.turn = if live.ended { String::new() } else { live.runner.clone() };
        seen.cut_s = None;
        return false;
    }
    if live.runner == seen.turn && live.ended && live.runner.starts_with(crate::meta_harness::RUNNER) {
        // Meta Harness gives another runner ID when a turn was cut off, as in `lost_jobs`.
        seen.turn.clear();
    }
    !seen.turn.is_empty() && now_s >= *seen.cut_s.get_or_insert(now_s) + GONE_S
}

const CUT_TEXT: &str = "amh: the process that ran your session stopped in the middle of your turn (for example a reboot of the machine). Resume from where you left off: check what your last commands really did, and your open items with `amh todo list`. Background commands and timers you had running are gone: start again those you still need.";

fn lost_text(jobs: &[String]) -> String {
    let shown = jobs.iter().take(5).map(|job| format!("\n- {job}")).collect::<String>();
    let more = jobs.len().saturating_sub(5);
    let more = if more > 0 { format!("\n- and {more} more") } else { String::new() };
    format!(
        "amh: the process that ran your session stopped (for example a restart of Omnigent's host), and with it the background commands and timers you had running:{shown}{more}\nNothing will wake you for them. Look at what they left behind, start again what you still need, and continue your task."
    )
}

/// Whether the fallback owns this failure: a Codex agent failing on 429s, capacity, or a dropped stream.
fn fallback_owns(task: &Task, evidence: &str) -> bool {
    task.field("tool") == Some("codex") && fallback::capacity_429(evidence)
}

/// Whether the model proxy itself refused the agent, on a block it keeps after a provider's limit: a new agent would be refused too.
// Dec 24 2026: the M1's proxy kept such a block for 13 h although the quota was back after 5 minutes; amh replaced 4 agents again and again.
fn proxy_refuses(evidence: &str) -> bool {
    evidence.contains("All credentials for model") && evidence.contains("cooling down")
}

fn refused_text(machine: &str, names: &[&str], quota: &str) -> String {
    format!(
        "amh: on {machine} the model proxy itself refuses {}: \"All credentials ... are cooling down\". Claude's quota as last published: {quota}. If there is quota, the proxy's block is old: clear it by setting the login's file to disabled and at once back to enabled (PATCH /v0/management/auth-files/status), or by restarting that proxy. amh does not replace these agents; it wakes them every {} minutes.",
        names.join(", "),
        MIN_AGE_S / 60
    )
}

/// Tell the first main manager that is not down itself, on this machine or another.
pub fn tell_main_manager(settings: &Settings, store: &Store, down: &BTreeSet<String>, text: &str) -> Result<String, String> {
    let managers = crate::settings::main_managers(settings);
    let to = managers.into_iter().find(|name| !down.contains(name)).ok_or("no main manager is up")?;
    match crate::remote::topic_for(settings, store, &to)? {
        Some(topic) => crate::remote::post(settings, &topic, text).map(drop)?,
        None => omnigent::send(settings, &agents::address_of(store, &to)?, text)?,
    }
    Ok(to)
}

/// One watcher pass: resume each unheld failed or gone agent once, then replace it if it is still down.
pub fn pass(
    settings: &Settings,
    store: &Store,
    found: &[(Task, Problem, String)],
    now_s: i64,
) -> Vec<String> {
    let mut logs = Vec::new();
    let mut state = State::from_json(
        &serde_json::from_str(&store.record(RECORD).unwrap_or_default()).unwrap_or(Value::Null),
    );
    let before = state.clone();
    let active = store.active().unwrap_or_default();
    let mut waiting: BTreeSet<String> = BTreeSet::new();
    // Remember when each agent address was first seen, so a new agent is never replaced within `MIN_AGE_S`.
    state
        .tasks
        .retain(|name, _| active.iter().any(|t| &t.name == name));
    for task in &active {
        let at = task.address();
        let entry = state.tasks.entry(task.name.clone()).or_default();
        if entry.at != at {
            *entry = Seen {
                at: at.to_owned(),
                seen_s: now_s,
                ..Seen::default()
            };
        }
    }
    let mut down: BTreeMap<&str, (&Task, &String)> = found
        .iter()
        .filter(|(task, problem, evidence)| {
            matches!(problem, Problem::Missing | Problem::Error)
                && !fallback_owns(task, evidence)
                && task.address().starts_with(omnigent::PREFIX)
                // Omnigent not answering says nothing about the agent.
                && !evidence.contains("Omnigent is unreachable")
        })
        .map(|(task, _, evidence)| (task.name.as_str(), (task, evidence)))
        .collect();
    // Refused by an API key without credit: the subscriptions have just run out, or the key was just tried again. Either way the observer should look now, not in up to 5 minutes.
    if down.iter().any(|(name, (_, evidence))| evidence.contains("Credit balance is too low") && state.tasks.get(*name).is_some_and(|seen| seen.resumed_s.is_none())) {
        let _ = std::fs::write(store.state_dir.join(quota_observer::POLL_NOW), "");
    }
    // While Claude's quota is out, a resumed Claude agent only fails again and is then replaced: wait for the quota, then resume it, also one resumed in vain just before.
    // Dec 23 2026: "agents failed for quota did not all resume" (oak_proxy.md, exxact_mig_low.md).
    let claude_down: Vec<&str> = down.iter().filter(|(_, (task, _))| task.field("tool") == Some("claude")).map(|(name, _)| *name).collect();
    let quota = if claude_down.is_empty() { Ok(Status::Unknown) } else { claude_first::quota(settings, &store.state_dir, now_s) };
    if !claude_down.is_empty() && matches!(quota, Ok(Status::Exhausted)) {
        logs.push(format!("revive: {} Claude agents down wait for Claude quota", claude_down.len()));
        for name in claude_down {
            down.remove(name);
            waiting.insert(name.to_owned());
            if let Some(seen) = state.tasks.get_mut(name) {
                seen.resumed_s = None;
            }
        }
    }
    // An agent that stayed up for `MIN_AGE_S` after a resume gets a fresh resume next time; one that falls over sooner is replaced.
    for (name, seen) in &mut state.tasks {
        if !down.contains_key(name.as_str())
            && seen.resumed_s.is_some_and(|s| now_s >= s + MIN_AGE_S)
        {
            seen.resumed_s = None;
        }
    }
    // Many down at once (an outage or a reboot): resume a few per pass and replace nobody, until it has lasted `OUTAGE_S`.
    let outage = down.len() > MAX_DOWN;
    state.outage_s = match (outage, state.outage_s) {
        (false, _) => None,
        (true, Some(since)) => Some(since),
        (true, None) => Some(now_s),
    };
    let young_outage = state.outage_s.is_some_and(|since| now_s < since + OUTAGE_S);
    if outage {
        logs.push(format!(
            "revive: {} agents down at once (outage since {}s ago); resuming {OUTAGE_RESUMES} per pass, {OUTAGE_STARTS} of them without a runner{}",
            down.len(),
            now_s - state.outage_s.unwrap_or(now_s),
            if young_outage { ", replacing none yet" } else { "" }
        ));
    }
    let down_names: BTreeSet<String> = down.keys().map(|&name| name.to_owned()).chain(waiting).collect();
    let mut starts_left = if outage { OUTAGE_STARTS } else { usize::MAX };
    let mut resumes_left = if outage { OUTAGE_RESUMES } else { usize::MAX };
    let mut replaced = young_outage;
    let mut refused: Vec<&str> = Vec::new();
    state.replaces_s.retain(|&s| s > now_s - HOUR_S);
    for (name, (task, evidence)) in down {
        let Some(seen) = state.tasks.get(name).cloned() else {
            continue;
        };
        let next = step(&seen, &state.replaces_s, now_s);
        if matches!(next, Step::Replace | Step::Capped) && proxy_refuses(evidence) {
            refused.push(name);
            if seen.resumed_s.is_some_and(|s| now_s >= s + MIN_AGE_S)
                && let Some(seen) = state.tasks.get_mut(name)
            {
                seen.resumed_s = None; // the next pass wakes it again
            }
            continue;
        }
        match next {
            Step::Wait | Step::Capped => {}
            Step::Resume if resumes_left == 0 || starts_left == 0 && !evidence.contains(RUNNING) => {}
            Step::Resume => {
                let text = "amh: your session failed or stopped. Resume your task from where you left off: check your open items with `amh todo list`. Background commands and timers you had running are gone: start again those you still need.";
                let sent = omnigent::send(settings, task.address(), text);
                if sent.as_ref().is_err_and(|error| error == omnigent::NO_SLOT) {
                    continue;
                }
                resumes_left -= 1;
                if !evidence.contains(RUNNING) {
                    starts_left -= 1;
                }
                logs.push(format!(
                    "{name}: down ({evidence}); resume sent: {}",
                    sent.as_ref()
                        .map_or_else(Clone::clone, |()| "ok".to_owned())
                ));
                if let Some(seen) = state.tasks.get_mut(name) {
                    seen.resumed_s = Some(now_s);
                    seen.jobs.clear();
                    seen.turn.clear();
                }
            }
            Step::Replace if replaced => {}
            Step::Replace => {
                replaced = true;
                // Re-check just before: still the same agent, still down, still not held.
                let fresh = store.load(name).ok();
                let still = fresh.as_ref().is_some_and(|t| t.address() == seen.at)
                    && omnigent::held(&seen.at).is_none()
                    && matches!(
                        omnigent::fetched_status(settings, &seen.at).0,
                        "missing" | "error"
                    );
                if !still {
                    logs.push(format!(
                        "{name}: changed or recovered before replacement; skipped"
                    ));
                    continue;
                }
                let reason = format!("because its agent stayed down after a resume ({evidence})");
                let message = "Your previous agent failed or went away and did not come back after a resume. Continue the task.";
                match agents::replace(settings, store, name, message, None, &reason) {
                    Ok(new) => {
                        state.replaces_s.push(now_s);
                        logs.push(format!("{name}: replaced by {new} {reason}"));
                    }
                    Err(error) => {
                        logs.push(format!("{name}: replacement failed: {error}"));
                        // Retry later only after another full resume wait.
                        if let Some(seen) = state.tasks.get_mut(name) {
                            seen.resumed_s = Some(now_s);
                        }
                    }
                }
            }
        }
    }
    if !refused.is_empty() {
        // Once for each stretch; between two tries an agent is not down for a moment.
        if state.refused_s.is_none_or(|s| now_s >= s + 2 * MIN_AGE_S) {
            let quota = match &quota {
                Ok(status) => status.name().to_owned(),
                Err(error) => format!("unknown ({error})"),
            };
            let machine = crate::remote::machine(settings).unwrap_or_else(|| "this machine".to_owned());
            let text = refused_text(&machine, &refused, &quota);
            match tell_main_manager(settings, store, &down_names, &text) {
                Ok(to) => {
                    state.refused_s = Some(now_s);
                    logs.push(format!("revive: the proxy refuses {}; told {to}", refused.join(", ")));
                }
                Err(error) => logs.push(format!("revive: the proxy refuses {}; telling a main manager failed: {error}", refused.join(", "))),
            }
        } else {
            state.refused_s = Some(now_s);
        }
    }
    for (name, seen) in &mut state.tasks {
        let Some(live) = omnigent::live(&seen.at).filter(|_| omnigent::held(&seen.at).is_none()) else {
            continue;
        };
        let cut = cut_turn(seen, &live, now_s);
        if !(lost_jobs(seen, &live, now_s) || cut) || resumes_left == 0 || starts_left == 0 || down_names.contains(name) {
            continue;
        }
        let text = if seen.jobs.is_empty() { CUT_TEXT.to_owned() } else { lost_text(&seen.jobs) };
        let sent = omnigent::send(settings, &seen.at, &text);
        if sent.as_ref().is_err_and(|error| error == omnigent::NO_SLOT) {
            continue;
        }
        resumes_left -= 1;
        starts_left -= 1;
        logs.push(format!(
            "{name}: its runner is gone with {} background command(s){}; told it: {}",
            seen.jobs.len(),
            if cut { " in the middle of a turn" } else { "" },
            sent.map_or_else(|error| error, |()| "ok".to_owned())
        ));
        seen.jobs.clear();
        seen.turn.clear();
        (seen.gone_s, seen.cut_s) = (None, None);
    }
    if state != before
        && let Err(error) = store.set_record(RECORD, &state.to_json().to_string())
    {
        logs.push(format!("revive: cannot save {RECORD}: {error}"));
    }
    logs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(seen_s: i64, resumed_s: Option<i64>) -> Seen {
        Seen {
            at: "omnigent://a".into(),
            seen_s,
            resumed_s,
            ..Seen::default()
        }
    }

    #[test]
    fn claude_agents_wait_for_quota_and_then_get_a_fresh_resume() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-revive-quota-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root)?;
        let store = Store { root: root.clone(), state_dir: root.clone() };
        crate::database::Database::open(&root.join("amh.sqlite3"))?;
        let task = Task::parse("x.md", "---\nstatus: running\ntool: claude\nrunat: omnigent://a\n---\n")?;
        store.save(&task)?;
        // Resumed in vain just before, and old enough to be replaced.
        let state = State { tasks: BTreeMap::from([("x.md".to_owned(), seen(1, Some(2)))]), ..State::default() };
        store.set_record(RECORD, &state.to_json().to_string())?;
        let now_s = 100_000;
        std::fs::write(crate::quota_observer::snapshot_path(&root), json!({"generated_at": now_s, "pools": {"claude": {"state": "exhausted"}}}).to_string())?;
        let found = [(task, Problem::Error, "session_status=failed runner_online=True Credit balance is too low".to_owned())];
        let logs = pass(&Settings::new(), &store, &found, now_s);
        assert_eq!(logs, ["revive: 1 Claude agents down wait for Claude quota"]);
        let after = State::from_json(&serde_json::from_str(&store.record(RECORD)?)?);
        assert_eq!(after.tasks["x.md"].resumed_s, None, "gets a resume once the quota is back");
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn an_agent_the_proxy_refuses_is_woken_now_and_then_but_never_replaced() -> Result<(), Box<dyn std::error::Error>> {
        const EVIDENCE: &str = "session_status=failed runner_online=True last_task_error={\"message\":\"API Error: Request rejected (429) · All credentials for model claude-opus-5-6 are cooling down via provider claude";
        assert!(proxy_refuses(EVIDENCE) && !proxy_refuses("Request rejected (429)"));
        let root = std::env::temp_dir().join(format!("amh-revive-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root)?;
        let store = Store { root: root.clone(), state_dir: root.clone() };
        crate::database::Database::open(&root.join("amh.sqlite3"))?;
        let task = Task::parse("x.md", "---\nstatus: running\ntool: claude\nrunat: omnigent://a\n---\n")?;
        store.save(&task)?;
        let now_s = 100_000;
        let run = |resumed_s: i64, refused_s: Option<i64>| -> Result<(Vec<String>, State), Box<dyn std::error::Error>> {
            let state = State { tasks: BTreeMap::from([("x.md".to_owned(), seen(1, Some(resumed_s)))]), refused_s, ..State::default() };
            store.set_record(RECORD, &state.to_json().to_string())?;
            let logs = pass(&Settings::new(), &store, &[(task.clone(), Problem::Error, EVIDENCE.to_owned())], now_s);
            Ok((logs, State::from_json(&serde_json::from_str(&store.record(RECORD)?)?)))
        };
        // Nobody can be told here, so the next pass tries to tell again.
        let (logs, after) = run(now_s - 700, None)?;
        assert_eq!(logs, ["revive: the proxy refuses x.md; telling a main manager failed: no main manager is up"]);
        assert_eq!((after.refused_s, after.tasks["x.md"].resumed_s, after.replaces_s.len()), (None, Some(now_s - 700), 0));
        // Told already, and the last try is 30 minutes old: silent, and the next pass wakes the agent.
        let (logs, after) = run(now_s - 1800, Some(now_s - 60))?;
        assert!(logs.is_empty(), "{logs:?}");
        assert_eq!((after.refused_s, after.tasks["x.md"].resumed_s), (Some(now_s), None));
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    fn live(online: bool, runner: &str, ended: bool, jobs: &[&str]) -> Live {
        Live { online, runner: runner.into(), ended, jobs: jobs.iter().map(|&j| j.to_owned()).collect(), model: None, tokens: None, acted_s: None, asked: false }
    }

    #[test]
    fn meta_harness_says_itself_when_commands_are_lost() {
        let live = |online: bool, runner: &str, jobs: &[&str]| Live { online, runner: runner.to_owned(), ended: true, jobs: jobs.iter().map(|&job| job.to_owned()).collect(), model: None, tokens: None, acted_s: None, asked: false };
        let mut finished = Seen::default();
        assert!(!lost_jobs(&mut finished, &live(true, "meta_harness:0", &["suite"]), 0));
        assert!((1..9).all(|n| !lost_jobs(&mut finished, &live(false, "meta_harness:0", &[]), n * 60)), "its program stopped because it was idle");
        let mut killed = Seen::default();
        assert!(!lost_jobs(&mut killed, &live(true, "meta_harness:0", &["suite"]), 0));
        assert!((1..9).any(|n| lost_jobs(&mut killed, &live(false, "meta_harness:1", &[]), n * 60)));
    }

    #[test]
    fn background_commands_that_died_with_their_runner_are_told_once_the_runner_stays_gone() {
        let mut s = seen(0, None);
        assert!(!lost_jobs(&mut s, &live(false, "r1", true, &[]), 0), "an idle agent whose runner is parked lost nothing");
        assert!(!lost_jobs(&mut s, &live(true, "r1", true, &["suite"]), 60));
        assert!(!lost_jobs(&mut s, &live(true, "r1", false, &[]), 120), "a turn hides the commands, they still run");
        assert!(!lost_jobs(&mut s, &live(false, "r1", true, &[]), 180), "perhaps only the connection");
        assert!(!lost_jobs(&mut s, &live(true, "r1", false, &[]), 200) && s.gone_s.is_none());
        assert!(!lost_jobs(&mut s, &live(false, "r1", true, &[]), 240));
        assert!(lost_jobs(&mut s, &live(false, "r1", true, &[]), 300));
        assert!(lost_jobs(&mut s, &live(true, "r2", false, &["new"]), 360), "also when something else woke it under a new runner");
        assert!(lost_text(&s.jobs).contains("- suite"));
        let mut done = seen(0, None);
        lost_jobs(&mut done, &live(true, "r1", true, &["suite"]), 0);
        assert!(!lost_jobs(&mut done, &live(true, "r1", true, &[]), 60) && done.jobs.is_empty(), "they finished");
        assert!(!lost_jobs(&mut done, &live(false, "r1", true, &[]), 600));
    }

    #[test]
    fn a_turn_cut_off_with_its_runner_is_told_once_the_runner_stays_gone() {
        let mut s = seen(0, None);
        assert!(!cut_turn(&mut s, &live(true, "r1", false, &[]), 0));
        // The state survives the reboot in the store; Omnigent may forget or keep the turn.
        let mut s = State::from_json(&State { tasks: BTreeMap::from([("x.md".to_owned(), s)]), ..State::default() }.to_json()).tasks.remove("x.md").unwrap_or_default();
        assert!(!cut_turn(&mut s, &live(false, "r1", true, &[]), 60), "perhaps only the connection");
        assert!(cut_turn(&mut s.clone(), &live(false, "r1", true, &[]), 120));
        assert!(cut_turn(&mut s.clone(), &live(false, "", false, &[]), 120));
        assert!(!cut_turn(&mut s, &live(true, "r2", false, &[]), 120), "something else woke it");
        assert!(!cut_turn(&mut s, &live(true, "r2", true, &[]), 180));
        assert!((4..9).all(|n| !cut_turn(&mut s, &live(false, "r2", true, &[]), n * 60)), "an idle agent lost nothing");
    }

    #[test]
    fn first_resume_then_wait_then_replace() {
        assert_eq!(step(&seen(0, None), &[], 5000), Step::Resume);
        assert_eq!(step(&seen(0, Some(5000)), &[], 5000 + 599), Step::Wait);
        assert_eq!(step(&seen(0, Some(5000)), &[], 5000 + 600), Step::Replace);
    }

    #[test]
    fn a_young_agent_is_never_replaced() {
        assert_eq!(step(&seen(1000, Some(1000)), &[], 1000 + 1799), Step::Wait);
        assert_eq!(
            step(&seen(1000, Some(1000)), &[], 1000 + 1800),
            Step::Replace
        );
    }

    #[test]
    fn replacements_are_capped_per_hour() {
        let recent = [100, 200, 300, 400, 500, 600];
        assert_eq!(step(&seen(0, Some(0)), &recent, 3000), Step::Capped);
        assert_eq!(step(&seen(0, Some(0)), &recent, 3650), Step::Capped);
        assert_eq!(step(&seen(0, Some(0)), &recent, 4300), Step::Replace);
    }

    #[test]
    fn state_round_trips() {
        let mut state = State::default();
        state.tasks.insert("x.md".into(), Seen { jobs: vec!["a".into()], runner: "r".into(), gone_s: Some(5), turn: "r".into(), cut_s: Some(6), ..seen(3, Some(4)) });
        state.replaces_s = vec![9];
        state.outage_s = Some(7);
        state.refused_s = Some(8);
        assert_eq!(State::from_json(&state.to_json()), state);
    }
}
