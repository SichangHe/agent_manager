//! Which message plays next inside a thread (web `app.mjs` `playFrom`, `maybeAutoplay`, `jump`; nvim `conversation.lua` `read_from`, `read_unread`, `step`), as pure functions.
//! The shell lists the messages of the thread shown (its id, whether the account wrote it, read, how many chunks it has) and gets back (message id, first chunk) pairs to play, ids to mark read, or the target of a skip.
//! Guarantees (tests in `tests/plan.rs`):
//! - only messages of others are played, in id order, each chunk once: a queue never repeats or reorders
//! - autoplay never queues a chunk at or before the forward-only watermark, and never a read message
//! - a skip forward past the last chunk ends reading (`End`), it never wraps to the start

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Msg { pub id: u64, pub mine: bool, pub read: bool, pub chunks: u32 }

/// A chunk: message id and 0-based chunk index.
pub type At = (u64, i64);

/// Messages of others in id order (the order they play in).
fn others(msgs: &[Msg]) -> Vec<Msg> {
    let mut v: Vec<Msg> = msgs.iter().filter(|m| !m.mine).copied().collect();
    v.sort_by_key(|m| m.id);
    v
}

/// The reading that starts at chunk `idx` of message `id`, then goes through every later message of others that has chunks (only the unread ones when `unread_only`).
/// When `id` is the account's own, or is gone, it starts at the first message of others after it (nothing when there is none). `idx` is clamped to the last chunk.
pub fn queue(msgs: &[Msg], id: u64, idx: u32, unread_only: bool) -> Vec<(u64, u32)> {
    let o = others(msgs);
    let Some(first) = o.iter().position(|m| m.id >= id && m.chunks > 0) else { return vec![] };
    let mut q: Vec<(u64, u32)> = vec![(o[first].id, if o[first].id == id { idx.min(o[first].chunks - 1) } else { 0 })];
    q.extend(o[first + 1..].iter().filter(|m| m.chunks > 0 && !(unread_only && m.read)).map(|m| (m.id, 0)));
    q
}

/// Is chunk `a` strictly after the watermark `wm` (the newest chunk ever started in the thread)?
fn after(a: At, wm: Option<At>) -> bool { wm.is_none_or(|w| a > w) }

pub struct Autoplay {
    /// What to play, as `queue` gives it.
    pub queue: Vec<(u64, u32)>,
    /// Unread messages older than the newest read one: the human has been past them (`Hand`).
    pub mark_hand: Vec<u64>,
    /// Unread messages with nothing to hear, or all of whose chunks started already (`Heard`).
    pub mark_heard: Vec<u64>,
    /// The saved position is finished or older than the watermark: forget it.
    pub clear_pos: bool,
    /// The saved position was taken: the queue starts there.
    pub resumed: bool,
}

/// What autoplay does when idle: `pos` is the position saved when a chunk last started (`pos_here`: in this thread), `wm` the forward-only watermark.
/// Forward only: anything older than the newest read message counts as read and is never played again. A saved position resumes exactly where listening stopped, then goes on with the unread messages after it.
pub fn autoplay(msgs: &[Msg], pos: Option<At>, pos_here: bool, pos_read: bool, wm: Option<At>) -> Autoplay {
    let o = others(msgs);
    let newest_read = o.iter().filter(|m| m.read).map(|m| m.id).max();
    let mark_hand: Vec<u64> = o.iter().filter(|m| !m.read && newest_read.is_some_and(|r| m.id < r)).map(|m| m.id).collect();
    let unread: Vec<Msg> = o.iter().filter(|m| !m.read && !mark_hand.contains(&m.id)).copied().collect();
    let chunk_after = |m: &Msg| (0..m.chunks as i64).any(|i| after((m.id, i), wm));
    let speakable: Vec<Msg> = unread.iter().filter(|m| m.chunks > 0 && chunk_after(m)).copied().collect();
    let mut mark_heard: Vec<u64> = unread.iter().filter(|m| m.chunks == 0).map(|m| m.id).collect();
    mark_heard.extend(unread.iter().filter(|m| m.chunks > 0 && !chunk_after(m) && pos.is_none_or(|p| p.0 != m.id)).map(|m| m.id));
    let clear_pos = pos.is_some_and(|p| pos_read || (pos_here && !after((p.0, p.1 - 1), wm)));
    let resume = pos.filter(|p| !clear_pos && pos_here && p.1 >= 0 && o.iter().any(|m| m.id == p.0 && (p.1 as u32) < m.chunks));
    if let Some((id, idx)) = resume {
        let mut q = vec![(id, idx as u32)];
        q.extend(speakable.iter().filter(|m| m.id > id).map(|m| (m.id, 0)));
        return Autoplay { queue: q, mark_hand, mark_heard, clear_pos, resumed: true };
    }
    let queue = speakable.iter().map(|m| (m.id, (0..m.chunks as i64).find(|&i| after((m.id, i), wm)).unwrap_or(0) as u32)).collect();
    Autoplay { queue, mark_hand, mark_heard, clear_pos, resumed: false }
}

