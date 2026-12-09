//! The outgoing queue: draft, send, then posted, refused or offline-retry, deduplicated by local id.
//!
//! One state machine for every shell. The shell only POSTs (or asks the relay), fetches the newest messages of a thread when asked to check,
//! and reports what happened. Per message the Verus-checked `outbox::step` decides post, check or wait; this module adds what is around it:
//! the queue (order per thread), the dedupe, the check's matching rule, the retry timer and what survives a restart.
//!
//! Wire format of `Sender::step` (also the C ABI `snd_step`): text fields are separated by 0x1f, records by 0x1e.
//! Events (tag, text, `a`, `b`):
//! - 0 submit: `id US key US text`; `a` bit 0 voice reply (the relay assembles it), bit 1 guard (the same text to the same thread within 120 s is refused); `b`: online
//! - 1 tick: `a`: online (a timer the core asked for fired, or the shell wants a poll)
//! - 2 posted: `id`; `a`: 0 delivered (`b`: server id, 0 if unknown), 1 refused, may retry (rate limit), 2 refused for good, 3 no answer or no connection
//! - 3 checked: `id RS m RS m ...` with `m = server_id US mine(0/1) US timestamp_s US content`; `a`: 0 answered, 1 no answer
//! - 4 echo: `id` of the local message; `a`: server id (the event queue showed it)
//! - 5 retry (the human's): `id`
//! - 6 cancel: `id`
//! - 7 online: the connection is back
//! - 8 restore: one record of an earlier `persist`: `id US key US voice US sent_ms US attempt US text`
//! Actions: `post US id`, `check US id`, `state US id US name` (sending, queued, failed, sent, cancelled, duplicate, refused-duplicate),
//! `timer US ms` (ask for a tick in ms; no timer is wanted when absent), `persist US records` (records separated by 0x1d, in the `restore` format; empty: nothing waits),
//! `restored US id US key US voice US text`.
use crate::outbox::{self, CheckOutcome, Event, PostOutcome, Request, State};

const US: char = '\u{1f}';
const RS: char = '\u{1e}';
const GS: char = '\u{1d}';
/// The same text to the same thread within this time is the same message pressed twice.
const GUARD_MS: u64 = 120_000;
/// A message already on the server counts as ours if it was written up to this long before we started sending.
const CHECK_SLACK_MS: u64 = 60_000;
/// A request the shell started (post or check) and never answered is treated as "no answer" after this long (a typed post: its own 15 s timeout plus slack).
pub const POST_DEADLINE_MS: u64 = 30_000;
/// The same for a voice reply, which waits for the relay: upload 30 s, post 15 s, relay 90 s.
pub const VOICE_DEADLINE_MS: u64 = 150_000;
/// Guarantee: a send ends as sent or failed (the human can retry) within this much online time after the tap or the retry; never pending forever.
pub const SEND_BUDGET_MS: u64 = 360_000;

struct Msg {
    id: String,
    key: String,
    text: String,
    voice: bool,
    sent_ms: u64,
    st: State,
    /// the last refusal was final: only the human's retry moves it
    fatal: bool,
    /// last state name told to the shell
    told: &'static str,
    /// online time since the tap or the human's retry
    spent: u64,
    /// when the request now in flight started
    flight_at: Option<u64>,
}

#[derive(Default)]
pub struct Sender {
    msgs: Vec<Msg>,
    recent: Vec<(String, String, u64)>,
    online: bool,
    persisted: String,
    timer: Option<u64>,
    last: Option<u64>,
}

fn name(m: &Msg) -> &'static str {
    match m.st {
        State::Queued { .. } => "queued",
        State::Posting { .. } | State::Checking { .. } => "sending",
        State::Delivered { .. } => "sent",
        State::Failed => "failed",
        State::Cancelled => "cancelled",
    }
}
fn clean(s: &str) -> String { s.chars().filter(|c| !matches!(*c, US | RS | GS)).collect() }

impl Sender {
    pub fn new() -> Self { Sender { online: true, ..Default::default() } }

    fn in_flight(m: &Msg) -> bool { matches!(m.st, State::Posting { .. } | State::Checking { .. }) }
    fn deadline(m: &Msg) -> u64 { if m.voice { VOICE_DEADLINE_MS } else { POST_DEADLINE_MS } }

