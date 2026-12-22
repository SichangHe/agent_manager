//! Read state: one owner per client (DESIGN "Redesign: one owner per state", migration step 3).
//! It joins the mark-read policy (`reads.rs`: which ids are read) and the flag queue (`flags.rs`: when the request goes out), so a shell can neither
//! flag an id the policy did not choose nor keep a batching of its own. The shell tells facts, sends exactly the ids in `send`, answers `Answered`,
//! runs the one timer `wake_ms` asks for, keeps `persist` across a restart and shows as read exactly the ids in `read`.
//! Rules added to the two modules:
//! - a message starting to play reads every earlier unread message of its thread, never itself (web `onItemStart`, nvim `mark_upto(first - 1)`): reading moves forward
//! - a failed request keeps its ids read here and asks again after `flags::FLAG_RETRY_MS` (the web's rule; nvim showed them unread again)
//! - an id read elsewhere, or deleted, is no longer ours to send
//! - 🧑 2026-12-19 "when the connection is unstable ... the web app would replay the previous message from the agent": a fetched copy (history or snapshot) saying unread
//!   is not an unread event: it may predate our own flag (a reload racing the flag request on reconnect). For an id this client flagged within `flags::ECHO_MS` it is stale:
//!   the id stays read (and is shown read again). Only `Unmarked` (the server's `update_message_flags` remove event) makes such an id unread.
use crate::flags::{self, Flags};
use crate::reads::{self, Reads};

/// What the shell does after one event.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Out {
    /// Read now: the shell shows them read (they may also be sent later).
    pub read: Vec<u64>,
    /// The ids of the one `POST /messages/flags` (op `add`, flag `read`) to send now.
    pub send: Vec<u64>,
    /// Send `Tick` after this many ms.
    pub wake_ms: Option<u64>,
    /// Every id read here and not yet confirmed by the server: what the shell keeps across a restart (and shows read after a reload).
    pub persist: Vec<u64>,
    /// After `CatchUp`: ask the server to read the whole thread up to this id (`POST /messages/flags/narrow`, `num_before`, nothing after).
    pub anchor: Option<u64>,
}

pub enum Ev<'a> {
    /// One event of the policy (`reads::Ev`).
    Policy(reads::Ev<'a>),
    /// A chunk of message `id` started playing.
    Started(u64),
    /// The timer fired.
    Tick,
    /// Send what waits now (the page became visible, the network came back, the editor quits).
    Flush,
    /// The request sent last answered: `ok`, or not (failed, offline, timed out).
    Answered { ok: bool },
    /// No longer ours to send (read elsewhere, deleted).
    Forget(Vec<u64>),
    /// Ids an earlier run had not confirmed (its `persist`): read, sent as soon as possible.
    Restore(Vec<u64>),
    /// A fetched copy of `id` (history, register snapshot) says unread where this client had it read: stale when this client flagged it lately, else unread again.
    FetchedUnread(u64),
}

#[derive(Default)]
pub struct ReadState { policy: Reads, queue: Flags }

impl ReadState {
    pub fn new() -> Self { Self::default() }

    /// Did this client flag `id` lately? Zulip echoes our flag back, which is not a read on another device.
    pub fn ours(&self, id: u64, now: u64) -> bool { self.queue.ours(id, now) }

    pub fn step(&mut self, ev: Ev, now: u64) -> Out {
        let mut anchor = None;
        let (read, q) = match ev {
            Ev::Policy(p) => {
                let remote = match p { reads::Ev::ReadRemotely(id) if !self.queue.ours(id, now) => Some(id), reads::Ev::Deleted { id, .. } => Some(id), _ => None };
                let ids = self.policy.step(p);
                anchor = self.policy.anchor();
                if let Some(id) = remote { self.queue.step(flags::Ev::Forget(vec![id]), now); }
                (ids.clone(), flags::Ev::Add(ids))
            }
            Ev::Started(id) => { let ids = self.policy.started(id); (ids.clone(), flags::Ev::Add(ids)) }
            Ev::Tick => (vec![], flags::Ev::Tick),
            Ev::Flush => (vec![], flags::Ev::Flush),
            Ev::Answered { ok } => (vec![], flags::Ev::Sent { ok }),
            Ev::Forget(ids) => (vec![], flags::Ev::Forget(ids)),
            Ev::FetchedUnread(id) if self.queue.ours(id, now) => (vec![id], flags::Ev::Tick),   // our flag is newer than the copy: keep it read
            Ev::FetchedUnread(id) => { let ids = self.policy.step(reads::Ev::Unmarked(id)); (ids.clone(), flags::Ev::Add(ids)) }
            Ev::Restore(ids) => { self.policy.restore_read(&ids); (ids.clone(), flags::Ev::Restore(ids)) }
        };
        let f = self.queue.step(q, now);
        Out { read, send: f.send, wake_ms: f.wake_ms, persist: f.persist, anchor }
    }
}
