//! Talking to the Omnigent server, which runs every agent session: send, status, stop, launch.
// Agents run on Omnigent only, not tmux.

use crate::shared::{GatherExt as _, AddAll as _};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::tasks::Task;

pub const PREFIX: &str = "omnigent://";
/// Ends a multi-line message to Claude Code, which shows such a message as pasted text and acts on it only when told to.
// The note is short and appended to the message itself.
const FOLLOW_UP: &str = "(Sent to you through amh; act on it.)";
const WAIT: Duration = Duration::from_secs(90);
/// Agent starts, including wakes of a session whose runner is offline, allowed per minute on the whole machine.
// amh itself queues every agent start and session resume, the watcher's retries included, so the whole machine stays within a safe rate whoever asks.
const STARTS_PER_MIN: usize = 2;

/// Starts allowed per minute: `launch.starts_per_minute` in config.toml, else `STARTS_PER_MIN`; read on every check so a change applies at once.
fn starts_per_min(settings: &Settings) -> usize {
    settings.get("launch.starts_per_minute")
        .and_then(|v| v.parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(STARTS_PER_MIN)
}

fn memory_low(settings: &Settings) -> bool {
    let Some(min) = settings.get("launch.min_available_mib").and_then(|v| v.parse().ok()) else {
        return false;
    };
    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    below_reserve(&meminfo, min)
}

fn below_reserve(meminfo: &str, min_mib: u64) -> bool {
    let available = meminfo.lines().find_map(|line| {
        line.strip_prefix("MemAvailable:")?.split_whitespace().next()?.parse::<u64>().ok()
    });
    available.is_none_or(|kib| kib / 1024 < min_mib)
}

fn waiters(text: &str) -> Vec<String> {
    serde_json::from_str::<Vec<Value>>(text)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|waiter| match waiter {
            Value::Number(pid) => Some(format!("{pid}:{pid}")),
            Value::String(waiter) => Some(waiter),
            _ => None,
        })
        .filter(|waiter| waiter.split_once(':').is_some_and(|(pid, tid)| thread_alive(pid, tid)))
        .gather()
}

/// Wait until starting one more agent keeps the machine within `STARTS_PER_MIN`, then record the start.
///
/// The start times of the last minute live in `amh-starts.json` in the state folder, under a lock shared by every amh process.
/// Set by the watcher: it must never sleep for a slot, since that would hold up the human's mail; a send over the limit fails and is retried on a later poll.
/// The error a start over the per-minute limit gets when the caller does not wait; `fallback` matches it.
/// The message that compacts an agent's context.
pub const COMPACT: &str = "/compact";
/// The refusal to compact a Codex agent during a turn, when its program would ignore it (`compact.rs`).
pub const IN_TURN: &str = "Codex compacts only between turns; retried later";
pub const NO_SLOT: &str =
    "no agent start slot free this minute (launch.starts_per_minute, default 2); retried later";

pub static NO_WAIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How many starts wait ahead of a new one, counting a full current minute as one; 0 means a start can go now.
pub fn start_backlog() -> usize {
    let path = crate::settings::state_dir().join("amh-starts.json");
    let read = |p: &std::path::Path| std::fs::read_to_string(p).ok();
    let settings = crate::settings::load().unwrap_or_default();
    let waiting = waiters(&read(&path.with_extension("queue.json")).unwrap_or_default()).len();
    let now_s = chrono::Utc::now().timestamp();
    let starts: Vec<i64> = read(&path)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let full = starts.iter().filter(|at| now_s - **at < 60).count() >= starts_per_min(&settings);
    waiting + usize::from(full || memory_low(&settings))
}

#[cfg(target_os = "linux")]
fn thread_id() -> i64 {
    // SAFETY: gettid has no preconditions.
    i64::from(unsafe { libc::gettid() })
}

/// Off Linux: an ID unique among this process's threads; `thread_alive` then checks only the process.
#[cfg(not(target_os = "linux"))]
fn thread_id() -> i64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(format!("{:?}", std::thread::current().id()).as_bytes());
    (hasher.finish() >> 1) as i64
}

#[cfg(target_os = "linux")]
fn thread_alive(pid: &str, tid: &str) -> bool {
    std::path::Path::new(&format!("/proc/{pid}/task/{tid}")).exists()
}

#[cfg(not(target_os = "linux"))]
fn thread_alive(pid: &str, _: &str) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    pid.parse().is_ok_and(|pid: libc::pid_t| unsafe { libc::kill(pid, 0) } == 0)
}

thread_local! {
    /// Set while the human's own order (e.g. "replace this agent with Claude") starts an agent: it skips the start limit and the queue.
    // An order to replace an agent must not wait behind bulk replacements that hold every start slot.
    pub static HUMAN_ORDER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn start_slot(title: &str) -> Result<(), String> {
    if HUMAN_ORDER.with(|order| order.get()) {
        return Ok(());
    }
    let path = crate::settings::state_dir().join("amh-starts.json");
    // A burst of wakes can keep a start waiting for long, so waiters are served in arrival order.
    let queue_path = path.with_extension("queue.json");
    // One waiter per thread: the daemon serves many starts in one process.
    let me = format!("{}:{}", std::process::id(), thread_id());
    // The watcher does not wait for slots; a request it serves does.
    let wait = crate::request::serving() || !NO_WAIT.load(std::sync::atomic::Ordering::Relaxed);
    let given_up = Instant::now() + Duration::from_secs(1800);
    let mut told = crate::request::serving();
    loop {
        let settings = crate::settings::load()?;
        let priority = crate::settings::priority_tasks(&settings).any(|tag| tag == title);
        let blocked = !priority && memory_low(&settings);
        let lock = std::fs::File::create(path.with_extension("lock"))
            .map_err(|e| format!("cannot open the start lock: {e}"))?;
        lock.lock()
            .map_err(|e| format!("cannot lock the start record: {e}"))?;
        // Older amh binaries write bare pids (numbers); read both, so neither kind drops the other's waiters.
        let mut queue = waiters(&std::fs::read_to_string(&queue_path).unwrap_or_default());
        if wait && !queue.contains(&me) {
            queue.push(me.clone());
        }
        let now_s = chrono::Utc::now().timestamp();
        let mut starts: Vec<i64> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        starts.retain(|at| now_s - at < 60);
        let my_turn = priority || queue.first().is_none_or(|head| *head == me);
        let outcome = if !blocked && starts.len() < starts_per_min(&settings) && my_turn {
            starts.push(now_s);
            queue.retain(|waiter| *waiter != me);
            crate::taskfile::write(&path, &json!(starts).to_string())
                .map_err(|e| format!("cannot write the start record: {e}"))
                .map(|()| true)
        } else if !wait {
            Err(NO_SLOT.to_owned())
        } else if Instant::now() >= given_up {
            queue.retain(|waiter| *waiter != me);
            Err("waited 30 min for a start slot (launch.starts_per_minute, default 2)".to_owned())
        } else {
            Ok(false)
        };
        crate::taskfile::write(&queue_path, &json!(queue).to_string())
            .map_err(|e| format!("cannot write the start queue: {e}"))?;
        drop(lock);
        match outcome {
            Ok(true) => break Ok(()),
            Ok(false) => {
                if !told {
                    told = true;
                    eprintln!("amh: waiting for a start slot: this machine starts at most {} agents a minute (launch.starts_per_minute){}", starts_per_min(&settings), if blocked { ", and memory is low now" } else { "" });
                }
                std::thread::sleep(Duration::from_secs(1))
            }
            Err(error) => break Err(error),
        }
    }
}

type Settings = BTreeMap<String, String>;

/// The session part of an agent address.
pub fn session(address: &str) -> Result<&str, String> {
    address.strip_prefix(PREFIX).ok_or_else(|| {
        format!("{address} is not an Omnigent session; amh reaches agents on Omnigent only")
    })
}

/// Call the Omnigent server and return its JSON answer: a POST when there is a `body`, else a GET.
pub fn api(
    settings: &Settings,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    api_traced(settings, method, path, body, None)
}

/// Correlate a human message with server dispatch timing without recording its contents.
pub struct DeliveryTrace<'a> {
    pub state_dir: &'a std::path::Path,
    pub task: &'a str,
    pub zulip_message_id: &'a str,
}

