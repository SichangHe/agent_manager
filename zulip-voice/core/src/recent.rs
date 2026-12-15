//! Recent voice: a rolling recording of the microphone, kept so a sent log comes with the last few minutes of audio.
//! 🧑 2026-12-15 "a rolling record, which drops older stuff. Do not take too much disk space ... a few MB is reasonable ... we should at least get five minutes."
//! The shells record independent segments (each playable alone) and report each finished one here; this says how many of the oldest to delete.
//! How far back it goes follows the data: segments are kept while they fit in `max_bytes`; past that the oldest go, except that
//! at least `min_ms` of audio stays as long as all of it fits in twice `max_bytes` (the hard cap).
use std::collections::VecDeque;

pub const MAX_BYTES: u64 = 4 << 20;
pub const MIN_MS: u64 = 5 * 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seg { pub start: u64, pub end: u64, pub bytes: u64 }

#[derive(Debug)]
pub struct Recent { pub max_bytes: u64, pub min_ms: u64, segs: VecDeque<Seg> }

impl Recent {
    pub fn new(max_bytes: u64, min_ms: u64) -> Self { Recent { max_bytes, min_ms, segs: VecDeque::new() } }
    pub fn bytes(&self) -> u64 { self.segs.iter().map(|s| s.bytes).sum() }
    /// Seconds of audio kept (sum of the segments; the gaps while the microphone was closed do not count).
    pub fn audio_ms(&self) -> u64 { self.segs.iter().map(|s| s.end.saturating_sub(s.start)).sum() }
    pub fn len(&self) -> usize { self.segs.len() }
    pub fn is_empty(&self) -> bool { self.segs.is_empty() }
    /// Start of the oldest kept segment: the log lines from here on describe the kept audio.
    pub fn oldest(&self) -> Option<u64> { self.segs.front().map(|s| s.start) }
    pub fn clear(&mut self) { self.segs.clear(); }
    /// The kept segment (index, oldest first) that holds time `t`, for a timeline of what was heard: a log line at `t` is heard at `t - start` into it.
    /// A time in a gap or before the oldest segment has none; a time past the newest segment's end belongs to the one still recording (index `len`).
    pub fn locate(&self, t: u64) -> Option<usize> {
        if let Some(i) = self.segs.iter().position(|s| s.start <= t && t < s.end) { return Some(i); }
        self.segs.back().filter(|s| t >= s.end).map(|_| self.segs.len())
    }

    /// A finished segment; returns how many of the oldest segments (in the order added) the shell deletes now.
    /// An empty segment (no bytes) is not kept and drops nothing.
    pub fn add(&mut self, start: u64, end: u64, bytes: u64) -> usize {
        if bytes == 0 { return 0; }
        self.segs.push_back(Seg { start, end: end.max(start), bytes });
        let mut dropped = 0;
        while self.segs.len() > 1 {
            let (total, first) = (self.bytes(), self.segs[0]);
            let rest_ms = self.audio_ms() - (first.end - first.start);
            let over_hard = total > 2 * self.max_bytes;
            if over_hard || (total > self.max_bytes && rest_ms >= self.min_ms) {
                self.segs.pop_front();
                dropped += 1;
            } else { break; }
        }
        dropped
    }
}

/// The network a log would go out on, as far as the shell can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Net { Unknown, Unmetered, Cellular, SaveData }

impl Net { pub fn from_u32(n: u32) -> Net { match n { 1 => Net::Unmetered, 2 => Net::Cellular, 3 => Net::SaveData, _ => Net::Unknown } } }

/// Whether a log being sent also uploads the recent voice, and if not, why (the shell logs the reason).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Upload { Yes, Off, Empty, Metered }

/// 🧑 "Maybe we don't do it if the user is on cellular network": a metered connection (cellular, or the browser's data saver) skips the audio; the log still goes.
pub fn upload(enabled: bool, segments: usize, net: Net) -> Upload {
    if !enabled { Upload::Off } else if segments == 0 { Upload::Empty } else if matches!(net, Net::Cellular | Net::SaveData) { Upload::Metered } else { Upload::Yes }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MB: u64 = 1 << 20;

    #[test]
    fn keeps_all_under_budget() {
        let mut r = Recent::new(4 * MB, MIN_MS);
        for i in 0..10 { assert_eq!(r.add(i * 20_000, (i + 1) * 20_000, 50_000), 0); }
        assert_eq!((r.len(), r.oldest()), (10, Some(0)));
    }

    #[test]
    fn drops_oldest_past_budget_keeping_five_minutes() {
        // 20 s segments of 100 KB: 4 MB holds about 41 segments (13.7 min); the 42nd pushes the first out
        let mut r = Recent::new(4 * MB, MIN_MS);
        let mut dropped = 0;
        for i in 0..100 { dropped += r.add(i * 20_000, (i + 1) * 20_000, 100_000); }
        assert!(r.bytes() <= 4 * MB);
        assert_eq!(dropped + r.len(), 100);
        assert_eq!(r.oldest(), Some((100 - r.len() as u64) * 20_000));
        assert!(r.audio_ms() >= MIN_MS);
    }

    #[test]
    fn five_minutes_beat_the_soft_budget_up_to_the_hard_cap() {
        // large segments: 20 s of 300 KB; 5 min = 15 segments = 4.5 MB > 4 MB, still kept
        let mut r = Recent::new(4 * MB, MIN_MS);
        for i in 0..40 { r.add(i * 20_000, (i + 1) * 20_000, 300_000); }
        assert!(r.audio_ms() >= MIN_MS && r.bytes() > 4 * MB && r.bytes() <= 8 * MB);
        // segments so big that 5 min would pass 8 MB: the hard cap wins
        let mut r = Recent::new(4 * MB, MIN_MS);
        for i in 0..40 { r.add(i * 20_000, (i + 1) * 20_000, 2 * MB); }
        assert!(r.bytes() <= 8 * MB && r.len() == 4);
    }

    #[test]
    fn one_huge_segment_stays_and_empty_ones_are_ignored() {
        let mut r = Recent::new(MB, MIN_MS);
        assert_eq!(r.add(0, 1000, 0), 0);
        assert!(r.is_empty());
        assert_eq!(r.add(0, 1000, 5 * MB), 0);
        assert_eq!(r.add(1000, 2000, 10), 1);
        assert_eq!(r.oldest(), Some(1000));
    }

    #[test]
    fn locate_maps_log_times_to_segments() {
        let mut r = Recent::new(MB, MIN_MS);
        r.add(1000, 2000, 1); r.add(5000, 6000, 1);
        assert_eq!([500, 1000, 1999, 3000, 5500, 6000, 9000].map(|t| r.locate(t)), [None, Some(0), Some(0), None, Some(1), Some(2), Some(2)]);
    }

    #[test]
    fn upload_rule() {
        assert_eq!(upload(true, 3, Net::Unknown), Upload::Yes);
        assert_eq!(upload(true, 3, Net::Unmetered), Upload::Yes);
        assert_eq!(upload(true, 3, Net::Cellular), Upload::Metered);
        assert_eq!(upload(true, 3, Net::SaveData), Upload::Metered);
        assert_eq!(upload(true, 0, Net::Unmetered), Upload::Empty);
        assert_eq!(upload(false, 3, Net::Unmetered), Upload::Off);
    }
}
