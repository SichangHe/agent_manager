//! amh's message delivery under simulation: the installed `amh` with its daemon, unchanged, between a simulated Omnigent and clients.
//!
//! `simrun AMH FIRST COUNT [seconds=N] [jobs=N] [only=FAULT,…] [off=FAULT] [other=AMH] [trace] [keep] [base=DIR]`: seeds FIRST.., no new one after N seconds;
//! prints the wrong ones and a summary; exit 1 when one was wrong. `run.sh` builds and runs it.
#[path = "../../base/src/pending_id.rs"]
mod pending_id;
mod zulip;
use serde_json::{Value, json};
use simrun::*;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

const OMNIGENT: u32 = 1;
const META_HARNESS: u32 = 2;
const ZULIP: u32 = 3;
const MANAGER: &str = "manager";
const N_AGENTS: usize = 3;

/// Faults and how many of 1000 chances they take in a seed that has them.
const FAULTS: [&str; 20] = ["halt", "kill_at_call", "outage", "refuse", "error_before", "error_after", "cut_before", "cut_after", "slow", "kill", "stop", "stall", "kill_before", "break_off", "replace", "disk_full", "disk_error", "busy", "talk", "idle"];

/// An agent of the template: ID, harness, whether on Meta Harness, what it was made from, and what it has read.
type Made = (String, String, bool, Value, Vec<String>);

struct Session {
    harness: String,
    /// What the agent read, with the time.
    items: Vec<(u64, String)>,
    /// What it said at the end of its turns.
    said: Vec<(u64, String)>,
    /// What it said and ran during its turns: the time, and 0 for words, 1 for a command, 2 for what that gave back.
    steps: Vec<(u64, u8)>,
    /// Until then it is between its words and their command's end, where it reads nothing.
    step_until: u64,
    /// What it read in this turn of the human's messages, to answer at the end.
    to_answer: Vec<String>,
    /// The human's messages that it answered with `SAME_WORDS`.
    said_same: Vec<String>,
    /// Every text it was sent, read or not.
    took: Vec<String>,
    /// Sent but not read: the stable ID and the text.
    pending: Vec<(String, String)>,
    /// What waited when Omnigent stopped it, listed as waiting until the time given; once it reads something, recorded as never read.
    ghosts: Vec<(u64, String, String)>,
    unrecorded: Vec<(u64, String)>,
    created_s: u64,
    busy_until: u64,
    /// Run by Meta Harness, with the keys of all messages it ever took.
    keys: Option<Vec<String>>,
    /// What amh asked for when it started the agent.
    made: Value,
    /// The human's messages that it had read but not answered when it was stopped.
    cut: Vec<String>,
    /// Its task was given to another agent, and this one was stopped; or it was only stopped, and the next message starts it again.
    stopped: bool,
}

enum Event {
    Answer { conn: ConnId, bytes: Vec<u8> },
    HangUp { conn: ConnId },
    Read { session: String },
    TurnEnd { session: String },
    /// In the middle of a turn: the agent says what it does, and runs a command.
    Step { session: String },
    Tell(usize),
    EndPoll { conn: ConnId },
    /// The human writes.
    Human(usize),
    StartDaemon,
    KillDaemon,
    StopDaemon,
    Disk { full: bool, bad_per_million: u64 },
    Calm,
    Check,
    Command(Vec<String>),
    /// Someone gives a task a fresh agent.
    Replace(usize),
    /// Someone stops a task's agent; the next message starts it again.
    Halt(usize),
}

struct Tell {
    agent: usize,
    text: String,
    from: String,
    proc: Option<ProcId>,
    code: Option<Option<i32>>,
    /// Told only after this one was done.
    after: Option<usize>,
    /// How many agents its task had had when it was done.
    n_homes: usize,
}

/// The whole answer to messages of the human that say `-same`, so several get the very same one.
const SAME_WORDS: &str = "Yes.";
/// How long amh waits for an agent that cannot be reached before it asks the manager.
const PATIENCE: u64 = 120 * S;
/// What an agent says in the middle of a turn: not its answer.
const NARRATION: &str = "Looking at it.";

/// A post of the human in the thread of an agent.
struct Wish {
    agent: usize,
    text: String,
    posted: Option<u64>,
}

struct Amh {
    zulip: zulip::Zulip,
    wishes: Vec<Wish>,
    amh: PathBuf,
    /// Another version of amh, for every second start of the daemon.
    other: Option<PathBuf>,
    shim: PathBuf,
    env: Vec<(&'static str, String)>,
    events: Vec<Option<Event>>,
    sessions: BTreeMap<String, Session>,
    names: Vec<String>,
    /// All agents each task ever had, the newest last.
    homes: Vec<Vec<String>>,
    replaces: Vec<ProcId>,
    daemon: Option<ProcId>,
    daemon_runs: u32,
    commands: HashMap<ProcId, Option<i32>>,
    tells: Vec<Tell>,
    rate: HashMap<&'static str, u64>,
    calm: bool,
    calm_at: u64,
    /// How often a write or sync fails with the fault `disk_error`.
    bad_per_million: u64,
    /// Agents have large contexts, and messages also come after an hour of silence.
    idle: bool,
    /// Until then Omnigent takes connections and never answers.
    outage: (u64, u64),
    wrong: Vec<String>,
    /// Wrong steps that the end state does not show.
    late: Vec<String>,
    counts: BTreeMap<&'static str, u64>,
    done: bool,
    quiet_checks: u32,
}

impl Amh {
    fn plan(&mut self, sim: &mut Sim, at: u64, event: Event) {
        self.events.push(Some(event));
        sim.at(at, self.events.len() as u64 - 1);
    }
    fn fault(&mut self, sim: &mut Sim, name: &'static str) -> bool {
        let hit = !self.calm && sim.rng.chance(self.rate.get(name).copied().unwrap_or(0));
        if hit {
            *self.counts.entry(name).or_default() += 1;
            sim.note(&format!("fault {name}"));
        }
        hit
    }
    /// Something was just posted or sent: a moment where a kill hurts most.
    fn kill_here(&mut self, sim: &mut Sim) {
        if self.fault(sim, "kill_at_call") && let Some(daemon) = self.daemon {
            let points = sim.rng.below(12) as i64 + 1;
            sim.kill_in(daemon, points);
        }
    }
    fn start_daemon(&mut self, sim: &mut Sim) {
        let mut env = self.env.clone();
        env.push(("AMH_DAEMON", "1".into()));
        env.push(("AMH_CLIENT", "0".into()));
        env.push(("SIMRUN_LOG_FILE", "1".into()));
        // A release or its way back: each start is of the other one.
        let amh = self.other.clone().filter(|_| self.daemon_runs % 2 == 1).unwrap_or_else(|| self.amh.clone());
        let shim = self.shim.clone();
        let proc = sim.start("daemon", &amh, &["daemon"], &env, &shim).expect("the daemon starts");
        self.daemon = Some(proc);
        self.daemon_runs += 1;
        // An error while it starts hurts most: what it does only once then fails.
        if !self.calm && self.rate.contains_key("disk_error") && sim.rng.chance(500) {
            let bad_per_million = *sim.rng.pick(&[50_000, 300_000]);
            sim.set_disk(false, bad_per_million);
            self.plan(sim, sim.now() + S, Event::Disk { full: false, bad_per_million: self.bad_per_million });
        }
        if !self.calm && sim.rng.chance(self.rate.get("kill").copied().unwrap_or(0)) {
            let points = if sim.rng.chance(300) { sim.rng.below(300) } else { sim.rng.below(6000) };
            sim.kill_in(proc, points as i64 + 1);
        }
    }
    fn command(&mut self, sim: &mut Sim, name: &str, args: &[&str]) -> ProcId {
        let mut env = self.env.clone();
        env.push(("AMH_CLIENT", "1".into()));
        let (amh, shim) = (self.amh.clone(), self.shim.clone());
        sim.start(name, &amh, args, &env, &shim).expect("a command starts")
    }