fn api_traced(
    settings: &Settings,
    method: &str,
    path: &str,
    body: Option<&Value>,
    trace: Option<&DeliveryTrace<'_>>,
) -> Result<Value, String> {
    crate::store::outside_lock("an Omnigent call");
    if let Some(answer) = crate::meta_harness::api(settings, method, path, body) {
        return answer;
    }
    let base = settings
        .get("omnigent.url")
        .map(String::as_str)
        .filter(|url| !url.is_empty())
        .unwrap_or("http://127.0.0.1:6767");
    let url = format!("{base}{path}");
    let agent: ureq::Agent = crate::http::builder()
        .http_status_as_error(false)
        // An import reads and stores a whole conversation.
        .timeout_global(Some(Duration::from_secs(if path == IMPORT { 300 } else { 30 })))
        .build()
        .into();
    let token = settings
        .get("omnigent.token")
        .filter(|token| !token.is_empty())
        .map(|token| format!("Bearer {token}"));
    let began = Instant::now();
    let started_at = chrono::Local::now().to_rfc3339();
    if let Some(trace) = trace {
        let _ = crate::log::event(
            trace.state_dir,
            "dispatch started",
            trace.task,
            json!({"zulip_message_id": trace.zulip_message_id, "path": path, "started_at": started_at}),
        );
    }
    let mut sent = match body {
        Some(body) => {
            let request = if method == "PATCH" {
                agent.patch(&url)
            } else {
                agent.post(&url)
            };
            let mut request = request.header("Content-Type", "application/json");
            if let Some(trace) = trace {
                request = request.header("X-Amh-Zulip-Message-Id", trace.zulip_message_id);
            }
            if let Some(token) = &token {
                request = request.header("Authorization", token);
            }
            request.send_json(body)
        }
        None => {
            let mut request = agent.get(&url);
            if let Some(token) = &token {
                request = request.header("Authorization", token);
            }
            request.call()
        }
    };
    let body_read = sent
        .as_mut()
        .ok()
        .map(|answer| answer.body_mut().read_to_string());
    let body_ok = body_read.as_ref().is_some_and(Result::is_ok);
    let text = body_read.and_then(Result::ok).unwrap_or_default();
    if let Some(trace) = trace {
        let timing_id = sent.as_ref().ok().and_then(|answer| {
            answer
                .headers()
                .get("X-Omnigent-Timing-Id")
                .and_then(|value| value.to_str().ok())
        });
        let _ = crate::log::event(
            trace.state_dir,
            "dispatch finished",
            trace.task,
            json!({"zulip_message_id": trace.zulip_message_id, "path": path,
                "started_at": started_at, "elapsed_ms": began.elapsed().as_secs_f64() * 1000.0,
                "request_id": timing_id, "http_status": sent.as_ref().ok().map(|answer| answer.status().as_u16()),
                "transport_ok": sent.is_ok() && body_ok, "body_ok": body_ok}),
        );
    }
    let answer = sent.map_err(|error| format!("Omnigent is unreachable at {url}: {error}"))?;
    let status = answer.status().as_u16();
    if !(200..300).contains(&status) {
        let shown: String = text.chars().take(300).gather();
        return Err(format!(
            "Omnigent answered {status} for {method} {path}: {shown}"
        ));
    }
    match serde_json::from_str(&text) {
        Ok(answer) => Ok(answer),
        Err(_) if body_ok && text.trim().is_empty() => Ok(Value::Null),
        Err(_) => Err(format!("Omnigent is unreachable at {url}: its answer broke off")),
    }
}

fn post_event(
    settings: &Settings,
    address: &str,
    kind: &str,
    data: Value,
) -> Result<Value, String> {
    api(
        settings,
        "POST",
        &format!("/v1/sessions/{}/events", session(address)?),
        Some(&json!({"type": kind, "data": data})),
    )
}

