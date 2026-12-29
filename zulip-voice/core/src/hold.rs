//! Who keeps the reading quiet, and when it goes on: the policy that nvim's `player.lua` used to keep in `run.held`, `run.holders`,
//! `M.holders`, `run.paused`, `run.moved` and the 250 ms restart debounce.
//! Pure state machine: events in, an `Out` back; the shell pauses and resumes the audio and owns the timer it is asked for.
//! Not Verus-verified (the proven guarantee, "nothing starts while `may_play` is false", is `play.rs`'s; the shell passes `!held()` as `may_play`).
//!
//! - the reading is held while any holder (the dictation session, the audio actor) holds it; the last release resumes it, unless the human paused it
//! - holds made while no reading exists wait for the next one; a reading that replaces another inherits them
//! - a move of the position (speed, skip) restarts after `DEBOUNCE_MS`; repeated moves add up
//! - so that a switch of agents does not leave playback paused, a hold whose reason is gone for `STALE_MS` is released

pub const DEBOUNCE_MS: u64 = 250;
pub const STALE_MS: u64 = 2000;

pub const VOICE: u8 = 1;
pub const ACTOR: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ev {
    /// `who` (a bit: `VOICE`, `ACTOR`) holds the reading.
    Hold(u8),
    Release(u8),
    /// The human's pause key.
    Toggle,
    /// The position moved (speed change, skip): restart soon.
    Move,
    DebounceFired,
    /// The human said "resume": go on whatever stopped it. `playing`: the audio plays now.
    Continue { playing: bool },
    /// A reading starts (replacing any other).
    ReadStart,
    /// The reading ended or was stopped for good.
    RunGone,
    /// What the shell sees of the holders' reasons: `actor_live`, `voice_live`.
    Watch { now: u64, actor_live: bool, voice_live: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Pos { #[default] Keep, Save, Clear }
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Resume { #[default] No, Go, Moved }
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Timer { #[default] No, Start, Cancel }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Out {
    /// Kill every audio process (a hold).
    pub kill: bool,
    /// Remember where the audio was (if it plays), or forget it.
    pub pos: Pos,
    /// Pause the player and silence its audio.
    pub pause: bool,
    /// Go on: `Moved` plays from the position moved to, `Go` where the core paused.
    pub resume: Resume,
    pub timer: Timer,
    /// "nothing is playing" was asked for.
    pub nothing: bool,
    /// Holders (bits) released as stale.
    pub stale: u8,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Hold {
    pub holders: u8,
    pub paused: bool,
    pub moved: bool,
    pub run: bool,
    stale_since: Option<u64>,
}

impl Hold {
    pub fn new() -> Hold { Hold::default() }
    pub fn held(&self) -> bool { self.holders != 0 }

    fn go(&mut self, o: &mut Out) {
        o.timer = Timer::Cancel;
        o.resume = if self.moved { Resume::Moved } else { Resume::Go };
        self.moved = false;
    }

    pub fn step(&mut self, e: Ev) -> Out {
        let mut o = Out::default();
        match e {
            Ev::Hold(w) => {
                self.holders |= w;
                o.kill = true;
                if self.run { o.pos = Pos::Save; o.pause = true; }
            }
            Ev::Release(w) => {
                self.holders &= !w;
                if self.run && self.holders == 0 && !self.paused { self.go(&mut o); }
            }
            Ev::Toggle => {
                if !self.run { o.nothing = true; }
                else if self.paused { self.paused = false; self.go(&mut o); }
                else { self.paused = true; o.pos = Pos::Save; o.pause = true; }
            }
            Ev::Move => if self.run {
                o.pause = true; o.pos = Pos::Clear; o.timer = Timer::Start;
                self.moved = true; self.paused = false;
            },
            Ev::DebounceFired => if self.run && self.holders == 0 && !self.paused { self.go(&mut o); },
            Ev::Continue { playing } => if self.run {
                if self.paused { self.paused = false; self.go(&mut o); }
                else if self.holders != 0 || !playing { self.holders = 0; self.go(&mut o); }
            },
            Ev::ReadStart => {
                self.run = true; self.paused = false; self.moved = false; self.stale_since = None;
                if self.holders != 0 { o.pause = true; }
            }
            Ev::RunGone => { *self = Hold { holders: if self.run { 0 } else { self.holders }, ..Hold::default() }; }
            Ev::Watch { now, actor_live, voice_live } => {
                let stale = (self.holders & ACTOR != 0 && !actor_live) || (self.holders & VOICE != 0 && !voice_live);
                if self.run && stale {
                    let since = *self.stale_since.get_or_insert(now);
                    if now.saturating_sub(since) > STALE_MS {
                        o.stale = self.holders;
                        self.holders = 0;
                        self.stale_since = None;
                        if !self.paused { self.go(&mut o); }
                    }
                } else { self.stale_since = None; }
            }
        }
        o
    }
}
