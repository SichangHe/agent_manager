//! C ABI shared by the web app (WASM: `../v2/zulip.mjs`, `../v2/app.mjs`, `../v2/player.mjs`) and nvim_zulip (native library, LuaJIT FFI).
//! Each state machine lives behind a handle (`*_new`); one caller thread. Numbers cross as `f64` (JS numbers); ids and ms fit in 2^53.
//! `NaN` means "none". A step's extra results are read with the getters right after it.
//! Bump `ABI` on any change to these signatures, or when a plugin stops working with a library that lacks a function: nvim_zulip downloads the release built for its `ABI`.
//! ABI 7: `msg_chunks`, `msg_speech`, `msg_out` (`chunk.rs`) are required: message chunking and speech text are the core's; the web app and the plugin keep no copy.
//!   Added within ABI 7 (additive; a plugin's stale ABI-7 library is refreshed by `core.lua`): `pace_boundary`, `pace_keep`, `pace_must_seek`, `pace_warm_wait`, `rs_reload`.
//!   Also required with ABI 7: `pace_first`, `pace_source`, `pace_warm`, `pace_out`, `pace_ahead`, `pace_const(4)`, `pace_const(5)` (how a shell gets a chunk's audio: request split, bundle choice, load-ahead, load timeout).
//! ABI 6: `app_arrival` is required (what a new message in the thread shown does is the core's; DESIGN step 5). `dir_*` added (web only).
//! ABI 5: `app_after_switch` is required (one after-switch rule for both shells).
//! ABI 2: `nav_*` (`nav.rs`) is required; the plugin has no fallback for a library without it.
//! ABI 4 (migration step 3): the read state is one handle, `rs_*` (`read.rs`); `rd_*` and `fq_*` are gone: the plugin keeps no read-flag batching of its own.
//! ABI 3 (migration step 2): `vs_step` tags 27 loading, 28 connection, 29 queue end, timer 8 and the earcons `end`, `upload_failed`, `transcribe_failed`, `no_previous`, `no_other` are required: the plugin keeps no loading sound or cue choice of its own.
use crate::conn::{self, Action, Conn, Event, Phase, PollOutcome, Status};
use crate::play::{self as pl, Player, Req as PlReq, Status as PlStatus};
use crate::ratecap::{RateCap, Refusal};
use crate::stream::{Out as StOut, Tracker};
use crate::audio::{self, Act, Actor};
use crate::grammar::Topic;
use crate::hold::{self, Hold};
use crate::voice::{self, Core, Earcon, Kw, Prompt, Tap, Timer};
use std::cell::{Cell, RefCell};

pub const ABI: u32 = 7;

thread_local! {
    static CONNS: RefCell<Vec<Conn>> = const { RefCell::new(Vec::new()) };
    static RATES: RefCell<Vec<RateCap>> = const { RefCell::new(Vec::new()) };
    static PLAYERS: RefCell<Vec<Player>> = const { RefCell::new(Vec::new()) };
    static HOLDS: RefCell<Vec<Hold>> = const { RefCell::new(Vec::new()) };
    static ACTORS: RefCell<Vec<Actor>> = const { RefCell::new(Vec::new()) };
    static ACTS: RefCell<Vec<Act>> = const { RefCell::new(Vec::new()) };
    static OUT: Cell<(f64, u32)> = const { Cell::new((f64::NAN, 0)) };
    static PL_OUT: Cell<pl::Out> = const { Cell::new(pl::Out { pause_audio: false, interrupt: false, ended: None, started: None, req: PlReq::None }) };
    static VOICES: RefCell<Vec<Core>> = const { RefCell::new(Vec::new()) };
    static VS_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static STREAMS: RefCell<Vec<Tracker>> = const { RefCell::new(Vec::new()) };
    static ST_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[no_mangle]
pub extern "C" fn vc_abi() -> u32 { ABI }

/// 1 when this library takes the shell's own sounds as events (tags 20 to 22): a shell with an older library plays them itself.
#[no_mangle]
pub extern "C" fn vs_owns_sounds() -> u32 { 1 }

/// 1 when this library takes `MicLost` and `MicBack` (tags 24 and 25): a shell with an older library tells the human itself.
#[no_mangle]
pub extern "C" fn vs_mic_events() -> u32 { 1 }
/// 1: event 35 (how far the recognizer is) and tag 5 of `st_step` are known; an older core takes them for other events.
#[no_mangle]
pub extern "C" fn vs_transcribed() -> u32 { 1 }

/// 1 when this library decides what happens when the message being read is deleted (tag 26, tag 11 with ids, action `read_from`): a shell with an older library does not wait for a replacement.
#[no_mangle]
pub extern "C" fn vs_replaces() -> u32 { 1 }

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

// ---- voice control (`voice.rs`) ----
// Text crosses as pointer + length (UTF-8). A step returns the length of its output, read at `vs_out()`: actions separated by 0x1e, fields by 0x1f.

#[no_mangle]
pub extern "C" fn vs_new() -> u32 { VOICES.with(|v| add(v, Core::new())) }
/// Memory the caller fills before a step (WASM: the page writes the text here).
#[no_mangle]
pub extern "C" fn vs_alloc(n: u32) -> *mut u8 { let mut v = Vec::<u8>::with_capacity(n as usize); let p = v.as_mut_ptr(); std::mem::forget(v); p }
/// # Safety
/// `p` and `n` come from `vs_alloc`.
#[no_mangle]
pub unsafe extern "C" fn vs_free(p: *mut u8, n: u32) { drop(Vec::from_raw_parts(p, 0, n as usize)); }
#[no_mangle]
pub extern "C" fn vs_out() -> *const u8 { VS_OUT.with_borrow(|o| o.as_ptr()) }
/// The voice core's state as text (`vs_out`, length returned) for a live swap of the shell: configuration, thread list, session and question, what was heard and done, timers pending. Sounds queued or playing are not part of it.
#[no_mangle]
pub extern "C" fn vs_save(h: u32) -> u32 {
    let out = VOICES.with_borrow(|l| l.get(h as usize).map(|c| c.save())).unwrap_or_default();
    VS_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 })
}
/// Replaces voice core `h` by a state from `vs_save` (any build), at time `now`. 0: refused (another snapshot version or a damaged one; `h` is unchanged). Else 1 + the length of the actions in `vs_out` (the timers to start again, as `vs_step` writes actions).
/// # Safety
/// `p` points at `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn vs_load(h: u32, p: *const u8, len: u32, now: f64) -> u32 {
    let text = String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned();
    let Some((core, acts)) = Core::load(&text, now as u64) else { return 0 };
    if !VOICES.with_borrow_mut(|l| l.get_mut(h as usize).map(|c| *c = core).is_some()) { return 0; }
    let out = acts.iter().map(|x| act_fields(x).join("\u{1f}")).collect::<Vec<_>>().join("\u{1e}");
    VS_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 + 1 })
}
/// Bits: 1 session open, 2 command mode, 4 suspended, 8 question open, 16 held by the human, 32 a sound is queued or playing, 64 a replacement is awaited, 128 the open reply only waits for its transcript (reading goes on).
#[no_mangle]
pub extern "C" fn vs_state(h: u32) -> u32 {
    VOICES.with_borrow(|l| l.get(h as usize).map_or(0, |c| c.session_open() as u32 | (c.in_command() as u32) << 1 | (c.suspended() as u32) << 2 | (c.choice_open() as u32) << 3 | (c.held() as u32) << 4 | (c.sound_busy() as u32) << 5 | (c.replacing() as u32) << 6 | (c.reply_tail() as u32) << 7 | (c.reply_unfinished() as u32) << 8))
}

/// 1 when words are needed now (`Core::wants_text`), 0 when the keyword spotter alone has to listen.
#[no_mangle]
pub extern "C" fn vs_wants_text(h: u32, now: f64) -> u32 { VOICES.with_borrow(|l| l.get(h as usize).is_some_and(|c| c.wants_text(now as u64))) as u32 }

/// The thread list in the core's order (`rank_threads`), names separated by newlines, at `vs_out()`; returns the length.
#[no_mangle]
pub extern "C" fn vs_threads(h: u32) -> u32 {
    let out = VOICES.with_borrow(|l| l.get(h as usize).map(|c| c.thread_names().join("\n"))).unwrap_or_default();
    VS_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 })
}
/// Where opening thread `p..len` really goes (`redirect_of`): the name at `vs_out()` (empty: nowhere else); returns the length.
/// # Safety
/// `p` points at `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn vs_redirect(h: u32, p: *const u8, len: u32) -> u32 {
    let name = String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned();
    let out = VOICES.with_borrow(|l| l.get(h as usize).and_then(|c| c.redirect(&name))).unwrap_or_default();
    VS_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 })
}

