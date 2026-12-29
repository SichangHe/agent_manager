//! `[switch: TASK]` lines in agent messages (DESIGN migration step 5, item 9). The web's rule (`app.mjs` `pendingSwitch`/`runSwitch` before the core had it):
//! a directive in an unread message waits for that message to be heard to its end, then the thread switches; at most once per message ever (the ids acted on
//! are kept by the shell, `persist`); one with nothing to hear fires as soon as nothing plays. The reading running out before its message was heard drops it.
//! Whether nvim obeys directives is an open question for the human (DESIGN); only the web uses this.
use std::collections::VecDeque;

/// Acted ids kept (the newest).
pub const ACTED_MAX: usize = 400;

#[derive(Debug, Clone)]
struct Pending { to: String, msg: Option<u64>, source: u64 }

#[derive(Debug, Default)]
pub struct Directives { pending: Option<Pending>, acted: VecDeque<u64> }

pub enum Ev<'a> {
    /// a new message of the thread shown; `to` its directive ("" none); `items` it has something to hear; `idle` nothing plays
    Arrived { id: u64, to: &'a str, items: bool, read: bool, idle: bool },
    /// the last chunk of message `id` was heard to its end; `was_unread` before this
    Ended { id: u64, to: &'a str, was_unread: bool },
    /// the reading ran out; `read`: the message the directive waits for (`waits`) is read now
    Idle { read: bool },
    /// the thread shown changed
    Switched,
    /// the acted ids saved earlier
    Restore(Vec<u64>),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Out {
    /// switch to this thread; the id is the message that asked (mark it heard first)
    pub switch: Option<(String, u64)>,
    /// the acted ids to keep, when they changed
    pub persist: Option<Vec<u64>>,
}

impl Directives {
    /// The message a pending directive waits for, if any.
    pub fn waits(&self) -> Option<u64> { self.pending.as_ref().and_then(|p| p.msg) }
    fn acted(&self, id: u64) -> bool { self.acted.contains(&id) }
    fn fire(&mut self) -> Out {
        let Some(p) = self.pending.take() else { return Out::default() };
        let id = p.msg.unwrap_or(p.source);
        if self.acted(id) { return Out::default(); }
        self.acted.push_back(id);
        while self.acted.len() > ACTED_MAX { self.acted.pop_front(); }
        Out { switch: Some((p.to, id)), persist: Some(self.acted.iter().copied().collect()) }
    }
    pub fn step(&mut self, ev: Ev) -> Out {
        match ev {
            Ev::Arrived { id, to, items, read, idle } => {
                if !to.is_empty() && !self.acted(id) && !read { self.pending = Some(Pending { to: to.into(), msg: items.then_some(id), source: id }); }
                if idle && !items && self.pending.as_ref().is_some_and(|p| p.msg.is_none()) { return self.fire(); }
                Out::default()
            }
            Ev::Ended { id, to, was_unread } => {
                if was_unread && self.pending.is_none() && !to.is_empty() && !self.acted(id) { self.pending = Some(Pending { to: to.into(), msg: Some(id), source: id }); }
                if self.pending.as_ref().is_some_and(|p| p.msg == Some(id)) { self.fire() } else { Out::default() }
            }
            Ev::Idle { read } => {
                if self.pending.as_ref().is_some_and(|p| p.msg.is_none() || read) { self.fire() } else { self.pending = None; Out::default() }
            }
            Ev::Switched => { self.pending = None; Out::default() }
            Ev::Restore(ids) => {
                self.acted = ids.into_iter().collect();
                while self.acted.len() > ACTED_MAX { self.acted.pop_front(); }
                Out::default()
            }
        }
    }
}
