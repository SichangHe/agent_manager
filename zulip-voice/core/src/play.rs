//! Playback decisions of the clip queue (`../v2/player.mjs`): which item plays, when it starts, holds, retries or reloads.
//! The glue owns the audio elements, bundles and seek positions; it performs the returned `Out` and feeds back results.
//!
//! Guarantees (Verus-checked on `step`):
//! - 🧑 "playing your reply in the middle of my input": nothing starts while `may_play` is false (the app pauses what plays when a session opens)
//! - a result tagged with an older generation is ignored, so a skip or new queue is never overridden by a slow load
//! - every request bumps the generation: at most one load or start is awaited
//! - at a chunk boundary whose next chunk is not the audio that follows, the audio is paused before the next item
//! - a load with no answer for `LOAD_STALL_MS` becomes an error, which retries at the first tick after its backoff: with ticks coming and `may_play`, no wait for one answer lasts for ever
//!   (that a load ever succeeds is not claimed)
//! - an error retries only after its backoff (at most 8 s), never during an input session
//! - an item ends at most once per pass: the index moves forward by exactly one when it does
use vstd::prelude::*;

verus! {

pub const STALL_MS: u64 = 7000;
pub const RETRY_CAP_MS: u64 = 8000;
/// A load nobody answers for this long counts as failed (🧑 2026-11-30 "it just got stuck. Saying that the clip ... has expired ... seemingly indefinitely"): the shell's URL re-mint or TTS batch can hang, and only `Loaded` ends `Await::Load`.
pub const LOAD_STALL_MS: u64 = 45000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status { Idle, Loading, Playing, Paused, Blocked, Error }

/// What the glue is waiting for under `gen`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Await { Nothing, Load, Start }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Player {
    pub status: Status,
    /// The current item; meaningful while `index < n`.
    pub index: u64,
    pub n: u64,
    pub gen: u64,
    pub awaiting: Await,
    /// The current item's audio is loaded in the active element (resume needs no reload).
    pub loaded: bool,
    /// Paused after most of the chunk was heard: resume moves on to the next item.
    pub paused_done: bool,
    pub attempt: u64,
    pub retry_at: u64,
    /// Last time the audio advanced (or a start was asked for).
    pub progress_ms: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// Replace the queue with `n` items and play `start`.
    Play { n: u64, start: u64 },
    /// `more` items were added at the end.
    Append { more: u64 },
    /// Future items were dropped: `n` items remain (never fewer than the current one).
    Truncate { n: u64 },
    /// `done`: most of the chunk was heard.
    Pause { done: bool },
    Resume,
    Retry,
    Stop,
    Loaded { gen: u64, ok: bool },
    /// `blocked`: the platform wants a tap first.
    Started { gen: u64, ok: bool, blocked: bool },
    /// The audio crossed the current chunk's end (also while its start is still settling); `contiguous`: the next item's audio follows right after in the same element.
    Boundary { contiguous: bool },
    /// The active element finished its audio.
    Ended,
    /// The active element failed while playing: reload now instead of waiting for the stall check.
    Broken,
    /// `progressed`: the audio clock moved since the last tick.
    Tick { progressed: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Req { None, Load, Start }

/// Effects, in this order: pause the audio, report `ended`, report `started`, then the request (tagged with the new `gen`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Out {
    pub pause_audio: bool,
    /// A load failed, a start was rejected, or the audio stalled.
    pub interrupt: bool,
    pub ended: Option<u64>,
    pub started: Option<u64>,
    pub req: Req,
}

pub open spec fn none() -> Out { Out { pause_audio: false, interrupt: false, ended: None, started: None, req: Req::None } }

/// `Loading` always waits for an answer.
pub open spec fn wf(p: Player) -> bool { p.index <= p.n && (p.status is Loading ==> !(p.awaiting is Nothing) && p.index < p.n) }

pub open spec fn starting(p: Player) -> bool { p.awaiting is Start }

/// Backoff before retry number `attempt + 1`: 1 s doubling, at most 8 s.
pub fn backoff_ms(attempt: u64) -> (r: u64) ensures r <= RETRY_CAP_MS {
    let mut ms: u64 = 1000;
    let mut i: u64 = 0;
    while i < attempt && ms < RETRY_CAP_MS invariant ms < 2 * RETRY_CAP_MS decreases attempt - i {
        ms = ms * 2; i = i + 1;
    }
    if ms > RETRY_CAP_MS { RETRY_CAP_MS } else { ms }
}

impl Player {
    pub fn new() -> Player {
        Player { status: Status::Idle, index: 0, n: 0, gen: 0, awaiting: Await::Nothing, loaded: false, paused_done: false, attempt: 0, retry_at: 0, progress_ms: 0 }
    }
}

fn quiet() -> (r: Out) ensures r == none() { Out { pause_audio: false, interrupt: false, ended: None, started: None, req: Req::None } }

fn next_gen(g: u64) -> (r: u64) ensures r != g { if g < u64::MAX { g + 1 } else { 0 } }

/// Load item `index` (status `Loading` unless paused); `attempt` counts retries after errors.
fn load(p: Player, index: u64, attempt: u64, may_play: bool, now: u64) -> (r: (Player, Out))
    requires index <= p.n,
    ensures r.1.req is Load, r.0.awaiting is Load, r.0.gen != p.gen, !starting(r.0) || may_play, r.1.ended is None, r.1.started is None,
        r.0.index == index, r.0.n == p.n, !r.1.pause_audio, !r.1.interrupt, !(r.0.status is Playing), !(r.0.status is Error), r.0.status is Loading ==> index < p.n,
        (index < p.n && may_play && !(p.status is Paused)) ==> r.0.status is Loading, index < p.n ==> r.0.progress_ms == now,
{
    if index >= p.n {
        // nothing to play: still bump `gen` so older results go stale; the load request finds no item and reports failure
        return (Player { status: Status::Idle, index, gen: next_gen(p.gen), awaiting: Await::Load, loaded: false, attempt, ..p }, Out { req: Req::Load, ..quiet() });
    }
    let status = if matches!(p.status, Status::Paused) || !may_play { Status::Paused } else { Status::Loading };
    (Player { status, index, gen: next_gen(p.gen), awaiting: Await::Load, loaded: false, attempt, progress_ms: now, ..p }, Out { req: Req::Load, ..quiet() })
}

/// The current item was heard: report it and load the next one, or go idle.
fn advance(p: Player, pause_audio: bool, may_play: bool, now: u64) -> (r: (Player, Out))
    requires p.index < p.n,
    ensures r.1.ended == Some(p.index), r.0.index == p.index + 1, !starting(r.0) || may_play, r.1.started is None,
        r.1.req is None || r.1.req is Load, r.0.index <= r.0.n, r.1.pause_audio == pause_audio,
        r.1.req is Load ==> r.0.awaiting is Load && r.0.gen != p.gen, !(r.0.status is Playing), !(r.0.status is Error), r.0.status is Loading ==> r.1.req is Load && r.0.index < r.0.n,
{
    let i = p.index + 1;
    if i >= p.n {
        (Player { status: Status::Idle, index: i, gen: next_gen(p.gen), awaiting: Await::Nothing, loaded: false, paused_done: false, attempt: 0, ..p },
         Out { pause_audio, ended: Some(p.index), ..quiet() })
    } else {
        let q = Player { status: if may_play { Status::Loading } else { Status::Paused }, paused_done: false, ..p };
        let (r, o) = load(q, i, 0, may_play, now);
        (r, Out { pause_audio, ended: Some(p.index), ..o })
    }
}

/// Holds playback as paused: an input session opened while a start was settling.
fn hold(p: Player) -> (r: (Player, Out)) ensures !starting(r.0), r.0.status is Paused, r.1.pause_audio, r.1.req is None, r.1.ended is None, r.1.started is None, r.0.gen == p.gen, r.0.index == p.index, r.0.n == p.n {
    let awaiting = if matches!(p.awaiting, Await::Start) { Await::Nothing } else { p.awaiting };
    (Player { status: Status::Paused, awaiting, ..p }, Out { pause_audio: true, ..quiet() })
}

/// `may_play`: false while the human is in an input session. `now`: the current time (ms).
#[verifier::rlimit(200)]
pub fn step(p: Player, e: Event, may_play: bool, now: u64) -> (r: (Player, Out))
    requires wf(p),
    ensures
        wf(r.0),
        // nothing plays during an input session
        !may_play ==> !starting(r.0) && !(r.1.req is Start) && r.1.started is None && (r.0.status is Playing ==> p.status is Playing),
        // stale results change nothing (beyond the hold an input session forces)
        (e is Loaded && e->Loaded_gen != p.gen && (may_play || !starting(p))) ==> r.0 == p && r.1 == none(),
        (e is Started && e->Started_gen != p.gen && (may_play || !starting(p))) ==> r.0 == p && r.1 == none(),
        // every request starts a new generation and is the one awaited
        !(r.1.req is None) ==> r.0.gen != p.gen,
        r.1.req is Load ==> r.0.awaiting is Load,
        r.1.req is Start ==> r.0.awaiting is Start,
        // a boundary into audio that does not follow pauses first
        (p.status is Playing && p.index < p.n && e == Event::Boundary { contiguous: false } && may_play) ==> r.1.pause_audio,
        // an item ends at most once: the index moves forward by exactly one
        r.1.ended is Some ==> r.1.ended->Some_0 == p.index && r.0.index == p.index + 1,
        // errors wait out their backoff
        (p.status is Error && e is Tick && now < p.retry_at) ==> r.1.req is None && (may_play || !starting(p) ==> r.0 == p),
        // ... which is at most `RETRY_CAP_MS` long, then a load goes out, but never during an input session
        (r.0.status is Error && !(p.status is Error)) ==> r.0.retry_at <= now + RETRY_CAP_MS,
        (p.status is Error && e is Tick && now >= p.retry_at && may_play && p.index < p.n) ==> r.1.req is Load && r.0.status is Loading,
        (p.status is Error && e is Tick && !may_play) ==> r.1.req is None,
        // a load nobody answers becomes an error; a start nobody answers is loaded again (or held by an input session)
        (p.status is Loading && p.awaiting is Load && e is Tick && now > p.progress_ms + LOAD_STALL_MS) ==> r.0.status is Error,
        (p.status is Loading && p.awaiting is Start && e is Tick && now > p.progress_ms + STALL_MS) ==> r.0.status is Paused || r.1.req is Load,
        // until then a tick changes nothing, so that time does come
        (p.status is Loading && e is Tick && r.0.status is Loading && r.1.req is None) ==> r.0 == p,
{
    if !may_play && matches!(p.awaiting, Await::Start) && !(matches!(e, Event::Stop)) && !(e matches Event::Play { .. }) {
        return hold(p);
    }
    match e {
        Event::Play { n, start } => {
            let q = Player { n, paused_done: false, status: if matches!(p.status, Status::Paused) { Status::Idle } else { p.status }, ..p };
            if start >= n {
                (Player { status: Status::Idle, index: n, gen: next_gen(p.gen), awaiting: Await::Nothing, loaded: false, ..q }, Out { pause_audio: true, ..quiet() })
            } else {
                let (r, o) = load(q, start, 0, may_play, now);
                (r, Out { pause_audio: true, ..o })
            }
        }
        Event::Append { more } => {
            let n = if p.n <= u64::MAX - more { p.n + more } else { p.n };
            let q = Player { n, ..p };
            if matches!(p.status, Status::Idle) && p.index >= p.n && n > p.n { load(q, p.n, 0, may_play, now) } else { (q, quiet()) }
        }
        Event::Truncate { n } => {
            let n = if p.index < p.n && n <= p.index { p.index + 1 } else if n < p.index { p.index } else { n };
            (Player { n, ..p }, quiet())
        }
        Event::Pause { done } =>
            if matches!(p.status, Status::Playing) || matches!(p.status, Status::Loading) || matches!(p.status, Status::Blocked) || matches!(p.status, Status::Error) {
                let awaiting = if matches!(p.awaiting, Await::Start) { Await::Nothing } else { p.awaiting };
                (Player { status: Status::Paused, paused_done: done && matches!(p.status, Status::Playing), awaiting, ..p }, Out { pause_audio: true, ..quiet() })
            } else { (p, quiet()) },
        Event::Resume =>
            if !may_play { (p, quiet()) }
            else if matches!(p.status, Status::Paused) && p.index < p.n {
                if p.paused_done { advance(Player { paused_done: false, ..p }, false, may_play, now) }
                else if p.loaded { (Player { status: Status::Loading, gen: next_gen(p.gen), awaiting: Await::Start, progress_ms: now, ..p }, Out { req: Req::Start, ..quiet() }) }
                else if matches!(p.awaiting, Await::Load) { (Player { status: Status::Loading, ..p }, quiet()) }
                else { load(Player { status: Status::Loading, ..p }, p.index, 0, may_play, now) }
            }
            else if matches!(p.status, Status::Error) { load(p, p.index, 0, may_play, now) }
            else { (p, quiet()) },
        Event::Retry =>
            if may_play && (matches!(p.status, Status::Error) || matches!(p.status, Status::Blocked)) { load(Player { status: Status::Loading, ..p }, p.index, 0, may_play, now) } else { (p, quiet()) },
        Event::Stop => (Player { status: Status::Idle, index: 0, n: 0, gen: next_gen(p.gen), awaiting: Await::Nothing, loaded: false, paused_done: false, attempt: 0, ..p }, Out { pause_audio: true, ..quiet() }),
        Event::Loaded { gen, ok } =>
            if gen != p.gen || !(matches!(p.awaiting, Await::Load)) { (p, quiet()) }
            else if p.index >= p.n { (Player { awaiting: Await::Nothing, status: Status::Idle, ..p }, quiet()) }
            else if !ok {
                if !may_play || matches!(p.status, Status::Paused) { (Player { status: Status::Paused, awaiting: Await::Nothing, ..p }, quiet()) }
                else { (Player { status: Status::Error, awaiting: Await::Nothing, retry_at: now.saturating_add(backoff_ms(p.attempt)), ..p }, Out { interrupt: true, ..quiet() }) }
            }
            else if matches!(p.status, Status::Paused) || !may_play { (Player { status: Status::Paused, awaiting: Await::Nothing, loaded: true, ..p }, quiet()) }
            else { (Player { gen: next_gen(p.gen), awaiting: Await::Start, loaded: true, progress_ms: now, ..p }, Out { req: Req::Start, ..quiet() }) },
        Event::Started { gen, ok, blocked } =>
            if gen != p.gen || !(matches!(p.awaiting, Await::Start)) { (p, quiet()) }
            else if ok && p.index < p.n { (Player { status: Status::Playing, awaiting: Await::Nothing, attempt: 0, progress_ms: now, ..p }, Out { started: Some(p.index), ..quiet() }) }
            else if blocked { (Player { status: Status::Blocked, awaiting: Await::Nothing, ..p }, quiet()) }
            else { (Player { status: Status::Error, awaiting: Await::Nothing, loaded: false, retry_at: now.saturating_add(backoff_ms(p.attempt)), ..p }, Out { interrupt: true, ..quiet() }) },
        Event::Boundary { contiguous } =>
            if !((matches!(p.status, Status::Playing) || matches!(p.awaiting, Await::Start)) && p.index < p.n) { (p, quiet()) }
            else if contiguous && p.index + 1 < p.n && may_play {
                // the next chunk's audio follows in the same element: keep playing, no reload
                let i = p.index + 1;
                (Player { status: Status::Playing, index: i, gen: next_gen(p.gen), awaiting: Await::Nothing, loaded: true, attempt: 0, progress_ms: now, ..p },
                 Out { ended: Some(p.index), started: Some(i), ..quiet() })
            }
            else { advance(Player { loaded: false, ..p }, true, may_play, now) },
        Event::Ended =>
            if (matches!(p.status, Status::Playing) || matches!(p.awaiting, Await::Start)) && p.index < p.n { advance(Player { loaded: false, ..p }, false, may_play, now) } else { (p, quiet()) },
        Event::Broken =>
            if (matches!(p.status, Status::Playing) || matches!(p.awaiting, Await::Start)) && p.index < p.n {
                let (r, o) = load(Player { status: Status::Loading, ..p }, p.index, 0, may_play, now);
                (r, Out { interrupt: true, pause_audio: true, ..o })
            } else { (p, quiet()) },
        Event::Tick { progressed } =>
            if matches!(p.status, Status::Error) {
                if now < p.retry_at { (p, quiet()) }
                else if !may_play { (Player { status: Status::Paused, ..p }, quiet()) }
                else {
                    let a = if p.attempt < u64::MAX { p.attempt + 1 } else { p.attempt };
                    load(Player { status: Status::Loading, ..p }, p.index, a, may_play, now)
                }
            }
            else if matches!(p.status, Status::Playing) && progressed { (Player { progress_ms: now, ..p }, quiet()) }
            else if matches!(p.status, Status::Loading) && matches!(p.awaiting, Await::Load) && now >= p.progress_ms && now - p.progress_ms > LOAD_STALL_MS {
                (Player { status: Status::Error, awaiting: Await::Nothing, loaded: false, retry_at: now.saturating_add(backoff_ms(p.attempt)), ..p }, Out { interrupt: true, ..quiet() })
            }
            else if (matches!(p.status, Status::Playing) || matches!(p.awaiting, Await::Start)) && now >= p.progress_ms && now - p.progress_ms > STALL_MS {
                let (r, o) = load(Player { status: Status::Loading, ..p }, p.index, 0, may_play, now);
                (r, Out { interrupt: true, pause_audio: true, ..o })
            }
            else { (p, quiet()) },
    }
}

} // verus!