fn prompt_fields(p: &Prompt) -> String {
    let join = |k: &str, xs: &[String]| std::iter::once(k.to_string()).chain(xs.iter().cloned()).collect::<Vec<_>>().join("\u{1d}");
    match p {
        Prompt::NoConn => "no_conn".into(), Prompt::Which => "which".into(), Prompt::Paused => "paused".into(), Prompt::Playing => "playing".into(), Prompt::SendingLog => "sending_log".into(), Prompt::LogFailed => "log_failed".into(), Prompt::MicLost(t) => join("mic_lost", &[t.clone()]),
        Prompt::NotCommand(t) => join("not_command", &[t.clone()]), Prompt::Unrecognized(t) => join("unrecognized", &[t.clone()]), Prompt::DidYouMean(t) => join("did_you_mean", &[t.clone()]), Prompt::TryHelp => "try_help".into(), Prompt::Help(t) => join("help", &[t.clone()]), Prompt::SwitchTo(n) => join("switch_to", &[spoken_name(n)]), Prompt::NoAgent(n) => join("no_agent", &[n.clone()]), Prompt::Ignored(t) => join("ignored", &[t.clone()]),
        // Released shells already render `help` as literal core-supplied text.
        Prompt::Notice(t) => join("help", std::slice::from_ref(t)),
        Prompt::Choices(ns) => join("choices", &ns.iter().map(|n| spoken_name(n)).collect::<Vec<_>>()),
        Prompt::Nav(n) => join("nav", &[n.dir.to_string(), n.count.to_string(), (n.whole as u8).to_string(), (n.unread as u8).to_string(), (n.restart as u8).to_string(), (n.end as u8).to_string()]),
        Prompt::Many(ps) => join("many", &[ps.iter().map(prompt_fields).collect::<Vec<_>>().join("\u{1c}")]),
    }
}
fn earcon_name(e: Earcon) -> &'static str {
    match e { Earcon::Ready => "ready", Earcon::Command => "command", Earcon::Done => "done", Earcon::Cancel => "cancel", Earcon::Empty => "empty", Earcon::Tick => "tick", Earcon::PulseInput => "pulse_input", Earcon::PulseCommand => "pulse_command",
        Earcon::Error => "error", Earcon::Nothing => "nothing", Earcon::Updated => "updated", Earcon::Interrupted => "interrupted", Earcon::Disconnected => "disconnected", Earcon::Limited => "limited", Earcon::Notice => "notice", Earcon::Reload => "reload",
        Earcon::End => "end", Earcon::UploadFailed => "upload_failed", Earcon::TranscribeFailed => "transcribe_failed", Earcon::NoPrevious => "no_previous", Earcon::NoOther => "no_other",
        Earcon::AutoplayHeld => "autoplay_held", Earcon::AutoplayOff => "autoplay_off", Earcon::AutoplayOn => "autoplay_on" }
}
fn earcon_of(name: &str) -> Earcon {
    use Earcon::*;
    [Ready, Command, Done, Cancel, Empty, Tick, PulseInput, PulseCommand, Error, Nothing, Updated, Interrupted, Disconnected, Limited, Notice, Reload, End, UploadFailed, TranscribeFailed, NoPrevious, NoOther, AutoplayHeld, AutoplayOff, AutoplayOn].into_iter().find(|e| earcon_name(*e) == name).unwrap_or(Tick)
}
fn act_fields(a: &voice::Act) -> Vec<String> {
    use voice::Act::*;
    let s = |x: &str| x.to_string();
    match a {
        Play => vec![s("play")], ReadFrom { id, chunk } => vec![s("read_from"), id.to_string(), chunk.to_string()], Pause => vec![s("pause")], StopSound => vec![s("stop_sound")], Flush => vec![s("flush")], Log(t) => vec![s("log"), t.clone()], CaptureFrom(ms) => vec![s("capture_from"), ms.to_string()], UploadLog => vec![s("upload_log")], Autoplay(on) => vec![s("autoplay"), s(if *on { "1" } else { "0" })], SwitchBack => vec![s("switch_back")], 
        Sound { id, sound: voice::Sound::Earcon(e) } => vec![s("sound"), id.to_string(), s("earcon"), s(earcon_name(*e))],
        Sound { id, sound: voice::Sound::Say(p) } => vec![s("sound"), id.to_string(), s("say"), prompt_fields(p)],
        Sound { id, sound: voice::Sound::Urgent(n, speak) } => vec![s("sound"), id.to_string(), s("urgent"), n.clone(), if *speak { s("1") } else { s("0") }],
        Sound { id, sound: voice::Sound::Waiting } => vec![s("sound"), id.to_string(), s("waiting")],
        Sound { id, sound: voice::Sound::Announce(n) } => vec![s("sound"), id.to_string(), s("announce"), spoken_name(n)],
        SendLate { to, text, utts } => [s("send_late"), to.clone(), text.clone()].into_iter().chain(utts.iter().map(u64::to_string)).collect(),
        Draft(t) => vec![s("draft"), t.clone()], Send(t, to) => vec![s("send"), t.clone(), to.clone()], SwitchThread(n) => vec![s("switch"), n.clone()], SwitchNext(n) => vec![s("switch_next"), n.clone()],
        Navigate(n) => vec![s("navigate"), n.dir.to_string(), n.count.to_string(), (n.whole as u8).to_string(), (n.unread as u8).to_string(), (n.restart as u8).to_string(), (n.end as u8).to_string()],
        Notify(p) => vec![s("notify"), prompt_fields(p)], Unheard(us) => std::iter::once(s("unheard")).chain(us.iter().map(|u| u.to_string())).collect(), Heard(t) => vec![s("heard"), t.clone()],
        Warm(ns) => std::iter::once(s("warm")).chain(ns.iter().cloned()).collect(),
        StartTimer(t, ms) => vec![s("start_timer"), (*t as u8).to_string(), ms.to_string()], CancelTimer(t) => vec![s("cancel_timer"), (*t as u8).to_string()],
    }
}
fn timer_of(i: u32) -> Timer { [Timer::Empty, Timer::End, Timer::Command, Timer::Choice, Timer::Verify, Timer::Pulse, Timer::PlayAck, Timer::Replace, Timer::Loading][(i as usize).min(8)] }

fn parse_cfg(text: &str) -> voice::Cfg {
    let mut c = voice::Cfg::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        match k {
            "start" => c.start = v.into(), "command" => c.command = v.into(), "end" => c.end = v.into(), "cancel" => c.cancel = v.into(),
            "zh" => c.zh = v.split(';').filter_map(|p| p.split_once(':')).map(|(a, b)| (a.to_string(), b.to_string())).collect(),
            "chinese_ui" => c.chinese_ui = v == "1", "autoplay" => c.autoplay = v == "1", "switch_confirm" => c.switch_confirm = v == "1",
            "long_silence_ms" => c.long_silence_ms = v.parse().unwrap_or(c.long_silence_ms),
            _ => {}
        }
    }
    c
}

