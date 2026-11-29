//! WASM exports for the web app's glue (`../v2/zulip.mjs`, `../v2/player.mjs`): one `Conn`, `RateCap` and `Player` per module instance.
//! Numbers cross as `f64` (JS numbers); event ids and ms fit in 2^53. `NaN` means "none".
use crate::conn::{self, Action, Conn, Event, Phase, PollOutcome, Status};
use crate::play::{self as pl, Player, Req as PlReq, Status as PlStatus};
use crate::outbox::{self, CheckOutcome, PostOutcome as Posted, Request, State};
use crate::ratecap::{RateCap, Refusal};
use std::cell::{Cell, RefCell};

thread_local! {
    static CONN: Cell<Conn> = Cell::new(Conn::new());
    static RATE: RefCell<RateCap> = RefCell::new(RateCap::new(100, 50, 60_000));
    static OUT: Cell<(f64, u32)> = const { Cell::new((f64::NAN, 0)) };
    static PLAYER: Cell<Player> = Cell::new(Player::new());
    static PL_OUT: Cell<pl::Out> = const { Cell::new(pl::Out { pause_audio: false, interrupt: false, ended: None, started: None, req: PlReq::None }) };
    static OB: Cell<[f64; 4]> = const { Cell::new([0.0; 4]) };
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

/// One outgoing message's step (`outbox.rs`). The state crosses as `(tag, attempt, not_before, x)`:
/// tags 0 queued (`x`: unsure), 1 posting, 2 checking, 3 delivered (`x`: server id), 4 failed, 5 cancelled.
/// Event tags: 0 tick (`a`: online), 1 posted ok (`a`: id), 2 refused, 3 post unknown, 4 found (`a`: id), 5 absent, 6 check unknown, 7 echo (`a`: id), 8 retry, 9 cancel, 10 wake.
/// Returns the request: 0 none, 1 post, 2 check; the new state is read with `ob_out(0..4)`.
#[no_mangle]
pub extern "C" fn outbox_step(tag: u32, attempt: f64, not_before: f64, x: f64, ev: u32, a: f64, now: f64) -> u32 {
    let attempt = attempt as u64;
    let s = match tag {
        0 => State::Queued { attempt, not_before: not_before as u64, unsure: x == 1.0 },
        1 => State::Posting { attempt },
        2 => State::Checking { attempt },
        3 => State::Delivered { server_id: x as u64 },
        4 => State::Failed,
        _ => State::Cancelled,
    };
    let id = a as u64;
    let e = match ev {
        0 => outbox::Event::Tick { now: now as u64, online: a == 1.0 },
        1 => outbox::Event::Posted(Posted::Ok { server_id: id }),
        2 => outbox::Event::Posted(Posted::Refused),
        3 => outbox::Event::Posted(Posted::Unknown),
        4 => outbox::Event::Checked(CheckOutcome::Found { server_id: id }),
        5 => outbox::Event::Checked(CheckOutcome::Absent),
        6 => outbox::Event::Checked(CheckOutcome::Unknown),
        7 => outbox::Event::Echo { server_id: id },
        8 => outbox::Event::Retry,
        9 => outbox::Event::Cancel,
        _ => outbox::Event::Wake,
    };
    let (next, req) = outbox::step(s, e, now as u64);
    OB.set(match next {
        State::Queued { attempt, not_before, unsure } => [0.0, attempt as f64, not_before as f64, unsure as u32 as f64],
        State::Posting { attempt } => [1.0, attempt as f64, 0.0, 0.0],
        State::Checking { attempt } => [2.0, attempt as f64, 0.0, 0.0],
        State::Delivered { server_id } => [3.0, 0.0, 0.0, server_id as f64],
        State::Failed => [4.0, 0.0, 0.0, 0.0],
        State::Cancelled => [5.0, 0.0, 0.0, 0.0],
    });
    match req { Request::None => 0, Request::Post => 1, Request::Check => 2 }
}
#[no_mangle]
pub extern "C" fn ob_out(i: u32) -> f64 { OB.get()[(i as usize).min(3)] }

/// One playback step (`play.rs`). Event tags: 0 play (`a` n, `b` start), 1 append (`a` more), 2 truncate (`a` n), 3 pause (`a` done),
/// 4 resume, 5 retry, 6 stop, 7 loaded (`a` gen, `b` ok), 8 started (`a` gen, `b`: 0 ok, 1 blocked, 2 failed), 9 boundary (`a` contiguous),
/// 10 ended, 11 tick (`a` progressed), 12 broken. Returns the request: 0 none, 1 load, 2 start; the rest is read with `pl_*`.
#[no_mangle]
pub extern "C" fn play_step(tag: u32, a: f64, b: f64, may_play: u32, now: f64) -> u32 {
    let e = match tag {
        0 => pl::Event::Play { n: a as u64, start: b as u64 },
        1 => pl::Event::Append { more: a as u64 },
        2 => pl::Event::Truncate { n: a as u64 },
        3 => pl::Event::Pause { done: a == 1.0 },
        4 => pl::Event::Resume,
        5 => pl::Event::Retry,
        6 => pl::Event::Stop,
        7 => pl::Event::Loaded { gen: a as u64, ok: b == 1.0 },
        8 => pl::Event::Started { gen: a as u64, ok: b == 0.0, blocked: b == 1.0 },
        9 => pl::Event::Boundary { contiguous: a == 1.0 },
        10 => pl::Event::Ended,
        11 => pl::Event::Tick { progressed: a == 1.0 },
        _ => pl::Event::Broken,
    };
    let p = PLAYER.get();
    if p.index > p.n { return 0; }
    let (next, out) = pl::step(p, e, may_play == 1, now as u64);
    PLAYER.set(next);
    PL_OUT.set(out);
    match out.req { PlReq::None => 0, PlReq::Load => 1, PlReq::Start => 2 }
}
#[no_mangle]
pub extern "C" fn pl_pause_audio() -> u32 { PL_OUT.get().pause_audio as u32 }
#[no_mangle]
pub extern "C" fn pl_interrupt() -> u32 { PL_OUT.get().interrupt as u32 }
/// The item that ended this step, or NaN.
#[no_mangle]
pub extern "C" fn pl_ended() -> f64 { PL_OUT.get().ended.map_or(f64::NAN, |i| i as f64) }
/// The item that started this step, or NaN.
#[no_mangle]
pub extern "C" fn pl_started() -> f64 { PL_OUT.get().started.map_or(f64::NAN, |i| i as f64) }
/// 0 idle, 1 loading, 2 playing, 3 paused, 4 blocked, 5 error.
#[no_mangle]
pub extern "C" fn pl_status() -> u32 {
    match PLAYER.get().status { PlStatus::Idle => 0, PlStatus::Loading => 1, PlStatus::Playing => 2, PlStatus::Paused => 3, PlStatus::Blocked => 4, PlStatus::Error => 5 }
}
#[no_mangle]
pub extern "C" fn pl_index() -> f64 { PLAYER.get().index as f64 }
#[no_mangle]
pub extern "C" fn pl_gen() -> f64 { PLAYER.get().gen as f64 }
#[no_mangle]
pub extern "C" fn pl_paused_done() -> u32 { PLAYER.get().paused_done as u32 }
