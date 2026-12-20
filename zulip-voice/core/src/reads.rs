//! The mark-read policy, from what the web app (`v2/app.mjs`, `v2/reads.mjs`) and nvim (`conversation.lua`: `mark_seen`, `mark_upto`) each decided.
//! Pure: events in, the ids to flag read out. The shell sends the Zulip request (`POST /messages/flags`, op `add`, flag `read`) for exactly the ids returned, batching them as it likes, and decides nothing.
//! Guarantee: sending never marks unread messages read. Only reading or hearing (`Heard`), the cursor passing (`CursorPast`), a hand mark (`Hand`) and a replacement of a read message (`Replacement`) do; `marks::allowed` (Verus) is the only gate.
//! - reading, passing or marking message N also reads every earlier unread message of its thread: read state only moves forward
//! - 🧑 amh replaces a message by deleting it and posting a new one: a new message with near-identical text (word-set Jaccard >= 0.8 over words longer than 2 letters) arriving within `REPLACEMENT_WINDOW_MS` of a deleted read one counts as read; also when it arrived before the deletion
//! - 🧑 2026-12-19 "when the connection is unstable ... replay the previous message": a deletion the client did not hear (its event queue was lost) is found on the reload as a
//!   message gone from the server's history (`Vanished`); when it happened is unknown, so its replacement (a later unread similar message of its thread) counts read whatever the time between
//! - only agent messages are registered (`Known`, `Arrived`); a message the core does not know is marked alone
use crate::grammar::normalize;
use crate::marks::{allowed, Why};
use std::collections::{BTreeMap, HashSet};

pub const REPLACEMENT_WINDOW_MS: u64 = 10_000;
const KEPT_GONE: usize = 10;