/// One event for voice core `h`; returns the output length (`vs_out`). Tags: 0 config (text `key=value` lines: start, command, end, cancel, zh `token:word;...`, chinese_ui, autoplay, switch_confirm, long_silence_ms),
/// 1 topics (text lines `name<TAB>max_id`), 2 voice on (`a`), 3 dictating (`a`), 4 keyword (`a`: 0 attention, 1 potato, 2 tornado, 3 tomato; `b` the word's end time on the audio clock), 5 onset (`a` utt), 6 partial (`a` utt, text),
/// 20 cue (text: an earcon name, `error`, `nothing`, `updated`, `interrupted`, `disconnected`, `limited`, `notice`, `reload`, `tick`, ...: queued like any sound, dropped while the human is in a session), 21 waiting (`a` 1 or 0: the waiting sound plays while the line is otherwise empty; action `sound ... waiting`, ended by `stop_sound`), 22 announce (text: a thread name; "Now on X" said),
/// 7 final (`a` utt, text, `b` speech ms, `c` no-speech probability, `d` average logprob), 8 over with no transcript, nothing missed (`a` utt), 34 its transcription failed, its audio is kept by the shell (`a` utt; action `unheard utt...` just before the `send` it goes with), 9 chunk started, 10 chunk ended (`a` more), 11 message arrived (`a` 1 here, 2 here and written by the human (nothing to read), `b` id and `c` sender id of the message, 0 when unknown), 26 message deleted (`a` id, `b` sender id, `c` the chunk of it being read, negative when it was not being read; the shell has stopped its speech: the core waits 4 s for a replacement and answers `read_from` or `play`),
/// 12 thread changed (text name, `a` playable), 13 tap (`a`: 0 send by hand, 1 toggle pause, 2 the shell's player was paused by the human, 3 resumed), 14 timer fired (`a`), 15 sound done (`a` id), 16 urgent (text topic), 17 segment (`a` start on the audio clock, text), 18 threads (text lines `name<TAB>max_id<TAB>unread<TAB>priority or empty<TAB>closed 0/1<TAB>urgent 0/1`; the core orders them, read them back with `vs_threads`), 19 log upload done (`a`: 1 ok, 0 failed), 23 clip cut (`a` utt: the speech is over, its transcript is still to come). 20 cue (text: an earcon name such as `error`, `nothing`, `updated`, `interrupted`, `disconnected`, `limited`, `notice`, `reload`, `tick`: queued like any sound, dropped while the human is in a session), 21 waiting (`a`: 1 or 0; the waiting sound plays while the line is otherwise empty, as action `sound ... waiting`, ended by `stop_sound`), 22 announce (text: a thread name; "Now on X" is said). 27 loading (`a`: 1 or 0: the reading's audio is loading or retrying; the core starts the waiting sound after 150 ms, never offline), 28 connection (`a`: 0 live, 1 retrying, 2 offline; the core says "connection lost" once and "reconnected"), 29 the reading ran out (the end beep, earcon `end`), 31 parts heard again as one (`a`..=`b` utts, text), 32 the same by the old words (text `old\x1fnew`).
/// 35 transcribed (`a` on the audio clock: everything said before it is transcribed, its words reported before this event; a shell whose recognizer does not say so never sends it).
/// # Safety
/// `p` points at `len` readable bytes (or `len` is 0).
#[no_mangle]
pub unsafe extern "C" fn vs_step(h: u32, tag: u32, p: *const u8, len: u32, a: f64, b: f64, c: f64, d: f64, now: f64) -> u32 {
    let text = if len == 0 { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned() };
    let utt = a as u64;
    let ev = match tag {
        0 => voice::Ev::Config(parse_cfg(&text)),
        1 => voice::Ev::Topics(text.lines().filter_map(|l| l.split_once('\t')).map(|(n, i)| Topic { name: n.to_string(), max_id: i.parse().unwrap_or(0), ..Default::default() }).collect()),
        2 => voice::Ev::VoiceOn(a == 1.0), 3 => voice::Ev::Dictating(a == 1.0),
        4 => voice::Ev::Keyword { end_ms: b as u64, word: match a as u32 { 0 => Kw::Attention, 1 => Kw::Potato, 2 => Kw::Tornado, _ => Kw::Tomato } },
        5 => voice::Ev::Onset { utt }, 6 => voice::Ev::Partial { utt, text },
        7 => voice::Ev::Final { utt, text, speech_ms: b as u64, no_speech: c, logprob: d },
        8 => voice::Ev::Failed { utt }, 34 => voice::Ev::Unheard { utt }, 9 => voice::Ev::ChunkStarted, 10 => voice::Ev::ChunkEnded { more: a == 1.0 },
        11 => voice::Ev::MessageArrived { here: a >= 1.0, own: a == 2.0, id: b as u64, sender: c as u64 }, 26 => voice::Ev::MessageDeleted { id: a as u64, sender: b as u64, chunk: (c >= 0.0).then_some(c as u32) }, 12 => voice::Ev::ThreadChanged { name: text, playable: a == 1.0 },
        13 => voice::Ev::Tap(match a as u32 { 0 => Tap::SendDraft, 2 => Tap::Hold(true), 3 => Tap::Hold(false), _ => Tap::TogglePause }),
        18 => voice::Ev::Threads(text.lines().map(|l| l.split('\t').collect::<Vec<_>>()).filter(|f| f.len() >= 6).map(|f| Topic { name: f[0].to_string(), max_id: f[1].parse().unwrap_or(0), unread: f[2].parse().unwrap_or(0), prio: f[3].parse().ok(), closed: f[4] == "1", urgent: f[5] == "1" }).collect()),
        14 => voice::Ev::TimerFired(timer_of(a as u32)), 16 => voice::Ev::Urgent { topic: text }, 17 => voice::Ev::Segment { start_ms: a as u64, text }, 19 => voice::Ev::LogDone { ok: a == 1.0 }, 20 => voice::Ev::Cue(earcon_of(&text)), 21 | 27 => voice::Ev::Waiting(a == 1.0), 28 => voice::Ev::Conn(match a as u32 { 2 => voice::ConnState::Offline, 1 => voice::ConnState::Retrying, _ => voice::ConnState::Live }), 29 => voice::Ev::QueueEnd, 35 => voice::Ev::Transcribed { to_ms: a as u64 }, 22 => voice::Ev::Announce(text), 30 => voice::Ev::Here(text), 36 => voice::Ev::AnnounceReady(text), 31 => voice::Ev::Joined { first: utt, last: b as u64, text }, 32 => { let (old, new) = text.split_once('\x1f').unwrap_or_default(); voice::Ev::JoinedText { old: old.into(), new: new.into() } }, 33 => { let (old, new) = text.split_once('\x1f').unwrap_or_default(); voice::Ev::Revised { utt, old: old.into(), new: new.into() } }, 23 => voice::Ev::ClipEnd { utt }, 24 => voice::Ev::MicLost { reason: text }, 25 => voice::Ev::MicBack, _ => voice::Ev::SoundDone(utt),
    };
    let acts = VOICES.with_borrow_mut(|l| l.get_mut(h as usize).map(|c| c.step(ev, now as u64))).unwrap_or_default();
    let out = acts.iter().map(|x| act_fields(x).join("\u{1f}")).collect::<Vec<_>>().join("\u{1e}");
    VS_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 })
}

// ---- utterances of a streaming recognizer (`stream.rs`) ----

#[no_mangle]
pub extern "C" fn st_new(now: f64) -> u32 { STREAMS.with(|s| add(s, Tracker::new(now as u64))) }
#[no_mangle]
pub extern "C" fn st_out() -> *const u8 { ST_OUT.with_borrow(|o| o.as_ptr()) }
/// One event for tracker `h`; returns the output length (`st_out`): records separated by 0x1e, fields by 0x1f: `u`, id, quiet (0/1), text (an utterance), `r`, id, old text, new text (an utterance that ended is worded differently now: for `vs_step` tag 33), or `l`, text (a log line).
/// Tags: 0 partial (text: the whole take), 1 commit segment (`a` index, text), 2 tick, 3 done (`a`: the id of the utterance whose reply ended), 4 seed (`a` id, text: a take already running), 5 the recognizer is up to date (a core with `vs_transcribed`).
/// # Safety
/// `p` points at `len` readable bytes (or `len` is 0).
#[no_mangle]
pub unsafe extern "C" fn st_step(h: u32, tag: u32, p: *const u8, len: u32, a: f64, now: f64) -> u32 {
    let text = if len == 0 { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned() };
    let now = now as u64;
    let out = STREAMS.with_borrow_mut(|l| l.get_mut(h as usize).map(|t| match tag {
        0 => t.partial(&text, now),
        1 => t.commit(a as u64, &text),
        2 => t.tick(now),
        3 => t.done(a as u64, now),
        5 => t.caught_up(now),
        _ => { t.seed(&text, a as u64, now); vec![] }
    })).unwrap_or_default();
    let out = out.iter().map(|o| match o {
        StOut::Utterance { id, text, quiet } => format!("u\u{1f}{id}\u{1f}{}\u{1f}{text}", *quiet as u8),
        StOut::Revised { id, old, text } => format!("r\u{1f}{id}\u{1f}{old}\u{1f}{text}"),
        StOut::Log(t) => format!("l\u{1f}{t}"),
    }).collect::<Vec<_>>().join("\u{1e}");
    ST_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 })
}
/// Whether speech is in progress or still being transcribed (a reply must not close or send then).
#[no_mangle]
pub extern "C" fn st_busy(h: u32, now: f64) -> u32 { STREAMS.with_borrow(|l| l.get(h as usize).is_some_and(|t| t.busy(now as u64))) as u32 }
/// Milliseconds since the human last changed what was heard; 0 while an utterance is going on.
#[no_mangle]
pub extern "C" fn st_quiet_ms(h: u32, now: f64) -> f64 { STREAMS.with_borrow(|l| l.get(h as usize).map_or(0, |t| t.quiet_ms(now as u64))) as f64 }
/// The take so far, for tag 4 of a tracker of another core file (a reload); returns the length (`st_out`).
#[no_mangle]
pub extern "C" fn st_take(h: u32) -> u32 {
    let text = STREAMS.with_borrow(|l| l.get(h as usize).map_or(String::new(), |t| t.take().to_string()));
    ST_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(text.as_bytes()); o.len() as u32 })
}
/// The id of the utterance going on (or the next one).
#[no_mangle]
pub extern "C" fn st_id(h: u32) -> f64 { STREAMS.with_borrow(|l| l.get(h as usize).map_or(0, |t| t.id())) as f64 }

