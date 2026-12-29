//! Playback and dictation policy of the web app (`v2/app.mjs` `mayPlay`, `resumeAfterPause`, `maybeAutoplay`, the hold-for-speech check; `v2/dictation.mjs`), as pure functions of what the shell observed.
//! The shell reads its DOM, recorder and timers into `Ctx`, asks, and does exactly what comes back.
//! Guarantees (tests in `tests/app_policy.rs`):
//! - nothing starts while a prompt is made or spoken, an input session is open or the human dictates; background speech holds only the start of a new message, never the next chunk of one being read (a play tap overrides it)
//! - a pause by the human holds until they resume: no gate lets playback go on by itself (`UserHold`)
//! - a dictation never sends with a clip missing: a failed clip keeps the draft and offers a retry
//! - playback that dictation paused is resumed after it, not restarted by autoplay

/// What the shell observed. `mic_quiet_ms`: since the microphone last heard speech; `sound_left_ms`: what a chime has left.
#[derive(Default, Clone, Copy, Debug)]
pub struct Ctx {
    pub user_hold: bool,
    pub session_open: bool,
    pub speaking: bool,
    pub dictating: bool,
    pub saying: bool,
    pub tap_force: bool,
    pub mid_message: bool,
    pub replacing: bool,
    pub autoplay: bool,
    pub has_thread: bool,
    pub idle: bool,
    pub paused: bool,
    pub paused_across_swap: bool,
    pub mic_quiet_ms: u64,
    pub sound_left_ms: u64,
}

/// Quiet the microphone must have been before playback may start (playback never starts while the human is talking).
pub const PLAY_QUIET_MS: u64 = 800;
/// Look again after this long while something still blocks.
pub const RECHECK_MS: u64 = 250;
/// A chime with less than this left is waited for; a longer one is not (it is a waiting sound, not a chime).
pub const CHIME_WAIT_MAX_MS: u64 = 3000;
const CHIME_SLACK_MS: u64 = 60;

#[derive(Debug, PartialEq, Eq)]
pub enum Gate { Go, No, Recheck(u64) }

/// May message audio start (the player's `may_play`)?
pub fn may_play(c: &Ctx) -> bool {
    !c.saying && !c.session_open && !c.dictating && (c.tap_force || c.mid_message || !c.speaking)
}

fn chime(c: &Ctx) -> Option<Gate> { (c.sound_left_ms > 0 && c.sound_left_ms < CHIME_WAIT_MAX_MS).then(|| Gate::Recheck(c.sound_left_ms + CHIME_SLACK_MS)) }

/// After a pause (a tap, a voice session or dictation ended): continue what was paused.
pub fn resume_gate(c: &Ctx) -> Gate {
    if c.user_hold { return Gate::No; }
    if c.session_open || c.speaking || c.mic_quiet_ms < PLAY_QUIET_MS { return Gate::Recheck(RECHECK_MS); }
    chime(c).unwrap_or(Gate::Go)
}

/// Should autoplay look for something to read now?
pub fn autoplay_gate(c: &Ctx) -> Gate {
    if c.paused_across_swap { return Gate::No; }
    if let Some(g) = chime(c) { return g; }
    if c.replacing { return Gate::No; }
    if c.autoplay && c.has_thread && c.idle && !c.speaking && c.mic_quiet_ms < PLAY_QUIET_MS { return Gate::Recheck(RECHECK_MS); }
    if !c.autoplay || !c.has_thread || c.speaking || !c.idle { return Gate::No; }
    Gate::Go
}

/// Reading was held at its start because of background speech (so that reading does not stay stopped): it continues once that speech is over. Only an open input session or dictation mutes it.
pub fn hold_over(c: &Ctx) -> bool {
    c.paused && !c.user_hold && c.autoplay && !c.session_open && !c.dictating && !c.speaking && c.mic_quiet_ms >= PLAY_QUIET_MS
}

// ---- after a switch ----

/// What plays after the human switches threads (DESIGN migration step 5). 🧑 "(1) resume where you stopped listening;
/// (2) otherwise autoplay the unread messages; (3) otherwise say 'nothing new'"): one rule for the web and nvim.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum After { Quiet, Resume, Unread, NothingNew,
    /// Autoplay is off: nothing plays, and the human is told that something would (`Held`) or that nothing is new (`NothingHeld`). A switch is never silent without a reason.
    Held, NothingHeld }

/// `blocked`: a voice session, a reply or dictation is open (nothing starts; the end of it asks again). `resume`: the core keeps a reading of this thread
/// cut off before (`nav.rs` `resume`). `unread`: messages from others not yet heard.
pub fn after_switch(autoplay: bool, blocked: bool, resume: bool, unread: bool) -> After {
    if blocked { After::Quiet } else if !autoplay { if resume || unread { After::Held } else { After::NothingHeld } } else if resume { After::Resume } else if unread { After::Unread } else { After::NothingNew }
}