pub enum Ev<'a> {
    /// A message loaded from history or the server's state; `at` is its timestamp (ms).
    Known { id: u64, thread: u64, read: bool, at: u64, text: &'a str },
    /// A new message; `at` is now (ms). May be the replacement of a deleted read message.
    Arrived { id: u64, thread: u64, read: bool, at: u64, text: &'a str },
    Deleted { id: u64, at: u64 },
    /// Message `id` is gone from the server's history, deleted at a time the client does not know (the event was missed while offline).
    Vanished(u64),
    /// Reading reached the end of message `id`, or it was played.
    Heard(u64),
    /// The cursor moved below message `id`.
    CursorPast(u64),
    /// The human marked `id` by hand.
    Hand(u64),
    /// The human sent a message: marks nothing.
    Sent,
    /// The server says `id` is read (elsewhere, or our own mark echoed back).
    ReadRemotely(u64),
    /// The mark of `id` did not reach the server: unread again, so the next move asks again.
    Unmarked(u64),
    /// A message the human wrote (`read`: the server already says so): never unread, so it alone is marked, nothing before it (web `app.mjs`: "own messages are never unread").
    Own { id: u64, thread: u64, read: bool, at: u64 },
    /// The thread was loaded and the server counts `server_unread` unread messages in it: everything older than the newest read message is read (forward only; web `catchUpReadMark`). `anchor` says where the server's own catch-up goes: it covers the backlog beyond the loaded history.
    CatchUp { thread: u64, server_unread: u64 },
}

struct Msg { thread: u64, read: bool, at: u64, text: String }
struct Gone { thread: u64, at: u64, text: String, anytime: bool }

#[derive(Default)]
pub struct Reads { msgs: BTreeMap<u64, Msg>, gone: Vec<Gone>, anchor: Option<u64>, restored: HashSet<u64> }

fn similar(a: &str, b: &str) -> bool {
    let words = |t: &str| normalize(t).split(' ').filter(|w| w.chars().count() > 2).map(str::to_string).collect::<HashSet<_>>();
    let (x, y) = (words(a), words(b));
    if !x.is_empty() && !y.is_empty() {
        let n = x.intersection(&y).count();
        if n as f64 / (x.len() + y.len() - n) as f64 >= 0.8 { return true; }
        // a changed footer or count: nearly all words of the shorter text are in the longer, which is not much longer
        let small = x.len().min(y.len());
        if small >= 6 && n as f64 / small as f64 >= 0.85 && x.len().max(y.len()) * 2 <= small * 3 { return true; }
    }
    // Text without spaces (Chinese), short texts and a changed footer: character pairs, the smaller text mostly inside the other.
    if x.len().min(y.len()) >= 3 { return false; }   // enough words: the word test above decides
    let pairs = |t: &str| { let c: Vec<char> = normalize(t).chars().filter(|c| !c.is_whitespace()).collect(); c.windows(2).map(|w| (w[0], w[1])).collect::<HashSet<_>>() };
    let (p, q) = (pairs(a), pairs(b));
    let small = p.len().min(q.len());
    small >= 8 && p.intersection(&q).count() as f64 / small as f64 >= 0.9 && p.len().max(q.len()) <= small * 2
}

impl Reads {
    pub fn new() -> Self { Self::default() }

    /// After `CatchUp`: the id up to which the shell also asks the server to mark the whole thread read (`POST /messages/flags/narrow`, anchor, `num_before`, nothing after); none when no call is needed.
    pub fn anchor(&self) -> Option<u64> { self.anchor }

    /// The ids to flag read now (each at most once until `Unmarked`).
    pub fn step(&mut self, ev: Ev) -> Vec<u64> {
        self.anchor = None;
        match ev {
            Ev::Known { id, thread, read, at, text } => { self.put(id, thread, read, at, text); vec![] }
            Ev::Arrived { id, thread, read, at, text } => {
                self.put(id, thread, read, at, text);
                let pred = if read { None } else { self.gone.iter().position(|g| g.thread == thread && (g.anytime || at.abs_diff(g.at) <= REPLACEMENT_WINDOW_MS) && similar(&g.text, text)) };
                match pred { Some(i) => { self.gone.remove(i); self.mark(Why::Replacement, vec![id]) } None => self.mark(Why::Arrived, vec![]) }
            }
            Ev::Deleted { id, at } => self.gone(id, at, false),
            Ev::Vanished(id) => self.gone(id, 0, true),
            Ev::Heard(id) => self.fill(Why::Heard, id),
            Ev::CursorPast(id) => self.fill(Why::CursorPast, id),
            Ev::Hand(id) => self.fill(Why::Hand, id),
            Ev::Sent => self.mark(Why::Sent, vec![]),
            Ev::Own { id, thread, read, at } => {
                self.put(id, thread, read, at, "");
                if read { vec![] } else { self.mark(Why::Own, vec![id]) }
            }
            Ev::CatchUp { thread, server_unread } => {
                let Some(newest) = self.msgs.iter().filter(|(_, m)| m.thread == thread && m.read).map(|(&id, _)| id).max() else { return vec![] };
                let earlier: Vec<u64> = self.msgs.iter().filter(|(&id, m)| m.thread == thread && !m.read && id < newest).map(|(&id, _)| id).collect();
                let unread_here = self.msgs.values().filter(|m| m.thread == thread && !m.read).count() as u64;
                if earlier.is_empty() && server_unread <= unread_here { return vec![]; }
                self.anchor = Some(newest);
                self.mark(Why::Watermark, earlier)
            }
            Ev::ReadRemotely(id) => { if let Some(m) = self.msgs.get_mut(&id) { m.read = true; } vec![] }
            Ev::Unmarked(id) => { if let Some(m) = self.msgs.get_mut(&id) { m.read = false; } self.mark(Why::Failed, vec![]) }
        }
    }

    /// A read message deleted (`anytime`: at an unknown time): its replacement counts read, also one already here.
    fn gone(&mut self, id: u64, at: u64, anytime: bool) -> Vec<u64> {
        let Some(m) = self.msgs.remove(&id) else { return vec![] };
        if !m.read { return vec![]; }
        self.gone.push(Gone { thread: m.thread, at, text: m.text, anytime });
        if self.gone.len() > KEPT_GONE { self.gone.remove(0); }
        let g = &self.gone[self.gone.len() - 1];
        let again = self.msgs.iter().find(|(&x, y)| x > id && !y.read && y.thread == g.thread && (anytime || at.abs_diff(y.at) <= REPLACEMENT_WINDOW_MS) && similar(&g.text, &y.text)).map(|(&x, _)| x);   // the replacement was already here
        match again { Some(x) => { self.gone.pop(); self.mark(Why::Replacement, vec![x]) } None => vec![] }
    }

    fn put(&mut self, id: u64, thread: u64, read: bool, at: u64, text: &str) {
        let read = read || self.restored.contains(&id);   // read here before a restart, not yet confirmed by the server
        self.msgs.insert(id, Msg { thread, read, at, text: text.to_string() });
    }

    /// A chunk of message `id` started playing: every earlier unread message of its thread is read (reading moves forward), never `id` itself. Unknown `id`: nothing.
    pub fn started(&mut self, id: u64) -> Vec<u64> {
        let Some(t) = self.msgs.get(&id).map(|m| m.thread) else { return vec![] };
        let ids = self.msgs.iter().filter(|(&x, y)| x < id && y.thread == t && !y.read).map(|(&x, _)| x).collect();
        self.mark(Why::Heard, ids)
    }

    /// Ids this client read before a restart and the server has not confirmed: read here, whatever the server lists.
    pub fn restore_read(&mut self, ids: &[u64]) {
        for id in ids { self.restored.insert(*id); if let Some(m) = self.msgs.get_mut(id) { m.read = true; } }
    }

    /// `id` and every earlier unread message of its thread; an unknown `id` alone.
    fn fill(&mut self, why: Why, id: u64) -> Vec<u64> {
        let ids = match self.msgs.get(&id) {
            None => vec![id],
            Some(m) => { let t = m.thread; self.msgs.iter().filter(|(&x, y)| x <= id && y.thread == t && !y.read).map(|(&x, _)| x).collect() }
        };
        self.mark(why, ids)
    }

    fn mark(&mut self, why: Why, ids: Vec<u64>) -> Vec<u64> {
        if !allowed(why) { return vec![]; }
        for id in &ids { if let Some(m) = self.msgs.get_mut(id) { m.read = true; } }
        ids
    }
}

/// What a reload of a thread's history means for the read state, the same for both shells:
/// `prev`: the ids the client had for the thread (`None`: its first view: nothing in it is new); `got`: the ids fetched; `from`: the oldest id the fetch covers
/// (`None`: a fetch of only newer messages, which says nothing about the cached ones); the range ends at the newest id fetched. Returns (vanished, arrived): cached ids in the covered range the server no
/// longer has (a deletion the client did not hear: `Ev::Vanished`), and fetched ids the client did not have (`Ev::Arrived`, so a repost of a read message is matched).
pub fn reload(prev: Option<&[u64]>, got: &[u64], from: Option<u64>) -> (Vec<u64>, Vec<u64>) {
    let Some(prev) = prev else { return (vec![], vec![]) };
    // covered: from `from` up to the newest id fetched; a cached id newer than that came in while the fetch was in flight, unseen by it, not gone
    let top = got.iter().copied().max();
    let vanished = match (from, top) { (Some(f), Some(t)) => prev.iter().copied().filter(|&id| id >= f && id <= t && !got.contains(&id)).collect(), _ => vec![] };
    let arrived = got.iter().copied().filter(|id| !prev.contains(id)).collect();
    (vanished, arrived)
}