/// 32 hexadecimal digits that stay the same for the same `key`, in every version of amh.
pub(crate) fn stable_id(key: &str) -> String {
    let hash = |basis: u64| key.bytes().fold(basis, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    format!("{:016x}{:016x}", hash(0xcbf2_9ce4_8422_2325), hash(0x9ae1_6a3b_2f90_404f))
}

/// A message for Omnigent. Its `stable_id`, from `key`, lets Omnigent drop a repeat of a message the agent has not read yet.
fn message_event(text: &str, key: Option<&str>) -> Value {
    let mut data = json!({"role": "user", "content": [{"type": "input_text", "text": text}]});
    if let Some(key) = key {
        data["stable_id"] = stable_id(key).into();
    }
    json!({"type": "message", "data": data})
}

fn post_message(
    settings: &Settings,
    address: &str,
    text: &str,
    key: Option<&str>,
    trace: Option<&DeliveryTrace<'_>>,
) -> Result<Value, String> {
    if let Some(sent) = crate::meta_harness::send(settings, session(address)?, text, key) {
        return sent.map(|()| json!({"queued": true}));
    }
    api_traced(
        settings,
        "POST",
        &format!("/v1/sessions/{}/events", session(address)?),
        Some(
            &message_event(text, key),
        ),
        trace,
    )
}

/// Close a session an agent left for good: stop it and archive it, keeping its history for reading.
// An old session left open after a fork keeps writing into the same files as the new one.
pub fn retire(settings: &Settings, address: &str) -> Result<(), String> {
    let id = session(address)?;
    let _ = post_event(settings, address, "stop_session", json!({}));
    api(
        settings,
        "PATCH",
        &format!("/v1/sessions/{id}"),
        Some(&json!({"archived": true})),
    )?;
    let after = api(
        settings,
        "GET",
        &format!("/v1/sessions/{id}?include_items=false"),
        None,
    )?;
    if after["runner_online"] == true && after["status"] == "running" {
        return Err(format!("{address} is archived but still running"));
    }
    Ok(())
}

/// Deliver `text` to an agent as its next user message.
pub fn send(settings: &Settings, address: &str, text: &str) -> Result<(), String> {
    send_checked(settings, address, text, Delivery::Normal, None, None)
}

enum Delivery<'a> {
    First,
    Normal,
    ThroughPause,
    /// Keeps when the message was posted, after all checks: they can take minutes, and other messages reach the agent meanwhile.
    Immediate(&'a std::cell::Cell<i64>),
    IfIdle(i64),
}

pub(crate) fn first_prompt(settings: &Settings, address: &str, prompt: &str) -> Result<(), String> {
    send_checked(settings, address, prompt, Delivery::First, Some(&format!("first:{address}")), None)
}

/// `send` to an agent only if it is still idle since `acted_s`, as the watcher saw it.
pub fn send_if_idle(settings: &Settings, address: &str, text: &str, acted_s: i64) -> Result<(), String> {
    send_checked(settings, address, text, Delivery::IfIdle(acted_s), None, None)
}

pub(crate) fn still_idle(session: &Value, acted_s: i64) -> bool {
    let live = live_of(session);
    session["status"] == "idle" && live.quiet() && live.acted_s == Some(acted_s)
}

/// What the error of a message says that waits because its agent does (`quota_pause`).
pub const QUOTA_WAIT: &str = "waits for quota, as a low-priority task";

/// The session at `address` as Omnigent has it, without its history.
pub fn session_value(settings: &Settings, address: &str) -> Result<Value, String> {
    api(settings, "GET", &format!("/v1/sessions/{}?include_items=false", session(address)?), None)
}

/// `send` also to an agent that waits for quota: for a message with the human's words, and those before it in the line, which they may build on.
pub fn send_through_pause(settings: &Settings, address: &str, text: &str, key: Option<&str>) -> Result<(), String> {
    send_checked(settings, address, text, Delivery::ThroughPause, key, None)
}

/// `send` for a message that is tried again after an error or a crash: `key` names it, the same at each try, so an agent of Meta Harness gets it once.
pub fn send_keyed(settings: &Settings, address: &str, text: &str, key: &str) -> Result<(), String> {
    send_checked(settings, address, text, Delivery::Normal, Some(key), None)
}

/// `send` without waiting for a start slot, for the human's own messages.
// The watcher delivers the human's messages without waiting behind start slots.
// Agents are held while their account is unavailable and released when it returns.
/// Agents held on purpose, by session id, with the reason; a held agent gets no messages and counts as paused.
fn holds_path() -> std::path::PathBuf {
    crate::settings::state_dir().join("amh-holds.json")
}

thread_local! {
    /// The holds file as this thread read it, and when; reused for a second, so one listing reads it once. `set_hold` clears it.
    static HOLDS: std::cell::RefCell<Option<(Instant, serde_json::Map<String, Value>)>> = const { std::cell::RefCell::new(None) };
}

fn holds() -> serde_json::Map<String, Value> {
    let fresh = HOLDS.with_borrow(|known| {
        known
            .as_ref()
            .filter(|(at, _)| at.elapsed() < Duration::from_secs(1))
            .map(|(_, holds)| holds.clone())
    });
    if let Some(known) = fresh {
        return known;
    }
    let read = read_holds();
    HOLDS.set(Some((Instant::now(), read.clone())));
    read
}

fn read_holds() -> serde_json::Map<String, Value> {
    std::fs::read_to_string(holds_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

/// Why the agent at `address` is held, if it is.
pub fn held(address: &str) -> Option<String> {
    let id = session(address).ok()?;
    holds()
        .get(id)
        .map(|why| why.as_str().unwrap_or("held").to_owned())
}

/// Hold the agent at `address` with `reason`, or release it when `reason` is `None`.
pub fn set_hold(address: &str, reason: Option<&str>) -> Result<(), String> {
    let id = session(address)?;
    HOLDS.set(None);
    let mut all = read_holds();
    match reason {
        Some(reason) => {
            all.insert(id.to_owned(), json!(reason));
        }
        None => {
            all.remove(id);
        }
    }
    crate::taskfile::write(&holds_path(), &Value::Object(all).to_string())
        .map_err(|e| format!("cannot write holds: {e}"))
}

/// The start of the error for a message to a replaced agent; the outbox dead-letters it at once.
pub const SUPERSEDED: &str = "superseded:";

/// The start of the error for a message to a session that was closed for good (`retire`, or archived in Omnigent).
pub const ARCHIVED: &str = "archived:";

/// Whether the agent may have a message although sending it failed with this error: no answer came back, and not already to the look at the session before it.
pub fn maybe_sent(error: &str) -> bool {
    no_answer(error) && !error.contains("?include_items=false")
}

/// Whether the error says that Omnigent or Meta Harness gave no usable answer: it may be back soon, and nothing is known about the agent or the message.
pub fn no_answer(error: &str) -> bool {
    error.contains("Omnigent is unreachable") || error.contains("Omnigent answered 5")
}

/// Whether sending again can never help, so a queue drops the message.
pub fn never_deliverable(error: &str) -> bool {
    error.starts_with(SUPERSEDED) || error.starts_with(ARCHIVED)
}

/// Why nothing is sent to `session`: it is archived, and no active task runs there. A message would start its runner again.
fn archived(address: &str, session: &Value, active: bool) -> Option<String> {
    (session["archived"] == true && !active)
        .then(|| format!("{ARCHIVED} {address} is archived and no active task runs there; not sent"))
}

/// The agent that replaced `address`, when a task's agent moved from it (`Store::save` records `superseded:ADDRESS`) and no
/// active task runs at `address` again; then nothing is sent there and its runner is not started.
// Messages queued for a replaced session must not restart or reach the old runner, also after a watcher restart; current deliveries and handoffs go on.
pub fn superseded(settings: &Settings, address: &str) -> Option<String> {
    if !address.starts_with(PREFIX) {
        return None;
    }
    superseded_in(&crate::store::Store::new(settings), address)
}

/// `superseded` in `store`.
pub fn superseded_in(store: &crate::store::Store, address: &str) -> Option<String> {
    let new = store.record(&format!("superseded:{address}")).ok().filter(|new| !new.trim().is_empty())?;
    let current = store.at(address).ok()?.iter().any(Task::is_active);
    (!current).then(|| new.trim().to_owned())
}

pub fn send_now_traced(
    settings: &Settings,
    address: &str,
    text: &str,
    key: &str,
    trace: Option<&DeliveryTrace<'_>>,
    posted_s: &std::cell::Cell<i64>,
) -> Result<(), String> {
    send_checked(settings, address, text, Delivery::Immediate(posted_s), Some(key), trace)
}

fn send_checked(
    settings: &Settings,
    address: &str,
    text: &str,
    delivery: Delivery<'_>,
    key: Option<&str>,
    trace: Option<&DeliveryTrace<'_>>,
) -> Result<(), String> {
    let slot_checked = !matches!(delivery, Delivery::Immediate(_));
    let through_pause = matches!(delivery, Delivery::ThroughPause | Delivery::Immediate(_));
    if let Some(id) = key
        && let Some(db) = crate::store::Store::new(settings).database()?
        && db.record(&format!("handed:{id}"))?.is_some()
    {
        return Ok(());
    }
    // A queued message to a replaced agent would restart the old runner on retry.
    if let Some(new) = superseded(settings, address) {
        if matches!(delivery, Delivery::First) {
            return Err(format!("first prompt for {address} superseded by {new}"));
        }
        // A planned handover: what comes after it goes to the fresh agent.
        if let Some(new) = crate::renew::follow(&crate::store::Store::new(settings), address)
            && superseded(settings, &new).is_none()
        {
            return send_checked(settings, &new, text, delivery, key, trace);
        }
        return Err(format!("{SUPERSEDED} {address} was replaced by {new}; not sent, and its runner is not started"));
    }
    if !matches!(delivery, Delivery::First) {
        crate::renew::deliver_first(settings, &crate::store::Store::new(settings), address)?;
    }
    if let Some(why) = held(address) {
        return Err(format!("{address} is held ({why}); keep requests pending"));
    }
    // The human's words go through, sent by them or passed on by an agent.
    if !through_pause && !crate::decide::quotes_human(text) && let Some(why) = crate::quota_pause::waiting(address) {
        return Err(format!("{address} {QUOTA_WAIT} ({why}); keep requests pending"));
    }
    let current = match api(
        settings,
        "GET",
        &format!(
            "/v1/sessions/{}?include_items=false&refresh_state=true",
            session(address)?
        ),
        None,
    ) {
        // An agent this machine's Omnigent does not know is on another machine: the agents' Zulip channel carries the message there.
        Err(error) if !matches!(delivery, Delivery::IfIdle(_) | Delivery::First) && crate::remote::elsewhere(settings, &error) => {
            // Notices for an agent on a retired machine never arrive: do not post them.
            let store = crate::store::Store::new(settings);
            let retired = store
                .active_mentioning(&[address.to_owned()])
                .unwrap_or_default()
                .iter()
                .any(|task| task.address() == address && crate::remote::task_retired(settings, task));
            if retired {
                return Err(format!("{address} ran on a retired machine (zulip.retired_machines); nothing sent"));
            }
            return crate::remote::post(settings, address, text).map(|_| ());
        }
        current => current?,
    };
    if let Delivery::IfIdle(acted_s) = delivery
        && !still_idle(&current, acted_s)
    {
        return Err(format!("{address} changed since the idle scan"));
    }
    // The human's own messages (sent without a slot check) reach a closed task's agent.
    if slot_checked && current["archived"] == true {
        let active = crate::store::Store::new(settings).at(address)?.iter().any(Task::is_active);
        if let Some(why) = archived(address, &current, active) {
            return Err(why);
        }
    }
    if !matches!(delivery, Delivery::IfIdle(_) | Delivery::First) && text.trim() != COMPACT {
        let handover = crate::renew::Handover { old: address, message_key: key, wrote: false };
        match crate::renew::on_message(settings, handover, &current, text, matches!(delivery, Delivery::Immediate(_)))? {
            crate::renew::Next::Same => {}
            crate::renew::Next::Started => return Ok(()),
            crate::renew::Next::Moved(new) => return send_checked(settings, &new, text, delivery, key, trace),
        }
    }
    // Omnigent's answer may have taken long. The message would start an agent again that was replaced and stopped meanwhile.
    if superseded(settings, address).is_some() {
        return send_checked(settings, address, text, delivery, key, trace);
    }
    let moved = crate::folders::fall_back(settings, address, &current)?;
    let current = match &moved {
        Some(_) => {
            let mut stopped = current;
            stopped["runner_online"] = json!(false);
            stopped
        }
        None => current,
    };
    if quota_paused(address, &current, crate::quota::Attempt::Reserve)? {
        return Err(format!(
            "{address} is paused for its provider session quota; keep requests pending"
        ));
    }
    let compact_codex = text.trim() == COMPACT && current["harness"].as_str().is_some_and(|harness| harness.contains("codex"));
    if compact_codex && (current["status"] == "running" || !current["active_response_id"].is_null()) {
        quota_paused(address, &current, crate::quota::Attempt::Release)?;
        return Err(IN_TURN.to_owned());
    }
    // A message to a session whose runner is offline starts that runner again.
    if slot_checked && current["runner_online"] != true
        && let Err(error) = start_slot(current["title"].as_str().unwrap_or_default())
    {
        quota_paused(address, &current, crate::quota::Attempt::Release)?;
        return Err(error);
    }
    // Codex reads `/compact` in a message as words.
    if compact_codex {
        let sent = post_event(settings, address, "compact", json!({}));
        if sent.is_err() {
            quota_paused(address, &current, crate::quota::Attempt::Release)?;
        }
        return sent.map(drop);
    }
    let claude = current["harness"]
        .as_str()
        .is_some_and(|harness| harness.contains("claude"));
    let text = &match &moved {
        Some(note) if text.trim() != COMPACT => format!("{note}\n\n{text}"),
        _ => text.to_owned(),
    };
    let text = &if claude && text.trim().contains('\n') {
        format!("{}\n\n{FOLLOW_UP}", text.trim_end())
    } else {
        text.to_owned()
    };
    if let Delivery::Immediate(posted_s) = delivery {
        posted_s.set(crate::replies::now_s());
    }
    let answer = match post_message(settings, address, text, key, trace) {
        Ok(answer) => answer,
        Err(error) => {
            if error.starts_with("Omnigent answered ") {
                quota_paused(address, &current, crate::quota::Attempt::Release)?;
            }
            return Err(error);
        }
    };
    if answer["queued"] != true {
        if answer["queued"] == false {
            quota_paused(address, &current, crate::quota::Attempt::Release)?;
        }
        return Err(format!("{address} did not queue the message: {answer}"));
    }
    Ok(())
}

pub fn session_error(session_value: &Value) -> &str {
    session_value["last_task_error"]
        .as_str()
        .or_else(|| session_value["last_task_error"]["message"].as_str())
        .unwrap_or_default()
}

fn quota_paused(
    address: &str,
    session_value: &Value,
    attempt: crate::quota::Attempt,
) -> Result<bool, String> {
    if session_value["status"].as_str().is_none() {
        return Err(
            "Omnigent returned an invalid session status; quota state is unchanged".to_owned(),
        );
    }
    let error = if session_value["status"] == "failed" {
        session_error(session_value)
    } else {
        ""
    };
    crate::quota::paused(
        &crate::settings::state_dir().join("amh-quota-pauses.json"),
        session(address)?,
        error,
        chrono::Utc::now(),
        updated_at(session_value),
        attempt,
    )
}

/// When a session last changed: an RFC3339 string, or a number of seconds or milliseconds since the epoch.
pub fn updated_at(session_value: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    time_field(session_value, "updated_at")
}

/// A session's time field: an RFC3339 string, or a number of seconds or milliseconds since the epoch.
pub fn time_field(session_value: &Value, key: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let at = &session_value[key];
    at.as_str()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&chrono::Utc))
        .or_else(|| {
            let n = at.as_i64()?;
            if n > 100_000_000_000 {
                chrono::DateTime::from_timestamp_millis(n)
            } else {
                chrono::DateTime::from_timestamp(n, 0)
            }
        })
}

/// A JSON value as the evidence line shows it.
fn shown(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Classify a session as `running`, `ready` (idle), `stuck` (waiting on an unanswered prompt), `error`, or `missing`, with one line of evidence. Pure.
pub fn classify(session: &Value) -> (&'static str, String) {
    let state = session["status"].as_str().unwrap_or_default();
    // The status must show Meta Harness for its agents, not the tool's own harness name.
    let on_meta_harness = session["runner_id"].as_str().is_some_and(|runner| runner.starts_with(crate::meta_harness::RUNNER));
    let evidence = format!(
        "session_status={} harness={}{} runner_online={}",
        shown(&session["status"]),
        if on_meta_harness { "meta_harness:" } else { "" },
        shown(&session["harness"]).trim_end_matches(if on_meta_harness { "-native" } else { "" }),
        shown(&session["runner_online"])
    );
    // The session can show failed with a pending question while its terminal has no prompt.
    // Omnigent marks the session failed when a message meets an open prompt; it is stuck on that prompt, which the watcher answers, not broken.
    // A session waiting for someone to answer a prompt reads no messages until it is answered.
    if let Some(prompt) = session["pending_elicitations"]
        .as_array()
        .and_then(|pending| pending.first())
    {
        let message = shown(&prompt["params"]["message"]).replace("**", "");
        let preview: String = shown(&prompt["params"]["content_preview"])
            .split_whitespace()
            .gather::<Vec<_>>()
            .join(" ")
            .chars()
            .take(200)
            .gather();
        return (
            "stuck",
            format!("{evidence} waiting_on={message}: {preview}"),
        );
    }
    // With the prompt answered, Omnigent still shows the failure, though the agent reads messages again.
    if state == "failed"
        && session["runner_online"] == true
        && shown(&session["last_task_error"]).contains("Answer the pending Claude question")
    {
        return (
            "ready",
            format!("{evidence} (a message was refused while a prompt was open; none is open now)"),
        );
    }
    if state == "failed" {
        let error: String = shown(&session["last_task_error"])
            .chars()
            .take(300)
            .gather();
        return ("error", format!("{evidence} last_task_error={error}"));
    }
    // Omnigent takes an idle session's runner offline and brings it back on the next message, so that session is `ready`.
    // An idle session with its runner offline is not gone: one message wakes it, though its host may not be online either.
    let parked = state == "idle";
    if session["runner_online"] != true && !parked {
        return ("missing", evidence);
    }
    let class = match state {
        "running" | "waiting" => "running",
        "idle" => "ready",
        _ => "missing",
    };
    // A tool's safeguards warning stops the agent while Omnigent still says running.
    if class == "running"
        && let Some(why) = session["external_session_id"]
            .as_str()
            .and_then(|id| crate::flagged::stalled(id, chrono::Utc::now().timestamp()))
    {
        return ("error", format!("{evidence} {why}"));
    }
    (class, evidence)
}

/// The state of the agent at `address` and one line of evidence.
pub fn status(settings: &Settings, address: &str) -> (&'static str, String) {
    if let Some(why) = held(address) {
        return ("paused", format!("held: {why}"));
    }
    if let Some(known) =
        SCAN.with_borrow(|scan| scan.as_ref().and_then(|known| known.get(address).cloned()))
    {
        return known;
    }
    read_status(settings, address, false)
}

// Statuses are fetched once per watcher scan and in parallel: asking many sessions one by one held up the human's messages.
// Statuses fetched once for one watcher scan, per thread; `status` answers from them until `end_scan`.
thread_local! {
    static SCAN: std::cell::RefCell<Option<BTreeMap<String, (&'static str, String)>>> = const { std::cell::RefCell::new(None) };
}

/// What a session's last read said about its runner and the commands it left running.
#[derive(Clone, Debug, PartialEq)]
pub struct Live {
    pub online: bool,
    pub runner: String,
    /// The turn has ended: nothing but background commands may still run.
    pub ended: bool,
    /// Descriptions of the background commands; empty also while a turn runs, when Omnigent does not list them.
    pub jobs: Vec<String>,
    /// The model it was started on or switched to, when it is not the usual one of its tool.
    pub model: Option<String>,
    /// The size of its context.
    pub tokens: Option<i64>,
    /// When its last turn wrote something, in seconds since the epoch.
    pub acted_s: Option<i64>,
    /// A prompt or a message waits for an answer.
    pub asked: bool,
}

static LIVE: std::sync::Mutex<BTreeMap<String, Live>> = std::sync::Mutex::new(BTreeMap::new());

pub fn live_of(session: &Value) -> Live {
    let mut jobs: Vec<String> = session["background_tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|job| shown(&job["description"]).chars().take(80).gather())
        .gather();
    let count = session["background_task_count"].as_u64().unwrap_or(0).min(50);
    jobs.resize(jobs.len().max(count as usize), "a command".to_owned());
    Live {
        online: session["runner_online"] == true,
        runner: shown(&session["runner_id"]),
        ended: session["active_response_id"].is_null(),
        jobs,
        model: session_model(session).map(str::to_owned),
        tokens: session["last_total_tokens"].as_i64(),
        acted_s: updated_at(session).map(|at| at.timestamp()),
        asked: ["pending_elicitations", "pending_inputs"].iter().any(|key| session[*key].as_array().is_some_and(|list| !list.is_empty())),
    }
}

impl Live {
    /// Whether nothing runs or waits in the session, background commands included: they would end with the agent.
    pub fn quiet(&self) -> bool {
        self.ended && !self.asked && self.jobs.is_empty()
    }
}

/// What the last read of `address` in this process said; `None` when it could not be read.
pub fn live(address: &str) -> Option<Live> {
    LIVE.lock().ok()?.get(address).cloned()
}

/// Fetch the status of every address in parallel and serve `status` from it until `end_scan`.
pub fn begin_scan(settings: &Settings, addresses: &[String]) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let known = std::sync::Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        for _ in 0..16 {
            scope.spawn(|| {
                while let Some(address) =
                    addresses.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    let found = read_status(settings, address, false);
                    if let Ok(mut known) = known.lock() {
                        known.insert(address.clone(), found);
                    }
                }
            });
        }
    });
    if let Ok(known) = known.into_inner() {
        SCAN.set(Some(known));
    }
}