    fn answer(&mut self, sim: &mut Sim, conn: ConnId, code: u32, body: &Value, delay: u64) {
        let body = body.to_string();
        let reason = if code == 200 { "OK" } else { "Error" };
        let bytes = format!("HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes();
        let at = sim.now() + delay;
        self.plan(sim, at, Event::Answer { conn, bytes });
    }

    fn request(&mut self, sim: &mut Sim, conn: ConnId, peer: u32, method: &str, path: &str, body: &[u8]) {
        let from_zulip = peer == ZULIP;
        sim.note(&format!("{} {method} {path}", if from_zulip { "zulip" } else { "omnigent" }));
        let now = sim.now();
        if !from_zulip && (self.outage.0..self.outage.1).contains(&now) {
            *self.counts.entry("outage").or_default() += 1;
            return;
        }
        let mut delay = sim.rng.between(MS, 20 * MS);
        if self.fault(sim, "slow") {
            delay = sim.rng.between(S, 120 * S);
        }
        if self.fault(sim, "cut_before") {
            return self.plan(sim, now + delay, Event::HangUp { conn });
        }
        if self.fault(sim, "error_before") {
            let body = error_body(sim, from_zulip, "not now");
            return self.answer(sim, conn, 503, &body, delay);
        }
        if method == "POST" && (path.ends_with("/messages") || path.ends_with("/events")) {
            if self.fault(sim, "kill_before") && let Some(daemon) = self.daemon {
                sim.kill_in(daemon, 1);
                return self.plan(sim, now + delay, Event::HangUp { conn });
            }
            self.kill_here(sim);
        }
        let (code, answer) = match from_zulip {
            true => match self.zulip_answer(sim, conn, method, path, body) {
                Some(answer) => (if answer["result"] == "success" { 200 } else { 400 }, answer),
                None => return,
            },
            false => self.serve(sim, method, path, &serde_json::from_slice(body).unwrap_or(Value::Null)),
        };
        if self.fault(sim, "cut_after") {
            return self.plan(sim, now + delay, Event::HangUp { conn });
        }
        if self.fault(sim, "error_after") {
            let body = error_body(sim, from_zulip, "timed out inside");
            return self.answer(sim, conn, 503, &body, delay);
        }
        if self.fault(sim, "break_off") {
            let body = answer.to_string();
            let half: String = body.chars().take(body.chars().count() / 2).collect();
            // Either the connection ends too early, or something between passes on half an answer as if it were whole.
            let length = if sim.rng.chance(500) { body.len() } else { half.len() };
            let bytes = format!("HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n{half}").into_bytes();
            self.plan(sim, now + delay, Event::Answer { conn, bytes });
            return self.plan(sim, now + delay + MS, Event::HangUp { conn });
        }
        self.answer(sim, conn, code, &answer, delay);
    }

    fn serve(&mut self, sim: &mut Sim, method: &str, path: &str, body: &Value) -> (u32, Value) {
        let now = sim.now();
        let limit = path.split(['?', '&']).find_map(|part| part.strip_prefix("limit=")?.parse().ok()).unwrap_or(100);
        let path = path.split('?').next().unwrap_or_default();
        let tools = ["claude", "codex", "cursor", "antigravity"];
        match (method, path) {
            ("GET", "/v1/agents") => return (200, json!({"data": tools.map(|t| json!({"id": format!("agent-{t}"), "name": format!("{t}-native-ui")}))})),
            ("GET", "/v1/hosts") => return (200, json!({"hosts": [{"host_id": "host-stub", "status": "online"}]})),
            ("POST", "/v1/sessions") => {
                let id = format!("{:032x}", 0xabbf + self.sessions.len());
                let tool = body["agent_id"].as_str().unwrap_or("agent-claude").trim_start_matches("agent-");
                let created_s = EPOCH_S + now / S;
                self.sessions.insert(id.clone(), Session { harness: format!("{tool}-native"), items: vec![], said: vec![], steps: vec![], step_until: 0, to_answer: vec![], cut: vec![], said_same: vec![], took: vec![], pending: vec![], ghosts: vec![], unrecorded: vec![], created_s, busy_until: 0, keys: None, made: body.clone(), stopped: false });
                self.joins(sim, &id);
                return (200, json!({"id": id}));
            }
            _ => {}
        }
        let Some(rest) = path.strip_prefix("/v1/sessions/") else { return if path.starts_with("/v1/") { (404, json!({"error": "no such path"})) } else { (200, json!({})) } };
        let (id, sub) = rest.split_once('/').unwrap_or((rest, ""));
        let restarts = self.has_task(sim, id);
        let Some(session) = self.sessions.get_mut(id) else { return (404, json!({"error": "no such session"})) };
        match (method, sub) {
            ("POST", "events") => {
                if body["type"] == "stop_session" {
                    session.stopped = true;
                    session.busy_until = 0;
                    session.cut.append(&mut session.to_answer);
                    session.ghosts.extend(session.pending.drain(..).map(|(stable, text)| (now + 600 * S, stable, text)));
                    sim.note(&format!("agent {id} is stopped"));
                }
                if body["type"] == "message" && restarts {
                    session.stopped = false;
                }
                if body["type"] == "message" && session.stopped {
                    self.late.push(format!("a message started the replaced agent {id} again"));
                }
                if body["type"] != "message" {
                    return (200, json!({"queued": true}));
                }
                let text = body["data"]["content"][0]["text"].as_str().unwrap_or_default().to_owned();
                let stable = body["data"]["stable_id"].as_str().unwrap_or_default().to_owned();
                if stable.is_empty() || !session.pending.iter().any(|(id, _)| *id == stable) {
                    session.took.push(text.clone());
                    session.pending.push((stable, text));
                    // The agent reads it, and Omnigent records it, up to 1 s later; a busy agent reads it at its next step.
                    let step = if session.busy_until > now && self.rate.contains_key("busy") { 100 * S } else { 1000 * MS };
                    let at = now + sim.rng.between(MS, step);
                    let session = id.to_owned();
                    self.plan(sim, at, Event::Read { session });
                }
                (200, json!({"queued": true}))
            }
            ("GET", "items") => {
                let message = |at: u64, role: &str, kind: &str, text: &str| (at, json!({"type": "message", "role": role, "created_at": EPOCH_S + at / S, "content": [{"type": kind, "text": text}]}));
                let mut items: Vec<(u64, Value)> = session.items.iter().map(|(at, text)| message(*at, "user", "input_text", text))
                    .chain(session.said.iter().map(|(at, text)| message(*at, "assistant", "output_text", text)))
                    .chain(session.steps.iter().filter(|(at, _)| *at <= now).map(|(at, what)| match what {
                        0 => message(*at, "assistant", "output_text", NARRATION),
                        1 => (*at, json!({"type": "function_call", "created_at": EPOCH_S + at / S, "arguments": "{\"command\": \"ls\"}"})),
                        _ => (*at, json!({"type": "function_call_output", "created_at": EPOCH_S + at / S, "output": ""})),
                    }))
                    .collect();
                for (n, (at, text)) in session.unrecorded.iter().enumerate() {
                    let mut lost = message(*at, "user", "input_text", text);
                    lost.1["response_id"] = json!(n);
                    items.extend([lost, (*at, json!({"type": "error", "created_at": EPOCH_S + at / S, "response_id": n, "code": "native_prompt_not_recorded"}))]);
                }
                items.sort_by_key(|(at, _)| *at);
                let items: Vec<Value> = items.into_iter().rev().take(limit).map(|(_, item)| item).collect();
                (200, json!({"data": items}))
            }
            ("GET", "resources") => (200, json!({"data": [{"type": "terminal", "metadata": {"running": !session.stopped}}]})),
            _ => {
                let status = if session.busy_until > now { "running" } else { "idle" };
                let last_s = session.items.last().into_iter().chain(session.said.last()).map(|(at, _)| EPOCH_S + at / S).max();
                let updated = last_s.unwrap_or(session.created_s).max(if self.idle { EPOCH_S } else { 0 });
                (200, json!({"id": id, "status": status, "active_response_id": (session.busy_until > now).then_some("r1"), "runner_online": true, "harness": session.harness, "labels": {}, "updated_at": updated, "pending_elicitations": [], "pending_inputs": session.pending.iter().cloned().chain(session.ghosts.iter().filter(|ghost| ghost.0 > now).map(|(_, stable, text)| (stable.clone(), text.clone()))).map(|(stable, text)| json!({"pending_id": pending_id::pending_id(id, &stable), "content": [{"type": "input_text", "text": text}]})).collect::<Vec<_>>(), "last_total_tokens": self.idle.then_some(150_000),
                    "title": session.made["title"], "workspace": session.made["workspace"], "model_override": session.made["model_override"], "reasoning_effort": session.made["reasoning_effort"], "terminal_launch_args": session.made["terminal_launch_args"]}))
            }
        }
    }

    fn harness(&mut self, sim: &mut Sim, conn: ConnId, body: &Value) {
        sim.note(&format!("harness {} {}", body["op"], body["id"]));
        let now = sim.now();
        if (self.outage.0..self.outage.1).contains(&now) {
            *self.counts.entry("outage").or_default() += 1;
            return;
        }
        let mut delay = sim.rng.between(MS / 10, 5 * MS);
        if self.fault(sim, "slow") {
            delay = sim.rng.between(S, 60 * S);
        }
        if self.fault(sim, "cut_before") {
            return self.plan(sim, now + delay, Event::HangUp { conn });
        }
        if body["op"] == "send" {
            self.kill_here(sim);
        }
        let answer = self.harness_answer(sim, body);
        if self.fault(sim, "cut_after") {
            return self.plan(sim, now + delay, Event::HangUp { conn });
        }
        self.plan(sim, now + delay, Event::Answer { conn, bytes: format!("{answer}\n").into_bytes() });
    }

    fn harness_answer(&mut self, sim: &mut Sim, body: &Value) -> Value {
        let now = sim.now();
        if body["op"] == "start" {
            let id = format!("{:032x}", 0xabbf + self.sessions.len());
            std::fs::create_dir_all(sim.dir.join("mh/agents").join(&id)).expect("an agent folder");
            let harness = format!("{}-native", body["tool"].as_str().unwrap_or_default());
            self.sessions.insert(id.clone(), Session { harness, items: vec![], said: vec![], steps: vec![], step_until: 0, to_answer: vec![], cut: vec![], said_same: vec![], took: vec![], pending: vec![], ghosts: vec![], unrecorded: vec![], created_s: EPOCH_S + now / S, busy_until: 0, keys: Some(vec![]), made: body.clone(), stopped: false });
            self.joins(sim, &id);
            return json!({"ok": {"id": id}});
        }
        let id = body["id"].as_str().unwrap_or_default().to_owned();
        let restarts = self.has_task(sim, &id);
        let Some(session) = self.sessions.get_mut(&id) else { return json!({"error": "no such agent"}) };
        let ms = |at: u64| EPOCH_S * 1000 + at / MS;
        match body["op"].as_str().unwrap_or_default() {
            "send" => {
                let key = body["key"].as_str().unwrap_or_default().to_owned();
                let keys = session.keys.get_or_insert_default();
                if !keys.contains(&key) {
                    session.stopped &= !restarts;
                    keys.push(key.clone());
                    session.took.push(body["text"].as_str().unwrap_or_default().to_owned());
                    session.pending.push((key, body["text"].as_str().unwrap_or_default().to_owned()));
                    let at = now + sim.rng.between(MS, 1000 * MS);
                    self.plan(sim, at, Event::Read { session: id });
                }
                json!({"ok": {}})
            }
            "status" => {
                let running = session.busy_until > now;
                let updated = session.items.last().map_or(session.created_s * 1000, |(at, _)| ms(*at));
                let queue: Vec<&str> = session.pending.iter().map(|(_, text)| text.as_str()).collect();
                json!({"ok": {"id": id, "title": "t", "tool": session.harness.trim_end_matches("-native"), "status": if running { "running" } else { "idle" },
                    "archived": false, "created_ms": session.created_s * 1000, "updated_ms": updated, "loaded": true, "n_lost": 0, "background": [], "dir": session.made["dir"], "model": session.made["model"], "effort": session.made["effort"], "queue": queue}})
            }
            "history" => {
                let mut items: Vec<(u64, &str, &str)> = session.items.iter().map(|(at, text)| (*at, "human", text.as_str()))
                    .chain(session.said.iter().map(|(at, text)| (*at, "agent", text.as_str())))
                    .chain(session.steps.iter().filter(|(at, _)| *at <= now).map(|(at, what)| match what {
                        0 => (*at, "agent", NARRATION),
                        1 => (*at, "tool", "ls"),
                        _ => (*at, "result", ""),
                    }))
                    .collect();
                items.sort_by_key(|(at, ..)| *at);
                let items: Vec<Value> = items.iter().map(|(at, kind, text)| json!({"kind": kind, "name": if *kind == "tool" { "Bash" } else { "" }, "text": text, "ms": ms(*at)})).collect();
                json!({"ok": {"items": items}})
            }
            "stop" | "archive" => {
                session.stopped = true;
                session.busy_until = 0;
                session.cut.append(&mut session.to_answer);
                session.pending.clear();
                sim.note(&format!("agent {id} is stopped"));
                json!({"ok": {}})
            }
            _ => json!({"ok": {}}),
        }
    }

    /// Whether a task names the agent `id` while agents are being stopped: a message may start it again.
    fn has_task(&self, sim: &Sim, id: &str) -> bool {
        self.rate.contains_key("halt") && (0..self.homes.len()).any(|n| std::fs::read_to_string(sim.dir.join(format!("root/task{n}.md"))).is_ok_and(|task| task.contains(&format!("runat: omnigent://{id}"))))
    }

    /// How often someone was told that `text` was not delivered.
    fn given_back(&self, text: &str) -> usize {
        self.sessions.values().flat_map(|session| &session.items).filter(|(_, item)| item.contains("NOT DELIVERED") && item.contains(text)).count()
    }

    /// When the agents of the task read `text`, in order.
    fn arrivals(&self, agent: usize, text: &str) -> Vec<u64> {
        let mut times: Vec<u64> = self.homes[agent].iter().flat_map(|id| &self.sessions[id].items).filter(|(_, item)| item.contains(text)).map(|(at, _)| *at).collect();
        times.sort();
        times
    }
    /// A new agent whose title names a task may become the task's agent.
    fn joins(&mut self, sim: &mut Sim, id: &str) {
        let title = self.sessions[id].made["title"].as_str().unwrap_or_default().to_owned();
        sim.note(&format!("agent {id} starts: {title}"));
        if let Some(agent) = (0..self.homes.len()).find(|n| title.contains(&format!("task{n}"))) {
            self.homes[agent].push(id.to_owned());
        }
    }

    /// Whether all is as promised; what is wrong is what waiting cannot cure or did not.
    /// How often the agents of task `n` said `SAME_WORDS` to the human, and how often the human got them.
    fn same_words(&self, n: usize) -> (usize, usize) {
        let said = self.homes[n].iter().flat_map(|id| &self.sessions[id].said).filter(|(_, text)| text == SAME_WORDS).count();
        let topic = format!("task{n}");
        let posts = self.zulip.posts.iter().filter(|post| post.sender == zulip::BOT && post.topic == topic);
        (said, posts.map(|post| post.content.lines().filter(|line| *line == SAME_WORDS).count()).sum())
    }

    fn check(&mut self, dir: &Path, last: bool) -> Vec<String> {
        for (n, name) in self.names.iter_mut().enumerate() {
            let task = std::fs::read_to_string(dir.join(format!("root/task{n}.md"))).unwrap_or_default();
            if let Some(id) = task.lines().find_map(|line| line.strip_prefix("runat: omnigent://")) {
                *name = id.trim().to_owned();
            }
        }
        let mut wrong = if last { self.late.clone() } else { vec![] };
        for (n, tell) in self.tells.iter().enumerate() {
            let arrived = self.arrivals(tell.agent, &tell.text);
            let same = self.tells.iter().filter(|t| t.agent == tell.agent && t.text == tell.text);
            let (told, tried) = (same.clone().filter(|t| t.code == Some(Some(0))).count(), same.count());
            let back = self.given_back(&tell.text);
            if last && back > 0 {
                *self.counts.entry("given back").or_default() += 1;
                if arrived.len() + back > tried {
                    wrong.push(format!("tell {n} was read {} times and given back {back} times", arrived.len()));
                }
            }
            match tell.code {
                None => wrong.push(format!("tell {n} never ended")),
                Some(code) if code != Some(0) && last && std::env::var_os("FAILS").is_some() => wrong.push(format!("tell {n} failed: {code:?}")),
                Some(Some(0)) if arrived.len() + back < told => wrong.push(format!("tell {n} was lost: {:?} arrived {} times of {told}", tell.text, arrived.len())),
                _ => {}
            }
            if arrived.len() > tried && self.sessions[&self.names[tell.agent]].keys.is_some() {
                wrong.push(format!("tell {n} came {} times through Meta Harness: {:?}", arrived.len(), tell.text));
            }
            if arrived.len() > tried {
                *self.counts.entry("twice").or_default() += u64::from(last);
                if last {
                    wrong.push(format!("tell {n} came {} times: {:?}", arrived.len(), tell.text));
                }
            }
            if last && tried == 1 && let Some(before) = tell.after {
                let before = &self.tells[before];
                if before.agent == tell.agent && before.code == Some(Some(0)) && before.text != tell.text
                    && let (Some(first), Some(second)) = (self.arrivals(tell.agent, &before.text).first(), arrived.first())
                    && first > second
                {
                    // Whether the replaced agent had read the one before is known only once Omnigent answers again; meanwhile the fresh agent gets the next.
                    let late = self.homes[tell.agent].iter().skip(before.n_homes).any(|id| self.sessions[id].items.iter().any(|(at, text)| at == first && text.contains(&before.text)));
                    // Each was read by another agent, the one before by the agent that was just being replaced: neither saw them in the wrong order.
                    let reader = |at: &u64, text: &str| self.homes[tell.agent].iter().find(|id| self.sessions[*id].items.iter().any(|(read, item)| read == at && item.contains(text)));
                    let apart = reader(first, &before.text) != reader(second, &tell.text);
                    // A message that no agent before the fresh one was sent still waited in amh: nothing excuses that it came after the next one.
                    let sent_before = self.homes[tell.agent].iter().take_while(|id| Some(*id) != reader(first, &before.text)).any(|id| self.sessions[id].took.iter().any(|text| text.contains(&before.text)));
                    match late && sent_before {
                        _ if apart => *self.counts.entry("overtook one that another agent read").or_default() += 1,
                        true => *self.counts.entry("overtook one that a replaced agent had not read").or_default() += 1,
                        false => wrong.push(format!("tell {n} overtook the one before it")),
                    }
                }
            }
        }
        for (n, homes) in self.homes.iter().enumerate() {
            for id in homes.iter().filter(|id| **id != self.names[n]) {
                // One whose start was cut off never got a prompt: it only takes up memory.
                let session = &self.sessions[id];
                if session.items.is_empty() {
                    *self.counts.entry("agents left without a task").or_default() += u64::from(last && !session.stopped);
                } else if !session.stopped {
                    wrong.push(format!("the replaced agent {id} of task{n} still runs"));
                }
            }
        }
        for (n, name) in self.names.iter().enumerate().filter(|(n, name)| self.homes[*n].first() != Some(name)) {
            // Stopped before it read its first prompt: its manager is told.
            if self.given_back(&format!("the agent of task{n}.md was stopped before it read its first prompt")) > 0 {
                *self.counts.entry("first prompts given back").or_default() += u64::from(last);
                continue;
            }
            match self.sessions[name].items.first() {
                Some((_, text)) if text.contains("You replace the agent") || text.contains("You take over this task") => {}
                _ => wrong.push(format!("the fresh agent {name} of task{n} did not get its first prompt first")),
            }
        }
        let early = self.zulip.posts.iter().filter(|post| post.sender == zulip::BOT && post.content.contains(NARRATION)).count();
        if last && early > 0 {
            wrong.push(format!("the human got {early} times what an agent said in the middle of a turn"));
        }
        for (n, homes) in self.homes.iter().enumerate() {
            let (said, shown) = self.same_words(n);
            // What a replaced agent said may never go out: the fresh agent answers then.
            if last && shown > said || shown < said && homes.len() == 1 {
                wrong.push(format!("task{n} said {SAME_WORDS:?} {said} times to the human, who got it {shown} times"));
            }
            *self.counts.entry("same words again").or_default() += if last { shown.saturating_sub(1) as u64 } else { 0 };
        }
        for (n, wish) in self.wishes.iter().enumerate() {
            let came = |id: &str| self.sessions[id].items.iter().filter(|(_, item)| item.contains(&wish.text)).count();
            let (own, manager) = (self.homes[wish.agent].iter().map(|id| came(id)).max().unwrap_or(0), came(MANAGER));
            let word = format!("<{}>", wish.text.split_whitespace().find(|word| word.starts_with("wish-")).unwrap_or_default());
            let answers = self.zulip.posts.iter().filter(|post| post.sender == zulip::BOT && post.content.contains(&word)).count();
            let same = self.homes[wish.agent].iter().any(|id| self.sessions[id].said_same.iter().any(|said| word[1..].starts_with(said.as_str())));
            // 1 order, 1 fresh agent: its first prompt has the order in it.
            let ordered = self.homes[wish.agent].iter().filter(|id| self.sessions[*id].items.first().is_some_and(|(_, item)| item.contains("You replace the agent") && item.contains(&wish.text))).count();
            if last && wish.text.starts_with("replace this agent") && ordered > 1 {
                wrong.push(format!("the human's 1 order to replace an agent, message {n}, started {ordered} fresh agents"));
            }
            // The manager gets it only when its agent gave no answer for long: the agents here are never gone.
            if let Some(posted) = wish.posted
                && let Some(read) = self.sessions[MANAGER].items.iter().find(|(_, item)| item.contains(&wish.text)).map(|(at, _)| *at)
                && read < posted + PATIENCE
                && last
            {
                wrong.push(format!("the manager got the human's message {n} after only {} s", (read - posted) / S));
            }
            // It may have read the message as a file that its first prompt names.
            let cut = self.homes[wish.agent].iter().any(|id| self.sessions[id].cut.iter().any(|cut| *cut == word[1..word.len() - 1]));
            // What was in a first prompt comes back with the fresh agent that the manager is told to start.
            let back = self.given_back(&format!("the agent of task{}.md was stopped before it read its first prompt", wish.agent)) > 0;
            if own + manager + answers == 0 && !same && !back && !cut {
                wrong.push(format!("the human's message {n} was lost"));
            }
            *self.counts.entry("answers cut off by a stop").or_default() += u64::from(last && own > 0 && answers == 0 && cut);
            if own > 0 && answers == 0 && !same && !cut {
                wrong.push(format!("the answer to the human's message {n} was lost"));
            }
            *self.counts.entry("wishes answered twice").or_default() += u64::from(last && answers > 1);
            if last && answers > 1 {
                wrong.push(format!("the human's message {n} was answered {answers} times, given {own} times"));
            }
            if last && own > 1 && self.sessions[&self.names[wish.agent]].keys.is_some() {
                wrong.push(format!("the human's message {n} came {own} times through Meta Harness"));
            }
            *self.counts.entry("wishes twice").or_default() += u64::from(last && own + manager > 1);
            if last && own + manager > 1 {
                wrong.push(format!("the human's message {n} came {own} times to the agent and {manager} times to the manager"));
            }
        }
        wrong
    }
}

/// The body of a 503. Zulip has words of its own, with which it may have saved the post all the same.
fn error_body(sim: &mut Sim, from_zulip: bool, what: &str) -> Value {
    match from_zulip && sim.rng.chance(500) {
        true => json!({"result": "error", "msg": "Server temporarily unavailable. Please try again.", "code": "SERVER_NOT_READY"}),
        false => json!({"error": what}),
    }
}

/// 1 HTTP request from the front of `bytes`.
fn http(bytes: &mut Vec<u8>) -> Option<(String, String, Vec<u8>)> {
    let end = bytes.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
    let mut first = head.lines().next()?.split(' ');
    let (method, path) = (first.next()?.to_owned(), first.next()?.to_owned());
    let header = |name: &str| head.lines().find_map(|line| line.split_once(':').filter(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.trim().to_owned()));
    let mut body = vec![];
    let mut at = end;
    if header("transfer-encoding").is_some_and(|how| how.contains("chunked")) {
        loop {
            let line = bytes[at..].windows(2).position(|w| w == b"\r\n")? + at;
            let n = usize::from_str_radix(std::str::from_utf8(&bytes[at..line]).ok()?.trim(), 16).ok()?;
            if bytes.len() < line + 2 + n + 2 {
                return None;
            }
            body.extend_from_slice(&bytes[line + 2..line + 2 + n]);
            at = line + 2 + n + 2;
            if n == 0 {
                break;
            }
        }
    } else {
        let n: usize = header("content-length").and_then(|n| n.parse().ok()).unwrap_or(0);
        if bytes.len() < end + n {
            return None;
        }
        body.extend_from_slice(&bytes[end..end + n]);
        at = end + n;
    }
    bytes.drain(..at);
    Some((method, path, body))
}

impl World for Amh {
    fn route(&mut self, sim: &mut Sim, _from: ProcId, to: &str) -> Route {
        match to {
            "tcp:127.0.0.1:7001" => {
                if self.fault(sim, "refuse") {
                    return Route::Fails(111);
                }
                Route::Peer(OMNIGENT)
            }
            "tcp:127.0.0.1:7002" => {
                if self.fault(sim, "refuse") {
                    return Route::Fails(111);
                }
                Route::Peer(ZULIP)
            }
            "unix:DIR/mh/sock" => {
                if self.fault(sim, "refuse") {
                    return Route::Fails(*sim.rng.pick(&[111, 2]));
                }
                Route::Peer(META_HARNESS)
            }
            _ if to.starts_with("unix:DIR/") && to.contains("amhd") => Route::Inside,
            _ => {
                sim.note(&format!("no route to {to}"));
                Route::Fails(111)
            }
        }
    }
    fn received(&mut self, sim: &mut Sim, conn: ConnId, peer: u32, bytes: &mut Vec<u8>) {
        if peer == META_HARNESS {
            while let Some(end) = bytes.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = bytes.drain(..=end).collect();
                let body = serde_json::from_slice(&line).unwrap_or(Value::Null);
                self.harness(sim, conn, &body);
            }
            return;
        }
        while let Some((method, path, body)) = http(bytes) {
            self.request(sim, conn, peer, &method, &path, &body);
        }
    }
    fn event(&mut self, sim: &mut Sim, event: u64) {
        let now = sim.now();
        match self.events[event as usize].take().expect("each event once") {
            Event::Answer { conn, bytes } => sim.send(conn, &bytes),
            Event::HangUp { conn } => sim.hang_up(conn),
            Event::Read { session } => {
                let same_words_open = self.homes.iter().position(|homes| homes.contains(&session)).is_some_and(|n| {
                    let (said, shown) = self.same_words(n);
                    shown < said
                });
                let said_same: Vec<String> = self.sessions.values().flat_map(|s| s.said_same.clone()).collect();
                let known = self.sessions.get_mut(&session).expect("a session");
                if now <= known.step_until && !known.pending.is_empty() {
                    let at = known.step_until + MS;
                    self.plan(sim, at, Event::Read { session });
                } else if !known.pending.is_empty() {
                    // At its step it reads all that waits: a message sent before one that it reads is not left for another turn.
                    known.unrecorded.extend(std::mem::take(&mut known.ghosts).into_iter().filter(|ghost| ghost.0 > now).map(|(.., text)| (now, text)));
                    for (n, (_, text)) in std::mem::take(&mut known.pending).into_iter().enumerate() {
                        sim.note(&format!("agent {session} reads {:?}", text.chars().take(80).collect::<String>()));
                        // The first prompt of a fresh agent names the files with the human's words; the agent answers what is open there.
                        for path in text.split([' ', ',', '\n']).filter(|word| word.starts_with("manager_mail/")) {
                            let words = std::fs::read_to_string(sim.dir.join("root").join(path.trim_end_matches('.'))).unwrap_or_default();
                            for word in words.split_whitespace().filter(|word| word.starts_with("wish-")) {
                                let answer = format!("<{word}>");
                                if !text.contains(&answer) && !known.said.iter().any(|(_, text)| text.contains(&answer)) && !self.zulip.posts.iter().any(|post| post.sender == zulip::BOT && post.content.contains(&answer)) && (same_words_open || !said_same.iter().any(|said| said == word)) {
                                    known.to_answer.push(word.to_owned());
                                }
                            }
                        }
                        known.to_answer.extend(text.split_whitespace().filter(|word| word.starts_with("wish-") && !known.said.iter().any(|(_, said)| said.contains(&format!("<{word}>"))) && !known.said_same.iter().any(|said| said == word)).map(str::to_owned));
                        known.items.push((now + n as u64, text));
                    }
                    let turn = if self.rate.contains_key("busy") && sim.rng.chance(300) { 400 * S } else { 40 * S };
                    known.busy_until = known.busy_until.max(now + sim.rng.between(2 * S, turn));
                    let at = known.busy_until;
                    if self.rate.contains_key("talk") {
                        let step = now + sim.rng.between(MS, at - now);
                        self.plan(sim, step, Event::Step { session: session.clone() });
                    }
                    self.plan(sim, at, Event::TurnEnd { session });
                }
            }
            Event::Step { session } => {
                let known = self.sessions.get_mut(&session).expect("a session");
                // Words and the command come within seconds, the command's end up to minutes later; all before the turn ends.
                if !known.stopped && known.step_until < now && known.busy_until > now + 30 * S {
                    let command = now + sim.rng.between(MS, 5 * S);
                    let gave = command + sim.rng.between(MS, 20 * S);
                    known.steps.extend([(now, 0), (command, 1), (gave, 2)]);
                    known.step_until = gave;
                }
            }
            Event::TurnEnd { session } => {
                let known = self.sessions.get_mut(&session).expect("a session");
                if !known.stopped && known.busy_until <= now && known.said.last().is_none_or(|(at, _)| *at < known.items.last().map_or(0, |(at, _)| *at)) {
                    let words = std::mem::take(&mut known.to_answer);
                    let text = if words.is_empty() { "Noted.".to_owned() } else if words.iter().all(|word| word.contains("-same")) {
                        known.said_same.extend(words);
                        SAME_WORDS.to_owned()
                    } else { format!("Done: {}", words.iter().map(|w| format!("<{w}>")).collect::<Vec<_>>().join(" ")) };
                    sim.note(&format!("agent {session} says {text}"));
                    known.said.push((now, text));
                }
            }
            Event::Tell(n) => {
                let (agent, text, from) = (format!("task{}.md", self.tells[n].agent), self.tells[n].text.clone(), self.tells[n].from.clone());
                let proc = self.command(sim, &format!("tell{n}"), &["tell", "agent", &agent, &text, "--from", &from]);
                self.tells[n].proc = Some(proc);
            }
            Event::EndPoll { conn } => self.end_poll(sim, conn),
            Event::Human(n) => {
                let (topic, text) = (format!("task{}", self.wishes[n].agent), self.wishes[n].text.clone());
                self.wishes[n].posted = Some(now);
                self.post(sim, zulip::HUMAN, topic, text);
            }
            Event::StartDaemon => self.start_daemon(sim),
            Event::KillDaemon => {
                if let Some(daemon) = self.daemon {
                    let points = sim.rng.below(50) as i64 + 1;
                    if !self.calm {
                        *self.counts.entry("kill").or_default() += 1;
                        sim.kill_in(daemon, points);
                    }
                }
            }
            Event::StopDaemon => {
                if let (Some(daemon), false) = (self.daemon, self.calm) {
                    *self.counts.entry("stop").or_default() += 1;
                    sim.signal(daemon, 15);
                }
            }
            Event::Disk { .. } if self.calm => {}
            Event::Disk { full, bad_per_million } => {
                *self.counts.entry("disk full").or_default() += u64::from(full);
                sim.set_disk(full, bad_per_million);
            }
            Event::Calm => {
                self.calm = true;
                sim.set_disk(false, 0);
                sim.config.stall_per_mille = 0;
                sim.note("calm");
                self.plan(sim, now + 10 * S, Event::Check);
            }
            Event::Check => {
                let wrong = self.check(&sim.dir, false);
                let unread = self.sessions.values().any(|session| !session.pending.is_empty());
                self.quiet_checks = if wrong.is_empty() && !unread { self.quiet_checks + 1 } else { 0 };
                if self.quiet_checks >= 2 || now > self.calm_at + 2000 * S {
                    self.wrong = self.check(&sim.dir, true);
                    self.done = true;
                    sim.stopped = true;
                } else {
                    self.plan(sim, now + 15 * S, Event::Check);
                }
            }
            Event::Replace(agent) => {
                if !self.calm {
                    *self.counts.entry("replace").or_default() += 1;
                    let proc = self.command(sim, "replace", &["agent", "replace", &format!("task{agent}.md"), "It went the wrong way."]);
                    self.replaces.push(proc);
                }
            }
            Event::Halt(agent) => {
                if !self.calm {
                    *self.counts.entry("halt").or_default() += 1;
                    self.command(sim, "halt", &["agent", "stop", &format!("task{agent}.md")]);
                }
            }
            Event::Command(args) => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let proc = self.command(sim, "command", &args);
                self.commands.insert(proc, None);
            }
        }
    }
    fn ended(&mut self, sim: &mut Sim, proc: ProcId, code: Option<i32>) {
        let now = sim.now();
        if self.daemon == Some(proc) {
            self.daemon = None;
            if !self.done {
                // As systemd does.
                self.plan(sim, now + S, Event::StartDaemon);
            }
        } else if let Some(n) = self.tells.iter().position(|t| t.proc == Some(proc)) {
            self.tells[n].code = Some(code);
            self.tells[n].n_homes = self.homes[self.tells[n].agent].len();
            for next in 0..self.tells.len() {
                if self.tells[next].after == Some(n) && self.tells[next].proc.is_none() {
                    let pause = sim.rng.between(MS, 3 * S);
                    self.plan(sim, now + pause, Event::Tell(next));
                }
            }
        } else if self.replaces.contains(&proc) {
            sim.note(&format!("replace ended: {code:?}"));
            *self.counts.entry("replaces that failed").or_default() += u64::from(code != Some(0));
        } else if let Some(command) = self.commands.get_mut(&proc) {
            *command = Some(code.unwrap_or(-1));
            sim.stopped = true;
        }
    }
}

