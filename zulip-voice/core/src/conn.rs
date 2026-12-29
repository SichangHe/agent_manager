//! The connection to Zulip: one event queue, long-polled, re-registered when lost.
//!
//! Mirrors `createEvents` in `../v2/zulip.mjs`. The glue does the I/O: it runs each request and feeds back the outcome.
//! Guarantees (Verus-checked on `step`):
//! - at most one request (register or poll) is in flight
//! - a poll only goes out with a queue, and asks from the queue's latest event id
//! - the latest event id never goes back while the queue is kept, so no event is applied twice
//! - while waiting, nothing goes out before the backoff ends (a kick ends it at once)
//! - a lost queue is re-registered and the app is told to resync
//!
//! The rules are about one step; "in flight" ends only with the answer, so they hold over a whole run by induction.
use vstd::prelude::*;

verus! {

pub const STALL_MS: u64 = 70000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Wait { not_before: u64 },
    Registering,
    Polling { started: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Conn {
    pub phase: Phase,
    /// The queue's latest event id; `None`: no queue.
    pub queue: Option<i64>,
    pub failures: u64,
    /// The next registration replaces a lost queue: the app must reload its state.
    pub resync: bool,
    /// The next poll returns at once (after a registration, error or kick) instead of blocking.
    pub quick: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PollOutcome {
    /// `max_id`: the largest event id received, if any.
    Ok { max_id: Option<i64> },
    Aborted,
    BadQueue,
    /// 429: wait until the shared gate opens.
    RateLimited { retry_at: u64 },
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Tick { now: u64 },
    /// Page resumed, network back, page frozen.
    Kick,
    /// `Some(last_event_id)` on success.
    Registered(Option<i64>),
    Polled(PollOutcome),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Register,
    Poll { last_event_id: i64, dont_block: bool },
    /// Cut the poll in flight; its outcome comes back as `Aborted`.
    Abort,
    /// A new queue: load the initial state; `resync`: it replaces a lost one.
    Init { resync: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status { Connecting, Live, Retrying, Offline }

pub open spec fn in_flight(p: Phase) -> bool { p is Registering || p is Polling }

/// Backoff after `failures` failures: 0.5 s doubling, at most 8 s.
pub fn backoff_ms(failures: u64) -> (r: u64) ensures r <= 8000 {
    let mut ms: u64 = 500;
    let mut i: u64 = 1;
    while i < failures && ms < 8000 invariant ms < 16000 decreases failures - i {
        ms = ms * 2; i = i + 1;
    }
    if ms > 8000 { 8000 } else { ms }
}

impl Conn {
    pub fn new() -> Conn { Conn { phase: Phase::Wait { not_before: 0 }, queue: None, failures: 0, resync: false, quick: true } }

    pub fn status(&self) -> Status {
        if self.failures >= 3 { Status::Offline }
        else if self.failures > 0 { Status::Retrying }
        else if self.queue.is_none() || !matches!(self.phase, Phase::Polling { .. }) && self.quick { Status::Connecting }
        else { Status::Live }
    }

    fn failed(self, now: u64) -> (r: Conn) ensures r.phase is Wait, r.queue == self.queue, r.resync == self.resync, now <= r.phase->Wait_not_before <= now + 8000 {
        let failures = if self.failures < u64::MAX { self.failures + 1 } else { self.failures };
        Conn { phase: Phase::Wait { not_before: now.saturating_add(backoff_ms(failures)) }, failures, quick: true, ..self }
    }
}

/// `now`: the current time (ms), for backoff and stall detection.
pub fn step(s: Conn, e: Event, now: u64) -> (r: (Conn, Action))
    ensures
        // requests start only when none is in flight, and put one in flight
        (r.1 is Register || r.1 is Poll) ==> !in_flight(s.phase) && in_flight(r.0.phase),
        r.1 is Register ==> r.0.phase is Registering && s.queue is None,
        r.1 is Abort ==> s.phase is Polling,
        // a poll needs a queue and asks from its latest event id
        r.1 is Poll ==> r.0.phase is Polling && s.queue == Some(r.1->Poll_last_event_id),
        // the latest event id never goes back
        (s.queue is Some && r.0.queue is Some) ==> s.queue->Some_0 <= r.0.queue->Some_0,
        // nothing goes out before the backoff ends
        (s.phase is Wait && e is Tick && e->Tick_now < s.phase->Wait_not_before) ==> r.1 is None,
        // a lost queue is replaced and the app resyncs
        (s.phase is Polling && e == Event::Polled(PollOutcome::BadQueue)) ==> r.0.queue is None && r.0.resync,
        // ... at the next tick that is due: a registration without a queue, else a poll
        (s.phase is Wait && e is Tick && e->Tick_now >= s.phase->Wait_not_before) ==> if s.queue is None { r.1 is Register } else { r.1 is Poll },
        // the resync is owed until it is told
        (s.resync && !r.0.resync) ==> r.1 is Init && r.1->Init_resync,
        // a request is in flight until its answer comes
        (in_flight(s.phase) && !in_flight(r.0.phase)) ==> e is Registered || e is Polled,
        // events received are never asked for again: the id moves up to the largest one
        (s.phase is Polling && s.queue is Some && e matches Event::Polled(PollOutcome::Ok { max_id: Some(m) })) ==> r.0.queue is Some && r.0.queue->Some_0 >= e->Polled_0->Ok_max_id->Some_0,
        // while waiting only a tick sends, and an early tick changes nothing
        (s.phase is Wait && !(e is Tick)) ==> r.1 is None,
        (s.phase is Wait && e is Tick && e->Tick_now < s.phase->Wait_not_before) ==> r.0 == s,
        // a kick ends the wait at once, and cuts a poll
        (s.phase is Wait && e is Kick) ==> r.0 == (Conn { phase: Phase::Wait { not_before: 0 }, ..s }),
        (s.phase is Polling && e is Kick) ==> r.1 is Abort,
{
    match (s.phase, e) {
        (Phase::Wait { not_before }, Event::Tick { now: t }) =>
            if t < not_before { (s, Action::None) }
            else { match s.queue {
                None => (Conn { phase: Phase::Registering, ..s }, Action::Register),
                Some(id) => (Conn { phase: Phase::Polling { started: t }, ..s }, Action::Poll { last_event_id: id, dont_block: s.quick }),
            } },
        (Phase::Wait { .. }, Event::Kick) => (Conn { phase: Phase::Wait { not_before: 0 }, ..s }, Action::None),
        (Phase::Polling { .. }, Event::Kick) => (s, Action::Abort),
        (Phase::Polling { started }, Event::Tick { now: t }) =>
            if t >= started && t - started > STALL_MS { (s, Action::Abort) } else { (s, Action::None) },
        (Phase::Registering, Event::Registered(r)) if s.queue.is_none() => match r {
            Some(id) => (Conn { phase: Phase::Wait { not_before: 0 }, queue: Some(id), resync: false, quick: true, ..s }, Action::Init { resync: s.resync }),
            None => (s.failed(now), Action::None),
        },
        (Phase::Polling { .. }, Event::Polled(o)) => match o {
            PollOutcome::Ok { max_id } => {
                let q = match (s.queue, max_id) { (Some(a), Some(b)) if b > a => Some(b), _ => s.queue };
                (Conn { phase: Phase::Wait { not_before: 0 }, queue: q, failures: 0, quick: false, ..s }, Action::None)
            }
            PollOutcome::Aborted => (Conn { phase: Phase::Wait { not_before: 0 }, quick: true, ..s }, Action::None),
            PollOutcome::BadQueue => (Conn { phase: Phase::Wait { not_before: 0 }, queue: None, resync: true, quick: true, ..s }, Action::None),
            PollOutcome::RateLimited { retry_at } => (Conn { phase: Phase::Wait { not_before: retry_at }, quick: true, ..s }, Action::None),
            PollOutcome::Failed => (s.failed(now), Action::None),
        },
        _ => (s, Action::None),
    }
}

} // verus!
