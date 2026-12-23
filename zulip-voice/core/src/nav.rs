//! Playback position and next target: the one owner (DESIGN.md "Redesign: one owner per state", migration step 1).
//! Before, three copies kept where listening stopped: nvim `player.last`, `run.resume_ms`, `position_after`, `conversation.resume_reading`;
//! web `voice2-pos`, `voice2-last`, the per-topic watermark `voice2-wm:*`, `pausedItem`, the skip `burst`. Each decided by itself where a skip or a resume goes.
//! The shells now report what the audio does (`Started`, `Progress`, `Paused`, `Ended`, `QueueEnd`, `Halted`, `Deleted`) and ask (`From`, `Nav`, `Latest`,
//! `Restart`, `Due`, `Autoplay`, `Continue`); the answer is what to play (`Play{queue, seek_ms}`), a target to show while taps go on (`Target`), or why nothing plays.
//! Order rules stay in `plan.rs`; this keeps the state they read.
//!
//! Guarantees (tests in `tests/nav.rs`):
//! - a seek is only ever given with the chunk it was paused in: a `Play` whose first chunk is not that chunk seeks 0 (2026-12-10 "cut to ~0.3 s")
//! - a skip with nothing playing starts from the chunk last heard in that thread, never from nothing ("previous message loaded nothing")
//! - after a chunk is heard to its end, a resume starts at the next chunk, never the heard one again; after the last one, nothing resumes
//! - the watermark only moves forward; autoplay never queues a chunk at or before it, unless resuming the chunk cut off mid-way
use crate::plan::{self, Jump, Msg, Skip};

/// Message id and 0-based chunk.
pub type At = (u64, u32);