fn environment(dir: &Path) -> Vec<(&'static str, String)> {
    let at = |name: &str| dir.join(name).display().to_string();
    vec![("HOME", at("home")), ("PATH", at("bin")), ("TMPDIR", at("tmp")), ("AMH_STATE_DIR", at("state")), ("AMH_CFG_DIR", at("cfg")), ("TZ", "UTC".into())]
}

fn write_settings(dir: &Path, more: &str) {
    let q = |path: &str| Value::from(dir.join(path).display().to_string());
    let settings = format!(
        "work_logs = {}\nmain_manager = \"omnigent://manager\"\n\n[mail]\nagent_address = \"sim@localhost.invalid\"\nhuman_address = \"sim@localhost.invalid\"\n\n[omnigent]\nurl = \"http://127.0.0.1:7001\"\ntoken = \"\"\n\n[fallback]\ncodex_to_claude = false\nproxy_url = \"http://127.0.0.1:7001\"\n\n[quota]\nproxy_url = \"http://127.0.0.1:7001\"\n\n[launch]\nharness = \"meta_harness\"\nharness_tools = \"codex\"\n\n[meta_harness]\ndir = {}\n\n[human]\ntransport = \"zulip\"\n\n[zulip]\nenv_file = {}\nhuman_id = \"7\"\nstream_id = \"1\"\n",
        q("root"), q("mh"), q("state/zulip.env")
    );
    std::fs::write(dir.join("state/zulip.env"), "ZULIP_BOT_EMAIL=bot@sim.invalid\nZULIP_BOT_API_KEY=x\nZULIP_SITE=https://127.0.0.1:7002\n").expect("settings");
    std::fs::write(dir.join("state/env.toml"), settings + more).expect("settings");
}

