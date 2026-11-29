//! WASM exports for the web app's glue (`../v2/zulip.mjs`): one `Conn` and one `RateCap` per module instance.
//! Numbers cross as `f64` (JS numbers); event ids and ms fit in 2^53. `NaN` means "none".
use crate::conn::{self, Action, Conn, Event, Phase, PollOutcome, Status};
use crate::ratecap::{RateCap, Refusal};
use std::cell::{Cell, RefCell};

thread_local! {
    static CONN: Cell<Conn> = Cell::new(Conn::new());
    static RATE: RefCell<RateCap> = RefCell::new(RateCap::new(100, 50, 60_000));
    static OUT: Cell<(f64, u32)> = const { Cell::new((f64::NAN, 0)) };
}

fn opt(x: f64) -> Option<i64> { if x.is_nan() { None } else { Some(x as i64) } }

/// Feeds one event; returns the action tag: 0 none, 1 register, 2 poll (`out_a` id, `out_b` dont_block), 3 abort, 4 init (`out_b` resync).
/// Event tags: 0 tick, 1 kick, 2 registered (`a`: last event id or NaN), 3 polled ok (`a`: max id or NaN), 4 aborted, 5 bad queue, 6 rate limited (`a`: retry at), 7 failed.
#[no_mangle]
pub extern "C" fn conn_step(tag: u32, a: f64, now: f64) -> u32 {
    let now = now as u64;
    let e = match tag {
        0 => Event::Tick { now },
        1 => Event::Kick,
        2 => Event::Registered(opt(a)),
        3 => Event::Polled(PollOutcome::Ok { max_id: opt(a) }),
        4 => Event::Polled(PollOutcome::Aborted),
        5 => Event::Polled(PollOutcome::BadQueue),
        6 => Event::Polled(PollOutcome::RateLimited { retry_at: a as u64 }),
        _ => Event::Polled(PollOutcome::Failed),
    };
    let (next, action) = conn::step(CONN.get(), e, now);
    CONN.set(next);
    let (tag, out) = match action {
        Action::None => (0, (f64::NAN, 0)),
        Action::Register => (1, (f64::NAN, 0)),
        Action::Poll { last_event_id, dont_block } => (2, (last_event_id as f64, dont_block as u32)),
        Action::Abort => (3, (f64::NAN, 0)),
        Action::Init { resync } => (4, (f64::NAN, resync as u32)),
    };
    OUT.set(out);
    tag
}

#[no_mangle]
pub extern "C" fn out_a() -> f64 { OUT.get().0 }
#[no_mangle]
pub extern "C" fn out_b() -> u32 { OUT.get().1 }
/// 0 connecting, 1 live, 2 retrying, 3 offline.
#[no_mangle]
pub extern "C" fn conn_status() -> u32 {
    match CONN.get().status() { Status::Connecting => 0, Status::Live => 1, Status::Retrying => 2, Status::Offline => 3 }
}
#[no_mangle]
pub extern "C" fn conn_failures() -> f64 { CONN.get().failures as f64 }
#[no_mangle]
pub extern "C" fn conn_has_queue() -> u32 { CONN.get().queue.is_some() as u32 }
/// When the next tick is due (ms), or NaN while a request is in flight.
#[no_mangle]
pub extern "C" fn conn_wait_until() -> f64 {
    match CONN.get().phase { Phase::Wait { not_before } => not_before as f64, _ => f64::NAN }
}

/// Replaces the call cap: at most `cap` call starts per `window_ms`, `low_cap` for optional calls.
#[no_mangle]
pub extern "C" fn rate_init(cap: u32, low_cap: u32, window_ms: f64) {
    let cap = cap.clamp(1, 1000) as u64;
    RATE.set(RateCap::new(cap, (low_cap as u64).min(cap), (window_ms as u64).max(1)));
}
/// Asks to start one call at `now`; NaN: granted, else when to ask again (ms).
#[no_mangle]
pub extern "C" fn rate_take(now: f64, low: u32) -> f64 {
    match RATE.with_borrow_mut(|r| r.try_take(now as u64, low == 1)) {
        Ok(()) => f64::NAN,
        Err(Refusal::Full { retry_at } | Refusal::Paused { retry_at }) => retry_at as f64,
    }
}
/// Another user of the key caused a 429: nothing starts before `until` (ms).
#[no_mangle]
pub extern "C" fn rate_pause(until: f64) { RATE.with_borrow_mut(|r| r.pause(until as u64)) }