/// A thread is spoken by its topic only ("AMH > foo" is "foo"); the shells get the name to say, the switch keeps the full name.
fn spoken_name(n: &str) -> String { n.rsplit(" > ").next().unwrap_or(n).to_string() }

// ---- who holds the reading (`hold.rs`) ----

#[no_mangle]
pub extern "C" fn hold_new() -> u32 { HOLDS.with(|h| add(h, Hold::new())) }

/// One step of hold `h`. Event tags: 0 hold (`a` who bit), 1 release (`a` who), 2 toggle pause, 3 move, 4 debounce fired,
/// 5 continue (`a` playing), 6 read start, 7 run gone, 8 watch (`a` actor live, `b` voice live; `now`).
/// Returns the effects packed in bits: 0 kill audio processes, 1-2 position (1 save if playing, 2 clear), 3 pause and silence,
/// 4-5 resume (1 go on, 2 play from the position moved to), 6-7 timer (1 start the 250 ms debounce, 2 cancel it), 8 "nothing is playing", 9-10 holders released as stale.
#[no_mangle]
pub extern "C" fn hold_step(h: u32, tag: u32, a: f64, b: f64, now: f64) -> u32 {
    use hold::{Ev, Pos, Resume, Timer as T};
    let e = match tag {
        0 => Ev::Hold(a as u8), 1 => Ev::Release(a as u8), 2 => Ev::Toggle, 3 => Ev::Move, 4 => Ev::DebounceFired,
        5 => Ev::Continue { playing: a == 1.0 }, 6 => Ev::ReadStart, 7 => Ev::RunGone,
        _ => Ev::Watch { now: now as u64, actor_live: a == 1.0, voice_live: b == 1.0 },
    };
    let o = HOLDS.with_borrow_mut(|l| l.get_mut(h as usize).map(|x| x.step(e)));
    let Some(o) = o else { return 0 };
    (o.kill as u32)
        | (match o.pos { Pos::Keep => 0, Pos::Save => 1, Pos::Clear => 2 } << 1)
        | ((o.pause as u32) << 3)
        | (match o.resume { Resume::No => 0, Resume::Go => 1, Resume::Moved => 2 } << 4)
        | (match o.timer { T::No => 0, T::Start => 1, T::Cancel => 2 } << 6)
        | ((o.nothing as u32) << 8)
        | ((o.stale as u32) << 9)
}
/// Bit 0: something holds the reading; bit 1: the human paused it.
#[no_mangle]
pub extern "C" fn hold_state(h: u32) -> u32 {
    HOLDS.with_borrow(|l| l.get(h as usize).map_or(0, |x| x.held() as u32 | ((x.paused as u32) << 1)))
}

// ---- the outgoing queue (`send.rs`) ----

thread_local! {
    static SENDERS: RefCell<Vec<crate::send::Sender>> = const { RefCell::new(Vec::new()) };
    static SND_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}
#[no_mangle]
pub extern "C" fn snd_new() -> u32 { SENDERS.with(|s| add(s, crate::send::Sender::new())) }
#[no_mangle]
pub extern "C" fn snd_out() -> *const u8 { SND_OUT.with_borrow(|o| o.as_ptr()) }
/// How many messages the queue still holds (not delivered, not cancelled).
#[no_mangle]
pub extern "C" fn snd_waiting(h: u32) -> u32 { SENDERS.with_borrow(|l| l.get(h as usize).map_or(0, |s| s.waiting() as u32)) }
/// One event for queue `h` (tags and the wire format: `send.rs`); `now` is the wall clock in ms. Returns the output length (`snd_out`).
/// # Safety
/// `p` points at `len` readable bytes (or `len` is 0).
#[no_mangle]
pub unsafe extern "C" fn snd_step(h: u32, tag: u32, p: *const u8, len: u32, a: f64, b: f64, now: f64) -> u32 {
    let text = if len == 0 { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned() };
    let out = SENDERS.with_borrow_mut(|l| l.get_mut(h as usize).map(|s| s.step(tag, &text, a, b, now as u64))).unwrap_or_default();
    SND_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 })
}

// ---- read state (`read.rs`: the mark-read policy of `reads.rs` and the flag queue of `flags.rs` behind one handle) ----

thread_local! {
    static READ_STATES: RefCell<Vec<crate::read::ReadState>> = const { RefCell::new(Vec::new()) };
    static RS_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}
#[no_mangle]
pub extern "C" fn rs_new() -> u32 { READ_STATES.with(|r| add(r, crate::read::ReadState::new())) }
#[no_mangle]
pub extern "C" fn rs_out() -> *const u8 { RS_OUT.with_borrow(|o| o.as_ptr()) }
/// 1 when this client flagged `id` lately (Zulip's echo of it is not a read on another device).
#[no_mangle]
pub extern "C" fn rs_ours(h: u32, id: f64, now: f64) -> u32 { READ_STATES.with_borrow(|l| l.get(h as usize).is_some_and(|r| r.ours(id as u64, now as u64))) as u32 }
/// One event for the read state `h` (rules: `read.rs`, `reads.rs`, `flags.rs`). Tags:
/// 0 known (`id`, `thread`, `flag` read, `at` timestamp ms, text), 1 arrived (same, `at` now), 2 deleted (`id`, `at` now), 3 heard `id`, 4 cursor past `id`, 5 hand mark `id`, 6 sent,
/// 7 read remotely `id`, 8 unread again `id` (the server says so), 9 own message (`id`, `thread`, `flag` read, `at`), 10 catch-up of `thread` (`id`: the server's unread count),
/// 11 a chunk of `id` started playing, 12 tick (the timer fired), 13 flush now, 14 the request answered (`flag` 1 ok), 15 forget the ids in the text, 16 restore the ids in the text (an earlier run's `persist`),
/// 17 `id` vanished: gone from the server's history, deleted at a time not known (a missed event).
/// Returns the output length (`rs_out`): five lines, ids separated by spaces: read now (show them read), send now (one `POST /messages/flags`), the ms after which to send a tick (`-`: none),
/// every id not yet confirmed (persist it), the anchor of a server-side catch-up (`-`: none).
/// # Safety
/// `p` points at `len` readable bytes (or `len` is 0).
#[no_mangle]
pub unsafe extern "C" fn rs_step(h: u32, tag: u32, p: *const u8, len: u32, id: f64, thread: f64, flag: u32, at: f64, now: f64) -> u32 {
    use crate::read::Ev;
    use crate::reads::Ev as P;
    let text = if len == 0 { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned() };
    let (id, thread, read, at) = (id as u64, thread as u64, flag == 1, at as u64);
    let ids = || text.split_whitespace().filter_map(|x| x.parse().ok()).collect::<Vec<u64>>();
    let ev = match tag {
        0 => Ev::Policy(P::Known { id, thread, read, at, text: &text }),
        1 => Ev::Policy(P::Arrived { id, thread, read, at, text: &text }),
        2 => Ev::Policy(P::Deleted { id, at }),
        3 => Ev::Policy(P::Heard(id)), 4 => Ev::Policy(P::CursorPast(id)), 5 => Ev::Policy(P::Hand(id)), 6 => Ev::Policy(P::Sent), 7 => Ev::Policy(P::ReadRemotely(id)),
        8 => Ev::Policy(P::Unmarked(id)),
        9 => Ev::Policy(P::Own { id, thread, read, at }),
        10 => Ev::Policy(P::CatchUp { thread, server_unread: id }),
        11 => Ev::Started(id), 12 => Ev::Tick, 13 => Ev::Flush, 14 => Ev::Answered { ok: read }, 15 => Ev::Forget(ids()),
        17 => Ev::Policy(P::Vanished(id)),
        _ => Ev::Restore(ids()),
    };
    let join = |v: &[u64]| v.iter().map(u64::to_string).collect::<Vec<_>>().join(" ");
    let out = READ_STATES.with_borrow_mut(|l| l.get_mut(h as usize).map(|r| r.step(ev, now as u64))).unwrap_or_default();
    let text = format!("{}\n{}\n{}\n{}\n{}", join(&out.read), join(&out.send), out.wake_ms.map_or("-".into(), |m| m.to_string()), join(&out.persist), out.anchor.map_or("-".into(), |a| a.to_string()));
    RS_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(text.as_bytes()); o.len() as u32 })
}