fn world(amh: &Path, shim: &Path, dir: &Path) -> Amh {
    Amh {
        zulip: zulip::Zulip::default(), wishes: vec![], amh: amh.to_owned(), other: None, shim: shim.to_owned(), env: environment(dir), events: vec![], sessions: BTreeMap::new(), names: vec![], homes: vec![], replaces: vec![], daemon: None, daemon_runs: 0,
        commands: HashMap::new(), tells: vec![], rate: HashMap::new(), calm: true, calm_at: 0, idle: false, bad_per_million: 0, outage: (0, 0), wrong: vec![], late: vec![], counts: BTreeMap::new(), done: false, quiet_checks: 0,
    }
}

/// A state folder with tasks and their agents, made by amh itself in a run without faults; the names of the sessions.
fn template(amh: &Path, shim: &Path, dir: &Path) -> Vec<Made> {
    let _ = std::fs::remove_dir_all(dir);
    for name in ["root", "state", "cfg", "tmp", "home", "bin", "work", "mh"] {
        std::fs::create_dir_all(dir.join(name)).expect("folders");
    }
    std::fs::write(dir.join("root/TODO.md"), "current:\n\nprevious:\n").expect("TODO.md");
    // The manager has a task of its own: amh gives it the human's message when an agent of its cannot be reached for long.
    std::fs::write(dir.join("root/manager.md"), "---\nversion: v1.0.0\nstatus: long_running\nis_manager: true\nrunat: omnigent://manager\ntool: claude\n---\nManage.\n").expect("the manager's task");
    std::fs::write(dir.join("cfg/config.toml"), "[instructions]\nworker = \"echo Work.\"\nmanager = \"echo Manage.\"\n[launch]\nstarts_per_minute = 1000\n").expect("config");
    std::fs::write(dir.join("work/prompt.md"), "Do nothing.\n").expect("a prompt");
    for (name, text) in [("getagentsmd", "#!/bin/sh\necho \"instructions $*\"\n"), ("ps", "#!/bin/sh\n"), ("systemctl", "#!/bin/sh\nexit 1\n")] {
        let path = dir.join("bin").join(name);
        std::fs::write(&path, text).expect("a stand-in");
        std::os::unix::fs::symlink("/bin/sh", dir.join("bin/sh")).ok();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("a stand-in");
    }
    write_settings(dir, "");
    let mut sim = Sim::new(dir, 1, Config { switch_every: 0, stall_per_mille: 0, stall_max: 0 }).expect("a simulation");
    sim.trace = std::fs::File::create(dir.join("trace")).ok();
    let mut world = world(amh, shim, dir);
    world.sessions.insert(MANAGER.to_owned(), Session { harness: "claude-native".to_owned(), items: vec![], said: vec![], steps: vec![], step_until: 0, to_answer: vec![], cut: vec![], said_same: vec![], took: vec![], pending: vec![], ghosts: vec![], unrecorded: vec![], created_s: EPOCH_S - 3600, busy_until: 0, keys: None, made: Value::Null, stopped: false });
    world.start_daemon(&mut sim);
    let (work, prompt) = (dir.join("work").display().to_string(), dir.join("work/prompt.md").display().to_string());
    for n in 0..N_AGENTS {
        let args = ["task", "start", &format!("task{n}.md"), "--tool", ["claude", "codex"][n % 2], "--dir", &work, "--prompt", &prompt, "--manager", "omnigent://manager"].map(str::to_owned).to_vec();
        world.plan(&mut sim, (5 + 30 * n as u64) * S, Event::Command(args));
        sim.stopped = false;
        let ended = sim.run(&mut world, (5 + 30 * (n as u64 + 1)) * S);
        assert!(ended && world.commands.values().all(|code| *code == Some(0)), "task start failed; see {}\n{}", dir.display(), sim.threads());
    }
    sim.stopped = false;
    sim.run(&mut world, 140 * S);
    let daemon = world.daemon.expect("the daemon");
    world.done = true;
    sim.signal(daemon, 15);
    sim.run(&mut world, 200 * S);
    assert!(!sim.alive(daemon), "the daemon does not stop: {}", sim.threads());
    world.sessions.iter().map(|(id, session)| (id.clone(), session.harness.clone(), session.keys.is_some(), session.made.clone(), session.items.iter().map(|(_, text)| text.clone()).collect())).collect()
}

