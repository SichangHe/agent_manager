//! Numbers of playback that both shells used to keep for themselves (web `player.mjs`, nvim `player.lua`), as Verus-checked pure functions:
//! how many chunks go into one speech request, when a paused chunk counts as heard, where a resume seeks.
//!
//! Guarantees (Verus):
//! - a batch has at least one chunk (when there is one) and at most `max_chunks`; beyond its first chunk it never exceeds `max_chars`
//! - a chunk paused after most of it was heard counts as heard only strictly before its end (past the end the audio clock plays on)
//! - a resume never seeks earlier than the position it was asked for, nor later than where it was paused
use vstd::prelude::*;

verus! {

/// `BATCH_CHUNKS`, `BATCH_CHARS` of the web (`budget tight` doubles the chars, so that pieces grow to suit the budget).
pub const BATCH_CHUNKS: u64 = 12;
pub const BATCH_CHUNKS_TIGHT: u64 = 20;
pub const BATCH_CHARS: u64 = 900;
pub const BATCH_CHARS_TIGHT: u64 = 1800;
/// Local speech (an engine on the machine) makes a bundle only when all of it is done: a few chunks, and the chunk waited for alone.
pub const BATCH_CHUNKS_LOCAL: u64 = 3;
pub const BATCH_CHUNKS_NOW: u64 = 1;
/// Local speech has no request to budget.
pub const BATCH_CHARS_LOCAL: u64 = 1_000_000;
/// Per mille of a chunk that must be heard before a pause counts it heard (`HEARD_FRACTION` 0.8).
pub const HEARD_PERMILLE: u64 = 800;
pub const END_SLACK_MS: u64 = 25;
pub const RESUME_BACKUP_MS: u64 = 2000;
/// Chunks of a thread rendered ahead in one request, requests kept in memory, how many chunks the player prepares ahead, how many message ahead are warmed.
/// Three warmed chunks: the first is short (`chunk::FIRST_SHORT`).
pub const WARM_CHUNKS: u64 = 3;
pub const WARM_KEEP: u64 = 6;
pub const AHEAD: u64 = 2;
pub const WARM_AHEAD: u64 = 3;
/// A load (speech made, audio downloaded, playable) not done after this long fails and the core retries it; both shells time it from the load's start.
/// Web had 15 s for the audio element alone, nvim 30 s for the whole load; a relay render took about 25 s, so the whole load gets 30 s.
/// The core's `play::LOAD_STALL_MS` (45 s) stays the backstop for a shell that never answers.
pub const LOAD_TIMEOUT_MS: u64 = 30_000;
/// The audio download/element load after the speech is made gets at least this long, even when the render ate the budget: audio that only missed the
/// deadline is not thrown away and asked for again (a render over ~28 s would loop).
pub const MIN_AUDIO_LOAD_MS: u64 = 8_000;

pub open spec fn sum_to(s: Seq<u32>, n: int) -> int decreases n {
    if n <= 0 { 0 } else { sum_to(s, n - 1) + s[n - 1] as int }
}

/// The first `r` chunks of `lens` (their text lengths) go into one request.
pub fn batch_len(lens: &[u32], max_chunks: u64, max_chars: u64) -> (r: usize)
    requires max_chars <= 1_000_000,
    ensures
        r <= lens.len(),
        lens.len() > 0 && max_chunks > 0 ==> r >= 1,
        r as u64 <= max_chunks || max_chunks == 0 && r == 0,
        r >= 2 ==> sum_to(lens@, r as int) <= max_chars as int,
{
    let mut n: usize = 0;
    let mut chars: u64 = 0;
    assert(sum_to(lens@, 0) == 0);
    while n < lens.len() && (n as u64) < max_chunks && (n == 0 || chars + lens[n] as u64 <= max_chars)
        invariant max_chars <= 1_000_000, n <= lens.len(), n as u64 <= max_chunks, chars as int == sum_to(lens@, n as int), chars <= 4294967295, n == 0 ==> chars == 0, n >= 2 ==> chars <= max_chars,
        decreases lens.len() - n,
    {
        assert(sum_to(lens@, n as int + 1) == sum_to(lens@, n as int) + lens@[n as int] as int);
        let len = lens[n] as u64;
        chars = chars + len;
        n = n + 1;
    }
    n
}

/// Request shape by mode: 0 service, 1 service with a tight request budget, 2 local speech, 3 local speech for the chunk played at once.
pub fn batch_params(mode: u32) -> (r: (u64, u64))
    ensures r.1 <= 1_000_000,
{
    match mode {
        0 => (BATCH_CHUNKS, BATCH_CHARS),
        1 => (BATCH_CHUNKS_TIGHT, BATCH_CHARS_TIGHT),
        2 => (BATCH_CHUNKS_LOCAL, BATCH_CHARS_LOCAL),
        _ => (BATCH_CHUNKS_NOW, BATCH_CHARS_LOCAL),
    }
}

/// Of a batch of `total` chunks, how many go in the first request. `cold`: nothing plays and the human waits for the first chunk: it goes alone and
/// the rest right behind in a second request, so the first sound waits for one chunk's rendering, not the batch's (playback must not be slow to start).
/// `second`: the batch begins at the second chunk of a message: it goes alone too, because the first is short (`chunk::FIRST_SHORT`, about 5 s of sound) and is over
/// before a whole batch is made (3 chunks can take about 13 s, 6 about 17 s). The shell asks again for what is left until nothing is.
pub fn first_request(total: usize, cold: bool, second: bool) -> (r: usize)
    ensures r <= total, total > 0 ==> r >= 1, !cold && !second ==> r == total, (cold || second) && total > 0 ==> r == 1,
{
    if (cold || second) && total > 1 { 1 } else { total }
}

/// A chunk spanning `start..end` ms was paused at `paused` ms: most of it was heard, so a resume moves on to the next chunk.
pub fn heard_done(paused: u64, start: u64, end: u64) -> (r: bool)
    requires start <= end, end <= 1_000_000_000_000,
    ensures r ==> start <= paused && paused + END_SLACK_MS < end && (paused - start) * 1000 >= HEARD_PERMILLE * (end - start),
{
    paused >= start && paused < end && end - paused > END_SLACK_MS && (paused - start) * 1000 >= HEARD_PERMILLE * (end - start)
}

/// Where a resume of a chunk ending at `end` ms seeks, when asked for `seek` and paused at `paused`: a little before the pause.
pub fn resume_seek(seek: u64, paused: u64, end: u64) -> (r: u64)
    ensures r >= seek, r <= (if seek > paused { seek } else { paused }),
{
    if paused >= RESUME_BACKUP_MS && paused - RESUME_BACKUP_MS < end && paused - RESUME_BACKUP_MS > seek { paused - RESUME_BACKUP_MS } else { seek }
}

} // verus!

