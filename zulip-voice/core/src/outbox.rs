//! One outgoing message, from the tap on Send to delivered, failed (audible) or cancelled.
//!
//! Guarantees (Verus-checked on `step`):
//! - at most one request (post or check) is in flight per message
//! - after a post whose outcome is unknown (timeout, cut connection), the next request is a check, never a second post
//! - delivered and cancelled are final; failed changes only on the user's retry or cancel, or when the message shows up after all
//! - offline, nothing is sent; the message waits (it is never dropped)
use vstd::prelude::*;

verus! {

pub const MAX_ATTEMPTS: u64 = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Waiting to be posted, not before `not_before`; `unsure`: an earlier post may have arrived, so check first.
    Queued { attempt: u64, not_before: u64, unsure: bool },
    Posting { attempt: u64 },
    Checking { attempt: u64 },
    Delivered { server_id: u64 },
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PostOutcome { Ok { server_id: u64 }, Refused, Unknown }

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome { Found { server_id: u64 }, Absent, Unknown }

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Tick { now: u64, online: bool },
    Posted(PostOutcome),
    Checked(CheckOutcome),
    /// The event queue showed our message (matched by local id).
    Echo { server_id: u64 },
    Retry,
    Cancel,
    /// The connection came back: a queued message goes out at once instead of after its backoff.
    Wake,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Request { None, Post, Check }

pub open spec fn in_flight(s: State) -> bool { s is Posting || s is Checking }
pub open spec fn is_final(s: State) -> bool { s is Delivered || s is Cancelled }

/// Backoff after `attempt` failures: 1.5 s doubling, at most 15 s.
pub fn backoff_ms(attempt: u64) -> (r: u64) ensures r <= 15000 {
    let mut ms: u64 = 1500;
    let mut i: u64 = 1;
    while i < attempt && ms < 15000 invariant ms < 30000 decreases attempt - i {
        ms = ms * 2; i = i + 1;
    }
    if ms > 15000 { 15000 } else { ms }
}

/// `now`: the current time (ms), used to schedule the retry after a failure.
pub fn step(s: State, e: Event, now: u64) -> (r: (State, Request))
    ensures
        // a request starts only from a state with none in flight, and puts the message in flight
        !(r.1 is None) ==> !in_flight(s) && in_flight(r.0),
        r.1 is Post ==> r.0 is Posting,
        r.1 is Check ==> r.0 is Checking,
        // an unsure message is checked before any post
        (s matches State::Queued { unsure: true, .. }) ==> !(r.1 is Post),
        // an unknown post outcome leads to a check, never straight to another post
        (s is Posting && e == Event::Posted(PostOutcome::Unknown)) ==> (r.0 matches State::Queued { unsure: true, .. }) || r.0 is Failed,
        // final states stay
        is_final(s) ==> r.0 == s && r.1 is None,
        // failed moves only on the user's retry or cancel, or when the message shows up after all
        (s is Failed && !(e is Retry) && !(e is Cancel) && !(e is Echo)) ==> r.0 == s && r.1 is None,
        // offline: nothing goes out
        (e matches Event::Tick { online: false, .. }) ==> r.1 is None,
        // ... and the message waits as it is
        (e matches Event::Tick { online: false, .. }) ==> r.0 == s,
        // only a tick sends
        !(e is Tick) ==> r.1 is None,
        // a request is in flight until its answer, the message itself, or the user's cancel comes
        (in_flight(s) && !in_flight(r.0)) ==> e is Posted || e is Checked || e is Echo || e is Cancel,
        // "unsure" stays until a check, also over a failure and the user's retry
        ((s matches State::Queued { unsure: true, .. }) && r.0 is Queued) ==> (r.0 matches State::Queued { unsure: true, .. }),
        (s is Failed && r.0 is Queued) ==> (r.0 matches State::Queued { unsure: true, .. }),
        // a message is given up only by the user's cancel, or after a request that failed
        (r.0 is Cancelled && !(s is Cancelled)) ==> e is Cancel,
        (r.0 is Failed && !(s is Failed)) ==> e is Posted || e is Checked,
{
    match (s, e) {
        (State::Delivered { .. }, _) | (State::Cancelled, _) => (s, Request::None),
        (_, Event::Echo { server_id }) => (State::Delivered { server_id }, Request::None),
        (_, Event::Cancel) => (State::Cancelled, Request::None),
        (State::Queued { attempt, unsure, .. }, Event::Wake) => (State::Queued { attempt, not_before: 0, unsure }, Request::None),
        (State::Failed, Event::Retry) => (State::Queued { attempt: 0, not_before: 0, unsure: true }, Request::None),
        (State::Queued { attempt, not_before, unsure }, Event::Tick { now: t, online }) =>
            if !online || t < not_before { (s, Request::None) }
            else if unsure { (State::Checking { attempt }, Request::Check) }
            else { (State::Posting { attempt }, Request::Post) },
        (State::Posting { attempt }, Event::Posted(o)) => match o {
            PostOutcome::Ok { server_id } => (State::Delivered { server_id }, Request::None),
            PostOutcome::Refused | PostOutcome::Unknown =>
                if attempt >= MAX_ATTEMPTS - 1 { (State::Failed, Request::None) }
                else { (State::Queued { attempt: attempt + 1, not_before: now.saturating_add(backoff_ms(attempt + 1)), unsure: matches!(o, PostOutcome::Unknown) }, Request::None) },
        },
        (State::Checking { attempt }, Event::Checked(o)) => match o {
            CheckOutcome::Found { server_id } => (State::Delivered { server_id }, Request::None),
            CheckOutcome::Absent => (State::Queued { attempt, not_before: 0, unsure: false }, Request::None),
            CheckOutcome::Unknown =>
                if attempt >= MAX_ATTEMPTS - 1 { (State::Failed, Request::None) }
                else { (State::Queued { attempt: attempt + 1, not_before: now.saturating_add(backoff_ms(attempt + 1)), unsure: true }, Request::None) },
        },
        _ => (s, Request::None),
    }
}

} // verus!