/// What a new agent message in the thread shown does (DESIGN migration step 5, items 8 and 15), one rule for the web and nvim.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Arrival {
    /// stays unread; nothing plays
    Nothing,
    /// nothing in it to hear: read it
    Heard,
    /// stays unread now; the end of the speech, session or dictation asks again (autoplay)
    Later,
    /// audio is locked: show "tap to listen"
    Banner,
    /// a reading of this thread runs: add it to that reading
    Append,
    /// start a reading (the core picks what: `nav.rs` "A")
    Start,
}
/// `here_running`: a reading of this thread is playing, loading or paused. `other_manual`: a reading of another thread the human started runs (nvim keeps one across threads).
/// `blocked`: a voice session, reply, dictation or command mode is open. `unlocked`: the shell may start audio (a browser's autoplay lock).
#[derive(Debug, Default, Clone, Copy)]
pub struct ArrivalCtx { pub has_items: bool, pub speaking: bool, pub blocked: bool, pub autoplay: bool, pub here_running: bool, pub other_manual: bool, pub unlocked: bool }
pub fn arrival(c: &ArrivalCtx) -> Arrival {
    if !c.has_items { Arrival::Heard }
    else if c.speaking || c.blocked { Arrival::Later }
    else if c.here_running { if c.unlocked { Arrival::Append } else { Arrival::Banner } }
    else if !c.autoplay || c.other_manual { Arrival::Nothing }
    else if !c.unlocked { Arrival::Banner }
    else { Arrival::Start }
}

/// What a start-word clip (standby) with no on-device keyword does (web `voicecontrol.mjs` `transcribe`). The server checks a short clip (0.3 to 3 s of speech,
/// at most `START_CHECKS_PER_MIN` a minute: the spotter misses the word during playback, which makes command mode hard to open).
/// The echo of our own waiting sound (short and quiet, about 350 ms at peak 0.3, heard as a stray word) must not spend the checks of the minute,
/// or the human's own clips after it are dropped untranscribed and their input is lost.
/// A clip recorded while the waiting sound plays is not checked when it looks like that echo: quiet (`peak`, the recorder's normalized peak, below `ECHO_PEAK`)
/// and short (under `ECHO_SPEECH_MS`). The human's own speech over the waiting sound must still be checked:
/// only the echo's level and length tell it apart.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum StartClip { Upload, Check, Drop }
pub const START_CHECKS_PER_MIN: u32 = 6;
/// The waiting sound's echo is quiet and short (measured: a peak of about 0.3 and about 0.3 s of speech).
pub const ECHO_PEAK: f64 = 0.35;
pub const ECHO_SPEECH_MS: u64 = 450;
pub fn start_clip(no_hit: bool, speech_ms: u64, checks_last_min: u32, waiting_sound: bool, empty_grace: bool, peak: f64) -> StartClip {
    if !no_hit { return StartClip::Upload; }
    let echo_like = waiting_sound && peak < ECHO_PEAK && speech_ms < ECHO_SPEECH_MS;
    if !echo_like && (300..=3000).contains(&speech_ms) && checks_last_min < START_CHECKS_PER_MIN { return StartClip::Check; }
    if empty_grace { StartClip::Upload } else { StartClip::Drop }
}

// ---- dictation ----

pub const CLIP_TRIES: u32 = 12;
/// Wait before the next try of a clip's transcription after `failed` failures so far (1, 2, ...): 1 s more each time up to 8 s; `None` once `CLIP_TRIES` tries have failed.
pub fn clip_retry_ms(failed: u32) -> Option<u64> { (failed < CLIP_TRIES).then(|| (1000 * failed as u64).min(8000)) }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Clip { Pending, Done, Failed }

/// The draft while dictating: what was typed before, then each finished clip's text, `…` while one is pending.
pub fn draft_text(base: &str, parts: &[(Clip, &str)]) -> String {
    let mut v: Vec<&str> = vec![base.trim()];
    v.extend(parts.iter().filter(|p| p.0 == Clip::Done).map(|p| p.1));
    let joined = v.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    if parts.iter().any(|p| p.0 == Clip::Pending) { joined + " …" } else { joined }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Then { Resume, Autoplay, Nothing }

/// What the dictation did when it began: reading is paused when it was playing or loading, and resumed afterwards, else autoplay looks again.
pub fn after_dictation(was_playing: bool) -> Then { if was_playing { Then::Resume } else { Then::Autoplay } }

#[derive(Debug, PartialEq, Eq)]
pub enum Finish {
    /// Not yet: still recording, or a clip is being transcribed.
    Wait,
    Done { offer_retry: bool, send: bool, then: Then },
}

/// The dictation stopped (`stopping`) and clips may still be pending: finished when none is. It sends the draft only when asked to, when it has text, and when no clip failed.
pub fn finish(stopping: bool, parts: &[Clip], send_after: bool, draft_has_text: bool, was_playing: bool) -> Finish {
    if !stopping || parts.contains(&Clip::Pending) { return Finish::Wait; }
    let failed = parts.contains(&Clip::Failed);
    Finish::Done { offer_retry: failed, send: send_after && draft_has_text && !failed, then: after_dictation(was_playing) }
}

/// "Send" while dictating goes at once: nothing to send (no text, no clip) resumes what was paused, else the send is done and the same follows.
pub fn send_now(has_content: bool, was_playing: bool) -> Then { if has_content { after_dictation(was_playing) } else if was_playing { Then::Resume } else { Then::Nothing } }