struct Outcome {
    seed: u64,
    wrong: Vec<String>,
    counts: BTreeMap<&'static str, u64>,
    digest: u64,
    steps: u64,
}

fn run(options: &Options, seed: u64, sessions: &[Made], dir: &Path) -> Outcome {
    let _ = std::fs::remove_dir_all(dir);
    copy(&options.template, dir);
    write_settings(dir, "");
    let mut dice = Rng(seed ^ 0x5eed);
    let mut world = world(&options.amh, &options.shim, dir);
    world.other = options.other.clone();
    for (id, harness, on_harness, made, read) in sessions {
        world.sessions.insert(id.clone(), Session { harness: harness.clone(), items: read.iter().map(|text| (0, text.clone())).collect(), said: vec![], steps: vec![], step_until: 0, to_answer: vec![], cut: vec![], said_same: vec![], took: vec![], pending: vec![], ghosts: vec![], unrecorded: vec![], created_s: EPOCH_S - 3600, busy_until: 0, keys: on_harness.then(Vec::new), made: made.clone(), stopped: false });
        if id != MANAGER {
            world.names.push(id.clone());
            world.homes.push(vec![id.clone()]);
        }
    }
    for fault in FAULTS {
        let on = match &options.only {
            Some(only) => only.split(',').any(|name| name == fault),
            // An hour of simulated silence costs 10 times the rest of a run, so only some seeds have it.
            None => options.off.as_deref() != Some(fault) && dice.chance(if fault == "idle" { 30 } else { 400 }),
        };
        if on {
            let rate = match fault {
                "kill" => 700,
                "slow" => *dice.pick(&[5, 50, 200]),
                _ => *dice.pick(&[20, 100, 400]),
            };
            world.rate.insert(fault, rate);
        }
    }
    world.calm = false;
    world.idle = world.rate.contains_key("idle");
    if world.idle {
        write_settings(dir, "\n[renew]\nidle_min = 50\nagents = \"task0,task1,task2\"\n");
    }
    world.zulip.first = 1000;
    let config = Config { switch_every: *dice.pick(&[0, 3, 30, 300]), stall_per_mille: world.rate.get("stall").map_or(0, |_| 20), stall_max: *dice.pick(&[10 * MS, S, 20 * S]) };
    let mut sim = Sim::new(dir, seed, config).expect("a simulation");
    if options.trace {
        sim.trace = std::fs::File::create(dir.join("trace")).ok();
    }
    world.start_daemon(&mut sim);
    let n_tells = dice.between(2, 12) as usize;
    let spread = *dice.pick(&[2 * S, 15 * S, 40 * S]);
    for n in 0..n_tells {
        let same = n > 0 && dice.chance(200);
        let agent = if same { world.tells[n - 1].agent } else { dice.below(N_AGENTS as u64) as usize };
        let text = if same { world.tells[n - 1].text.clone() } else { format!("sim-{n}-word. {}", dice.pick(&["Go on.", "First line.\nSecond line.", "Please answer?"])) };
        let after = (n > 0 && dice.chance(500)).then(|| n - 1);
        let from = format!("sender{}", if same { 0 } else { dice.below(2) });
        world.tells.push(Tell { agent, text, from, proc: None, code: None, after, n_homes: 0 });
        if after.is_none() {
            let at = 2 * S + dice.below(spread);
            world.plan(&mut sim, at, Event::Tell(n));
        }
    }
    let kind = if dice.chance(300) { "same" } else { "word" };
    // Sometimes all go to 1 agent, so several wait for its answer at once.
    let one = dice.chance(300).then(|| dice.below(N_AGENTS as u64) as usize);
    for n in 0..dice.below(5) as usize {
        let agent = one.unwrap_or_else(|| dice.below(N_AGENTS as u64) as usize);
        // The human can ask amh itself for a fresh agent; what is written after that is for the fresh one.
        let order = if world.rate.contains_key("replace") && dice.chance(200) { "replace this agent. " } else { "" };
        world.wishes.push(Wish { agent, text: format!("{order}wish-{n}-{kind}. Please do it."), posted: None });
        let at = 2 * S + dice.below(spread);
        world.plan(&mut sim, at, Event::Human(n));
    }
    if world.rate.contains_key("replace") {
        for _ in 0..dice.between(1, 3) {
            let at = 2 * S + dice.below(spread + 10 * S);
            world.plan(&mut sim, at, Event::Replace(dice.below(N_AGENTS as u64) as usize));
        }
    }
    if world.rate.contains_key("halt") {
        for _ in 0..dice.between(1, 3) {
            let at = 2 * S + dice.below(spread + 10 * S);
            world.plan(&mut sim, at, Event::Halt(dice.below(N_AGENTS as u64) as usize));
        }
    }
    for (fault, event) in [("kill", (|| Event::KillDaemon) as fn() -> Event), ("stop", || Event::StopDaemon)] {
        if world.rate.contains_key(fault) {
            for _ in 0..dice.between(1, 4) {
                let at = 2 * S + dice.below(spread + 10 * S);
                world.plan(&mut sim, at, event());
            }
        }
    }
    world.calm_at = 60 * S + spread;
    if world.rate.contains_key("disk_error") {
        world.bad_per_million = *dice.pick(&[300, 3000, 30000]);
        let bad_per_million = world.bad_per_million;
        world.plan(&mut sim, S, Event::Disk { full: false, bad_per_million });
    }
    if world.rate.contains_key("disk_full") {
        let bad_per_million = 0;
        for _ in 0..dice.between(1, 3) {
            let from = 2 * S + dice.below(spread + 10 * S);
            world.plan(&mut sim, from, Event::Disk { full: true, bad_per_million });
            world.plan(&mut sim, from + dice.between(MS, 40 * S), Event::Disk { full: false, bad_per_million });
        }
    }
    if world.rate.contains_key("outage") {
        let from = dice.below(10 * S);
        world.outage = (from, from + *dice.pick(&[60, 900, 1800]) * S);
        world.calm_at = world.calm_at.max(world.outage.1);
    }
    // Later messages, around when the provider forgets the context: the agent has written its records, or not, or a fresh one starts.
    if world.idle {
        let later = dice.between(55, 130) * 60 * S;
        for n in world.tells.len()..world.tells.len() + dice.between(1, 4) as usize {
            let agent = dice.below(N_AGENTS as u64) as usize;
            world.tells.push(Tell { agent, text: format!("sim-{n}-later. Go on."), from: "sender0".into(), proc: None, code: None, after: None, n_homes: 0 });
            let at = later + dice.below(spread);
            world.plan(&mut sim, at, Event::Tell(n));
        }
        for n in world.wishes.len()..world.wishes.len() + dice.below(3) as usize {
            let agent = dice.below(N_AGENTS as u64) as usize;
            world.wishes.push(Wish { agent, text: format!("wish-{n}-later. Please do it."), posted: None });
            let at = later + dice.below(spread);
            world.plan(&mut sim, at, Event::Human(n));
        }
        world.calm_at = world.calm_at.max(later + spread + 60 * S);
    }
    let calm_at = world.calm_at;
    world.plan(&mut sim, calm_at, Event::Calm);
    let ended = sim.run(&mut world, calm_at + 3000 * S);
    for wish in &world.wishes {
        let first = world.sessions.values().flat_map(|s| &s.items).filter(|(_, item)| item.contains(&wish.text)).map(|(at, _)| *at).min();
        if let (Some(posted), Some(first)) = (wish.posted, first) {
            *world.counts.entry("wishes").or_default() += 1;
            for (name, s) in [("wishes over 5 s", 5), ("wishes over 20 s", 20), ("wishes that took over 60 s", 60), ("wishes over 300 s", 300)] {
                *world.counts.entry(name).or_default() += u64::from(first - posted > s * S);
            }
        }
    }
    if !ended && world.wrong.is_empty() {
        world.wrong = vec![format!("the run did not end:\n{}", sim.threads())];
    }
    world.done = true;
    *world.counts.entry("daemon runs").or_default() += u64::from(world.daemon_runs);
    *world.counts.entry("disk refusals").or_default() += sim.disk_refusals();
    *world.counts.entry("tells").or_default() += world.tells.len() as u64;
    *world.counts.entry("tells that failed").or_default() += world.tells.iter().filter(|t| t.code != Some(Some(0))).count() as u64;
    let outcome = Outcome { seed, wrong: world.wrong.clone(), counts: world.counts.clone(), digest: sim.digest, steps: sim.steps };
    drop(sim);
    outcome
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a folder");
    for entry in std::fs::read_dir(from).expect("the template").flatten() {
        let (kind, name) = (entry.file_type().expect("a kind"), entry.file_name());
        if kind.is_dir() {
            copy(&entry.path(), &to.join(&name));
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(std::fs::read_link(entry.path()).expect("a link"), to.join(&name)).expect("a link");
        } else if kind.is_file() && !["shared", "trace", "daemon.err", "daemon.out"].contains(&name.to_string_lossy().as_ref()) {
            std::fs::copy(entry.path(), to.join(&name)).expect("a copy");
        }
    }
}