/// What a reload of a thread's history means (`reads::reload`). `p`: line 1 the ids the client had (`-`: its first view), line 2 the fetched ids, line 3 the oldest id the fetch
/// covers (`-`: only newer messages were fetched); ids separated by spaces. Output at `rs_out`: line 1 the vanished ids (tell each as tag 17), line 2 the arrived ids (tag 1). Returns its length.
/// # Safety
/// `p` points at `len` readable bytes (or `len` is 0).
#[no_mangle]
pub unsafe extern "C" fn rs_reload(p: *const u8, len: u32) -> u32 {
    let text = if len == 0 { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned() };
    let mut lines = text.split('\n');
    let ids = |l: &str| l.split_whitespace().filter_map(|x| x.parse().ok()).collect::<Vec<u64>>();
    let (prev, got, from) = (lines.next().unwrap_or("-").trim(), lines.next().unwrap_or(""), lines.next().unwrap_or("-").trim());
    let prev = (prev != "-").then(|| ids(prev));
    let (vanished, arrived) = crate::reads::reload(prev.as_deref(), &ids(got), from.parse().ok());
    let join = |v: &[u64]| v.iter().map(u64::to_string).collect::<Vec<_>>().join(" ");
    let out = format!("{}\n{}", join(&vanished), join(&arrived));
    RS_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 })
}

// ---- the play/pause tap machine (`tap.rs`) ----

thread_local! {
    static TAPS: RefCell<Vec<crate::tap::Tap>> = const { RefCell::new(Vec::new()) };
}
#[no_mangle]
pub extern "C" fn tap_new() -> u32 { TAPS.with(|r| add(r, crate::tap::Tap::new())) }
/// 1 when the human holds the reading (nothing resumes or autoplays by itself).
#[no_mangle]
pub extern "C" fn tap_hold(h: u32) -> u32 { TAPS.with_borrow(|l| l.get(h as usize).is_some_and(|t| t.user_hold())) as u32 }
/// 1 while a play tap overrides background speech.
#[no_mangle]
pub extern "C" fn tap_force(h: u32) -> u32 { TAPS.with_borrow(|l| l.get(h as usize).is_some_and(|t| t.tap_force())) as u32 }
/// One event for tap machine `h` (rules: `tap.rs`). Tags: 0 play tap, 1 feed tap, 2 media pause, 3 media play, 4 spoken hold (`bits` 128: on), 5 a chunk started, 6 an input session opened,
/// 7 the connection is back, 8 restore (`bits` 128: held). `status`: 0 idle, 1 loading, 2 playing, 3 paused, 4 error, 5 blocked.
/// `bits`: 1 input session or dictation, 2 online, 4 the browser says online, 8 paused across a swap, 16 on a sentence, 32 that sentence is the one playing, 64 on an agent message, 128 on.
/// Returns what to do: 0 nothing, 1 refused (input session), 2 pause, 3 resume, 4 resume through the gates, 5 retry, 6 read the thread, 7 read the tapped message, 8 read from the tapped sentence,
/// 9 say "loading", 10 say "waiting for the connection", 11 say "still loading".
#[no_mangle]
pub extern "C" fn tap_step(h: u32, tag: u32, status: u32, bits: u32, now: f64) -> u32 {
    use crate::tap::{Act, Ev, Seen, Status};
    let st = match status { 1 => Status::Loading, 2 => Status::Playing, 3 => Status::Paused, 4 => Status::Error, 5 => Status::Blocked, _ => Status::Idle };
    let b = |x: u32| bits & x != 0;
    let seen = Seen { status: st, input_open: b(1), online: b(2), browser_online: b(4), paused_across_swap: b(8) };
    let ev = match tag {
        0 => Ev::Tap(seen), 1 => Ev::FeedTap { seen, on_sentence: b(16), sentence_is_now: b(32), on_message: b(64) }, 2 => Ev::MediaPause, 3 => Ev::MediaPlay(seen),
        4 => Ev::Hold(b(128)), 5 => Ev::Started, 6 => Ev::InputOpen, 7 => Ev::Reconnected(st), _ => Ev::Restore { hold: b(128) },
    };
    let act = TAPS.with_borrow_mut(|l| l.get_mut(h as usize).map(|t| t.step(ev, now as u64))).unwrap_or_default();
    match act { Act::Nothing => 0, Act::HeldByInput => 1, Act::Pause => 2, Act::Resume => 3, Act::ResumeGated => 4, Act::Retry => 5, Act::PlayThread => 6, Act::PlayTapped => 7, Act::Seek => 8, Act::SayLoading => 9, Act::SayWaitConn => 10, Act::SayStillLoading => 11 }
}

// ---- playback numbers (`pace.rs`) and which message plays next (`plan.rs`) ----

/// How many of the chunks go into one speech request: `p` holds their text lengths, separated by spaces; `mode`: 0 service, 1 service with a tight request budget, 2 local speech,
/// 3 (old, kept for older plugins) local speech for the chunk played at once; the cold-start split is now `pace_first`.
/// # Safety
/// `p` points at `len` readable bytes (or `len` is 0).
#[no_mangle]
pub unsafe extern "C" fn pace_batch(p: *const u8, len: u32, mode: u32) -> u32 {
    let text = if len == 0 { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned() };
    let lens: Vec<u32> = text.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    let (chunks, chars) = crate::pace::batch_params(mode);
    crate::pace::batch_len(&lens, chunks, chars) as u32
}
/// 1 when a chunk spanning `start..end` ms, paused at `paused` ms, was mostly heard (a resume moves on to the next chunk).
#[no_mangle]
pub extern "C" fn pace_heard_done(paused: f64, start: f64, end: f64) -> u32 {
    let (s, e) = (start.max(0.0) as u64, (end.max(0.0) as u64).min(1_000_000_000_000));
    crate::pace::heard_done(paused.max(0.0) as u64, s.min(e), e) as u32
}
/// Where a resume seeks (ms): asked for `seek`, paused at `paused`, the chunk ends at `end`.
#[no_mangle]
pub extern "C" fn pace_resume_seek(seek: f64, paused: f64, end: f64) -> f64 { crate::pace::resume_seek(seek.max(0.0) as u64, paused.max(0.0) as u64, end.max(0.0) as u64) as f64 }
/// A pacing constant: 0 `AHEAD`, 1 `WARM_CHUNKS`, 2 `WARM_KEEP`, 3 `WARM_AHEAD`, 4 `LOAD_TIMEOUT_MS`, 5 `MIN_AUDIO_LOAD_MS`.
#[no_mangle]
pub extern "C" fn pace_const(which: u32) -> f64 {
    use crate::pace::*;
    (match which { 0 => AHEAD, 1 => WARM_CHUNKS, 2 => WARM_KEEP, 3 => WARM_AHEAD, 4 => LOAD_TIMEOUT_MS, _ => MIN_AUDIO_LOAD_MS }) as f64
}
/// How many of a batch of `total` chunks go in the first request (`pace::first_request`); `cold`: 1 nothing plays and the human waits for the first,
/// 2 the batch begins at the second chunk of its message. An older core knows only the value 1 and answers `total` to the others.
#[no_mangle]
pub extern "C" fn pace_first(total: u32, cold: u32) -> u32 { crate::pace::first_request(total as usize, cold == 1, cold == 2) as u32 }
/// Where a chunk's audio comes from (`pace::source`). `bits`: 1 service fits, 2 service loaded, 4 local fits, 8 local loaded, 16 local engine, 32 a request in flight covers it.
/// Returns 0 service, 1 local, 2 join the request in flight, 3 request it.
#[no_mangle]
pub extern "C" fn pace_source(bits: u32) -> u32 {
    use crate::pace::{source, Seen, Source};
    let b = |i: u32| bits & (1 << i) != 0;
    match source(Seen { service_fits: b(0), service_loaded: b(1), local_fits: b(2), local_loaded: b(3), local_engine: b(4), in_flight: b(5) }) { Source::Service => 0, Source::Local => 1, Source::Join => 2, Source::Request => 3 }
}
/// A chunk boundary (`pace::boundary`): the clock at `pos` ms in a chunk ending at `end` ms; `next_start`: where the next chunk starts in the same audio (NaN: not in it).
/// Returns 0 not yet, 1 crossed and the audio plays on into the next chunk, 2 crossed and the next chunk is elsewhere.
#[no_mangle]
pub extern "C" fn pace_boundary(pos: f64, end: f64, next_start: f64) -> u32 {
    use crate::pace::{boundary, Boundary};
    let next = if next_start.is_nan() { None } else { Some(next_start.max(0.0) as u64) };
    match boundary(pos.max(0.0) as u64, end.max(0.0) as u64, next) { Boundary::NotYet => 0, Boundary::Contiguous => 1, Boundary::Gap => 2 }
}
/// 1 when a start of the chunk `seek..end` ms on audio playing at `cur` ms keeps its position (`pace::keep_position`).
#[no_mangle]
pub extern "C" fn pace_keep(cur: f64, seek: f64, end: f64) -> u32 { crate::pace::keep_position(cur.max(0.0) as u64, seek.max(0.0) as u64, end.max(0.0) as u64) as u32 }
/// 1 when audio at `cur` ms must be moved to `target` ms (`pace::must_seek`).
#[no_mangle]
pub extern "C" fn pace_must_seek(cur: f64, target: f64) -> u32 { crate::pace::must_seek(cur.max(0.0) as u64, target.max(0.0) as u64) as u32 }
/// Ms before chunks may be warmed ahead (0: now; `pace::warm_wait`). `bits`: 1 on-demand speech in flight, 2 a prompt being made, 4 a prompt playing, 8 offline.
#[no_mangle]
pub extern "C" fn pace_warm_wait(bits: u32) -> f64 {
    let b = |i: u32| bits & (1 << i) != 0;
    crate::pace::warm_wait(crate::pace::Busy { on_demand: b(0), making_prompt: b(1), prompt_playing: b(2), offline: b(3) }) as f64
}
thread_local! { static PACE_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) }; }
#[no_mangle]
pub extern "C" fn pace_out() -> *const u8 { PACE_OUT.with_borrow(|o| o.as_ptr()) }
/// What to ask for ahead (`pace::ahead_targets`): input and output as `pace_warm`.
/// # Safety
/// `p` points at `len` readable bytes (or `len` is 0).
#[no_mangle]
pub unsafe extern "C" fn pace_ahead(p: *const u8, len: u32) -> u32 { pace_positions(p, len, crate::pace::ahead_targets) }
unsafe fn pace_positions(p: *const u8, len: u32, f: fn(&[u64]) -> Vec<usize>) -> u32 {
    let text = if len == 0 { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned() };
    let keys: Vec<u64> = text.split_whitespace().map(|x| x.parse().unwrap_or(0)).collect();
    let out = f(&keys).iter().map(usize::to_string).collect::<Vec<_>>().join(" ");
    PACE_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 })
}
/// What to load ahead (`pace::warm_targets`): `p` holds a bundle key per chunk from the playing one on, separated by spaces (0: none). Output at `pace_out`: the positions, separated by spaces; returns its length.
/// # Safety
/// `p` points at `len` readable bytes (or `len` is 0).
#[no_mangle]
pub unsafe extern "C" fn pace_warm(p: *const u8, len: u32) -> u32 { pace_positions(p, len, crate::pace::warm_targets) }