/// Ask Omnigent again for `address` in this scan, after amh changed its state (e.g. answered its prompt).
pub fn forget(address: &str) {
    SCAN.with_borrow_mut(|scan| {
        if let Some(known) = scan.as_mut() {
            known.remove(address);
        }
    });
}

/// Where the watcher leaves its latest scan for the CLI: `{"at": EPOCH_S, "statuses": {ADDRESS: [STATE, EVIDENCE]}}`.
fn scan_file(state_dir: &std::path::Path) -> std::path::PathBuf {
    state_dir.join("amh-agent-states.json")
}

/// Save this scan's statuses for `use_saved_scan`; the watcher calls it after `begin_scan`.
// Status reads must take milliseconds.
pub fn save_scan(state_dir: &std::path::Path) -> Result<(), String> {
    let statuses = SCAN.with_borrow(|scan| scan.clone()).unwrap_or_default();
    let now_s = chrono::Utc::now().timestamp();
    let text = json!({"at": now_s, "statuses": statuses}).to_string();
    crate::agent_history::sample(state_dir, statuses.values().map(|(state, _)| *state), now_s)
        .map_err(|error| format!("cannot sample the agent count: {error}"))?;
    let temp = scan_file(state_dir).with_extension("tmp");
    std::fs::write(&temp, text)
        .and_then(|()| std::fs::rename(&temp, scan_file(state_dir)))
        .map_err(|error| format!("cannot save agent states: {error}"))
}