/// Taps within this many ms of the last one move the target only; the last target plays when they stop.
pub const SKIP_DEBOUNCE_MS: u64 = 350;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spot {
    /// Where an interrupted reading goes on: the chunk not yet heard to its end and the ms into it it was paused at.
    pub resume: Option<(At, u64)>,
    /// The chunk that started last while reading through (web `voice2-pos`): autoplay's saved position; gone at the end of its message.
    pub apos: Option<At>,
    /// The chunk heard last (web `voice2-last`): a skip with nothing playing moves from it.
    pub last: Option<At>,
    /// The newest chunk ever started (forward only).
    pub wm: Option<At>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Burst { key_ix: usize, target: At, until: u64, pending: bool }

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Ev {
    /// The thread's messages (`plan::Msg`), as the shell shows them now.
    Msgs(Vec<Msg>),
    Started(At),
    /// Ms of audio heard of the chunk playing.
    Progress(u64),
    Paused,
    /// The position moved by speed or replay: the chunk restarts from its start.
    Moved,
    /// Chunk heard to its end.
    Ended(At),
    /// Reading ran to its end by itself.
    QueueEnd,
    /// Reading stopped (by hand, or a switch away): it can go on later.
    Halted,
    Deleted(u64),
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Ask {
    /// Read from this chunk (cursor, a replacement, a tap on a sentence).
    From(At),
    /// A skip: chunk or `whole` message, `dir` -1/0/1, `count` times; `restart`: back restarts a chunk played over 2 s (keyboard; the voice's "previous message" does not);
    /// `anchor`: where the human is when nothing was heard (nvim: the message under the cursor); `defer`: show the target, play after the debounce.
    Nav { whole: bool, dir: i32, count: u32, restart: bool, anchor: Option<u64>, defer: bool },
    /// The newest message of others.
    Latest,
    /// The message playing (or heard last) from its start.
    Restart,
    /// The skip debounce ran out.
    Due,
    /// Nothing plays and nothing holds: what plays by itself.
    Autoplay,
    /// "resume"/"play" with nothing loaded: go on where reading stopped.
    Continue,
}

#[derive(Debug, PartialEq, Eq, Clone, Default)]
pub struct Out {
    /// Play these chunks (the first from `seek_ms` into it), then every later message.
    pub play: Option<(Vec<(u64, u32)>, u64)>,
    /// Show this chunk as the target; send `Due` after `SKIP_DEBOUNCE_MS`.
    pub target: Option<At>,
    pub end: bool,
    pub no_earlier: bool,
    pub nothing: bool,
    /// Ids to mark read by hand (older than the newest read) and as heard (empty, or all started).
    pub mark_hand: Vec<u64>,
    pub mark_heard: Vec<u64>,
    /// The persistent state changed: the shell stores `dump()`.
    pub persist: bool,
}

#[derive(Default)]
pub struct Nav {
    keys: Vec<String>,
    spots: Vec<Spot>,
    msgs: Vec<Vec<Msg>>,
    playing: Option<(usize, At)>,
    play_ms: u64,
    burst: Option<Burst>,
}

/// Chunks of others' messages with something to say, in play order.
fn flat(msgs: &[Msg]) -> Vec<At> {
    let mut o: Vec<&Msg> = msgs.iter().filter(|m| !m.mine && m.chunks > 0).collect();
    o.sort_by_key(|m| m.id);
    o.iter().flat_map(|m| (0..m.chunks).map(move |i| (m.id, i))).collect()
}

impl Nav {
    pub fn new() -> Nav { Nav::default() }

    fn ix(&mut self, key: &str) -> usize {
        if let Some(i) = self.keys.iter().position(|k| k == key) { return i; }
        self.keys.push(key.to_string());
        self.spots.push(Spot::default());
        self.msgs.push(Vec::new());
        self.keys.len() - 1
    }

    pub fn spot(&self, key: &str) -> Spot { self.keys.iter().position(|k| k == key).map(|i| self.spots[i]).unwrap_or_default() }

    /// An event of thread `key` with no clock (tests): as at a time past every skip debounce.
    pub fn event(&mut self, key: &str, e: Ev) -> Out { self.event_at(key, e, u64::MAX) }

    /// An event of thread `key` at `now`.
    pub fn event_at(&mut self, key: &str, e: Ev, now: u64) -> Out {
        let k = self.ix(key);
        let mut o = Out::default();
        let before = self.spots[k];
        match e {
            Ev::Msgs(m) => self.msgs[k] = m,
            Ev::Started(at) => {
                self.playing = Some((k, at));
                self.play_ms = 0;
                // an old reading's chunk starting while taps still move the target is not where listening is; once the debounce is over it is, `Due` or not
                if !self.burst.is_some_and(|b| b.pending && b.key_ix == k && now < b.until) {
                    let s = &mut self.spots[k];
                    s.resume = Some((at, 0));
                    s.apos = Some(at);
                    s.last = Some(at);
                    if s.wm.is_none_or(|w| at > w) { s.wm = Some(at); }
                }
            }
            Ev::Progress(ms) => self.play_ms = ms,
            Ev::Paused => if let Some((pk, at)) = self.playing {
                if let Some((r, _)) = self.spots[pk].resume.filter(|(r, _)| *r == at) { self.spots[pk].resume = Some((r, self.play_ms)); }
            },
            Ev::Moved => if let Some((r, _)) = self.spots[k].resume { self.spots[k].resume = Some((r, 0)); },
            Ev::Ended(at) => {
                let f = flat(&self.msgs[k]);
                let next = f.iter().position(|&c| c == at).and_then(|i| f.get(i + 1)).copied();
                let s = &mut self.spots[k];
                s.resume = next.map(|n| (n, 0));
                if next.is_none_or(|n| n.0 != at.0) && s.apos.is_some_and(|a| a.0 == at.0) { s.apos = None; }
                if self.playing.is_some_and(|(pk, p)| pk == k && p == at) { self.play_ms = 0; }
            }
            Ev::QueueEnd => {
                self.burst = None;
                if self.playing.is_some_and(|(pk, _)| pk == k) { self.playing = None; }
                let s = &mut self.spots[k];
                s.resume = None;
                s.apos = None;
            }
            Ev::Halted => {
                if self.playing.is_some_and(|(pk, _)| pk == k) { self.playing = None; }
                self.burst = None;
            }
            Ev::Deleted(id) => {
                let f = flat(&self.msgs[k]);
                let s = &mut self.spots[k];
                // the message reading stopped in is gone and nothing replaced it: on with the one after it
                if let Some(((rid, _), _)) = s.resume.filter(|((rid, _), _)| *rid == id) {
                    s.resume = f.iter().find(|c| c.0 > rid && c.1 == 0).map(|&c| (c, 0));
                }
                if s.apos.is_some_and(|a| a.0 == id) { s.apos = None; }
                if s.last.is_some_and(|a| a.0 == id) { s.last = None; }
                if self.playing.is_some_and(|(pk, p)| pk == k && p.0 == id) { self.playing = None; }
            }
        }
        o.persist = self.spots[k] != before;
        o
    }

    fn play_from(&self, k: usize, at: At, seek: u64) -> Out {
        let q = plan::queue(&self.msgs[k], at.0, at.1, false);
        if q.is_empty() { return Out { nothing: true, ..Out::default() }; }
        let seek = if q[0] == at { seek } else { 0 };
        Out { play: Some((q, seek)), ..Out::default() }
    }

    /// A request about thread `key` at `now`.
    pub fn ask(&mut self, key: &str, a: Ask, now: u64) -> Out {
        let k = self.ix(key);
        let before = self.spots[k];
        let msgs = self.msgs[k].clone();
        let o = match a {
            Ask::From(at) => { self.burst = None; self.play_from(k, at, 0) }
            Ask::Latest => {
                self.burst = None;
                match flat(&msgs).last() { Some(&(id, _)) => self.play_from(k, (id, 0), 0), None => Out { nothing: true, ..Out::default() } }
            }
            Ask::Restart => {
                self.burst = None;
                let at = self.playing.filter(|(pk, _)| *pk == k).map(|p| p.1).or(self.spots[k].last);
                match at {
                    Some((id, _)) => self.play_from(k, (id, 0), 0),
                    // nothing playing or heard: the same as a keyboard "previous message" (both shells)
                    None => return self.ask(key, Ask::Nav { whole: true, dir: -1, count: 1, restart: true, anchor: None, defer: false }, now),
                }
            }
            Ask::Nav { whole, dir, count, restart, anchor, defer } => {
                let in_burst = self.burst.filter(|b| b.key_ix == k && now < b.until);
                let playing = self.playing.filter(|(pk, _)| *pk == k).map(|p| p.1);
                // "again": the chunk (or message) playing, else the one heard last, from its start; with neither, the one before
                if dir == 0 {
                    if let Some((id, idx)) = in_burst.map(|b| b.target).or(playing).or(self.spots[k].last) {
                        self.burst = None;
                        let o = self.play_from(k, (id, if whole { 0 } else { idx }), 0);
                        return self.finish(k, before, o);
                    }
                }
                let dir = if dir == 0 { -1 } else { dir };
                let mut from = in_burst.map(|b| b.target).or(playing);
                let mut burst = in_burst.is_some();
                let mut r = Jump::Nothing;
                let mut moved = None;
                for _ in 0..count.max(1) {
                    let s = Skip { whole, dir, played_ms: self.play_ms, from: from.map(|(a, b)| (a, b as i64)), burst, no_restart: !restart, heard: self.spots[k].last.map(|(a, b)| (a, b as i64)), anchor };
                    r = plan::jump(&msgs, &s);
                    match r { Jump::To(id, idx) => { from = Some((id, idx)); moved = from; burst = true; } _ => break }
                }
                // "back twenty" with fewer before it goes to the first, instead of nowhere (playtest 2026-12-23)
                if let (Jump::NoEarlier, Some((id, idx))) = (&r, moved) { r = Jump::To(id, idx); }
                match r {
                    Jump::To(id, idx) => {
                        let pending = in_burst.is_some() || defer;
                        self.burst = Some(Burst { key_ix: k, target: (id, idx), until: now + SKIP_DEBOUNCE_MS, pending });
                        if pending { Out { target: Some((id, idx)), ..Out::default() } } else { self.play_from(k, (id, idx), 0) }
                    }
                    Jump::End => {
                        self.burst = None;
                        let s = &mut self.spots[k];
                        s.resume = None;
                        s.apos = None;
                        Out { end: true, ..Out::default() }
                    }
                    Jump::NoEarlier => Out { no_earlier: true, ..Out::default() },
                    Jump::Nothing => Out { nothing: true, ..Out::default() },
                }
            }
            Ask::Due => match self.burst.take() {
                Some(b) if b.pending && b.key_ix == k => self.play_from(k, b.target, 0),
                _ => Out::default(),
            },
            Ask::Continue => {
                self.burst = None;
                match self.resume_here(k) { Some((at, seek)) => self.play_from(k, at, seek), None => Out { nothing: true, ..Out::default() } }
            }
            Ask::Autoplay => { self.burst = None; self.autoplay(k) }
        };
        self.finish(k, before, o)
    }

    fn finish(&mut self, k: usize, before: Spot, mut o: Out) -> Out {
        // every chunk after the first message starts at 0 (nvim's player takes one start chunk): a later message that would start past its first chunk
        // (the watermark is inside it) ends the queue there; the next autoplay goes on from the watermark
        if let Some((q, _)) = o.play.as_mut() {
            if let Some(cut) = q.iter().skip(1).position(|e| e.1 > 0) { q.truncate(cut + 1); }
        }
        // what was asked to play is where the reading is while it loads: a skip right after it moves from there
        if let Some(q0) = o.play.as_ref().and_then(|(q, _)| q.first().copied()) { self.playing = Some((k, q0)); self.play_ms = 0; }
        // a play that starts at the resume chunk takes its seek with it (0: from its start), so no later start of that chunk seeks by an old pause
        if let Some(((q0, seek), r)) = o.play.as_ref().and_then(|(q, seek)| q.first().map(|a| (*a, *seek))).zip(self.spots[k].resume) {
            if q0 == r.0 { self.spots[k].resume = Some((q0, seek)); }
        }
        o.persist = self.spots[k] != before;
        o
    }

    /// Ms into chunk `at` of thread `key` that its audio starts at: where it was paused, else 0. The shell asks at every start of the audio.
    pub fn seek(&self, key: &str, at: At) -> u64 {
        self.keys.iter().position(|k| k == key).and_then(|k| self.spots[k].resume).filter(|(r, _)| *r == at).map_or(0, |r| r.1)
    }

    /// The chunk a reading of thread `key` was cut off in, when its message is unread: what autoplay goes on with (no change of state).
    pub fn cut(&self, key: &str) -> Option<At> {
        let k = self.keys.iter().position(|x| x == key)?;
        self.resume_here(k).map(|r| r.0).filter(|(id, _)| !self.msgs[k].iter().any(|m| m.id == *id && m.read))
    }

    /// The resume point of thread `k`, when its message is still there with that chunk.
    fn resume_here(&self, k: usize) -> Option<(At, u64)> {
        self.spots[k].resume.filter(|((id, idx), _)| self.msgs[k].iter().any(|m| m.id == *id && !m.mine && *idx < m.chunks))
    }

    fn autoplay(&mut self, k: usize) -> Out {
        let msgs = &self.msgs[k];
        let s = self.spots[k];
        let read = |id: u64| msgs.iter().any(|m| m.id == id && m.read);
        let to_i = |a: Option<At>| a.map(|(x, y)| (x, y as i64));
        // a reading cut off mid-message (switch away, stop, reload) goes on in that chunk, from where it was paused
        let cut = self.resume_here(k).filter(|((id, _), _)| !read(*id));
        let a = plan::autoplay(msgs, if cut.is_some() { None } else { to_i(s.apos) }, true, s.apos.is_some_and(|p| read(p.0)), to_i(s.wm));
        let mut o = Out { mark_hand: a.mark_hand, mark_heard: a.mark_heard.into_iter().filter(|id| cut.is_none_or(|((c, _), _)| c != *id)).collect(), ..Out::default() };
        if a.clear_pos { self.spots[k].apos = None; }
        let queue = match cut {
            Some((at, seek)) => {
                let mut q = vec![at];
                q.extend(a.queue.into_iter().filter(|e| e.0 > at.0));
                o.play = Some((q, seek));
                return o;
            }
            None => a.queue,
        };
        if queue.is_empty() { o.nothing = true; } else { o.play = Some((queue, 0)); }
        o
    }

    /// Every thread's position, one line each, for the shell to keep (`restore` reads it back).
    pub fn dump(&self) -> String {
        let at = |a: Option<At>| a.map_or("- -".to_string(), |(x, y)| format!("{x} {y}"));
        self.keys.iter().zip(&self.spots).filter(|(_, s)| **s != Spot::default()).map(|(k, s)| {
            format!("{} {} {} {} {} {}\n", esc(k), at(s.resume.map(|r| r.0)), s.resume.map_or(0, |r| r.1), at(s.apos), at(s.last), at(s.wm))
        }).collect()
    }

    pub fn restore(&mut self, blob: &str) {
        for line in blob.lines() {
            let f: Vec<&str> = line.split(' ').collect();
            if f.len() != 10 { continue; }
            let n = |i: usize| f[i].parse::<u64>().ok();
            let at = |i: usize| n(i).zip(n(i + 1)).map(|(a, b)| (a, b as u32));
            let k = self.ix(&unesc(f[0]));
            self.spots[k] = Spot { resume: at(1).map(|a| (a, n(3).unwrap_or(0))), apos: at(4), last: at(6), wm: at(8) };
        }
    }
}

fn esc(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c { '%' => o.push_str("%25"), ' ' => o.push_str("%20"), '\n' => o.push_str("%0A"), '\r' => o.push_str("%0D"), '\t' => o.push_str("%09"), _ => o.push(c) }
    }
    if o.is_empty() { "%".into() } else { o }
}

fn unesc(s: &str) -> String {
    if s == "%" { return String::new(); }
    let b = s.as_bytes();
    let mut o = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) { o.push(v); i += 3; continue; }
        }
        o.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&o).into_owned()
}