thread_local! { static PLAN_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) }; }
#[no_mangle]
pub extern "C" fn plan_out() -> *const u8 { PLAN_OUT.with_borrow(|o| o.as_ptr()) }
/// Which message plays next (`plan.rs`). Input text (`p`, `len`): a header line, then one line per message of the thread `id mine read chunks` (`mine`, `read` 0 or 1). `-` means none.
/// - `Q id idx unread_only`: the queue that starts at chunk `idx` of message `id`; output one `id idx` line per message to play
/// - `A pos_id pos_idx pos_here pos_read wm_id wm_idx`: what autoplay does; output `Q id idx` lines, `H ids` (mark read by hand), `D ids` (mark heard), `C` (forget the saved position), `R` (it resumes there)
/// - `J whole dir unused from_id from_idx burst unused heard_id heard_idx anchor`: a skip; output `To id idx`, `End`, `NoEarlier` or `Nothing`
/// Returns the output length (`plan_out`).
/// # Safety
/// `p` points at `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn plan_step(p: *const u8, len: u32) -> u32 {
    use crate::plan::{self, At, Jump, Msg, Skip};
    let text = String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned();
    let mut lines = text.lines();
    let head: Vec<&str> = lines.next().unwrap_or("").split_whitespace().collect();
    let msgs: Vec<Msg> = lines.filter_map(|l| {
        let n: Vec<u64> = l.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        (n.len() == 4).then(|| Msg { id: n[0], mine: n[1] == 1, read: n[2] == 1, chunks: n[3] as u32 })
    }).collect();
    let num = |i: usize| head.get(i).and_then(|x| x.parse::<i64>().ok());
    let at = |i: usize| num(i).zip(num(i + 1)).map(|(a, b)| -> At { (a as u64, b) });
    let ids = |v: &[u64]| v.iter().map(u64::to_string).collect::<Vec<_>>().join(" ");
    let pairs = |q: &[(u64, u32)], tag: &str| q.iter().map(|(a, b)| format!("{tag}{a} {b}\n")).collect::<String>();
    let out = match head.first().copied() {
        Some("Q") => pairs(&plan::queue(&msgs, num(1).unwrap_or(0) as u64, num(2).unwrap_or(0) as u32, num(3) == Some(1)), ""),
        Some("A") => {
            let a = plan::autoplay(&msgs, at(1), num(3) == Some(1), num(4) == Some(1), at(5));
            format!("{}H {}\nD {}\n{}{}", pairs(&a.queue, "Q "), ids(&a.mark_hand), ids(&a.mark_heard), if a.clear_pos { "C\n" } else { "" }, if a.resumed { "R\n" } else { "" })
        }
        Some("J") => {
            let s = Skip { whole: num(1) == Some(1), dir: num(2).unwrap_or(1) as i32, from: at(4), burst: num(6) == Some(1), heard: at(8), anchor: num(10).map(|x| x as u64) };
            match plan::jump(&msgs, &s) { Jump::To(a, b) => format!("To {a} {b}"), Jump::End => "End".into(), Jump::NoEarlier => "NoEarlier".into(), Jump::Nothing => "Nothing".into() }
        }
        _ => String::new(),
    };
    PLAN_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 })
}

// ---- playback and dictation policy of the web app (`app.rs`) ----

fn app_ctx(bits: u32, mic_quiet_ms: f64, sound_left_ms: f64) -> crate::app::Ctx {
    let b = |i: u32| bits >> i & 1 == 1;
    crate::app::Ctx { user_hold: b(0), session_open: b(1), speaking: b(2), dictating: b(3), saying: b(4), tap_force: b(5), mid_message: b(6), replacing: b(7), autoplay: b(8), has_thread: b(9), idle: b(10), paused: b(11), paused_across_swap: b(12),
        mic_quiet_ms: mic_quiet_ms.max(0.0) as u64, sound_left_ms: sound_left_ms.max(0.0) as u64 }
}
/// A playback decision (`app.rs`). `bits`: 0 user hold, 1 session open, 2 speaking, 3 dictating, 4 saying, 5 tap force, 6 mid message, 7 replacing, 8 autoplay, 9 has thread, 10 idle, 11 paused, 12 paused across swap.
/// `kind` 0 `may_play`: 1 or 0. 1 `resume_gate`, 2 `autoplay_gate`: -1 not now, 0 go, otherwise look again after that many ms. 3 `hold_over`: 1 or 0.
#[no_mangle]
pub extern "C" fn app_gate(kind: u32, bits: u32, mic_quiet_ms: f64, sound_left_ms: f64) -> f64 {
    use crate::app::*;
    let c = app_ctx(bits, mic_quiet_ms, sound_left_ms);
    let gate = |g: Gate| match g { Gate::Go => 0.0, Gate::No => -1.0, Gate::Recheck(ms) => ms as f64 };
    match kind { 0 => may_play(&c) as u32 as f64, 1 => gate(resume_gate(&c)), 2 => gate(autoplay_gate(&c)), _ => hold_over(&c) as u32 as f64 }
}

/// After a switch (`app.rs` `after_switch`). `bits`: 0 autoplay, 1 blocked, 2 a cut-off reading to resume, 3 unread. Returns 0 quiet, 1 resume, 2 play unread, 3 say "nothing new"; with autoplay off (nothing may play): 4 cue `autoplay_held`, 5 cue `nothing`.
#[no_mangle]
pub extern "C" fn app_after_switch(bits: u32) -> u32 {
    use crate::app::*;
    match after_switch(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0) { After::Quiet => 0, After::Resume => 1, After::Unread => 2, After::NothingNew => 3, After::Held => 4, After::NothingHeld => 5 }
}

