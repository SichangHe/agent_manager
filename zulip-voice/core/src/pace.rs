//! Numbers of playback that both shells used to keep for themselves (web `player.mjs`, nvim `player.lua`), as Verus-checked pure functions:
//! how many chunks go into one speech request, when a paused chunk counts as heard, where a resume seeks.
//!
//! Guarantees (Verus):
//! - a batch has at least one chunk (when there is one) and at most `max_chunks`; beyond its first chunk it never exceeds `max_chars`
//! - a chunk paused after most of it was heard counts as heard only strictly before its end (past the end the audio clock plays on)
//! - a resume never seeks earlier than the position it was asked for, nor later than where it was paused
use vstd::prelude::*;

verus! {

/// `BATCH_CHUNKS`, `BATCH_CHARS` of the web (`budget tight` doubles the chars: 🧑 "you should dynamically adjust. And. Produce larger pieces as suitable").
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
pub const WARM_CHUNKS: u64 = 2;
pub const WARM_KEEP: u64 = 6;
pub const AHEAD: u64 = 2;
pub const WARM_AHEAD: u64 = 3;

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

/// A chunk spanning `start..end` ms was paused at `paused` ms: most of it was heard, so a resume moves on to the next chunk.
pub fn heard_done(paused: u64, start: u64, end: u64) -> (r: bool)
    requires start <= end, end <= 1_000_000_000_000,
    ensures r ==> start <= paused && paused + END_SLACK_MS < end,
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