/// A skip's request: `whole` message or chunk, `dir` -1, 0 (again) or 1.
pub struct Skip {
    pub whole: bool,
    pub dir: i32,
    /// How long the current chunk has played (ms): "previous message" in the first chunk after `RESTART_AFTER_MS` goes to the message's own beginning.
    pub played_ms: u64,
    /// The chunk playing, or the target of a burst of taps.
    pub from: Option<At>,
    /// `from` is the target of a burst (taps in quick succession): never restarts.
    pub burst: bool,
    /// The last chunk heard in this thread.
    pub heard: Option<At>,
    /// Where the human is in the thread when nothing has been heard (nvim: the message under the cursor).
    pub anchor: Option<u64>,
}

pub const RESTART_AFTER_MS: u64 = 2000;

#[derive(Debug, PartialEq, Eq)]
pub enum Jump {
    /// Play this chunk (then every later message).
    To(u64, u32),
    /// Past the last chunk: reading ends, nothing plays, nothing wraps around.
    End,
    /// Before the first chunk.
    NoEarlier,
    /// The thread has nothing to play.
    Nothing,
}

pub fn jump(msgs: &[Msg], s: &Skip) -> Jump {
    let o: Vec<Msg> = others(msgs).into_iter().filter(|m| m.chunks > 0).collect();
    let flat: Vec<At> = o.iter().flat_map(|m| (0..m.chunks as i64).map(|i| (m.id, i))).collect();
    if flat.is_empty() { return Jump::Nothing; }
    let at_of = |a: Option<At>| a.and_then(|a| flat.iter().position(|&f| f == a));
    let (at, hi) = (at_of(s.from), at_of(s.heard));
    let read = |id: u64| o.iter().any(|m| m.id == id && m.read);
    let first_unread = flat.iter().find(|f| !read(f.0)).copied();
    let msg_idx = |id: u64| o.iter().position(|m| m.id == id);
    let first_of = |i: Option<usize>| i.and_then(|i| o.get(i)).map(|m| (m.id, 0u32));
    let anchor = s.anchor.and_then(|id| o.iter().find(|m| m.id >= id));
    // 🧑 2026-12-25: "When we are in the middle of a message, skipping backward once should go back to the previous block [chunk] ... twice should go two blocks back. For skipping messages ...
    // sometimes I want to listen to the beginning of the same message. So, instead of skipping more blocks, it should skip just to the beginning of the message."
    let midway = |chunk: i64| !s.burst && (chunk > 0 || s.played_ms > RESTART_AFTER_MS);
    let target: Option<(u64, u32)> = if s.whole {
        match s.from {
            Some(f) => {
                let at = msg_idx(f.0).map_or(-1, |mi| mi as i64) + s.dir as i64 + (s.dir < 0 && midway(f.1)) as i64;
                first_of((at >= 0).then_some(at as usize))
            }
            None if s.dir < 0 => match (hi, anchor) {
                (Some(h), _) => Some((flat[h].0, 0)),
                (None, Some(a)) => Some((a.id, 0)),
                _ => first_of(Some(o.len() - 1)),
            },
            None => match (first_unread, hi, anchor) {
                (_, None, Some(a)) => Some((a.id, 0)),
                (Some(f), _, _) => Some((f.0, 0)),
                (None, Some(h), _) => first_of(msg_idx(flat[h].0).map(|i| i + 1)),
                _ => None,
            },
        }
    } else if let Some(at) = at {
        Some(at as i64 + s.dir as i64).filter(|&i| i >= 0).and_then(|i| flat.get(i as usize)).map(|f| (f.0, f.1 as u32))
    } else if s.dir < 0 {
        match (hi, anchor) {
            (Some(h), _) => Some((flat[h].0, flat[h].1 as u32)),
            (None, Some(a)) => Some((a.id, a.chunks - 1)),
            _ => flat.last().map(|f| (f.0, f.1 as u32)),
        }
    } else {
        match (hi, anchor, first_unread) {
            (None, Some(a), _) => Some((a.id, 0)),
            (_, _, Some(f)) => Some((f.0, f.1 as u32)),
            (Some(h), _, None) => flat.get(h + 1).map(|f| (f.0, f.1 as u32)),
            _ => None,
        }
    };
    match target { Some((id, idx)) => Jump::To(id, idx), None if s.dir > 0 => Jump::End, None => Jump::NoEarlier }
}