/// What the shell sees about the audio for one chunk. `service`: the relay's pre-rendered bundle; `local`: one this client asked for (on demand or warmed ahead).
/// `fits`: the bundle holds the chunk with the same text; `loaded`: its audio is already here (web: in an element; nvim: bytes downloaded or made).
/// `local_engine`: speech is made on this machine (nvim local TTS). `in_flight`: a request in flight covers the chunk.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Seen { pub service_fits: bool, pub service_loaded: bool, pub local_fits: bool, pub local_loaded: bool, pub local_engine: bool, pub in_flight: bool }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source { Service, Local, Join, Request }

/// Where a chunk's audio comes from, one rule for both shells:
/// - a loaded local bundle beats an unloaded service one (else, when the service's bundle arrives while the on-demand one plays, the next chunk belongs to a bundle no element holds)
/// - with a local engine the service's audio is used only when already here (downloading it is the latency local speech avoids)
/// - else the service's, else a local one that fits (even when the service's text no longer matches), else join a request in flight, else request it.
pub fn source(s: Seen) -> Source {
    if s.local_fits && s.local_loaded && !(s.service_fits && s.service_loaded) { return Source::Local; }
    if s.service_fits && (s.service_loaded || !s.local_engine) { return Source::Service; }
    if s.local_fits { return Source::Local; }
    if s.in_flight { Source::Join } else { Source::Request }
}

