//! The audio actor: one line for the sounds around the message audio (spoken prompts, chimes), played one at a time.
//! 🧑 2026-11-30 "The command response is overlapped with playback ... It should be an actor, and the actor should have an internal queue of things,
//! but also drain its queue immediately when requests for cancellation arrive."
//! Pure state machine: requests in, actions out; no I/O, clock or randomness. The caller plays what `Act::Play` names and reports `Done`.
//! Shared by the web app (`../v2/player.mjs`, WASM) and nvim_zulip (`player.lua`, native). Not Verus-verified: `tests/audio_sim.rs` checks it.
//!
//! - a job `holds` the message: while it plays the message audio is paused (`PauseMsg`), and resumes (`ResumeMsg`) only once the line is empty
//! - `Cancel` drops every queued job (`Drop`) at once and stops the one playing (`Stop`); the caller still reports its `Done`
//! - a resume asked for while a holding job plays waits for the empty line; the human's own pause outranks such a pending resume
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ev {
    /// A job wants to play.
    Enqueue { id: u64, holds: bool },
    /// The job `id` ended, failed, or was stopped.
    Done { id: u64 },
    /// Drain the line now.
    Cancel,
    /// Someone asks to resume the message audio.
    ResumeAsked,
    /// The human paused the message: forget a pending resume.
    UserPaused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Start playing job `id`.
    Play(u64),
    /// Stop the job playing; its `Done` follows.
    Stop(u64),
    /// Job `id` will never play.
    Drop(u64),
    /// Pause the message audio.
    PauseMsg,
    /// Resume the message audio.
    ResumeMsg,
}

#[derive(Clone, Debug, Default)]
pub struct Actor {
    q: VecDeque<(u64, bool)>,
    cur: Option<(u64, bool)>,
    held: bool,
    resume_wanted: bool,
}

impl Actor {
    pub fn new() -> Self { Self::default() }
    /// The job playing.
    pub fn current(&self) -> Option<u64> { self.cur.map(|c| c.0) }
    pub fn queued(&self) -> usize { self.q.len() }
    /// A holding job is playing: the message audio must not run.
    pub fn holding(&self) -> bool { self.cur.is_some_and(|c| c.1) }

    fn next(&mut self, msg_playing: bool, msg_may_resume: bool, out: &mut Vec<Act>) {
        if let Some((id, holds)) = self.q.pop_front() {
            if holds && msg_playing {
                out.push(Act::PauseMsg);
                self.held = true;
            }
            self.cur = Some((id, holds));
            out.push(Act::Play(id));
        } else {
            self.cur = None;
            if self.held || self.resume_wanted {
                self.held = false;
                self.resume_wanted = false;
                if msg_may_resume { out.push(Act::ResumeMsg); }
            }
        }
    }

    /// `msg_playing`: the message audio plays or loads now. `msg_may_resume`: it is paused and allowed to play.
    pub fn step(&mut self, e: Ev, msg_playing: bool, msg_may_resume: bool) -> Vec<Act> {
        let mut out = Vec::new();
        match e {
            Ev::Enqueue { id, holds } => {
                self.q.push_back((id, holds));
                if self.cur.is_none() { self.next(msg_playing, msg_may_resume, &mut out); }
            }
            Ev::Done { id } => {
                if self.cur.map(|c| c.0) == Some(id) { self.next(msg_playing, msg_may_resume, &mut out); }
            }
            Ev::Cancel => {
                out.extend(self.q.drain(..).map(|(id, _)| Act::Drop(id)));
                if let Some((id, _)) = self.cur { out.push(Act::Stop(id)); }
            }
            Ev::ResumeAsked => {
                if self.holding() { self.resume_wanted = true; } else if msg_may_resume { out.push(Act::ResumeMsg); }
            }
            Ev::UserPaused => { self.held = false; self.resume_wanted = false; }
        }
        out
    }
}
