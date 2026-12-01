//! C ABI shared by the web app (WASM: `../v2/zulip.mjs`, `../v2/app.mjs`, `../v2/player.mjs`) and nvim_zulip (native library, LuaJIT FFI).
//! Each state machine lives behind a handle (`*_new`); one caller thread. Numbers cross as `f64` (JS numbers); ids and ms fit in 2^53.
//! `NaN` means "none". A step's extra results are read with the getters right after it.
//! Bump `ABI` on any change to these signatures: nvim_zulip downloads the release built for its `ABI`.
use crate::conn::{self, Action, Conn, Event, Phase, PollOutcome, Status};
use crate::outbox::{self, CheckOutcome, PostOutcome as Posted, Request, State};
use crate::play::{self as pl, Player, Req as PlReq, Status as PlStatus};
use crate::ratecap::{RateCap, Refusal};
use crate::audio::{self, Act, Actor};
use std::cell::{Cell, RefCell};

pub const ABI: u32 = 1;

thread_local! {
    static CONNS: RefCell<Vec<Conn>> = const { RefCell::new(Vec::new()) };
    static RATES: RefCell<Vec<RateCap>> = const { RefCell::new(Vec::new()) };
    static PLAYERS: RefCell<Vec<Player>> = const { RefCell::new(Vec::new()) };
    static ACTORS: RefCell<Vec<Actor>> = const { RefCell::new(Vec::new()) };
    static ACTS: RefCell<Vec<Act>> = const { RefCell::new(Vec::new()) };
    static OUT: Cell<(f64, u32)> = const { Cell::new((f64::NAN, 0)) };
    static PL_OUT: Cell<pl::Out> = const { Cell::new(pl::Out { pause_audio: false, interrupt: false, ended: None, started: None, req: PlReq::None }) };
    static OB: Cell<[f64; 4]> = const { Cell::new([0.0; 4]) };
}

#[no_mangle]
pub extern "C" fn vc_abi() -> u32 { ABI }

fn opt(x: f64) -> Option<i64> { if x.is_nan() { None } else { Some(x as i64) } }

/// Pushes `v` and returns its handle.
fn add<T>(list: &RefCell<Vec<T>>, v: T) -> u32 {
    let mut l = list.borrow_mut();
    l.push(v);
    (l.len() - 1) as u32
}

// ---- connection (`conn.rs`) ----

#[no_mangle]
pub extern "C" fn conn_new() -> u32 { CONNS.with(|c| add(c, Conn::new())) }