/// A new agent message in the thread shown (`app.rs` `arrival`). `bits`: 0 has something to hear, 1 the human speaks, 2 blocked (session, reply, dictation, command mode),
/// 3 autoplay, 4 a reading of this thread runs, 5 a reading of another thread the human started runs, 6 audio unlocked.
/// Returns 0 nothing, 1 read it (nothing to hear), 2 later (stays unread), 3 show "tap to listen", 4 append to the reading, 5 start a reading.
#[no_mangle]
pub extern "C" fn app_arrival(bits: u32) -> u32 {
    use crate::app::*;
    let b = |i: u32| bits >> i & 1 == 1;
    match arrival(&ArrivalCtx { has_items: b(0), speaking: b(1), blocked: b(2), autoplay: b(3), here_running: b(4), other_manual: b(5), unlocked: b(6) }) {
        Arrival::Nothing => 0, Arrival::Heard => 1, Arrival::Later => 2, Arrival::Banner => 3, Arrival::Append => 4, Arrival::Start => 5,
    }
}

// ---- `[switch: TASK]` directives (`directive.rs`, web only) ----

thread_local! {
    static DIRS: RefCell<Vec<crate::directive::Directives>> = const { RefCell::new(Vec::new()) };
    static DIR_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}
#[no_mangle]
pub extern "C" fn dir_new() -> u32 { DIRS.with(|r| add(r, crate::directive::Directives::default())) }
#[no_mangle]
pub extern "C" fn dir_out() -> *const u8 { DIR_OUT.with_borrow(|o| o.as_ptr()) }
/// The message a pending directive of `h` waits for, -1 none.
#[no_mangle]
pub extern "C" fn dir_waits(h: u32) -> f64 { DIRS.with_borrow(|l| l.get(h as usize).and_then(|d| d.waits())).map_or(-1.0, |id| id as f64) }
/// One event (`directive.rs`). Tags: 0 arrived (`id`, `p` the directive's thread or empty, `bits` 1 has something to hear, 2 read, 4 idle), 1 ended (`id`, `p`, `bits` 1 was unread),
/// 2 idle (`bits` 1 the awaited message is read), 3 switched, 4 restore (`p` ids separated by spaces). Answer at `dir_out`: line 1 `id<TAB>thread` to switch to (empty: none),
/// line 2 the acted ids to keep (`-`: unchanged). Returns its length.
/// # Safety
/// `p` points at `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn dir_step(h: u32, tag: u32, id: f64, p: *const u8, len: u32, bits: u32) -> u32 {
    use crate::directive::Ev;
    let text = if len == 0 { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned() };
    let (id, b) = (id as u64, |i: u32| bits >> i & 1 == 1);
    let ev = match tag {
        0 => Ev::Arrived { id, to: &text, items: b(0), read: b(1), idle: b(2) },
        1 => Ev::Ended { id, to: &text, was_unread: b(0) },
        2 => Ev::Idle { read: b(0) },
        3 => Ev::Switched,
        _ => Ev::Restore(text.split_whitespace().filter_map(|x| x.parse().ok()).collect()),
    };
    let out = DIRS.with_borrow_mut(|l| l.get_mut(h as usize).map(|d| d.step(ev))).unwrap_or_default();
    let text = format!("{}\n{}", out.switch.map_or(String::new(), |(t, id)| format!("{id}\t{t}")),
        out.persist.map_or("-".into(), |v| v.iter().map(u64::to_string).collect::<Vec<_>>().join(" ")));
    DIR_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(text.as_bytes()); o.len() as u32 })
}

/// A start-word clip (`app.rs` `start_clip`). `bits`: 0 no on-device keyword, 1 the waiting sound plays, 2 empty grace; `peak` the clip's normalized peak (0 when unknown). Returns 0 upload, 1 check on the server, 2 drop.
#[no_mangle]
pub extern "C" fn app_start_clip(bits: u32, speech_ms: f64, checks_last_min: u32, peak: f64) -> u32 {
    use crate::app::*;
    match start_clip(bits & 1 != 0, speech_ms.max(0.0) as u64, checks_last_min, bits & 2 != 0, bits & 4 != 0, peak) { StartClip::Upload => 0, StartClip::Check => 1, StartClip::Drop => 2 }
}

thread_local! { static APP_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) }; }
#[no_mangle]
pub extern "C" fn app_out() -> *const u8 { APP_OUT.with_borrow(|o| o.as_ptr()) }
fn clip_states(states: &str) -> Vec<crate::app::Clip> { use crate::app::Clip::*; states.chars().map(|c| match c { '0' => Pending, '1' => Done, _ => Failed }).collect() }
/// The draft of a dictation (`app.rs` `draft_text`): `p` is the text typed before, then each clip as a state digit (0 pending, 1 done, 2 failed) and its text, all separated by `\x1f`. Returns the length of the text in `app_out`.
/// # Safety
/// `p` points at `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn dict_draft(p: *const u8, len: u32) -> u32 {
    let text = String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned();
    let mut fields = text.split('\x1f');
    let base = fields.next().unwrap_or("");
    let parts: Vec<(crate::app::Clip, &str)> = fields.map(|f| (clip_states(&f[..1.min(f.len())])[0], f.get(1..).unwrap_or(""))).collect();
    let out = crate::app::draft_text(base, &parts);
    APP_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 })
}
fn then_code(t: crate::app::Then) -> u32 { match t { crate::app::Then::Nothing => 0, crate::app::Then::Resume => 1, crate::app::Then::Autoplay => 2 } }
/// Is the dictation finished (`app.rs` `finish`)? `states`: one digit per clip (0 pending, 1 done, 2 failed). `flags`: bit 0 stopping, 1 send after, 2 draft has text, 3 was playing.
/// Returns 0 to wait, else 1 + 2 if a retry is offered + 4 if the draft is sent + 8 times what follows (1 resume reading, 2 autoplay).
/// # Safety
/// `p` points at `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn dict_finish(p: *const u8, len: u32, flags: u32) -> u32 {
    use crate::app::Finish;
    let states = String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned();
    match crate::app::finish(flags & 1 == 1, &clip_states(&states), flags & 2 == 2, flags & 4 == 4, flags & 8 == 8) {
        Finish::Wait => 0,
        Finish::Done { offer_retry, send, then } => 1 + 2 * offer_retry as u32 + 4 * send as u32 + 8 * then_code(then),
    }
}
/// What follows a send made while dictating (`app.rs` `send_now`): 0 nothing, 1 resume reading, 2 autoplay.
#[no_mangle]
pub extern "C" fn dict_send_now(has_content: u32, was_playing: u32) -> u32 { then_code(crate::app::send_now(has_content == 1, was_playing == 1)) }
/// Wait before the next try of a clip's transcription after `failed` failures (1, 2, ...), in ms; -1 when it gives up.
#[no_mangle]
pub extern "C" fn dict_retry_ms(failed: u32) -> f64 { crate::app::clip_retry_ms(failed).map_or(-1.0, |m| m as f64) }

// ---- playback position and next target (`nav.rs`) ----

thread_local! {
    static NAVS: RefCell<Vec<crate::nav::Nav>> = const { RefCell::new(Vec::new()) };
    static NAV_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}
