//! Batching of the Zulip `read` flag requests (web `reads.mjs` `flush`, nvim `conversation.lua` `read_queue`), one queue for both shells.
//! `reads.rs` decides which ids are read; this queue decides when and how they go out. The shell sends the request for the ids in `Out::send` (`POST /messages/flags`, op `add`, flag `read`), answers `Sent`, and runs the one timer `wake_ms` asks for.
//! Guarantees (`tests/flags_sim.rs`):
//! - an id is never lost: it stays queued until a request carrying it succeeds (or `Forget`), a failed request puts its ids back, and `persist` always lists everything not yet confirmed
//! - one request in flight at a time; ids added meanwhile go in the next one
//! - ids wait `FLAG_BATCH_MS` after the last one added (a scroll through a thread is one request, not one per move); after a failure the next request waits `FLAG_RETRY_MS`
//! - an id this client flagged is remembered as ours for `ECHO_MS`: Zulip echoes the flag back, which is not a read on another device
use std::collections::{BTreeMap, BTreeSet};

pub const FLAG_BATCH_MS: u64 = 1500;
pub const FLAG_RETRY_MS: u64 = 15_000;
pub const ECHO_MS: u64 = 300_000;

pub enum Ev {
    /// Ids the policy says are read.
    Add(Vec<u64>),
    /// The timer fired (or anything else happened): send if due.
    Tick,
    /// Send what waits now, whatever the batch delay (the page became visible, the network came back).
    Flush,
    /// The request answered: `ok`, or not (failed, offline, timed out).
    Sent { ok: bool },
    /// No longer ours to send (read elsewhere, deleted).
    Forget(Vec<u64>),
    /// Ids saved by an earlier run: sent as soon as possible.
    Restore(Vec<u64>),
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Out {
    /// The ids to send in one request now.
    pub send: Vec<u64>,
    /// Send a `Tick` after this many ms (nothing when none is needed).
    pub wake_ms: Option<u64>,
    /// Every id not yet confirmed: what a shell keeps across a restart.
    pub persist: Vec<u64>,
}

#[derive(Default)]
pub struct Flags { waiting: BTreeSet<u64>, flying: Vec<u64>, in_flight: bool, last_add: u64, retry_at: u64, ours: BTreeMap<u64, u64> }

impl Flags {
    pub fn new() -> Self { Self::default() }

    /// Was `id` flagged by this client in the last `ECHO_MS`?
    pub fn ours(&self, id: u64, now: u64) -> bool { self.ours.get(&id).is_some_and(|&t| now.saturating_sub(t) <= ECHO_MS) }

    pub fn step(&mut self, ev: Ev, now: u64) -> Out {
        let mut force = false;
        match ev {
            Ev::Add(ids) => {
                for &id in &ids { self.ours.insert(id, now); }
                self.ours.retain(|_, &mut t| now.saturating_sub(t) <= ECHO_MS);
                if !ids.is_empty() { self.last_add = now; }
                self.waiting.extend(ids);
            }
            Ev::Tick => {}
            Ev::Flush => force = true,
            Ev::Sent { ok } => {
                if !self.in_flight { return self.out(now, vec![]); }
                self.in_flight = false;
                if ok { self.flying.clear(); } else { self.waiting.extend(self.flying.drain(..)); self.retry_at = now + FLAG_RETRY_MS; }
            }
            Ev::Forget(ids) => { for id in &ids { self.waiting.remove(id); } self.flying.retain(|id| !ids.contains(id)); }
            Ev::Restore(ids) => { self.waiting.extend(ids); self.last_add = now.saturating_sub(FLAG_BATCH_MS); }
        }
        let due = force || now >= self.last_add + FLAG_BATCH_MS;
        let send = if !self.in_flight && !self.waiting.is_empty() && due && now >= self.retry_at {
            self.flying = std::mem::take(&mut self.waiting).into_iter().collect();
            self.in_flight = true;
            self.flying.clone()
        } else { vec![] };
        self.out(now, send)
    }

    fn out(&self, now: u64, send: Vec<u64>) -> Out {
        let wake_ms = (!self.in_flight && !self.waiting.is_empty()).then(|| (self.last_add + FLAG_BATCH_MS).max(self.retry_at).saturating_sub(now));
        let mut persist: Vec<u64> = self.waiting.iter().chain(self.flying.iter()).copied().collect();
        persist.sort_unstable(); persist.dedup();
        Out { send, wake_ms, persist }
    }
}