struct Options {
    amh: PathBuf,
    /// Another version of amh, for every second start of the daemon.
    other: Option<PathBuf>,
    shim: PathBuf,
    template: PathBuf,
    only: Option<String>,
    off: Option<String>,
    trace: bool,
    keep: bool,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let word = |key: &str| args.iter().find_map(|arg| arg.strip_prefix(key).map(str::to_owned));
    let base = word("base=").map_or_else(|| PathBuf::from(format!("/dev/shm/simrun.{}", std::process::id())), PathBuf::from);
    let options = Options {
        amh: std::fs::canonicalize(&args[1]).expect("amh"),
        shim: std::env::current_exe().expect("this program").with_file_name("libsimshim.so"),
        template: base.join("template"),
        other: word("other=").map(|path| std::fs::canonicalize(path).expect("the other amh")),
        only: word("only="), off: word("off="),
        trace: args.iter().any(|a| a == "trace"), keep: args.iter().any(|a| a == "keep"),
    };
    let (first, count): (u64, u64) = (args[2].parse().expect("first seed"), args[3].parse().expect("number of seeds"));
    let sessions = template(&options.amh, &options.shim, &options.template);
    let next = std::sync::atomic::AtomicU64::new(first);
    let outcomes = std::sync::Mutex::new(vec![]);
    let workers = word("jobs=").and_then(|n| n.parse().ok()).unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from));
    let seconds = word("seconds=").and_then(|n| n.parse().ok()).unwrap_or(u64::MAX);
    let began = std::time::Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if seed >= first + count || began.elapsed().as_secs() >= seconds {
                    return;
                }
                let dir = base.join(format!("{seed:08}"));
                let outcome = run(&options, seed, &sessions, &dir);
                if !options.keep {
                    let _ = std::fs::remove_dir_all(&dir);
                }
                outcomes.lock().expect("no panic").push(outcome);
            });
        }
    });
    let mut outcomes = outcomes.into_inner().expect("no panic");
    outcomes.sort_by_key(|o| o.seed);
    let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
    for outcome in &outcomes {
        for (name, n) in &outcome.counts {
            *counts.entry(name).or_default() += n;
        }
        for wrong in outcome.wrong.iter().take(2) {
            println!("seed {}: {wrong}", outcome.seed);
        }
        if options.keep {
            println!("seed {} digest {:016x} steps {}", outcome.seed, outcome.digest, outcome.steps);
        }
    }
    let wrong = outcomes.iter().filter(|o| !o.wrong.is_empty()).count();
    println!("{} seeds, {wrong} wrong, {:.1} s; {counts:?}", outcomes.len(), began.elapsed().as_secs_f64());
    if options.keep {
        println!("kept {}", base.display());
    } else {
        let _ = std::fs::remove_dir_all(&base);
    }
    std::process::exit(i32::from(wrong > 0));
}