/// What to load ahead while the chunk at position 0 plays: `keys[i]` names the bundle holding chunk i (0: none yet). Returns the first position of each of the
/// next `WARM_AHEAD` distinct bundles other than the playing one, so a hand-over needs no download (web: into an idle element; nvim: its bytes).
pub fn warm_targets(keys: &[u64]) -> Vec<usize> {
    let mut seen: Vec<u64> = keys.first().copied().filter(|&k| k != 0).into_iter().collect();
    let mut out = Vec::new();
    for (i, &k) in keys.iter().enumerate().skip(1) {
        if out.len() as u64 >= WARM_AHEAD { break; }
        if k == 0 || seen.contains(&k) { continue; }
        seen.push(k);
        out.push(i);
    }
    out
}

/// How long the audio load may take, `remaining_ms` of the load budget left once the speech is made.
pub fn audio_load_budget(remaining_ms: u64) -> u64 { remaining_ms.max(MIN_AUDIO_LOAD_MS) }

/// What to ask for ahead while the chunk at position 0 plays (`keys` as in `warm_targets`): the first `AHEAD` chunks outside the playing bundle, so a long
/// bundle's successor is being made while it plays (nvim had "the first chunk after the playing bundle", the web the next two chunks).
pub fn ahead_targets(keys: &[u64]) -> Vec<usize> {
    let playing = keys.first().copied().unwrap_or(0);
    (1..keys.len()).filter(|&i| playing == 0 || keys[i] != playing).take(AHEAD as usize).collect()
}

/// A chunk boundary inside a bundle is reported `END_SLACK_MS` before the chunk's end offset (the shell's timer looks every ~40 ms and must not run into the next word);
/// the next chunk plays on from the same audio only when its start is within `CONTIGUOUS_MS` of that end (web and nvim had these numbers each).
pub const CONTIGUOUS_MS: u64 = 60;
/// An element already playing within this of where a start asks it to be is not moved (a seek is audible); also how far before the asked position it may already be.
pub const SEEK_SLACK_MS: u64 = 120;
/// Proactive speech (chunks warmed ahead) waits this long and looks again while something the human waits for is busy.
pub const WARM_YIELD_MS: u64 = 400;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Boundary { NotYet, Contiguous, Gap }

/// The audio clock is at `pos` ms in a chunk ending at `end` ms; `next_start`: where the next chunk starts in the same audio (`None`: it is not in this audio).
/// `Contiguous`: the boundary is crossed and the audio plays on into the next chunk; `Gap`: crossed, and the next chunk must be started anew (the core pauses:
/// the old audio never plays on under the next highlight).
pub fn boundary(pos: u64, end: u64, next_start: Option<u64>) -> Boundary {
    if pos + END_SLACK_MS < end { return Boundary::NotYet; }
    match next_start { Some(s) if s.abs_diff(end) <= CONTIGUOUS_MS => Boundary::Contiguous, _ => Boundary::Gap }
}

/// A start of the chunk `seek..end` ms on audio already playing at `cur` ms: true when it plays on from where it is (already inside the chunk: never jump back).
pub fn keep_position(cur: u64, seek: u64, end: u64) -> bool { cur + SEEK_SLACK_MS >= seek && cur + END_SLACK_MS < end }

/// Whether audio at `cur` ms must be moved to `target` ms (a small difference is not worth an audible seek).
pub fn must_seek(cur: u64, target: u64) -> bool { cur.abs_diff(target) > SEEK_SLACK_MS }

/// What the human may be waiting for while chunks are warmed ahead.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Busy { pub on_demand: bool, pub making_prompt: bool, pub prompt_playing: bool, pub offline: bool }

/// Ms before proactive speech may be requested (0: now): it yields to on-demand speech, a prompt being made or spoken, and never goes out offline.
pub fn warm_wait(b: Busy) -> u64 { if b.on_demand || b.making_prompt || b.prompt_playing || b.offline { WARM_YIELD_MS } else { 0 } }