    /// Online time passes; a request nobody answered becomes "no answer"; a message out of time fails (the human can retry it). Nothing stays pending.
    fn expire(&mut self, now: u64, out: &mut Vec<String>) {
        let dt = now.saturating_sub(self.last.unwrap_or(now));
        self.last = Some(now);
        let mut blocked: Vec<String> = vec![];
        for m in self.msgs.iter_mut() {
            if matches!(m.st, State::Delivered { .. } | State::Cancelled | State::Failed) { continue; }
            // only the head of a thread's queue spends its budget: a message waiting behind another is not late by its own fault
            let behind = blocked.contains(&m.key);
            if !behind { blocked.push(m.key.clone()); }
            if self.online && !behind { m.spent += dt; }
            if Self::in_flight(m) && m.flight_at.is_some_and(|t| now >= t + Self::deadline(m)) {
                let ev = if matches!(m.st, State::Posting { .. }) { Event::Posted(PostOutcome::Unknown) } else { Event::Checked(CheckOutcome::Unknown) };
                out.push(format!("expired{US}{}{US}{}", m.id, if matches!(m.st, State::Posting { .. }) { "post" } else { "check" }));
                m.st = outbox::step(m.st, ev, now).0;
            }
            if m.spent >= SEND_BUDGET_MS && !matches!(m.st, State::Failed) {
                out.push(format!("expired{US}{}{US}budget", m.id));
                m.st = State::Failed;
            }
            if !Self::in_flight(m) { m.flight_at = None; }
        }
        let failed: Vec<(String, String)> = self.msgs.iter().filter(|m| matches!(m.st, State::Failed)).map(|m| (m.key.clone(), m.text.clone())).collect();
        self.recent.retain(|r| !failed.iter().any(|f| f.0 == r.0 && f.1 == r.1));
    }

    fn find(&mut self, id: &str) -> Option<usize> { self.msgs.iter().position(|m| m.id == id) }

    /// Starts what may start: per thread, a message goes out only when the ones before it are delivered or failed for good.
    fn pump(&mut self, now: u64, out: &mut Vec<String>) {
        let mut blocked: Vec<String> = vec![];
        for i in 0..self.msgs.len() {
            let key = self.msgs[i].key.clone();
            if blocked.contains(&key) { continue; }
            let (st, req) = outbox::step(self.msgs[i].st, Event::Tick { now, online: self.online }, now);
            self.msgs[i].st = st;
            if Self::in_flight(&self.msgs[i]) && self.msgs[i].flight_at.is_none() { self.msgs[i].flight_at = Some(now); }
            let m = &self.msgs[i];
            match req { Request::Post => out.push(format!("post{US}{}", m.id)), Request::Check => out.push(format!("check{US}{}", m.id)), Request::None => {} }
            if matches!(m.st, State::Queued { .. } | State::Posting { .. } | State::Checking { .. }) { blocked.push(key); }
        }
    }

    fn finish(&mut self, now: u64, out: &mut Vec<String>) {
        self.msgs.iter_mut().for_each(|m| {
            let n = name(m);
            if n != m.told { m.told = n; out.push(format!("state{US}{}{US}{n}", m.id)); }
        });
        // delivered and cancelled messages are done
        self.msgs.retain(|m| !matches!(m.st, State::Delivered { .. } | State::Cancelled));
        let list: Vec<String> = self.msgs.iter().filter(|m| !matches!(m.st, State::Failed) || !m.fatal).map(|m| {
            let attempt = match m.st { State::Queued { attempt, .. } | State::Posting { attempt } | State::Checking { attempt } => attempt, _ => 0 };
            format!("{}{US}{}{US}{}{US}{}{US}{attempt}{US}{}", clean(&m.id), clean(&m.key), m.voice as u8, m.sent_ms, clean(&m.text))
        }).collect();
        let blob = list.join(&GS.to_string());
        if blob != self.persisted { out.push(format!("persist{US}{blob}")); self.persisted = blob; }
        let due = self.msgs.iter().filter_map(|m| {
            let budget = SEND_BUDGET_MS.saturating_sub(m.spent);
            match m.st {
                State::Queued { not_before, .. } => Some(not_before.saturating_sub(now).min(budget)),
                State::Posting { .. } | State::Checking { .. } => Some(m.flight_at.map_or(budget, |t| (t + Self::deadline(m)).saturating_sub(now)).min(budget)),
                _ => None,
            }
        }).min();
        if self.online && due.is_some() && due != self.timer { out.push(format!("timer{US}{}", due.unwrap())); }
        self.timer = if self.online { due } else { None };
    }

