//! The play/pause tap machine and the resume on reconnect (DESIGN "Redesign: one owner per state", migration step 4; items 13 and 16 of "Behavior still in the shells").
//! Before, the web kept it in `app.mjs` (`togglePlay`, the feed tap, the media keys, `holdPlayback`, the reconnect handler) with its own `userHold` and `tapForce`.
//! The shell reports the tap with what it sees (player status, input session, connection) and carries out the one `Act` returned; it keeps no hold of its own and asks
//! `user_hold` / `tap_force` for the gates of `app.rs`.
//! Rules (each was a web rule, kept):
//! - a play tap, also one on a message in the feed, is refused during an input session (or dictation): the session holds the reading
//! - a tap while audio loads is idempotent: within `REPEAT_MS` of the last play tap it only says "loading"; later it pauses; offline it says "waiting for the connection" and keeps waiting
//! - a tap after an error retries, at most once per `REPEAT_MS`
//! - pausing (tap, feed tap, media pause, spoken "pause") holds: nothing autoplays or resumes by itself (not even on reconnect) until a play tap, "resume" or a reading starts
//! - a play tap overrides background speech until the next input session opens (`tap_force`)
//! - the connection coming back resumes what the outage stopped (retry an error, resume a pause or a cut-off reading), unless the human holds it

pub const REPEAT_MS: u64 = 1500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status { Idle, Loading, Playing, Paused, Error, Blocked }

/// What the shell sees when the human taps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen { pub status: Status, pub input_open: bool, pub online: bool, pub browser_online: bool, pub paused_across_swap: bool }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ev {
    /// The play button, the space key, a media play while not paused.
    Tap(Seen),
    /// A tap on the feed: `on_sentence` (a spoken sentence of an agent message), `sentence_is_now` (the one playing), `on_message` (an agent message).
    FeedTap { seen: Seen, on_sentence: bool, sentence_is_now: bool, on_message: bool },
    /// The media session's pause key (lock screen, headphones).
    MediaPause,
    /// The media session's play key.
    MediaPlay(Seen),
    /// A spoken "pause" (true) or "resume"/"play" (false).
    Hold(bool),
    /// A chunk started playing.
    Started,
    /// An input session is open (the play tap's override ends).
    InputOpen,
    /// The connection is live again after an outage, with the player in `status`.
    Reconnected(Status),
    /// A swapped-in build carries the hold of the one before.
    Restore { hold: bool },
}

/// What the shell does; at most one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Act {
    #[default]
    Nothing,
    /// Refused: an input session holds the reading (flash ✕, say so).
    HeldByInput,
    /// Pause the player (flash ❚❚).
    Pause,
    /// Resume the paused player (flash ▶).
    Resume,
    /// Resume through the gates (`resumeAfterPause`): a paused chunk, or the reading a swap or a drop cut off.
    ResumeGated,
    /// Retry the failed audio.
    Retry,
    /// Start reading the thread: the first unread message, else the last one.
    PlayThread,
    /// Play the tapped message from its start.
    PlayTapped,
    /// Read from the tapped sentence.
    Seek,
    /// Say the audio is still loading; nothing changes.
    SayLoading,
    /// Say it waits for the connection; nothing changes.
    SayWaitConn,
    /// Say it is still loading after an error; nothing changes.
    SayStillLoading,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Tap { hold: bool, force: bool, last_play: Option<u64>, last_error: Option<u64> }

impl Tap {
    pub fn new() -> Self { Self::default() }
    /// The human holds the reading: nothing resumes or autoplays by itself.
    pub fn user_hold(&self) -> bool { self.hold }
    /// A play tap overrides background speech (until the next input session).
    pub fn tap_force(&self) -> bool { self.force }

    fn recent(t: Option<u64>, now: u64) -> bool { t.is_some_and(|t| now.saturating_sub(t) < REPEAT_MS) }
    fn pause(&mut self) -> Act { self.hold = true; self.force = false; Act::Pause }

    pub fn step(&mut self, ev: Ev, now: u64) -> Act {
        match ev {
            Ev::Tap(s) | Ev::MediaPlay(s) if matches!(ev, Ev::MediaPlay(_)) && s.status == Status::Paused => { self.hold = false; Act::ResumeGated }
            Ev::Tap(s) | Ev::MediaPlay(s) => self.tap(s, now),
            Ev::FeedTap { seen, on_sentence, sentence_is_now, on_message } => {
                let other = on_sentence && on_message && !sentence_is_now;   // a different sentence still seeks
                if matches!(seen.status, Status::Playing | Status::Loading) && !other { return self.pause(); }
                // 🧑 2026-12-23 "if I have auto play off and voice control on, it still plays. Okay. When I exit input mode": a touch on a message while speaking queued it, and it played after the input
                if seen.input_open { return if on_message || seen.status == Status::Paused { Act::HeldByInput } else { Act::Nothing }; }
                if on_sentence && on_message { return Act::Seek; }
                if seen.status == Status::Paused { self.hold = false; return Act::ResumeGated; }
                if on_message { Act::PlayTapped } else { Act::Nothing }
            }
            Ev::MediaPause => self.pause(),
            Ev::Hold(on) => { self.hold = on; if on { self.force = false; } Act::Nothing }
            Ev::Started => { self.hold = false; Act::Nothing }
            Ev::InputOpen => { self.force = false; Act::Nothing }
            Ev::Reconnected(st) => {
                if self.hold { return Act::Nothing; }
                match st { Status::Error | Status::Blocked => Act::Retry, Status::Paused | Status::Idle => Act::ResumeGated, _ => Act::Nothing }
            }
            Ev::Restore { hold } => { self.hold = hold; Act::Nothing }
        }
    }

    fn tap(&mut self, s: Seen, now: u64) -> Act {
        if s.input_open { return Act::HeldByInput; }
        if s.status != Status::Playing { self.force = true; self.hold = false; } else { self.force = false; }
        if s.status == Status::Loading {
            if !s.online { return Act::SayWaitConn; }
            if Self::recent(self.last_play, now) { self.last_play = Some(now); return if s.browser_online { Act::SayLoading } else { Act::SayWaitConn }; }
            return self.pause();
        }
        self.last_play = Some(now);
        match s.status {
            Status::Playing => { self.hold = true; Act::Pause }
            Status::Paused => Act::Resume,
            Status::Error | Status::Blocked => {
                if Self::recent(self.last_error, now) { return if s.browser_online { Act::SayStillLoading } else { Act::SayWaitConn }; }
                self.last_error = Some(now);
                Act::Retry
            }
            _ if s.paused_across_swap => Act::ResumeGated,
            _ => Act::PlayThread,
        }
    }
}