#[no_mangle]
pub extern "C" fn nav_new() -> u32 { NAVS.with(|n| add(n, crate::nav::Nav::new())) }
#[no_mangle]
pub extern "C" fn nav_out() -> *const u8 { NAV_OUT.with_borrow(|o| o.as_ptr()) }
/// One event or request for the position keeper `h` (rules: `nav.rs`). Text `p`: line 1 the head, line 2 the thread key, then (for `M`) one line per message
/// `id mine read chunks` or (for `R`) the saved lines of `W`. `-` means none.
/// Events: `M` the thread's messages, `S id idx` chunk started, `P ms` heard of it so far, `Z` paused, `X` moved (restarts the chunk), `E id idx` chunk heard to its end,
/// `Q` reading ran to its end, `H` reading stopped (can go on later), `D id` message deleted, `R` restore, `W` dump, `K id idx` the ms into that chunk its audio starts at (output `Seek ms`), `I` the chunk a reading was cut off in, its message unread (output `Cut id idx`, or nothing); `K` and `I` change nothing.
/// Requests: `F id idx` read from, `N whole dir count unused anchor defer` skip, `L` latest, `G` restart the message, `U` the skip debounce ran out, `A` autoplay, `C` continue.
/// Output (`nav_out`), lines: `Hand ids`, `Heard ids` (mark read), then `Play seek_ms` followed by one `id idx` line per chunk to start at, or `Target id idx ms` (show it, send `U` after `ms`),
/// or `End`, `NoEarlier`, `Nothing`; last, when the kept state changed (always for `W`), `Persist` followed by the lines to keep. Returns the output length.
/// # Safety
/// `p` points at `len` readable bytes (or `len` is 0).
#[no_mangle]
pub unsafe extern "C" fn nav_step(h: u32, p: *const u8, len: u32, now: f64) -> u32 {
    use crate::nav::{Ask, Ev, SKIP_DEBOUNCE_MS};
    use crate::plan::Msg;
    let text = if len == 0 { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned() };
    let mut lines = text.split('\n');
    let head: Vec<&str> = lines.next().unwrap_or("").split_whitespace().collect();
    let key = lines.next().unwrap_or("").to_string();
    let rest: Vec<&str> = lines.collect();
    let num = |i: usize| head.get(i).and_then(|x| x.parse::<u64>().ok());
    let int = |i: usize| head.get(i).and_then(|x| x.parse::<i64>().ok());
    let at = |i: usize| num(i).zip(num(i + 1)).map(|(a, b)| (a, b as u32));
    let now = now.max(0.0) as u64;
    enum Step { E(Ev), A(Ask), Restore, Dump, Seek((u64, u32)), Cut, None }
    let step = match head.first().copied() {
        Some("M") => Step::E(Ev::Msgs(rest.iter().filter_map(|l| {
            let n: Vec<u64> = l.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            (n.len() == 4).then(|| Msg { id: n[0], mine: n[1] == 1, read: n[2] == 1, chunks: n[3] as u32 })
        }).collect())),
        Some("S") => at(1).map_or(Step::None, |a| Step::E(Ev::Started(a))),
        Some("P") => Step::E(Ev::Progress(num(1).unwrap_or(0))),
        Some("Z") => Step::E(Ev::Paused),
        Some("X") => Step::E(Ev::Moved),
        Some("E") => at(1).map_or(Step::None, |a| Step::E(Ev::Ended(a))),
        Some("Q") => Step::E(Ev::QueueEnd),
        Some("H") => Step::E(Ev::Halted),
        Some("D") => num(1).map_or(Step::None, |i| Step::E(Ev::Deleted(i))),
        Some("R") => Step::Restore,
        Some("W") => Step::Dump,
        Some("K") => at(1).map_or(Step::None, Step::Seek),
        Some("I") => Step::Cut,
        Some("F") => at(1).map_or(Step::None, |a| Step::A(Ask::From(a))),
        Some("N") => Step::A(Ask::Nav { whole: int(1) == Some(1), dir: int(2).unwrap_or(1).clamp(-1, 1) as i32, count: num(3).unwrap_or(1).clamp(1, 50) as u32, anchor: num(5), defer: int(6) == Some(1) }),
        Some("L") => Step::A(Ask::Latest),
        Some("G") => Step::A(Ask::Restart),
        Some("U") => Step::A(Ask::Due),
        Some("A") => Step::A(Ask::Autoplay),
        Some("C") => Step::A(Ask::Continue),
        _ => Step::None,
    };
    let ids = |v: &[u64]| v.iter().map(u64::to_string).collect::<Vec<_>>().join(" ");
    let out = NAVS.with_borrow_mut(|l| {
        let Some(n) = l.get_mut(h as usize) else { return String::new() };
        let (o, dump) = match step {
            Step::E(e) => { let o = n.event_at(&key, e, now); let d = o.persist; (o, d) }
            Step::A(a) => { let o = n.ask(&key, a, now); let d = o.persist; (o, d) }
            Step::Restore => { n.restore(&rest.join("\n")); (Default::default(), false) }
            Step::Dump => (Default::default(), true),
            Step::Seek(a) => return format!("Seek {}\n", n.seek(&key, a)),
            Step::Cut => return n.cut(&key).map_or(String::new(), |(a, b)| format!("Cut {a} {b}\n")),
            Step::None => (Default::default(), false),
        };
        let mut s = String::new();
        if !o.mark_hand.is_empty() { s += &format!("Hand {}\n", ids(&o.mark_hand)); }
        if !o.mark_heard.is_empty() { s += &format!("Heard {}\n", ids(&o.mark_heard)); }
        if let Some((q, seek)) = &o.play {
            s += &format!("Play {seek}\n");
            for (a, b) in q { s += &format!("{a} {b}\n"); }
        }
        if let Some((a, b)) = o.target { s += &format!("Target {a} {b} {SKIP_DEBOUNCE_MS}\n"); }
        if o.end { s += "End\n"; }
        if o.no_earlier { s += "NoEarlier\n"; }
        if o.nothing { s += "Nothing\n"; }
        if dump { s += "Persist\n"; s += &n.dump(); }
        s
    });
    NAV_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(out.as_bytes()); o.len() as u32 })
}

// ---- recent voice (`recent.rs`) ----
// Optional for nvim_zulip (guarded with pcall), so the ABI number stays.

thread_local! { static RECENTS: RefCell<Vec<crate::recent::Recent>> = const { RefCell::new(Vec::new()) }; }

/// A rolling recording's bookkeeping: `max_bytes` and `min_ms` as in `recent.rs`; NaN takes the defaults (4 MiB, 5 min).
#[no_mangle]
pub extern "C" fn rc_new(max_bytes: f64, min_ms: f64) -> u32 {
    let d = |x: f64, def: u64| if x.is_nan() || x <= 0.0 { def } else { x as u64 };
    RECENTS.with(|r| add(r, crate::recent::Recent::new(d(max_bytes, crate::recent::MAX_BYTES), d(min_ms, crate::recent::MIN_MS))))
}
/// One finished segment (ms times, size in bytes); returns how many of the oldest segments to delete now.
#[no_mangle]
pub extern "C" fn rc_add(h: u32, start: f64, end: f64, bytes: f64) -> u32 {
    RECENTS.with_borrow_mut(|l| l.get_mut(h as usize).map_or(0, |r| r.add(start as u64, end as u64, bytes.max(0.0) as u64) as u32))
}
/// Start (ms) of the oldest kept segment, NaN when none.
#[no_mangle]
pub extern "C" fn rc_oldest(h: u32) -> f64 { RECENTS.with_borrow(|l| l.get(h as usize).and_then(|r| r.oldest()).map_or(f64::NAN, |x| x as f64)) }
/// Which kept segment (0 = oldest) holds time `t`: NaN for none, the count for the segment still being recorded. See `Recent::locate`.
#[no_mangle]
pub extern "C" fn rc_locate(h: u32, t: f64) -> f64 { RECENTS.with_borrow(|l| l.get(h as usize).and_then(|r| r.locate(t as u64)).map_or(f64::NAN, |i| i as f64)) }
#[no_mangle]
pub extern "C" fn rc_count(h: u32) -> u32 { RECENTS.with_borrow(|l| l.get(h as usize).map_or(0, |r| r.len() as u32)) }
#[no_mangle]
pub extern "C" fn rc_bytes(h: u32) -> f64 { RECENTS.with_borrow(|l| l.get(h as usize).map_or(0.0, |r| r.bytes() as f64)) }
#[no_mangle]
pub extern "C" fn rc_clear(h: u32) { RECENTS.with_borrow_mut(|l| if let Some(r) = l.get_mut(h as usize) { r.clear() }) }
/// Whether a log also uploads the recent voice: 0 yes, 1 the setting is off, 2 nothing recorded, 3 metered network.
/// `net`: 0 unknown, 1 unmetered (Wi-Fi, wired), 2 cellular, 3 data saver.
#[no_mangle]
pub extern "C" fn rc_upload(enabled: u32, segments: u32, net: u32) -> u32 {
    use crate::recent::{upload, Net, Upload};
    match upload(enabled != 0, segments as usize, Net::from_u32(net)) { Upload::Yes => 0, Upload::Off => 1, Upload::Empty => 2, Upload::Metered => 3 }
}

// ---- message chunking and speech text (`chunk.rs`) ----

thread_local! { static MSG_OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) }; }
#[no_mangle]
pub extern "C" fn msg_out() -> *const u8 { MSG_OUT.with_borrow(|o| o.as_ptr()) }
fn msg_put(s: String) -> u32 { MSG_OUT.with_borrow_mut(|o| { o.clear(); o.extend_from_slice(s.as_bytes()); o.len() as u32 }) }
/// The blocks, chunks and footers of a message (wire form: `chunk.rs`), read with `msg_out`. `flags`: 1 `p` is a whole message (its title line is not text), 2 split the first spoken chunk short (local speech), 4 only the footers.
/// # Safety
/// `p` points at `len` readable bytes (or `len` is 0).
#[no_mangle]
pub unsafe extern "C" fn msg_chunks(p: *const u8, len: u32, flags: u32) -> u32 {
    let text = if len == 0 { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned() };
    msg_put(crate::chunk::message_chunks(&text, flags).wire())
}
/// What a speech engine should say for Markdown `p` (read with `msg_out`).
/// # Safety
/// `p` points at `len` readable bytes (or `len` is 0).
#[no_mangle]
pub unsafe extern "C" fn msg_speech(p: *const u8, len: u32) -> u32 {
    let text = if len == 0 { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, len as usize)).into_owned() };
    msg_put(crate::chunk::speech_text(&text))
}