    pub fn step(&mut self, tag: u32, text: &str, a: f64, b: f64, now: u64) -> String {
        let mut out: Vec<String> = vec![];
        let f: Vec<&str> = text.split(US).collect();
        self.expire(now, &mut out);
        match tag {
            0 => if let [id, key, body] = f[..] {
                self.online = b == 1.0;
                self.recent.retain(|r| now < r.2 + GUARD_MS);
                if self.msgs.iter().any(|m| m.id == id) { out.push(format!("state{US}{id}{US}duplicate")); }
                else if (a as u32) & 2 != 0 && self.recent.iter().any(|r| r.0 == key && r.1 == body) { out.push(format!("state{US}{id}{US}refused-duplicate")); }
                else {
                    if (a as u32) & 2 != 0 { self.recent.push((key.into(), body.into(), now)); }
                    self.msgs.push(Msg { id: id.into(), key: key.into(), text: body.into(), voice: (a as u32) & 1 != 0, sent_ms: now, st: State::Queued { attempt: 0, not_before: 0, unsure: false }, fatal: false, told: "", spent: 0, flight_at: None });
                }
            },
            1 => self.online = a == 1.0,
            7 => {
                self.online = true;
                for m in &mut self.msgs {
                    if matches!(m.st, State::Failed) && !m.fatal { m.spent = 0; }
                    if matches!(m.st, State::Failed) && !m.fatal { m.st = outbox::step(m.st, Event::Retry, now).0; if m.voice { m.st = State::Queued { attempt: 0, not_before: 0, unsure: false }; } }
                    m.st = outbox::step(m.st, Event::Wake, now).0;
                }
            }
            8 => if let [id, key, voice, sent, attempt, body] = f[..] {
                if self.find(id).is_none() {
                    // a request in flight when the last run ended may have arrived: a typed message is looked for before it is posted again
                    let voice = voice == "1";
                    let attempt = attempt.parse().unwrap_or(0u64).min(outbox::MAX_ATTEMPTS - 1);
                    self.msgs.push(Msg { id: id.into(), key: key.into(), text: body.into(), voice, sent_ms: sent.parse().unwrap_or(now), st: State::Queued { attempt, not_before: 0, unsure: !voice }, fatal: false, told: "", spent: 0, flight_at: None });
                    out.push(format!("restored{US}{id}{US}{key}{US}{}{US}{body}", voice as u8));
                }
            },
            2 | 3 | 4 | 5 | 6 => {
                let id = text.split(RS).next().unwrap_or("");
                if let Some(i) = self.find(id) {
                    let st = self.msgs[i].st;
                    let id_n = a as u64;
                    let ev = match tag {
                        2 => Some(Event::Posted(match a as u32 { 0 => PostOutcome::Ok { server_id: b as u64 }, 1 | 2 => PostOutcome::Refused, _ => PostOutcome::Unknown })),
                        3 if a == 1.0 => Some(Event::Checked(CheckOutcome::Unknown)),
                        3 => {
                            let m = &self.msgs[i];
                            let found = text.split(RS).skip(1).filter_map(|r| {
                                let g: Vec<&str> = r.splitn(4, US).collect();
                                if let [sid, mine, ts, content] = g[..] {
                                    let ts: f64 = ts.parse().unwrap_or(0.0);
                                    (mine == "1" && content == m.text && ts * 1000.0 >= m.sent_ms.saturating_sub(CHECK_SLACK_MS) as f64).then(|| sid.parse::<u64>().unwrap_or(0))
                                } else { None }
                            }).max();
                            Some(Event::Checked(found.map_or(CheckOutcome::Absent, |server_id| CheckOutcome::Found { server_id })))
                        }
                        4 => Some(Event::Echo { server_id: id_n }),
                        5 => Some(Event::Retry),
                        _ => Some(Event::Cancel),
                    };
                    if let Some(ev) = ev {
                        let was_posting = matches!(st, State::Posting { .. });
                        self.msgs[i].st = outbox::step(st, ev, now).0;
                        if tag == 2 && a as u32 == 2 && was_posting { self.msgs[i].st = State::Failed; self.msgs[i].fatal = true; }
                        if tag == 5 { self.msgs[i].fatal = false; self.msgs[i].spent = 0; }
                        if matches!(self.msgs[i].st, State::Failed | State::Cancelled) {
                            let (k, t) = (self.msgs[i].key.clone(), self.msgs[i].text.clone());
                            self.recent.retain(|r| !(r.0 == k && r.1 == t));
                        }
                    }
                }
            }
            _ => {}
        }
        self.pump(now, &mut out);
        self.finish(now, &mut out);
        out.join(&RS.to_string())
    }

    pub fn waiting(&self) -> usize { self.msgs.len() }
}