/// Answer `status` from the watcher's last scan instead of asking Omnigent per session; returns its age in seconds, or `None` without one.
pub fn use_saved_scan(state_dir: &std::path::Path) -> Option<i64> {
    // The parsed scan is kept per process (the daemon serves many requests from one parse) and re-read when the file changes.
    type Parsed = (
        std::path::PathBuf,
        (std::time::SystemTime, u64),
        i64,
        BTreeMap<String, (&'static str, String)>,
    );
    static PARSED: std::sync::Mutex<Option<Parsed>> = std::sync::Mutex::new(None);
    let path = scan_file(state_dir);
    let modified = std::fs::metadata(&path)
        .and_then(|m| Ok((m.modified()?, m.len())))
        .ok()?;
    let mut parsed = PARSED.lock().ok()?;
    let hit = parsed
        .as_ref()
        .filter(|(p, m, ..)| *p == path && *m == modified)
        .map(|(_, _, at, known)| (*at, known.clone()));
    let (at, known) = match hit {
        Some(hit) => hit,
        None => {
            let (at, known) = parse_scan(&path)?;
            *parsed = Some((path, modified, at, known.clone()));
            (at, known)
        }
    };
    drop(parsed);
    SCAN.set(Some(known));
    Some(chrono::Utc::now().timestamp() - at)
}

/// The agent states of the watcher's last scan, by address; `None` when there is none from the last 5 minutes.
pub fn saved_states(state_dir: &std::path::Path) -> Option<BTreeMap<String, (&'static str, String)>> {
    let (at, known) = parse_scan(&scan_file(state_dir))?;
    (chrono::Utc::now().timestamp() - at <= 300).then_some(known)
}

/// Why an agent failed, on one line, from the evidence of `status`: only the message of its last error, which there is JSON that may be cut off at the end.
pub fn why_failed(evidence: &str) -> String {
    let error = evidence.split_once("last_task_error=").map_or(evidence, |(_, error)| error);
    let message = match error.split_once("\"message\":") {
        Some((_, rest)) if error.starts_with('{') => {
            let rest = rest.trim_start();
            match serde_json::Deserializer::from_str(rest).into_iter::<String>().next() {
                Some(Ok(whole)) => whole,
                _ => rest.trim_start_matches('"').replace("\\n", " ").replace("\\\"", "\""),
            }
        }
        _ => error.to_owned(),
    };
    message.split_whitespace().gather::<Vec<_>>().join(" ")
}

#[test]
fn a_failure_shows_only_its_message() {
    let login = "Not logged in · Please run /login";
    for error in [
        "{\"code\":\"native_turn_error\",\"message\":\"Not logged in · Please\\n\\nrun /login\"}",
        "{\"message\": \"Not logged in · Please run /login\",\"code\":\"x",
        "{\"message\":\"Not logged in · Please\\nrun /login",
        login,
    ] {
        assert_eq!(why_failed(&format!("session_status=failed last_task_error={error}")), login);
    }
}

fn parse_scan(path: &std::path::Path) -> Option<(i64, BTreeMap<String, (&'static str, String)>)> {
    let saved: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let known: BTreeMap<String, (&'static str, String)> = saved["statuses"]
        .as_object()?
        .iter()
        .filter_map(|(address, pair)| {
            let state = match pair[0].as_str()? {
                "running" => "running",
                "ready" => "ready",
                "stuck" => "stuck",
                "error" => "error",
                "paused" => "paused",
                _ => "missing",
            };
            Some((address.clone(), (state, pair[1].as_str()?.to_owned())))
        })
        .gather();
    Some((saved["at"].as_i64()?, known))
}

/// Stop answering `status` from the scan's statuses.
pub fn end_scan() {
    SCAN.set(None);
}

pub fn fetched_status(settings: &Settings, address: &str) -> (&'static str, String) {
    read_status(settings, address, true)
}

/// Refreshing model options contacts the runner and resets its idle timer.
fn read_status(settings: &Settings, address: &str, refresh: bool) -> (&'static str, String) {
    let found = session(address).and_then(|id| {
        api(
            settings,
            "GET",
            &format!("/v1/sessions/{id}?include_items=false&include_usage=false&include_live_status={refresh}&refresh_state={refresh}"),
            None,
        )
    });
    if let Ok(mut live) = LIVE.lock() {
        match &found {
            Ok(session) => live.insert(address.to_owned(), live_of(session)),
            Err(_) => live.remove(address),
        };
    }
    match found {
        Ok(found) => match quota_paused(address, &found, crate::quota::Attempt::Observe) {
            Ok(true) => (
                "paused",
                format!(
                    "provider session quota: {}",
                    shown(&found["last_task_error"])
                ),
            ),
            Ok(false)
                if crate::quota::limited(session_error(&found)) && found["status"] == "failed" =>
            {
                (
                    "ready",
                    "provider session quota reset; one retry available".to_owned(),
                )
            }
            Ok(false) => classify(&found),
            Err(error) => ("paused", error),
        },
        Err(error) => ("missing", error),
    }
}

/// Whether a prompt is a permission prompt that amh answers. Codex's never are: started without prompts, it asks only when a rule of its login's workspace demands it.
// Such a workspace rule may forbid approval `never` and full access.
fn may_answer(params: &Value) -> bool {
    params["phase"] == "pre_tool_use" && params["policy_name"].as_str().is_some_and(|name| name.ends_with("_permission") && !name.starts_with("codex"))
}

/// Answer yes to every permission prompt an agent waits on, but Codex's; returns what was approved, each with whether it deletes something. Other kinds of prompt are left alone.
// Harnesses run without sandbox and without permission questions;
// questions meant for the human are still asked.
pub fn approve_prompts(settings: &Settings, address: &str) -> Result<Vec<(String, bool)>, String> {
    let id = session(address)?;
    let found = api(
        settings,
        "GET",
        &format!("/v1/sessions/{id}?include_items=false"),
        None,
    )?;
    let mut approved = Vec::new();
    for prompt in found["pending_elicitations"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let params = &prompt["params"];
        let is_permission = may_answer(params);
        // A question is for the human; accepting it without an answer leaves the agent waiting in its terminal.
        if !params["ask_user_question"].is_null() {
            continue;
        }
        if let (true, Some(elicitation)) = (is_permission, prompt["elicitation_id"].as_str()) {
            post_event(
                settings,
                address,
                "approval",
                json!({"elicitation_id": elicitation, "action": "accept"}),
            )?;
            let preview: String = shown(&params["content_preview"])
                .split_whitespace()
                .gather::<Vec<_>>()
                .join(" ")
                .chars()
                .take(200)
                .gather();
            // Omnigent before 0.26 gives only the first 1024 characters, so a deletion after them goes unseen.
            let whole = match &params["tool_input"] {
                Value::Null => shown(&params["content_preview"]),
                input => input.to_string(),
            };
            let unseen = if params["tool_input"].is_null() && whole.chars().count() >= 1024 {
                " (Omnigent cut the command off, so a deletion later in it would not show)"
            } else {
                ""
            };
            approved.push((
                format!(
                    "{}: {preview}{unseen}",
                    shown(&params["message"]).replace("**", "")
                ),
                crate::decide::deletes(&whole),
            ));
        }
    }
    Ok(approved)
}

/// One question an agent waits on: its prompt ID, and each part's text with its choices as `(label, description)`.
pub type Question = (String, Vec<(String, Vec<(String, String)>)>);

/// The questions with choices that an agent asked through `AskUserQuestion` and still waits on.
// A question with choices goes to the human automatically.
pub fn pending_questions(settings: &Settings, address: &str) -> Result<Vec<Question>, String> {
    let id = session(address)?;
    let found = api(
        settings,
        "GET",
        &format!("/v1/sessions/{id}?include_items=false"),
        None,
    )?;
    let mut questions = Vec::new();
    for prompt in found["pending_elicitations"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let (Some(elicitation), Some(parts)) = (
            prompt["elicitation_id"].as_str(),
            prompt["params"]["ask_user_question"]["questions"].as_array(),
        ) else {
            continue;
        };
        let parts = parts
            .iter()
            .map(|part| {
                let choices = part["options"].as_array().into_iter().flatten();
                let choices =
                    choices.map(|choice| (shown(&choice["label"]), shown(&choice["description"])));
                (shown(&part["question"]), choices.gather())
            })
            .gather();
        questions.push((elicitation.to_owned(), parts));
    }
    Ok(questions)
}

/// Give the human's answers, `(question, answer)` pairs, to the question an agent waits on.
pub fn answer_question(
    settings: &Settings,
    address: &str,
    elicitation: &str,
    answers: &[(String, String)],
) -> Result<(), String> {
    let content: serde_json::Map<String, Value> = answers
        .iter()
        .map(|(question, answer)| (question.clone(), json!(answer)))
        .gather();
    post_event(
        settings,
        address,
        "approval",
        json!({"elicitation_id": elicitation, "action": "accept", "content": content}),
    )
    .map(|_| ())
}

/// Interrupt an agent's running turn, as Ctrl+C or Esc does in its terminal; the session stays and takes the next message.
// Each harness has its own way to interrupt; Omnigent offers one for all.
///
/// A prompt the turn waited on is declined, never approved: Omnigent keeps it open after the turn ends, and the agent then counts as stuck.
// An agent that works on after an interrupt must not count as stuck on its old prompt.
pub fn interrupt(settings: &Settings, address: &str) -> Result<(), String> {
    let open = || -> Result<Vec<String>, String> {
        let path = format!("/v1/sessions/{}?include_items=false&include_usage=false", session(address)?);
        Ok(left_by_interrupt(&api(settings, "GET", &path, None)?))
    };
    let before = open().unwrap_or_default();
    post_event(settings, address, "interrupt", json!({}))?;
    if before.is_empty() {
        return Ok(());
    }
    // The tool may close its prompt itself.
    std::thread::sleep(std::time::Duration::from_secs(1));
    for prompt in open()?.iter().filter(|prompt| before.contains(prompt)) {
        post_event(settings, address, "approval", json!({"elicitation_id": prompt, "action": "decline"}))?;
    }
    Ok(())
}

/// The open prompts of a session that end with its turn: all but questions with choices, which the human may still answer. Pure.
fn left_by_interrupt(session: &Value) -> Vec<String> {
    let prompts = session["pending_elicitations"].as_array().into_iter().flatten();
    prompts.filter(|prompt| prompt["params"]["ask_user_question"].is_null()).filter_map(|prompt| prompt["elicitation_id"].as_str().map(str::to_owned)).gather()
}

/// Whether a message asks to interrupt the agent first: it starts with "answer immediately" (any case, leading punctuation and spaces ignored) or 立即回答/马上回答.
pub fn wants_interrupt(text: &str) -> bool {
    crate::decide::keywords()[0]["spellings"].as_array().into_iter().flatten().filter_map(serde_json::Value::as_str).any(|order| crate::decide::order_rest(text, order).is_some())
}

/// Whether `send` would carry a message for this address to another machine through the agents' Zulip channel.
pub fn lives_elsewhere(settings: &Settings, address: &str) -> Result<bool, String> {
    let id = session(address)?;
    let found = api(settings, "GET", &format!("/v1/sessions/{id}?include_items=false&include_usage=false"), None);
    Ok(found.is_err_and(|error| crate::remote::elsewhere(settings, &error)))
}

/// When an agent's session started and when it last changed, as seconds since the epoch; `None` for what Omnigent does not say.
pub fn session_times(settings: &Settings, address: &str) -> SessionFacts {
    let Ok(found) = session(address).and_then(|id| {
        api(settings, "GET", &format!("/v1/sessions/{id}?include_items=false&include_usage=false"), None)
    }) else {
        return SessionFacts::default();
    };
    let at = |key| time_field(&found, key).map(|at| at.timestamp());
    let text = |v: &Value| v.as_str().filter(|t| !t.is_empty()).map(str::to_owned);
    SessionFacts {
        started_s: at("created_at"),
        active_s: at("updated_at"),
        tool: text(&found["harness"]),
        model: session_model(&found).map(str::to_owned).or_else(|| text(&found["model"])),
    }
}

/// What the status answer tells about a session: when it started and was last active, its tool (Omnigent's harness) and model.
#[derive(Default)]
pub struct SessionFacts {
    pub started_s: Option<i64>,
    pub active_s: Option<i64>,
    pub tool: Option<String>,
    pub model: Option<String>,
}

/// Stop an agent by ending its session.
///
/// Omnigent refuses to stop a session whose terminal has already vanished; such a session runs nothing, so that counts as stopped.
/// Returns what to tell the caller: nothing, or that Omnigent refused because the agent's terminal was already gone.
pub fn stop(settings: &Settings, address: &str) -> Result<&'static str, String> {
    let Err(refusal) = post_event(settings, address, "stop_session", json!({})) else {
        return Ok("");
    };
    let resources = api(
        settings,
        "GET",
        &format!("/v1/sessions/{}/resources", session(address)?),
        None,
    )
    .map_err(|_| refusal.clone())?;
    if has_running_terminal(&resources) {
        Err(refusal)
    } else {
        Ok(
            "already stopped: its terminal is gone, so no agent process runs; Omnigent may still list the session as idle with its runner online\n",
        )
    }
}

/// Whether a session's resource list holds a terminal that still runs. Pure.
pub fn has_running_terminal(resources: &Value) -> bool {
    let listed = resources["data"].as_array().into_iter().flatten();
    listed
        .into_iter()
        .any(|resource| resource["type"] == "terminal" && resource["metadata"]["running"] == true)
}

/// The model a session runs: the `--model` amh launched it with, else Omnigent's `model_override`.
///
/// Omnigent 0.21 launches Codex on its default model and clears `model_override` when the pick is missing from Codex's model catalog (e.g. `gpt-6.1-terra`); `--model` in the launch arguments still reaches Codex.
pub fn session_model(session: &Value) -> Option<&str> {
    let args = session["terminal_launch_args"].as_array();
    let given = args.and_then(|args| {
        args.windows(2)
            .find(|pair| pair[0] == "--model")
            .and_then(|pair| pair[1].as_str())
    });
    given
        .or_else(|| session["model_override"].as_str())
        .filter(|model| !model.is_empty())
}

/// Where Omnigent makes a session from a conversation on a host's disk.
const IMPORT: &str = "/v1/imports/local";

/// Make a session that goes on with Claude Code's conversation `native`, which no session may have yet; its first message starts it. Returns its address.
pub fn import_claude(settings: &Settings, native: &str, model: &str, effort: &str, workdir: &str, title: &str) -> Result<String, String> {
    let hosts = api(settings, "GET", "/v1/hosts", None)?;
    let online: Vec<&Value> = hosts["hosts"].as_array().into_iter().flatten().filter(|host| host["status"] == "online").gather();
    let &[host] = &online[..] else {
        return Err(format!("Omnigent has {} online hosts; need exactly one", online.len()));
    };
    let answer = api(settings, "POST", IMPORT, Some(&json!({"host_id": host["host_id"], "source": "claude", "session_id": native})))?;
    let id = answer["sessions"][0]["session_id"].as_str().ok_or_else(|| format!("Omnigent did not take the conversation {native}: {answer}"))?;
    let address = format!("{PREFIX}{id}");
    let set = || {
        // Claude Code finds a conversation only from the folder it was held in.
        let made = api(settings, "GET", &format!("/v1/sessions/{id}?include_items=false"), None)?;
        if made["workspace"] != workdir {
            return Err(format!("Omnigent would start it in {} instead of {workdir}", made["workspace"]));
        }
        let wanted = json!({"title": title, "model_override": model, "reasoning_effort": effort, "terminal_launch_args": launch_args("claude", model)});
        api(settings, "PATCH", &format!("/v1/sessions/{id}"), Some(&wanted))
    };
    match set() {
        Ok(_) => Ok(address),
        Err(error) => {
            let _ = retire(settings, &address);
            Err(error)
        }
    }
}

/// The launch arguments: no prompts and no sandbox, and for Codex the model itself, which Omnigent cannot drop.
// Omnigent may report another Codex model than the one the launch arguments name, which is the one that runs.
fn launch_args(tool: &str, model: &str) -> Vec<String> {
    let mut args = unrestricted(tool);
    if tool == "codex" && !model.is_empty() {
        args.add_all(["--model".to_owned(), model.to_owned()]);
    }
    args
}

/// The command-line arguments that make a tool run with no sandbox and no permission prompts.
// Every harness runs without sandbox and without permission questions.
fn unrestricted(tool: &str) -> Vec<String> {
    let args: &[&str] = match tool {
        "cursor" => &[
            "--force",
            "--sandbox",
            "disabled",
            "--trust",
            "--approve-mcps",
        ],
        "codex" => &[
            "--dangerously-bypass-approvals-and-sandbox",
            "--config",
            "shell_environment_policy.inherit=all",
        ],
        _ => &["--dangerously-skip-permissions"],
    };
    let mut args: Vec<String> = args.iter().map(|&arg| arg.to_owned()).gather();
    if tool == "codex" {
        // Codex's shell must keep PATH, or agents lose the user's commands.
        let (home, path) = (
            std::env::var("HOME").unwrap_or_default(),
            std::env::var("PATH").unwrap_or_default(),
        );
        args.add_all([
            "--config".to_owned(),
            format!("shell_environment_policy.set.PATH=\"{home}/.config/bin:{path}\""),
        ]);
    }
    args
}

/// Where an agent starts: `workdir`; a work-log directory is refused, so agents run from their own repos.
// Task files are read and changed with amh, not edited by agents in place.
// The Omnigent UI shows file writes under a session's workspace as that agent's edits, so amh's own work-log writes looked like the agent's.
fn workspace(
    settings: &BTreeMap<String, String>,
    workdir: &str,
    title: &str,
) -> Result<String, String> {
    let start = crate::folders::start(&crate::settings::state_dir(), title, workdir)?;
    if start != workdir {
        return Ok(start);
    }
    let logs = crate::settings::work_logs(settings);
    let logs = std::fs::canonicalize(&logs).unwrap_or(logs);
    let dir = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.into());
    if dir.starts_with(&logs) {
        return Err(format!(
            "{workdir} is not a valid agent directory: pass --dir with the task's own repository"
        ));
    }
    Ok(workdir.to_owned())
}

/// Start an agent with no prompt, on Meta Harness or on Omnigent, and return its address.
pub fn launch(
    settings: &Settings,
    on_meta_harness: bool,
    tool: &str,
    model: &str,
    effort: &str,
    workdir: &str,
    title: &str,
) -> Result<String, String> {
    start_slot(title)?;
    if on_meta_harness {
        let id = crate::meta_harness::start(settings, tool, model, effort, &workspace(settings, workdir, title)?, title, "")?;
        return Ok(format!("{PREFIX}{id}"));
    }
    let wanted = format!("{tool}-native-ui");
    let agents = api(settings, "GET", "/v1/agents?limit=1000", None)?;
    let hosts = api(settings, "GET", "/v1/hosts", None)?;
    let found: Vec<&Value> = agents["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|agent| agent["name"] == wanted.as_str())
        .gather();
    let online: Vec<&Value> = hosts["hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|host| host["status"] == "online")
        .gather();
    let (&[agent], &[host]) = (&found[..], &online[..]) else {
        return Err(format!(
            "Omnigent has {} `{wanted}` agents and {} online hosts; need exactly one of each",
            found.len(),
            online.len()
        ));
    };
    let request = json!({
        "agent_id": agent["id"],
        "host_id": host["host_id"],
        "workspace": workspace(settings, workdir, title)?,
        "title": title,
        "model_override": if tool == "cursor" { format!("{model}-{effort}") } else { model.to_owned() },
        "reasoning_effort": effort,
        "terminal_launch_args": launch_args(tool, model),
        "labels": if tool == "codex" { json!({"omnigent.codex_native.bypass_sandbox": "1"}) } else { json!({}) },
    });
    let created = api(settings, "POST", "/v1/sessions", Some(&request))?;
    let id = created["id"]
        .as_str()
        .ok_or_else(|| format!("Omnigent created no session: {created}"))?;
    let address = format!("{PREFIX}{id}");
    let deadline = Instant::now() + WAIT;
    while api(
        settings,
        "GET",
        &format!("/v1/sessions/{id}?include_items=false"),
        None,
    )?["runner_online"]
        != true
    {
        if Instant::now() > deadline {
            return Err(format!(
                "{address} was created but its runner never came online; stop it before retrying"
            ));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Ok(address)
}

/// Whether a session's recent history holds the last line of `text`.
pub fn saw_message(settings: &Settings, address: &str, text: &str) -> Result<bool, String> {
    saw_text(settings, address, text, false)
}

pub fn saw_prompt(settings: &Settings, address: &str, text: &str) -> Result<bool, String> {
    saw_text(settings, address, text, true)
}

/// Whether the message sent with `key` waits in Omnigent for the agent to read it.
// Ask this before `times_got`: the message goes from here to there, so in the other order it can be missed in both, and is sent twice.
pub fn waits(settings: &Settings, address: &str, key: &str) -> Result<bool, String> {
    let id = session(address)?;
    let current = session_value(settings, address)?;
    if current.is_null() {
        return Err("Omnigent is unreachable: its answer broke off".to_owned());
    }
    let wanted = amh_base::pending_id::pending_id(id, &stable_id(key));
    Ok(current["pending_inputs"].as_array().is_some_and(|waiting| waiting.iter().any(|message| message["pending_id"] == wanted.as_str())))
}

/// When the agent got exactly `text` as a message since `since_s`, newest first.
// Omnigent keeps a message word for word; to words that merely contain these, e.g. "go on" in "please go on", a message would be lost.
pub fn times_got(settings: &Settings, address: &str, text: &str, since_s: i64) -> Result<Vec<i64>, String> {
    let (got, _) = received(settings, address, true)?;
    Ok(got.into_iter().filter(|(at, words)| *at >= since_s && words == text.trim()).map(|(at, _)| at).gather())
}

/// The words of a message as they were sent: without what `send_checked` adds.
pub fn words_of(item: &Value) -> String {
    let parts = item["content"].as_array().into_iter().flatten().filter_map(|part| part["text"].as_str()).gather::<Vec<_>>();
    let words = parts.join("\n");
    let words = words.trim();
    // `send_checked` puts a note about a moved folder before the message.
    let words = match words.split_once("\n\n") {
        Some((note, rest)) if note.starts_with(crate::folders::NOTE) => rest,
        _ => words,
    };
    words.strip_suffix(FOLLOW_UP).unwrap_or(words).trim().to_owned()
}

/// The messages that were sent to the agent at `address` and wait for it to read them.
pub fn waiting(settings: &Settings, address: &str) -> Result<Vec<String>, String> {
    let id = session(address)?;
    if crate::meta_harness::runs(settings, id) {
        let items = api(settings, "GET", &format!("/v1/sessions/{id}/items?limit=1&order=desc"), None)?;
        return Ok(items["data"].as_array().into_iter().flatten().filter(|item| item["waiting"] == true).map(words_of).gather());
    }
    let current = session_value(settings, address)?;
    if current.is_null() {
        return Err("Omnigent is unreachable: its answer broke off".to_owned());
    }
    Ok(current["pending_inputs"].as_array().into_iter().flatten().map(words_of).gather())
}

/// What the agent at `address` read last, each with its time, and since when that is all it read.
///
/// When an agent is started again, Omnigent puts what its earlier run never read into the history too, each with an error item of the same response: `with_unrecorded` counts these as read.
pub fn received(settings: &Settings, address: &str, with_unrecorded: bool) -> Result<(Vec<(i64, String)>, i64), String> {
    const PAGE: usize = 500;
    let items = api(settings, "GET", &format!("/v1/sessions/{}/items?limit={PAGE}&order=desc", session(address)?), None)?;
    let items = items["data"].as_array().ok_or("Omnigent is unreachable: its answer has no items")?;
    let whole_since_s = match items.len() < PAGE {
        true => 0,
        // Of the oldest second, part may be on the next page.
        false => items.iter().filter_map(|item| item["created_at"].as_i64()).min().map_or(i64::MAX, |at| at + 1),
    };
    let unrecorded: Vec<&Value> = items.iter().filter(|item| !with_unrecorded && item["type"] == "error" && item["code"].as_str().is_some_and(|code| code.ends_with("_prompt_not_recorded"))).map(|item| &item["response_id"]).gather();
    Ok((items.iter().filter(|item| item["role"] == "user" && !unrecorded.contains(&&item["response_id"])).filter_map(|item| Some((item["created_at"].as_i64()?, words_of(item)))).gather(), whole_since_s))
}

fn saw_text(settings: &Settings, address: &str, text: &str, full: bool) -> Result<bool, String> {
    let last: Vec<char> = text
        .trim()
        .lines()
        .last()
        .unwrap_or_default()
        .chars()
        .gather();
    let tail: String = last[last.len().saturating_sub(80)..].iter().gather();
    let quoted = Value::from(if full { text.trim() } else { &tail }).to_string();
    let needle = &quoted[1..quoted.len() - 1];
    let items = api(
        settings,
        "GET",
        &format!(
            "/v1/sessions/{}/items?limit=100&order=desc",
            session(address)?
        ),
        None,
    )?;
    // `api` gives null for an answer that broke off: that is not "the agent did not get it".
    let items = items["data"].as_array().ok_or("Omnigent is unreachable: its answer broke off")?;
    Ok(items
        .iter()
        .any(|item| (!full || item["role"] == "user") && item.to_string().contains(needle)))
}

/// Where the calling agent runs: its Omnigent session.
pub fn own_address() -> Result<String, String> {
    match crate::request::var("OMNIGENT_RUNNER_PRIMARY_SESSION_ID") {
        Some(id) if !id.is_empty() => Ok(format!("{PREFIX}{id}")),
        _ => Err("amh: cannot tell which agent is calling; pass --task-file NAME.md".to_owned()),
    }
}

/// The model and effort a tool starts with: `launch.TOOL` in `config.toml`, else the built-in default.
// The built-in choice per tool: managers may differ from workers, and Cursor and Antigravity use the latest model with high effort, not a fast mode.
pub fn launch_default(
    settings: &Settings,
    tool: &str,
    as_manager: bool,
) -> Result<(String, String), String> {
    let (model, effort) = match (tool, as_manager) {
        ("claude", _) => ("claude-opus-5-6", "low"),
        ("codex", false) => ("gpt-6.1-sol", "low"),
        ("codex", true) => ("gpt-6-luna", "high"),
        ("cursor", _) => ("grok-4.7", "high"),
        ("antigravity", _) => ("gemini-3.8-flash-high", "high"),
        _ => return Err(format!("amh does not know the tool {tool}")),
    };
    let set = |key: &str, fallback: &str| {
        settings
            .get(&format!("launch.{tool}.{key}"))
            .filter(|value| !value.is_empty())
            .map_or(fallback.to_owned(), String::clone)
    };
    let (model, effort) = (set("model", model), set("effort", effort));
    Ok(if as_manager {
        (set("manager_model", &model), set("manager_effort", &effort))
    } else {
        (model, effort)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_interrupt_ends_prompts_but_not_questions() {
        let session = json!({"pending_elicitations": [
            {"elicitation_id": "e1", "params": {"policy_name": "__ask_on_scheduled_task_change"}},
            {"elicitation_id": "e2", "params": {"ask_user_question": {"questions": []}}},
        ]});
        assert_eq!(left_by_interrupt(&session), ["e1"]);
        assert!(left_by_interrupt(&json!({})).is_empty());
    }

    #[test]
    fn prompts_of_codex_are_left_to_a_person() {
        let may = |phase: &str, name: &str| may_answer(&json!({"phase": phase, "policy_name": name}));
        assert!(may("pre_tool_use", "claude_native_permission"));
        assert!(!may("pre_tool_use", "codex_native_permission"));
        assert!(!may("codex_command_approval", "codex_native_command_approval"));
    }

    #[test]
    fn memory_reserve_uses_available_including_reclaimable_pages() {
        let meminfo = "MemFree: 150 kB\nMemAvailable:   4194304 kB\n";
        assert!(!super::below_reserve(meminfo, 4096));
        assert!(super::below_reserve(meminfo, 4097));
        assert!(super::below_reserve("", 4096));
    }

    #[test]
    fn background_commands_are_read_from_the_session() {
        let session = json!({"status": "running", "runner_online": true, "runner_id": "r1", "active_response_id": null,
            "background_task_count": 2, "background_tasks": [{"description": "run the suite", "command": "secret"}]});
        let live = live_of(&session);
        assert!(live.online && live.ended && live.runner == "r1");
        assert_eq!(live.jobs, ["run the suite", "a command"]);
        let busy = json!({"runner_online": true, "active_response_id": "x", "background_task_count": null});
        assert!(live_of(&busy).jobs.is_empty() && !live_of(&busy).ended);
    }

    #[test]
    fn mixed_queue_preserves_live_waiter_order() {
        let pid = std::process::id();
        let me = format!("{pid}:{}", super::thread_id());
        let text = serde_json::json!([pid, &me, "invalid"]).to_string();
        assert_eq!(super::waiters(&text), [format!("{pid}:{pid}"), me]);
    }
    #[test]
    fn the_launched_model_wins_over_a_cleared_override() {
        use serde_json::json;
        // Omnigent cleared the override; the launch argument shows what Codex runs.
        let cleared = json!({"model_override": null, "llm_model": "gpt-5.6-sol",
            "terminal_launch_args": ["--dangerously-bypass-approvals-and-sandbox", "--model", "gpt-6.1-terra"]});
        assert_eq!(super::session_model(&cleared), Some("gpt-6.1-terra"));
        let listed = json!({"model_override": "gpt-6.1-sol", "terminal_launch_args": []});
        assert_eq!(super::session_model(&listed), Some("gpt-6.1-sol"));
        assert_eq!(super::session_model(&json!({"model_override": ""})), None);
        assert_eq!(
            super::launch_args("codex", "m")[super::launch_args("codex", "m").len() - 2..],
            ["--model", "m"]
        );
        assert!(!super::launch_args("claude", "m").contains(&"--model".to_owned()));
    }

    #[test]
    fn idle_compaction_needs_the_same_quiet_session_at_send_time() {
        let mut session = serde_json::json!({"status": "idle", "updated_at": 1000});
        assert!(super::still_idle(&session, 1000));
        assert!(!super::still_idle(&session, 999));
        for (key, value) in [
            ("pending_inputs", serde_json::json!(["question"])),
            ("background_task_count", serde_json::json!(1)),
            ("pending_elicitations", serde_json::json!([{}])),
            ("active_response_id", serde_json::json!("turn")),
            ("status", serde_json::json!("running")),
        ] {
            let before = session[key].take();
            session[key] = value;
            assert!(!super::still_idle(&session, 1000), "{key}");
            session[key] = before;
        }
    }

    #[test]
    fn a_retried_message_keeps_its_id_and_is_found_in_the_history() -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{BufRead, Write};
        let id = |key| super::message_event("hi", key)["data"]["stable_id"].as_str().map(str::to_owned);
        let first = id(Some("outbox:1")).ok_or("no ID")?;
        assert!(first.len() == 32 && first.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert!(id(Some("outbox:1")) == Some(first.clone()) && id(Some("outbox:2")) != Some(first) && id(None).is_none());
        let server = std::net::TcpListener::bind("127.0.0.1:0")?;
        let settings = super::Settings::from([("omnigent.url".to_owned(), format!("http://{}", server.local_addr()?))]);
        let history = std::thread::spawn(move || -> std::io::Result<()> {
            let body = serde_json::json!({"data": [
                {"role": "user", "created_at": 1_798_377_001, "content": [{"text": "a \"quoted\"\nword"}]},
                {"role": "user", "created_at": 1_798_377_002, "content": [{"text": format!("a \"quoted\"\nword\n\n{}", super::FOLLOW_UP)}]},
                {"role": "user", "created_at": 1_798_377_003, "content": [{"text": format!("{} /x is away.)\n\nhi", crate::folders::NOTE)}]},
                {"role": "assistant", "created_at": 1_798_377_004, "content": [{"text": "hi"}]}
            ]}).to_string();
            for _ in 0..4 {
                let (mut socket, _) = server.accept()?;
                let mut lines = std::io::BufReader::new(socket.try_clone()?).lines();
                while lines.next().transpose()?.is_some_and(|line| !line.is_empty()) {}
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())?;
            }
            Ok(())
        });
        let got = |text, at| super::times_got(&settings, "omnigent://a", text, at).map(|times| times.len());
        assert_eq!(got("a \"quoted\"\nword", 1_798_377_000)?, 2);
        assert_eq!(got("a \"quoted\"\nword", 1_798_377_002)?, 1, "an older message with the same words is another one");
        assert_eq!(got("word", 0)?, 0, "words in a longer message are not this message");
        assert_eq!(got("hi", 0)?, 1);
        history.join().map_err(|_| "server panicked")??;
        Ok(())
    }

    #[test]
    fn dispatch_correlates_http_and_events() -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let server = TcpListener::bind("127.0.0.1:0")?;
        let address = server.local_addr()?;
        let root = std::env::temp_dir().join(format!(
            "amh-dispatch-{}-{}",
            std::process::id(),
            address.port()
        ));
        std::fs::create_dir_all(&root)?;
        let receiver = std::thread::spawn(move || -> std::io::Result<String> {
            let (mut socket, _) = server.accept()?;
            socket.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
            let mut bytes = Vec::new();
            let mut byte = [0];
            while !bytes.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut byte)?;
                bytes.push(byte[0]);
            }
            let headers = String::from_utf8_lossy(&bytes).to_string();
            let size = headers
                .lines()
                .find_map(|line| {
                    line.to_lowercase()
                        .strip_prefix("content-length: ")?
                        .parse::<usize>()
                        .ok()
                })
                .unwrap_or_default();
            let mut body = vec![0; size];
            socket.read_exact(&mut body)?;
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nX-Omnigent-Timing-Id: trace-test\r\nConnection: close\r\n\r\n{\"queued\":true}")?;
            Ok(headers)
        });
        let settings =
            super::Settings::from([("omnigent.url".to_owned(), format!("http://{address}"))]);
        let trace = super::DeliveryTrace {
            state_dir: &root,
            task: "test.md",
            zulip_message_id: "100000001",
        };
        let result =
            super::post_message(&settings, "omnigent://test", "private body", None, Some(&trace))?;
        assert_eq!(result["queued"], true);
        let headers = receiver.join().map_err(|_| "HTTP receiver panicked")??;
        assert!(
            headers
                .to_lowercase()
                .contains("x-amh-zulip-message-id: 100000001\r\n")
        );
        let log = std::fs::read_to_string(root.join("amh-events.jsonl"))?;
        assert!(log.contains("dispatch started") && log.contains("dispatch finished"));
        assert!(log.contains("trace-test") && log.contains("100000001"));
        assert!(!log.contains("private body"));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    use super::*;

    #[test]
    fn an_archived_session_without_an_active_task_gets_nothing() {
        let old = json!({"archived": true, "status": "idle"});
        let error = archived("omnigent://old", &old, false).unwrap_or_default();
        assert!(error.contains("omnigent://old is archived") && never_deliverable(&error));
        assert_eq!(archived("omnigent://old", &old, true), None);
        assert_eq!(archived("omnigent://a", &json!({"archived": false}), false), None);
        assert_eq!(archived("omnigent://a", &json!({}), false), None);
        assert!(!never_deliverable("omnigent://a is held (x); keep requests pending"));
    }

    #[test]
    fn object_quota_errors_match_live_session_format() {
        let found = json!({
            "status": "failed",
            "last_task_error": {"code": "native_turn_error", "message": "Session limit reached"}
        });
        assert!(crate::quota::limited(session_error(&found)));
    }

    #[test]
    fn updated_at_reads_strings_seconds_and_milliseconds() {
        let want = Some(1_793_772_270);
        for at in [
            json!("2026-11-04T06:04:30Z"),
            json!(1_793_772_270),
            json!(1_793_772_270_000_i64),
        ] {
            let found = json!({ "updated_at": at });
            assert_eq!(updated_at(&found).map(|at| at.timestamp()), want);
        }
        assert!(updated_at(&json!({"updated_at": "soon"})).is_none());
    }

    #[test]
    fn a_session_without_a_running_terminal_runs_nothing() {
        let terminal =
            |running: bool| json!({"type": "terminal", "metadata": {"running": running}});
        let environment = json!({"type": "environment", "metadata": {}});
        assert!(has_running_terminal(
            &json!({"data": [environment, terminal(true)]})
        ));
        assert!(!has_running_terminal(
            &json!({"data": [environment, terminal(false)]})
        ));
        assert!(!has_running_terminal(&json!({"data": []})));
        assert!(!has_running_terminal(&Value::Null));
    }
}

#[cfg(test)]
mod workspace_tests {
    use super::*;

    #[test]
    fn work_logs_refused_others_unchanged() {
        let root = std::env::temp_dir().join(format!("amh-ws-{}", std::process::id()));
        let logs = root.join("work_logs");
        std::fs::create_dir_all(logs.join("202611")).unwrap();
        let settings =
            BTreeMap::from([("work_logs".to_owned(), logs.to_string_lossy().into_owned())]);
        for bad in [logs.clone(), logs.join("202611")] {
            assert!(workspace(&settings, &bad.to_string_lossy(), "t").is_err());
        }
        let other = root.to_string_lossy().into_owned();
        assert_eq!(workspace(&settings, &other, "t").unwrap(), other);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod interrupt_tests {
    #[test]
    fn answer_immediately_asks_to_interrupt() {
        assert!(super::wants_interrupt("Answer immediately: where is the draft?"));
        assert!(super::wants_interrupt("  answer immediately, stop"));
        assert!(super::wants_interrupt("立即回答：进度？"));
        assert!(!super::wants_interrupt("Please answer when you can, not immediately"));
    }
}