/// Feeds one event to connection `h`; returns the action: 0 none, 1 register, 2 poll (`out_a` id, `out_b` dont_block), 3 abort, 4 init (`out_b` resync).
/// Event tags: 0 tick, 1 kick, 2 registered (`a`: last event id or NaN), 3 polled ok (`a`: max id or NaN), 4 aborted, 5 bad queue, 6 rate limited (`a`: retry at), 7 failed.
#[no_mangle]
pub extern "C" fn conn_step(h: u32, tag: u32, a: f64, now: f64) -> u32 {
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
    let Some(action) = CONNS.with_borrow_mut(|l| l.get_mut(h as usize).map(|c| { let (next, action) = conn::step(*c, e, now); *c = next; action })) else { return 0 };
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

fn conn(h: u32) -> Conn { CONNS.with_borrow(|l| l.get(h as usize).copied().unwrap_or_else(Conn::new)) }
/// 0 connecting, 1 live, 2 retrying, 3 offline.
#[no_mangle]
pub extern "C" fn conn_status(h: u32) -> u32 {
    match conn(h).status() { Status::Connecting => 0, Status::Live => 1, Status::Retrying => 2, Status::Offline => 3 }
}
#[no_mangle]
pub extern "C" fn conn_failures(h: u32) -> f64 { conn(h).failures as f64 }
#[no_mangle]
pub extern "C" fn conn_has_queue(h: u32) -> u32 { conn(h).queue.is_some() as u32 }
/// When the next tick is due (ms), or NaN while a request is in flight.
#[no_mangle]
pub extern "C" fn conn_wait_until(h: u32) -> f64 {
    match conn(h).phase { Phase::Wait { not_before } => not_before as f64, _ => f64::NAN }
}

// ---- call cap (`ratecap.rs`) ----

/// A call cap: at most `cap` call starts per `window_ms`, `low_cap` for optional calls.
#[no_mangle]
pub extern "C" fn rate_new(cap: u32, low_cap: u32, window_ms: f64) -> u32 {
    let cap = cap.clamp(1, 1000) as u64;
    RATES.with(|r| add(r, RateCap::new(cap, (low_cap as u64).min(cap), (window_ms as u64).max(1))))
}
/// Asks cap `h` to start one call at `now`; NaN: granted, else when to ask again (ms).
#[no_mangle]
pub extern "C" fn rate_take(h: u32, now: f64, low: u32) -> f64 {
    match RATES.with_borrow_mut(|l| l.get_mut(h as usize).map(|r| r.try_take(now as u64, low == 1))) {
        Some(Ok(())) => f64::NAN,
        Some(Err(Refusal::Full { retry_at } | Refusal::Paused { retry_at })) => retry_at as f64,
        None => now + 1000.0,
    }
}
/// Another user of the key caused a 429: cap `h` starts nothing before `until` (ms).
#[no_mangle]
pub extern "C" fn rate_pause(h: u32, until: f64) { RATES.with_borrow_mut(|l| if let Some(r) = l.get_mut(h as usize) { r.pause(until as u64) }) }

// ---- one outgoing message (`outbox.rs`): the caller keeps the state ----

/// One outgoing message's step. The state crosses as `(tag, attempt, not_before, x)`:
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

// ---- playback (`play.rs`) ----

#[no_mangle]
pub extern "C" fn play_new() -> u32 { PLAYERS.with(|p| add(p, Player::new())) }

/// One playback step of player `h`. Event tags: 0 play (`a` n, `b` start), 1 append (`a` more), 2 truncate (`a` n), 3 pause (`a` done),
/// 4 resume, 5 retry, 6 stop, 7 loaded (`a` gen, `b` ok), 8 started (`a` gen, `b`: 0 ok, 1 blocked, 2 failed), 9 boundary (`a` contiguous),
/// 10 ended, 11 tick (`a` progressed), 12 broken. Returns the request: 0 none, 1 load, 2 start; the rest is read with `pl_*`.
#[no_mangle]
pub extern "C" fn play_step(h: u32, tag: u32, a: f64, b: f64, may_play: u32, now: f64) -> u32 {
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
    let out = PLAYERS.with_borrow_mut(|l| {
        let p = l.get_mut(h as usize)?;
        if p.index > p.n { return None; }
        let (next, out) = pl::step(*p, e, may_play == 1, now as u64);
        *p = next;
        Some(out)
    });
    let Some(out) = out else { return 0 };
    PL_OUT.set(out);
    match out.req { PlReq::None => 0, PlReq::Load => 1, PlReq::Start => 2 }
}
#[no_mangle]
pub extern "C" fn pl_pause_audio() -> u32 { PL_OUT.get().pause_audio as u32 }
#[no_mangle]
pub extern "C" fn pl_interrupt() -> u32 { PL_OUT.get().interrupt as u32 }
/// The item that ended in the last step, or NaN.
#[no_mangle]
pub extern "C" fn pl_ended() -> f64 { PL_OUT.get().ended.map_or(f64::NAN, |i| i as f64) }
/// The item that started in the last step, or NaN.
#[no_mangle]
pub extern "C" fn pl_started() -> f64 { PL_OUT.get().started.map_or(f64::NAN, |i| i as f64) }

fn player(h: u32) -> Player { PLAYERS.with_borrow(|l| l.get(h as usize).copied().unwrap_or_else(Player::new)) }
/// 0 idle, 1 loading, 2 playing, 3 paused, 4 blocked, 5 error.
#[no_mangle]
pub extern "C" fn pl_status(h: u32) -> u32 {
    match player(h).status { PlStatus::Idle => 0, PlStatus::Loading => 1, PlStatus::Playing => 2, PlStatus::Paused => 3, PlStatus::Blocked => 4, PlStatus::Error => 5 }
}
#[no_mangle]
pub extern "C" fn pl_index(h: u32) -> f64 { player(h).index as f64 }
#[no_mangle]
pub extern "C" fn pl_gen(h: u32) -> f64 { player(h).gen as f64 }
#[no_mangle]
pub extern "C" fn pl_paused_done(h: u32) -> u32 { player(h).paused_done as u32 }

// ---- audio actor (`audio.rs`) ----

#[no_mangle]
pub extern "C" fn au_new() -> u32 { ACTORS.with(|a| add(a, Actor::new())) }

/// One step of audio actor `h`. Event tags: 0 enqueue (`id`, `holds`), 1 done (`id`), 2 cancel, 3 resume asked, 4 user paused.
/// `msg_playing`: the message audio plays or loads; `msg_may_resume`: it is paused and may play. Returns how many actions follow;
/// read action `i` with `au_kind(i)` (0 play, 1 stop, 2 drop, 3 pause message, 4 resume message) and `au_id(i)`.
#[no_mangle]
pub extern "C" fn au_step(h: u32, tag: u32, id: f64, holds: u32, msg_playing: u32, msg_may_resume: u32) -> u32 {
    let id = id as u64;
    let e = match tag {
        0 => audio::Ev::Enqueue { id, holds: holds == 1 },
        1 => audio::Ev::Done { id },
        2 => audio::Ev::Cancel,
        3 => audio::Ev::ResumeAsked,
        _ => audio::Ev::UserPaused,
    };
    let acts = ACTORS.with_borrow_mut(|l| l.get_mut(h as usize).map(|a| a.step(e, msg_playing == 1, msg_may_resume == 1))).unwrap_or_default();
    let n = acts.len() as u32;
    ACTS.replace(acts);
    n
}
#[no_mangle]
pub extern "C" fn au_kind(i: u32) -> u32 {
    ACTS.with_borrow(|a| match a.get(i as usize) { Some(Act::Play(_)) => 0, Some(Act::Stop(_)) => 1, Some(Act::Drop(_)) => 2, Some(Act::PauseMsg) => 3, Some(Act::ResumeMsg) => 4, None => 5 })
}
#[no_mangle]
pub extern "C" fn au_id(i: u32) -> f64 {
    ACTS.with_borrow(|a| match a.get(i as usize) { Some(Act::Play(x) | Act::Stop(x) | Act::Drop(x)) => *x as f64, _ => f64::NAN })
}
/// The job playing, or NaN.
#[no_mangle]
pub extern "C" fn au_current(h: u32) -> f64 { ACTORS.with_borrow(|l| l.get(h as usize).and_then(|a| a.current()).map_or(f64::NAN, |x| x as f64)) }
