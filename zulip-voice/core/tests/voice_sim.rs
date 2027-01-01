//! Simulation of voice control: a fake shell (timers, sounds that take time, reading, thread switches) around `voice::Core`.
//! Scripted scenarios (one per bug of the week), replays of real log excerpts (`tests/traces/*.trace`), and seeded fuzzing.
//! The shell checks the invariants on every action: never two sounds at once, never a sound over reading, one send per session,
//! no control word in a sent text, reading never started inside a session, and (once calm) reading not stuck held with no session open.
//! Also: the Verus-checked reply ledger agrees with the session; every dictated word ends up exactly once (`fuzz_dictated_words_end_up_once`);
//! the flaky-race class of the e2e runs (a polling shell, a reload mid-utterance, the announce and thread change of a switch in either order) is explored by seed.
//! `SIM_RUNS=N`, `SIM_SEED=S` as in the other simulations; the fuzz runs here also take `SIM_FROM=S`.
use voice_core::grammar::{after_start, has_cancel_word, is_command_word, sounds_like, Topic};
use voice_core::voice::{ConnState, Act, Cfg, Core, Earcon, Ev, Kw, Sound, Tap, Timer};

const TIMERS: [Timer; 9] = [Timer::Empty, Timer::End, Timer::Command, Timer::Choice, Timer::Verify, Timer::Pulse, Timer::PlayAck, Timer::Replace, Timer::Loading];
/// The longest an open session stays silent with nothing else playing: the beat is every 5 s, a `verifying` moment adds a little.
const BEAT_GAP_MS: u64 = 9000;
const EARCON_MS: u64 = 300;
const SAY_MS: u64 = 1500;
const SWITCH_MS: u64 = 400;
/// A tone may wait this long for a sound the control word stopped, or one that has to end first.
const OWED_MS: u64 = 2500;

struct Env {
    beat_since: Option<u64>, swap: bool, core: Core, now: u64, timers: [Option<u64>; 9], sound: Option<(u64, u64)>, later: Vec<(u64, Ev)>,
    playing: bool, content: bool, msg: u64, sent: Vec<String>, acts: Vec<(u64, Act)>, draft: String,
    opens: u32, ends: u32, was_open: bool, utt: u64, redirect: bool, errs: Vec<String>, mode: voice_core::mode::Mode, opened: u64,
    /// The human's speech as the shell reports it: utterance -> onset ms, until its transcript (or failure) arrives; and typing/dictating by hand.
    heard: std::collections::BTreeMap<u64, u64>, typing: bool,
    /// Speech the session could count: the time of the latest partial of plain words (no control word) since the last session ended, and the utterance ids already used up.
    spoke_ms: Option<u64>, used_utt: u64,
    /// The latest text of each utterance, and a snapshot of it taken when a reply was sent: no session may open from text a send already used.
    texts: std::collections::BTreeMap<u64, String>, used: std::collections::BTreeMap<u64, String>, touched: std::collections::BTreeSet<u64>, opened_by: std::collections::BTreeMap<(u64, String), u64>, evn: u64, last_sent: Option<(String, u64)>,
    /// Utterances whose audio went with a reply, per send that had some.
    audio: Vec<Vec<u64>>,
    /// Onset time of each utterance, and when the end word was last heard on the device during a session: speech that began after it is not part of the reply that send carries (seed 2360).
    onset_at: std::collections::BTreeMap<u64, u64>, end_kw: Option<u64>,
    /// Guarantees: when the last urgent notice sounded; a switch since the last keyword (no command earcon may follow it); a delivered-twice final is being replayed (it must change nothing).
    /// Guarantee: utterances whose clip was cut and whose transcript is not back: they never count as speech.
    clipped: std::collections::BTreeSet<u64>,
    /// Guarantee: reading never stays stuck. Plays the shell ignores (it has nothing it can start), and since when the core believes a reading plays that does not.
    want_on: bool, deaf: u32, stuck_since: Option<u64>,
    /// Guarantee: a deleted message never leaves reading silent while unread messages remain. Since when the message being read is gone and nothing reads (calm time only).
    gap_since: Option<u64>,
    /// The thread shown when the end word was heard in the open reply, and where each reply went.
    end_thread: Option<String>, sent_to: Vec<String>,
    /// The threads of the replies that wait for their last words, in the order they were said (`None`: not known); the one of the reply being sent now.
    late_threads: std::collections::VecDeque<Option<String>>, late_goes: Option<Option<String>>,
    last_urgent_snd: Option<u64>, shown_thread: String, text_thread: Option<String>, switched: bool, dup: bool, sent_hi: u64,
    /// Guarantee: after an end, no new session opens without a start keyword. Whether a start or command word (spotted or in a transcript) came since the last session ended.
    start_seen: bool,
    /// The compose box as the web shell keeps it (`voicecontrol.mjs`): before a step with no session open the box becomes the base; `Act::Draft` shows the dictated text after
    /// the base (empty: the base alone); `Act::Send` sends the base with the text and empties the box. `kept`: bases that went out with a send. Text in the box is not lost.
    kept: Vec<String>, base: String, dict: String,
    /// A shell that learns of its player's state only by polling it (nvim `handsfree.watch`, every `POLL_MS`): Play starts the player and nothing is reported until the poll.
    /// `run`: the reading the player holds (a new one on `ReadFrom`, a jump, or a switch that resumes the thread at once); `was_*`: what the last poll saw.
    /// When the shell last looked at its player.
    polled_at: u64,
    poll: Option<Poll>, run: u64, was_playing: bool, was_run: u64, had_content: bool, prng: u64,
    /// Guarantee (nvim_zulip 54390bc): since when a reading plays that the core does not know of (nothing could pause it).
    unknown_since: Option<u64>, overlap_since: Option<u64>,
    /// Guarantee (start and end notification sounds are always played): the tone owed for a session that opened (since when), or for one that ended (`None`: any answer).
    owed: Option<(Option<Earcon>, u64)>, done_told: bool, owed_say: bool,
    /// A stopped sound ends up to this long after its stop, as a real player does (nvim about 40 ms, the web up to 10).
    stop_lag: u64,
}
/// How the polling shell tells a reading start.
#[derive(Clone, Copy, PartialEq)]
enum Poll {
    /// nvim_zulip after 54390bc: a reading that replaced the one playing between two polls is a new start (`ChunkEnded`, then `ChunkStarted`).
    Run,
    /// Before 54390bc: only a change of playing / not playing was reported.
    Edge,
    /// 54390bc as it was: what the poll saw stays its memory even when the core paused the player since (in its answer to the poll, or for any sound), so a chunk
    /// that played again before the next poll looked unchanged and was never reported.
    Stale,
}
const POLL_MS: u64 = 250;

impl Env {
    fn new(cfg: Cfg, topics: &[&str]) -> Env {
        let mut e = Env { polled_at: 1000, late_threads: Default::default(), late_goes: None, audio: vec![], owed: None, done_told: false, owed_say: false, stop_lag: 0, swap: false, start_seen: true, gap_since: None, beat_since: None, core: Core::new(), now: 1000, timers: [None; 9], sound: None, later: vec![], playing: false, content: false, msg: 0, sent: vec![], acts: vec![], draft: String::new(), opens: 0, ends: 0, was_open: false, utt: 0, redirect: false, errs: vec![], mode: voice_core::mode::Mode::Standby, opened: 0, heard: Default::default(), typing: false, spoke_ms: None, used_utt: 0, texts: Default::default(), used: Default::default(), touched: Default::default(), opened_by: Default::default(), evn: 0, last_sent: None, onset_at: Default::default(), clipped: Default::default(), want_on: false, deaf: 0, stuck_since: None, end_kw: None, end_thread: None, sent_to: vec![], last_urgent_snd: None, switched: false, dup: false, sent_hi: 0, shown_thread: String::new(), text_thread: None, kept: vec![], base: String::new(), dict: String::new(), poll: None, run: 0, was_playing: false, was_run: 0, had_content: false, prng: 0x9E37_79B9_7F4A_7C15, unknown_since: None, overlap_since: None };
        e.ev(Ev::Config(cfg));
        e.ev(Ev::Topics(topics.iter().enumerate().map(|(i, n)| Topic { name: n.to_string(), max_id: i as u64, ..Default::default() }).collect()));
        e.ev(Ev::VoiceOn(true));
        e
    }
    /// Nothing the human or a sound does holds reading back (the deleted-message wait counts only such time).
    fn calm(&self) -> bool { !self.core.session_open() && !self.core.suspended() && !self.core.held() && !self.core.speaking() && !self.typing && self.sound.is_none() && !self.core.sound_busy() && self.deaf == 0 && self.content }
    fn err(&mut self, m: String) { self.errs.push(format!("t={} {m}", self.now)); }
    fn ev(&mut self, ev: Ev) {
        if let Ev::MessageDeleted { chunk: Some(_), .. } = &ev { self.gap_since = Some(self.now); if self.poll == Some(Poll::Run) { self.was_playing = false; } }   // the core takes it as the reading stopped
        if let Ev::Onset { utt } = &ev { self.onset_at.insert(*utt, self.now); self.clipped.remove(utt); }
        if let Ev::ClipEnd { utt } = &ev { self.clipped.insert(*utt); }
        if let Ev::Final { utt, .. } | Ev::Failed { utt } | Ev::Unheard { utt } = &ev { self.clipped.remove(utt); }
        if matches!(ev, Ev::Keyword { .. } | Ev::Onset { .. } | Ev::Partial { .. } | Ev::Final { .. }) { self.switched = false; }
        if let Ev::Keyword { word: Kw::Tomato, .. } = &ev { self.end_kw = self.core.session_open().then_some(self.now); if self.core.session_open() && !self.core.in_command() && !self.core.verifying() { self.end_thread = Some(self.shown_thread.clone()); } }
        if let Ev::Tap(Tap::SendDraft) = &ev { self.end_thread = None; }
        if let Ev::Partial { utt, text } = &ev {
            let plain = |w: &str| !(sounds_like("tomato", &[w]) || sounds_like("attention", &[w]) || is_command_word(w, "potato") || has_cancel_word(w, "tornado"));
            let words: Vec<&str> = text.split_whitespace().collect();
            if *utt > self.used_utt && self.core.session_open() && !self.core.in_command() && !words.is_empty() && words.iter().all(|w| plain(w)) && !self.typing { self.spoke_ms = Some(self.now); }
        }
        if let Ev::VoiceOn(on) = &ev { self.want_on = *on; }
        if let Ev::VoiceOn(_) = &ev { self.used_utt = 0; self.sent_hi = 0; self.spoke_ms = None; self.utt = 0; self.heard.clear(); self.onset_at.clear(); self.end_kw = None; self.texts.clear(); self.used.clear(); self.opened_by.clear(); }
        match &ev { Ev::Onset { utt } => { if !self.typing && !(self.core.suspended() && !self.core.session_open()) { self.heard.insert(*utt, self.now); } } Ev::Final { utt, .. } | Ev::Failed { utt } | Ev::Unheard { utt } => { self.heard.remove(utt); } Ev::Dictating(d) => self.typing = *d, _ => {} }
        // the web shell keeps a box per thread: in another thread the reply's text is not in the box until the core draws it there (`Act::Draft`)
        if let Ev::ThreadChanged { name, .. } = &ev { if *name != self.shown_thread && self.core.session_open() { self.dict.clear(); } self.shown_thread = name.clone(); }
        let mut q = vec![ev];
        self.evn += 1;
        while let Some(ev) = q.pop() {
            let trigger = match &ev { Ev::Partial { utt, text } | Ev::Final { utt, text, .. } => { let t = voice_core::grammar::normalize(text); self.texts.insert(*utt, t.clone()); if self.core.session_open() { self.touched.insert(*utt); } Some((*utt, t)) } _ => None };
            let ev_start = match &ev { Ev::Keyword { word: Kw::Attention | Kw::Potato, .. } => true, Ev::Partial { text, .. } | Ev::Final { text, .. } | Ev::Segment { text, .. } => text.split_whitespace().any(|w| sounds_like("attention", &[w]) || is_command_word(w, "potato")), _ => false };
            if ev_start { self.start_seen = true; }
            let by_timeout = matches!(ev, Ev::TimerFired(voice_core::voice::Timer::Empty));   // designed: speech within GRACE_MS of an empty session's timeout is the reply (`standby_final`)
            if !self.core.session_open() { self.base = self.compose_box(); self.dict.clear(); }
            // the draft of a reply that is over (sent by hand, cancelled) says nothing about the next one, which may be audio only and never have a draft
            if !self.core.session_open() && !self.core.reply_unfinished() { self.text_thread = None; }
            let (from, n0, by_hand) = (self.acts.len(), self.core.sessions_opened(), matches!(ev, Ev::Tap(_)));
            let was_cmd = self.core.in_command();
            if matches!(ev, Ev::Onset { .. }) && self.owed_say { self.owed = None; }   // a spoken answer to a command gives way to the human's speech; tones do not
            // Guarantee (the large model runs only for input and command mode): while the core wants no text, a transcript without a start or command word changes nothing
            let unwanted = !ev_start && !self.typing && !self.core.wants_text(self.now) && match &ev { Ev::Partial { text, .. } | Ev::Final { text, .. } => !voice_core::grammar::is_command_alone(text, "potato") && ["attention", "pause"].iter().all(|w| after_start(text, w).is_none()), _ => false };   // ("Poor." alone is the command word misheard, "Paws, ..." the start word "pause" of an old log)
            let acts = self.core.step(ev, self.now);
            if unwanted && (self.core.sessions_opened() != n0 || acts.iter().any(|a| match a { Act::Send(..) | Act::SendLate { .. } | Act::SwitchThread(_) => true, Act::Draft(t) => !t.is_empty(), _ => false })) {
                self.err(format!("a transcript mattered while the core wanted no text: {acts:?}"));
            }
            let reopened_now = self.core.sessions_opened() != n0 && self.core.session_open();
            for a in acts { self.apply(a, &mut q); }
            // Guarantee: one queue owns all audio; message chunks count too: after every step a sound (the waiting ringback aside) and a chunk never play together
            // (a polling shell's player may start a chunk by itself; the core hears of it at the next poll and pauses it then: overlaps up to one poll are the shell's)
            if self.playing && self.sound.is_some_and(|(id, _)| !self.acts.iter().any(|(_, a)| matches!(a, Act::Sound { id: i, sound: Sound::Waiting } if *i == id))) {
                let since = *self.overlap_since.get_or_insert(self.now);
                if self.poll.is_none() || self.now.saturating_sub(since) > POLL_MS + 50 { self.err("a chunk plays over a sound (two audio streams at once)".into()); }
            } else { self.overlap_since = None; }
            // Guarantee (#537): the state saves and loads back whole; with `swap` the core is replaced by its own restored copy whenever no sound is queued or playing, and nothing may change
            let snap = self.core.save();
            match Core::load(&snap, self.now) {
                Some((c2, _)) => { if c2.save() != snap { self.err("save then load lost state".into()); } if self.swap && !self.core.sound_busy() && self.sound.is_none() { self.core = c2; } }
                None => self.err("a saved state was refused".into()),
            }
            // Guarantee: voice control never turns off by itself (a lost microphone included): only `VoiceOn` changes it
            if self.core.voice_on() != self.want_on { self.err("voice control changed without VoiceOn".into()); }
            let open = self.core.session_open();
            // Guarantee: the Verus-checked reply ledger (`reply.rs`) is the session's: every open, end, cancel, restore and close went through it
            let l = self.core.ledger();
            if l.open != open || l.n != self.core.sessions_opened() || l.verifying != self.core.verifying() { self.err(format!("the reply ledger disagrees with the session: {l:?}, open {open}, opened {}, verifying {}", self.core.sessions_opened(), self.core.verifying())); }
            if open && !self.was_open && !self.start_seen { self.err("a session opened after an end without a start keyword".into()); }
            if !open && self.was_open { self.start_seen = ev_start || by_timeout; }
            if reopened_now { self.owed_say = false; self.owed = Some((Some(if self.core.in_command() { Earcon::Command } else { Earcon::Ready }), self.now)); }
            // (the end tone may come at the spotted end word, before the reply goes)
            if !open && self.was_open && !self.done_told && !by_hand { self.owed = Some((None, self.now)); self.owed_say = was_cmd; }
            if reopened_now || (!open && self.was_open) { self.done_told = false; }
            if self.switched || self.typing || !self.core.voice_on() || self.core.suspended() { self.owed = None; }
            for i in from..self.acts.len() { if let Act::Sound { sound: Sound::Earcon(Earcon::Done), .. } = &self.acts[i].1 { self.done_told = open; } if let Act::Sound { sound, .. } = &self.acts[i].1 { if self.owed.as_ref().is_some_and(|o| match &o.0 { Some(k) => matches!(sound, Sound::Earcon(e) if e == k), None => !matches!(sound, Sound::Waiting | Sound::Urgent(..)) }) { self.owed = None; } } }
            if open && !self.was_open { self.opens += 1; if let Some((u, t)) = &trigger { if !self.core.in_command() && self.used.get(u) == Some(t) {
                    // text a send already used opens nothing, unless it has a start word after its last end word (the tail is new speech)
                    let ws: Vec<&str> = t.split(' ').collect();
                    let last_end = ws.iter().position(|w| sounds_like("tomato", &[*w]) || w.contains("草莓"));   // the first end word ends the reply: a start word after it opens the next
                    let tail_starts = last_end.is_some_and(|i| ws[i + 1..].iter().any(|w| sounds_like("attention", &[*w]) || is_command_word(w, "potato")));
                    if !tail_starts { self.err(format!("a session opened from utterance {u}, whose text a send already used: {t:?}")); }
                } } }
            if !open && self.was_open { self.ends += 1; self.used_utt = self.utt; }
            if !self.core.verifying() { self.end_thread = None; }
            self.was_open = open;
            let m = self.core.mode();
            let reopened = self.core.sessions_opened() != self.opened;
            self.opened = self.core.sessions_opened();
            if !reopened && m != self.mode && self.mode != voice_core::mode::Mode::Standby && m != voice_core::mode::Mode::Standby { self.err(format!("mode went {:?} -> {m:?}", self.mode)); }
            if (m == voice_core::mode::Mode::Standby) == open { self.err(format!("mode {m:?} with session_open {open}")); }
            self.mode = m;
            if self.gap_since.is_some() && !self.calm() { self.gap_since = Some(self.now); }
            // guarantee: noise never holds reading beyond its speech: once every utterance the core waits for has had its clip cut, nobody is speaking, whatever the transcripts take
            if !open && self.core.speaking() && self.core.pending_utts().iter().all(|u| self.clipped.contains(u)) { self.err("reading held for speech whose clip was already cut".into()); }
        }
    }
    fn apply(&mut self, a: Act, q: &mut Vec<Ev>) {
        self.acts.push((self.now, a.clone()));
        // Guarantee: a final delivered twice changes nothing (idempotent commands: one send per session, a command runs once per line)
        if self.dup && matches!(a, Act::Send(..) | Act::SwitchThread(_) | Act::SwitchBack | Act::SwitchNext(_) | Act::Navigate(_) | Act::UploadLog | Act::Autoplay(_)) { self.err(format!("a repeated final repeated an effect ({a:?})")); }
        if matches!(a, Act::SwitchThread(_) | Act::SwitchBack | Act::SwitchNext(_)) { self.switched = true; }
        if matches!(a, Act::CaptureFrom(_)) { self.switched = false; }   // the command word opens a new session after the switch it set free (seed 10307): its earcon is that session's own
        // Guarantee: a switch never plays the command earcon (the announce is the cue)
        if let Act::Sound { sound: Sound::Earcon(voice_core::voice::Earcon::Command), .. } = &a { if self.switched { self.err("a switch played the command earcon".into()); } }
        // Guarantee: one urgent notice per burst
        if let Act::Sound { sound: Sound::Urgent(..), .. } = &a {
            if self.last_urgent_snd.is_some_and(|t| self.now.saturating_sub(t) < voice_core::voice::URGENT_GAP_MS) { self.err("a second urgent notice inside the burst gap".into()); }
            self.last_urgent_snd = Some(self.now);
        }
        match a {
            Act::Play | Act::ReadFrom { .. } => {
                if let Act::ReadFrom { chunk, .. } = a { if chunk > 4 { self.err(format!("reading resumed at chunk {chunk}, past the chunk reached")); } }
                self.stuck_since = None;   // each ask restarts the wait for its answer
                // a polling shell answers every ask at its next poll, also when its player already played (else the core's wait for `ChunkStarted` runs out while it plays)
                if self.poll == Some(Poll::Run) { self.was_playing = false; }
                if self.core.session_open() && !matches!(self.acts.iter().rev().nth(1), Some((_, Act::Navigate(_)))) && self.core.in_command() { self.err("Play inside a command session".into()); }
                if self.deaf > 0 { self.deaf -= 1; } else if self.content && !self.playing { if self.sound_over_reading() { self.err("reading started over a sound".into()); } self.playing = true; if self.poll.is_some() { if matches!(a, Act::ReadFrom { .. }) { self.run += 1; } } else { q.push(Ev::ChunkStarted); } }
            }
            Act::Navigate(_) => { if self.poll == Some(Poll::Run) { self.was_playing = false; } if self.content { if self.sound_over_reading() { self.err("navigation started reading over a sound".into()); } if self.poll.is_some() { self.run += 1; } else if !self.playing { q.push(Ev::ChunkStarted); } self.playing = true; } }
            // a polling shell's core now knows nothing plays: the next poll that sees the player play reports a start (nvim_zulip; `Poll::Stale` before)
            Act::Pause => { self.playing = false; if self.poll == Some(Poll::Run) { self.was_playing = false; } }
            Act::Sound { id, ref sound } => {
                // the one rule for unsolicited sound: never while the human speaks (an onset younger than the core's stale limit) or types, never in a session
                if matches!(sound, Sound::Urgent(..)) {
                    let window = if self.core.noisy_room() { voice_core::voice::NOISY_SPEAKING_MS } else { voice_core::voice::PENDING_MAX_MS };   // a noisy room: only speech that began moments ago counts
                    let speaking = self.heard.values().any(|t| self.now.saturating_sub(*t) < window);
                    if self.core.session_open() || self.typing || speaking { self.err(format!("unsolicited sound while the human speaks or in a session ({a:?}; session {}, typing {}, speaking {speaking}; heard {:?} now {})", self.core.session_open(), self.typing, self.heard, self.now)); }
                }
                if self.sound.is_some() { self.err(format!("two sounds at once ({a:?})")); }
                // (a polling shell's reading the core has not heard of yet is paused at the next poll: the overlap check after each step bounds it)
                if self.playing && !matches!(sound, Sound::Waiting) && (self.poll.is_none() || self.core.playing()) { self.err(format!("sound over reading ({a:?})")); }
                self.sound = Some((id, self.now + match sound { Sound::Earcon(_) => EARCON_MS, Sound::Waiting => u64::MAX / 4, _ => SAY_MS }));
            }
            // a stopped waiting sound is over at once (the core does not wait for its `SoundDone`, which still comes and changes nothing); any other sound ends and reports it
            Act::StopSound => { if let Some((id, end)) = self.sound { if end >= u64::MAX / 4 { self.sound = None; self.later.push((self.now + 1, Ev::SoundDone(id))); } else { self.sound = Some((id, end.min(self.now + if self.stop_lag > 0 { self.now % self.stop_lag } else { 0 }))); } } }
            // the reply a false cancel word discarded comes back: the session reopens without a new start word (it had one)
            Act::Log(ref m) if m.starts_with("false cancel word") => self.start_seen = true,
            // so does one the human asked back
            Act::Log(ref m) if m.starts_with("restore: the cancelled reply is open") => self.start_seen = true,
            // speech that began in a reply sent by hand comes as a new reply (its start word was the one before the send)
            Act::Log(ref m) if m.starts_with("words said before the draft was sent by hand") => self.start_seen = true,
            Act::Log(ref m) if m.starts_with("its last words are still being transcribed") => { let t = self.end_thread.take().or(self.text_thread.take()); self.late_threads.push_back(t); }
            Act::Log(ref m) if m.starts_with("the late reply ") => { self.late_threads.pop_front(); }   // not sent
            Act::Log(ref m) if m.starts_with("the last words are in: sending") => self.late_goes = Some(self.late_threads.pop_front().expect("a late reply nobody waited for")),
            Act::Log(ref m) if m == "empty session timed out" => {
                if let Some(t) = self.spoke_ms { if self.now.saturating_sub(t) < voice_core::voice::EMPTY_HOLD_MS { self.err(format!("a session timed out as empty {} ms after a partial of plain words", self.now - t)); } }
            }
            // Guarantee: the agent shown equals the agent a reply is sent to: the last non-empty draft was put in the thread shown at the send
            Act::Draft(t) => {
                if !t.is_empty() { self.text_thread = Some(self.shown_thread.clone()); }
                self.dict = t.clone();
                self.draft = t;
            }
            Act::Unheard(us) => self.audio.push(us),
            Act::SendLate { to, text, utts } => {
                if !utts.is_empty() { self.audio.push(utts); }
                if !text.is_empty() { self.sent.push(text); }
                self.sent_to.push(to);
            }
            Act::Send(t, to) => {
                // another reply may be open or ended by now: a late one is checked against its own thread only
                let late = self.late_goes.take();
                if let Some(Some(k)) = &late { if *k != to { self.err(format!("a late reply said in {k:?} went to {to:?}")); } }
                // the reply goes to the thread its draft was last put in: the thread shown, or (never a wrong thread) the one shown when the end word was heard
                let (dt, k) = if late.is_some() { (None, None) } else { (self.text_thread.take(), self.end_thread.take()) };
                // (said before the run named any thread: the name is empty there too; a real shell names its thread before anything else, `Here`)
                let to = if late.is_none() && to.is_empty() && dt.as_deref().or(k.as_deref()) != Some("") { self.shown_thread.clone() } else { to };
                if let Some(k) = k { if k != to { self.err(format!("the end word was heard in {k:?} but the reply went to {to:?}")); } }
                else if let Some(dt) = dt { if dt != to { self.err(format!("reply drafted in {dt:?} but sent to {to:?}")); } }
                self.sent_to.push(to);
                if after_start(&t, "attention").is_some() { self.err(format!("start word in the sent text: {t:?}")); }
                if t.chars().any(|c| ('\u{0e00}'..='\u{0e7f}').contains(&c)) { self.err(format!("Thai script in the sent text (the end word misheard): {t:?}")); }
                if t.split_whitespace().any(|w| sounds_like("tomato", &[w]) || sounds_like("attention", &[w]) || is_command_word(w, "potato")) || has_cancel_word(&t, "tornado") { self.err(format!("control word in the sent text: {t:?}")); }
                // a reply never starts with the last words of the reply before it (the stream's window), 3 or more words, within a minute
                if let Some((prev, at)) = &self.last_sent {
                    if self.now.saturating_sub(*at) <= 60_000 {
                        let (p, n): (Vec<String>, Vec<String>) = (voice_core::grammar::normalize(prev).split(' ').map(String::from).collect(), voice_core::grammar::normalize(&t).split(' ').map(String::from).collect());
                        // (words the human really said again in an utterance after the last send are no replay: the fuzz phrases repeat by chance)
                        for k in 3..=p.len().min(n.len()) { if n[..k] == p[p.len() - k..] && !self.texts.iter().any(|(u, tx)| *u > self.sent_hi && tx.contains(&n[..k].join(" "))) { self.err(format!("a reply starts with the tail of the one before it ({k} words): {t:?} after {prev:?}")); break; } }
                    }
                }
                self.last_sent = Some((t.clone(), self.now)); self.sent_hi = self.utt;
                let end_kw = self.end_kw.take(); self.used = self.texts.iter().filter(|(u, _)| self.touched.contains(u) && end_kw.is_none_or(|k| self.onset_at.get(u).is_none_or(|o| *o <= k))).map(|(u, t)| (*u, t.clone())).collect();
                self.sent.push(t);
                if !self.base.is_empty() { self.kept.push(std::mem::take(&mut self.base)); } self.dict.clear();
            }
            Act::StartTimer(t, ms) => self.timers[t as usize] = Some(self.now + ms),
            Act::CancelTimer(t) => self.timers[t as usize] = None,
            Act::SwitchThread(n) => { self.later.push((self.now + SWITCH_MS, Ev::ThreadChanged { name: n.clone(), playable: true })); if self.redirect && n.starts_with("urgent") { self.later.push((self.now + SWITCH_MS + 100, Ev::ThreadChanged { name: n.replace("urgent · ", ""), playable: true })); } self.playing = false; }
            Act::SwitchBack | Act::SwitchNext(_) => { self.later.push((self.now + SWITCH_MS, Ev::ThreadChanged { name: "other".into(), playable: true })); self.playing = false; }
            Act::Flush | Act::Log(_) | Act::CaptureFrom(_) | Act::Notify(_) | Act::UploadLog | Act::Autoplay(_) | Act::Warm(_) | Act::Heard(_) => {}
        }
    }
    /// Advances to `until`, delivering due timers, finished sounds and scheduled events in time order.
    fn run_to(&mut self, until: u64) {
        loop {
            let mut next: Option<(u64, u8, usize)> = None;
            let mut consider = |t: u64, k: u8, i: usize| if t <= until && next.is_none_or(|n| (t, k) < (n.0, n.1)) { next = Some((t, k, i)); };
            for (i, t) in self.timers.iter().enumerate() { if let Some(t) = t { consider(*t, 0, i); } }
            if let Some((_, t)) = self.sound { consider(t, 1, 0); }
            for (i, (t, _)) in self.later.iter().enumerate() { consider(*t, 2, i); }
            if self.poll.is_some() { consider((self.polled_at / POLL_MS + 1) * POLL_MS, 3, 0); }   // (from the last look, not from now: one due together with a timer was skipped)
            let Some((t, k, i)) = next else { break };
            // Guarantee (nvim_zulip 54390bc, "nothing is read while paused"): every reading that plays is one the core knows of, so a sound, a session or "pause" can stop it
            if self.poll.is_some() && self.playing && !self.core.playing() {
                let since = *self.unknown_since.get_or_insert(self.now);
                if t.saturating_sub(since) > 1000 { self.err(format!("a reading plays that the core does not know of since {since} (a pause or a sound cannot stop it)")); self.unknown_since = Some(t); }
            } else { self.unknown_since = None; }
            // Guarantee (#579): in an open session with nothing playing, the keep-alive beat comes at least every `BEAT_GAP_MS`
            if self.core.session_open() && !self.core.suspended() && !self.core.verifying() && self.sound.is_none() && !self.playing {   // (after the end sound the reply only waits for its transcripts: no beat)
                let since = *self.beat_since.get_or_insert(self.now);
                if t.saturating_sub(since) > BEAT_GAP_MS { self.err(format!("no keep-alive beat for {} ms in an open session (since {since})", t - since)); self.beat_since = Some(t); }
            } else { self.beat_since = None; }
            if let Some((k, since)) = self.owed { if t.saturating_sub(since) > OWED_MS { self.err(format!("no tone for a session that {} at {since}", if k.is_some() { "opened" } else { "ended" })); self.owed = None; } }
            // Guarantee: a deleted message never leaves reading silent while unread messages remain: within `REPLACE_WAIT_MS` and a moment the core reads the replacement or what comes after, unless the human holds, speaks, types or a sound plays (those restart the wait)
            if let Some(since) = self.gap_since {
                let calm = self.calm();
                if self.playing { self.gap_since = None; } else if !calm { self.gap_since = Some(t); }
                else if t.saturating_sub(since) > voice_core::voice::REPLACE_WAIT_MS + 500 { self.err(format!("a deleted message left reading silent since {since} with unread messages remaining")); self.gap_since = None; }
            }
            // Guarantee: reading never stays stuck: a core that believes a reading plays while the shell plays nothing hears it within `PLAY_ACK_MS` and says reading is off
            if self.core.playing() && !self.playing { let since = *self.stuck_since.get_or_insert(self.now); if t.saturating_sub(since) > Core::PLAY_ACK_MS + 1000 { self.err(format!("the core believes a reading plays, the shell plays nothing, since {since}")); self.stuck_since = Some(t); } } else { self.stuck_since = None; }
            self.now = self.now.max(t);
            match k {
                0 => { self.timers[i] = None; self.ev(Ev::TimerFired(TIMERS[i])); }
                1 => { let (id, _) = self.sound.take().unwrap_or_else(|| unreachable!()); self.ev(Ev::SoundDone(id)); }
                2 => {
                    let (_, e) = self.later.remove(i);
                    if let Ev::ThreadChanged { .. } = e {
                        self.content = true; self.gap_since = None;
                        // a polling shell may resume the new thread's reading at once (nvim: a switch back), a new reading the core has not been told of
                        self.playing = self.poll.is_some() && self.coin() && !self.core.session_open() && !self.core.held();
                        if self.playing { self.run += 1; }
                    }
                    self.ev(e);
                }
                _ => { self.polled_at = self.now; self.poll_player(); }
            }
        }
        self.now = self.now.max(until);
    }
    fn after(&mut self, ms: u64) { self.run_to(self.now + ms); }
    fn coin(&mut self) -> bool { self.prng ^= self.prng << 13; self.prng ^= self.prng >> 7; self.prng ^= self.prng << 17; self.prng & 1 == 0 }
    /// nvim `handsfree.watch`: what the player does now, against what the last poll saw.
    fn poll_player(&mut self) {
        let Some(rule) = self.poll else { return };
        let (playing, content, run) = (self.playing, self.content, self.run);
        // what the core is told now is what it knows after the poll; a `Pause` in its answer (a chunk that started over a sound) makes it "not playing" again (`apply`)
        let mut was = std::mem::replace(&mut self.was_playing, playing);
        let had = std::mem::replace(&mut self.had_content, content);
        if rule != Poll::Edge && playing && was && run != self.was_run { self.ev(Ev::ChunkEnded { more: true }); was = false; }
        self.was_run = run;
        if playing && !was { self.ev(Ev::ChunkStarted); }
        else if (!playing && was) || (!playing && content != had) { self.ev(Ev::ChunkEnded { more: content }); }
        if rule != Poll::Run { self.was_playing = playing; }
    }
    /// The human sends the compose box by hand (web `send()`): what it holds goes out, the box empties, the core hears the tap.
    fn hand_send(&mut self) {
        let b = self.compose_box();
        if !b.is_empty() { self.kept.push(b); }
        self.base.clear(); self.dict.clear(); self.draft.clear(); self.text_thread = None;
        self.ev(Ev::Tap(Tap::SendDraft));
    }
    fn kw(&mut self, k: Kw) { self.ev(Ev::Keyword { word: k, end_ms: self.now }); }
    /// One utterance: onset, `partials` as it grows, the final transcript; speech takes `ms` in all.
    fn say(&mut self, partials: &[&str], fin: &str, ms: u64) -> u64 {
        self.utt += 1; let utt = self.utt;
        self.ev(Ev::Onset { utt });
        let step = ms / (partials.len() as u64 + 1);
        for p in partials { self.after(step); self.ev(Ev::Partial { utt, text: p.to_string() }); }
        self.after(step);
        self.ev(Ev::Final { utt, text: fin.to_string(), speech_ms: ms, no_speech: 0.0, logprob: -0.1 });
        utt
    }
    fn speak(&mut self, text: &str) { self.say(&[], text, 1200); }
    fn start(&mut self) { self.content = true; self.ev(Ev::MessageArrived { here: true, own: false, id: 0, sender: 0 }); self.after(10); }
    /// A sound that reading must not start over: any but the waiting sound already stopped (`StopSound` in this step; its end comes moments later and it never holds reading).
    fn sound_over_reading(&self) -> bool {
        self.sound.is_some_and(|(id, end)| !(end <= self.now && self.acts.iter().any(|(_, a)| matches!(a, Act::Sound { id: i, sound: Sound::Waiting } if *i == id))))
    }
    fn ok(&self) { assert!(self.errs.is_empty(), "{:#?}\n{}", self.errs, self.acts()); }
    fn acts(&self) -> String { self.acts.iter().map(|(t, a)| format!("{t} {a:?}")).collect::<Vec<_>>().join("\n") }
}
fn env() -> Env { Env::new(Cfg::default(), &["human_mgr", "weather_viz", "garden_plan", "urgent · garden_plan"]) }

/// One utterance whose partials each hold the end word sends the reply once, not several times.
#[test]
fn one_send_per_utterance() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention);
    let u = e.say(&["Hello", "Hello world", "Hello world. Tomato.", "Hello world. Tomato."], "Hello world. Tomato.", 2000);
    for _ in 0..3 { e.ev(Ev::Partial { utt: u, text: "Hello world. Tomato.".into() }); e.ev(Ev::Final { utt: u, text: "Hello world. Tomato.".into(), speech_ms: 2000, no_speech: 0.0, logprob: 0.0 }); }
    e.after(30_000);
    assert_eq!(e.sent, ["Hello world."], "{}", e.acts()); e.ok();
}

/// The human's first input must not be cut and half thrown out: the empty-session timer fires while they are mid-sentence
#[test]
fn empty_timeout_mid_speech_keeps_the_input() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention);
    e.after(7500);
    e.say(&["First part of a long"], "First part of a long sentence. Tomato.", 5000);   // speech runs over the 8 s empty timer
    e.after(5000);
    assert_eq!(e.sent, ["First part of a long sentence."], "{}", e.acts()); e.ok();
}
/// The same bug when the timer already closed the session: speech that began 0.4 s later counts as the reply, with no start word.
#[test]
fn speech_right_after_empty_timeout_is_the_reply() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention);
    e.after(8000 + 100);
    assert!(!e.core.session_open());
    e.ev(Ev::Onset { utt: 9 }); e.after(900);
    e.ev(Ev::Final { utt: 9, text: "My email inbox is full. Tomato.".into(), speech_ms: 900, no_speech: 0.0, logprob: 0.0 });
    e.after(5000);
    assert_eq!(e.sent, ["My email inbox is full."], "{}", e.acts()); e.ok();
}

/// 'switch back' heard as 'back' or fused into "switchback"
#[test]
fn switch_back_variants() {
    for said in ["Switch back.", "Switchback.", "Switched back.", "Which back.", "Twitch back.", "Go back.", "Previous agent."] {
        let mut e = env(); e.start();
        e.kw(Kw::Potato);
        e.speak(said);
        assert!(e.acts.iter().any(|(_, a)| *a == Act::SwitchBack), "{said}: {}", e.acts()); e.ok();
    }
    let mut e = env(); e.start();
    e.speak("Potato, switchback, tomato.");   // from standby, in one utterance
    assert!(e.acts.iter().any(|(_, a)| *a == Act::SwitchBack), "{}", e.acts()); assert!(e.sent.is_empty());
}
/// A bare "back" stays a one-step navigation (the web app's behavior); see DESIGN.md for the open question about a clipped "switch".
#[test]
fn bare_back_navigates() {
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.speak("Back."); e.after(3000);
    assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(n) if n.dir == -1 && n.count == 1)), "{}", e.acts());
}

/// One "Attention." that fires both POTATO and ATTENTION on the spotter opens input: the dictation after it is a reply, never commands.
#[test]
fn start_word_heard_as_command_word_opens_reply() {
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.kw(Kw::Attention); e.speak("Attention.");
    assert!(!e.core.in_command() && e.core.session_open(), "{}", e.acts());
    e.speak("I think we go back to the old plan."); e.kw(Kw::Tomato); e.after(3000);
    assert!(!e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(_))), "{}", e.acts());
    assert_eq!(e.sent, ["I think we go back to the old plan."], "{}", e.acts()); e.ok();
}

/// Input mode and command mode never switch into each other. POTATO during dictation is not a command and not text.
#[test]
fn potato_in_dictation_is_dropped() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention);
    e.speak("Some words already");
    e.kw(Kw::Potato);
    assert!(!e.core.in_command() && e.core.session_open(), "{}", e.acts());
    e.speak("potato next two. Buy a potato salad. Tomato."); e.after(3000);
    assert!(!e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(_) | Act::CaptureFrom(_))), "{}", e.acts());
    assert_eq!(e.sent, ["Some words already next two. Buy a salad."], "{}", e.acts()); e.ok();
}
/// The end word heard in Thai (or Han) script after an English reply never reaches the message; a reply wholly in Han survives.
#[test]
fn end_word_in_another_script_is_not_sent() {
    for (said, sent) in [("Attention. Please check the build log. โทเมโท", "Please check the build log."), ("Attention. Please check the build log 西红柿。", "Please check the build log"), ("Attention. 请把构建日志发给我谢谢", "请把构建日志发给我谢谢")] {
        let mut e = env(); e.start();
        e.kw(Kw::Attention); e.speak(said); e.kw(Kw::Tomato); e.after(3000);
        assert_eq!(e.sent, [sent], "{}", e.acts()); e.ok();
    }
}
/// A command session never turns into input: the end word, or a start word with a reply, ends it (a new session may open).
#[test]
fn command_session_never_becomes_input() {
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.kw(Kw::Tomato);
    assert!(!e.core.session_open(), "{}", e.acts());
    e.after(3000); e.kw(Kw::Potato);
    let n = e.core.sessions_opened();
    e.speak("Attention. A reply after the start word. Tomato."); e.after(3000);
    assert!(e.core.sessions_opened() > n && e.sent == ["A reply after the start word."], "{}", e.acts()); e.ok();
}

/// 草莓头 for tomato and 二天神 for attention
#[test]
fn chinese_hearings_of_the_control_words() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention);
    e.speak("二天神。你好，我回来了。草莓头。");
    e.after(3000);
    assert_eq!(e.sent, ["你好，我回来了。"], "{}", e.acts()); e.ok();
    let mut e = env(); e.start();
    e.kw(Kw::Attention);
    e.speak("The bakery opens before the first tram.");
    e.speak("草莓头。");   // the end word alone, after the text
    e.after(2000);
    assert_eq!(e.sent, ["The bakery opens before the first tram."], "{}", e.acts());
}

/// After a switch to an urgent thread that redirects back, 'resume' still works
#[test]
fn urgent_redirect_does_not_stick() {
    let mut e = env(); e.redirect = true; e.start();
    e.kw(Kw::Potato);
    e.speak("switch to urgent garden plan");
    e.after(3000);
    assert!(e.playing, "autoplay after the switch: {}", e.acts());
    // held by a stop, then switched away and back: the hold is gone and "resume" works anyway
    e.kw(Kw::Potato); e.speak("stop"); e.after(3000);
    assert!(!e.playing && e.core.held());
    e.kw(Kw::Potato); e.speak("resume"); e.after(3000);
    assert!(e.playing && !e.core.held(), "{}", e.acts()); e.ok();
}
/// With autoplay on, a switch starts playing by itself.
#[test]
fn switch_then_autoplay() {
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.speak("switch to weather viz");
    e.after(5000);
    assert!(e.playing, "{}", e.acts()); e.ok();
    let mut cfg = Cfg::default(); cfg.autoplay = false;
    let mut e = Env::new(cfg, &["weather_viz", "human_mgr"]); e.start();
    e.kw(Kw::Potato); e.speak("switch to weather viz"); e.after(5000);
    assert!(!e.playing, "{}", e.acts());
}

/// Prompts never overlap playback: every sound waits for reading to pause and for the sound before it
#[test]
fn prompts_never_overlap() {
    let mut e = env(); e.start();
    assert!(e.playing);
    e.kw(Kw::Potato);
    e.speak("next two back one pause");
    e.after(20_000);
    e.ok();
    assert!(e.core.suspended());
}

#[test]
fn cancel_and_duplicates() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("Throw this away"); e.kw(Kw::Tornado);
    e.after(2000);
    assert!(e.sent.is_empty() && e.playing, "{}", e.acts());
    e.kw(Kw::Attention); e.speak("Same reply. Tomato."); e.after(3000);
    e.kw(Kw::Attention); e.speak("Same reply. Tomato."); e.after(3000);
    // Dictated words are never dropped: the same words said again in a new reply are new speech and go (not dropped
    // as duplicates); only a replay of the utterance already sent is held back (`one_send_per_utterance`, `same_final_replayed_into_a_new_session_is_not_sent_again`)
    assert_eq!(e.sent, ["Same reply.", "Same reply."]); e.ok();
}
/// R1 (`reply.rs`): the words of an utterance already sent never go out again, even when a repeated delivery of it lands in a new session.
#[test]
fn same_final_replayed_into_a_new_session_is_not_sent_again() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention);
    let u = e.say(&["Same reply."], "Same reply.", 1200);
    e.kw(Kw::Tomato); e.after(3000);
    assert_eq!(e.sent, ["Same reply."], "{}", e.acts());
    // the start word again, and the recognizer delivers the old utterance's text once more under its id
    e.kw(Kw::Attention);
    e.ev(Ev::Final { utt: u, text: "Same reply. Tomato.".into(), speech_ms: 1200, no_speech: 0.0, logprob: 0.0 });
    e.kw(Kw::Tomato); e.after(30_000);
    assert_eq!(e.sent, ["Same reply."], "{}", e.acts()); e.ok();
}
#[test]
fn end_word_by_device_needs_the_transcript() {
    // the matrix: speech that begins after the end word never joins the reply that goes (it used to reopen input)
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("A false alarm so far");
    e.kw(Kw::Tomato);   // spotter fired: flush, last piece checked
    e.speak("and more words");   // began after the end word, no end word in it: not part of the reply
    e.after(3000);
    assert_eq!(e.sent, ["A false alarm so far"], "{}", e.acts());
    assert!(!e.core.session_open());
}
/// Playtest: with the on-device words off, a Chinese reply said in one breath was thrown away.
#[test]
fn chinese_reply_in_one_transcript_without_a_spotter() {
    let mut e = env(); e.start();
    e.speak("Attention, 好的，谢谢 tomato."); e.after(8000);
    assert_eq!(e.sent.len(), 1, "{}", e.acts()); assert!(e.sent[0].contains("好的") && e.sent[0].contains("谢谢"), "{:?}", e.sent); e.ok();
}
/// Playtest: the web page numbers utterances from 1 again after a live update; the open reply's parts were mixed up ("right now fix the build") or lost.
#[test]
fn an_open_reply_keeps_its_parts_when_the_numbers_start_again() {
    for (first, then, sent) in [("fix the build", "right now", "fix the build right now"), ("check the old door", "check the new door", "check the old door check the new door")] {
        let mut e = env(); e.start();
        e.speak("Attention no tomato"); e.after(3000); e.speak("Attention. Hello there. Tomato."); e.after(3000);
        e.speak(&format!("Attention {first}")); e.after(300);
        e.reload(); e.ev(Ev::VoiceOn(true)); e.utt = 0;
        e.speak(&format!("{then} tomato")); e.after(3000);
        assert_eq!(voice_core::grammar::normalize(e.sent.last().unwrap()), sent, "{:?}", e.sent); e.ok();
    }
}
/// Playtest: with the on-device words off, "resume" after "pause" did nothing (its text was thrown away while paused).
#[test]
fn resume_without_a_spotter_acts_while_paused() {
    let mut e = env(); e.start();
    e.speak("Potato pause."); e.after(5000);
    assert!(e.core.suspended() && !e.playing, "{}", e.acts());
    e.speak("I would like to resume my work."); e.speak("Potato next."); e.after(5000);
    assert!(e.core.suspended() && !e.playing && e.sent.is_empty(), "{}", e.acts());
    e.speak("Potato resume."); e.after(5000);
    assert!(!e.core.suspended() && e.playing, "{}", e.acts()); e.ok();
}
#[test]
fn suspended_by_pause_until_resume() {
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.speak("pause"); e.after(5000);
    assert!(e.core.suspended() && !e.playing);
    e.kw(Kw::Attention); e.speak("attention hello"); e.after(20_000);
    assert!(e.sent.is_empty() && !e.core.session_open() && !e.playing);
    e.kw(Kw::Potato); e.speak("resume"); e.after(3000);
    assert!(!e.core.suspended() && e.playing, "{}", e.acts()); e.ok();
}
/// The end tone of an empty session waits behind a prompt; speech that begins then stops the prompt, not the tone.
#[test]
fn timed_out_tone_survives_speech() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention);
    for _ in 0..200 { if !e.core.session_open() { break; } if !e.core.sound_busy() { e.ev(Ev::LogDone { ok: false }); } e.after(50); }
    assert!(!e.core.session_open() && !sounds(&e).iter().any(|s| s.contains("Empty")), "the tone does not wait here: the test tests nothing\n{}", e.acts());
    e.utt += 1; let u = e.utt; e.ev(Ev::Onset { utt: u }); e.after(1000);
    assert!(sounds(&e).iter().any(|s| s.contains("Empty")), "{}", e.acts());
}
/// The end tone waits behind the start tone; a cancel word that comes then has nothing to cancel and does not take the tone away.
#[test]
fn end_tone_survives_a_cancel_word_after_the_reply() {
    let mut e = env(); e.start();
    e.utt += 1; let u = e.utt; e.ev(Ev::Onset { utt: u }); e.after(300);
    e.ev(Ev::Final { utt: u, text: "Attention. blue lamps Tomato".into(), speech_ms: 900, no_speech: 0.0, logprob: -0.1 });
    let done = |e: &Env| sounds(e).iter().any(|s| s.contains("Done"));
    assert!(!e.core.session_open() && !done(&e), "the tone does not wait here: the test tests nothing\n{}", e.acts());
    e.after(15); e.kw(Kw::Tornado); e.after(1000);
    assert!(done(&e), "{}", e.acts()); assert_eq!(e.sent, ["blue lamps"]);
}
/// Speech after the end word waits until the reply has gone. Sent by hand: it is heard then, and the next reply does not wait for it.
#[test]
fn speech_after_the_end_word_is_heard_after_a_send_by_hand() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.after(300);
    e.utt += 1; let u = e.utt; e.ev(Ev::Onset { utt: u }); e.after(300); e.ev(Ev::ClipEnd { utt: u });
    e.kw(Kw::Tomato); e.after(400);
    e.utt += 1; let v = e.utt; e.ev(Ev::Onset { utt: v }); e.after(500); e.ev(Ev::ClipEnd { utt: v });
    e.ev(Ev::Final { utt: v, text: "blue lamps".into(), speech_ms: 900, no_speech: 0.0, logprob: -0.1 });
    assert!(e.core.pending_utts().contains(&v), "not held: the test tests nothing\n{}", e.acts());
    e.hand_send();
    assert!(!e.core.pending_utts().contains(&v), "{}", e.acts());
    e.ev(Ev::Final { utt: u, text: "".into(), speech_ms: 900, no_speech: 0.0, logprob: -0.1 }); e.after(1000);
    if !e.core.session_open() { e.kw(Kw::Attention); }
    e.after(30_000);
    assert!(!e.core.session_open(), "{}", e.acts());
}
#[test]
fn tap_send_by_hand_closes_the_session() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("typed instead"); e.ev(Ev::Tap(Tap::SendDraft)); e.after(30_000);
    assert!(e.sent.is_empty() && !e.core.session_open());
}

// ---- trace replay ----
/// A trace file: `cfg key=value ...`, `topics a|b`, then `<ms> <event>` lines (`kw X`, `onset N`, `partial N text`, `final N text`, `chunk-start`, `chunk-end`, `message`, `tap send`),
/// then `expect send <text>` / `expect nosend` / `expect act <Debug text>` / `expect idle`.
fn replay(path: &str) {
    let src = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let (mut cfg, mut topics, mut threads) = (Cfg::default(), vec![], vec![]);
    let mut lines = src.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).peekable();
    while let Some(l) = lines.peek() {
        if let Some(r) = l.strip_prefix("cfg ") { for kv in r.split(' ') { match kv.split_once('=') { Some(("zh", v)) => cfg.chinese_ui = v == "1", Some(("autoplay", v)) => cfg.autoplay = v == "1", Some(("start", v)) => cfg.start = v.into(), Some(("end", v)) => cfg.end = v.into(), Some(("command", v)) => cfg.command = v.into(), _ => {} } } }
        else if let Some(r) = l.strip_prefix("threads ") { threads = r.split('|').map(|t| { let f: Vec<&str> = t.split(',').collect(); Topic { name: f[0].to_string(), max_id: f[1].parse().unwrap(), unread: f[2].parse().unwrap(), prio: f[3].parse().ok(), closed: f[4] == "1", urgent: f[5] == "1", ..Default::default() } }).collect(); topics = threads.iter().map(|t| t.name.clone()).collect(); }
        else if let Some(r) = l.strip_prefix("topics ") { topics = r.split('|').map(str::to_string).collect(); }
        else { break; }
        lines.next();
    }
    let names: Vec<&str> = topics.iter().map(String::as_str).collect();
    let mut e = Env::new(cfg, &names); e.now = 0; e.content = true; e.ev(Ev::MessageArrived { here: true, own: false, id: 0, sender: 0 });
    if !threads.is_empty() { e.ev(Ev::Threads(threads)); }
    let mut expects = vec![];
    for l in lines {
        if let Some(x) = l.strip_prefix("expect ") { expects.push(x.to_string()); continue; }
        if let Some(x) = l.strip_prefix("expectcount ") { expects.push(format!("count {x}")); continue; }
        let (t, rest) = l.split_once(' ').unwrap_or((l, ""));
        e.run_to(t.parse().unwrap_or_else(|_| panic!("{path}: bad time in {l}")));
        let (kind, arg) = rest.split_once(' ').unwrap_or((rest, ""));
        let num = |s: &str| s.split(' ').next().and_then(|n| n.parse::<u64>().ok()).unwrap_or_else(|| panic!("{path}: {l}"));
        let text = || arg.split_once(' ').map_or("", |x| x.1).to_string();
        match kind {
            "seg" => e.ev(Ev::Segment { start_ms: num(arg), text: text() }),
            "kw" => e.kw(match arg { "ATTENTION" => Kw::Attention, "POTATO" => Kw::Potato, "TORNADO" => Kw::Tornado, _ => Kw::Tomato }),
            "onset" => e.ev(Ev::Onset { utt: num(arg) }),
            "miclost" => e.ev(Ev::MicLost { reason: arg.to_string() }),
            "micback" => e.ev(Ev::MicBack),
            "clipend" => e.ev(Ev::ClipEnd { utt: num(arg) }),
            "partial" => e.ev(Ev::Partial { utt: num(arg), text: text() }),
            "final" => e.ev(Ev::Final { utt: num(arg), text: text(), speech_ms: 800, no_speech: 0.0, logprob: -0.1 }),
            "chunk-start" => e.ev(Ev::ChunkStarted), "chunk-end-last" => { e.playing = false; e.content = false; e.ev(Ev::ChunkEnded { more: false }) }
            "chunk-end" => { e.playing = false; e.ev(Ev::ChunkEnded { more: true }) }
            "reading-gone" => e.ev(Ev::ChunkEnded { more: false }),   // the shell's poll: the old reading was dropped while nothing plays
            "message-own" => { let f: Vec<u64> = arg.split(' ').filter_map(|n| n.parse().ok()).collect(); e.ev(Ev::MessageArrived { here: true, own: true, id: f.first().copied().unwrap_or(0), sender: f.get(1).copied().unwrap_or(0) }) }
            "message" => { let f: Vec<u64> = arg.split(' ').filter_map(|n| n.parse().ok()).collect(); e.content = true; e.ev(Ev::MessageArrived { here: true, own: false, id: f.first().copied().unwrap_or(0), sender: f.get(1).copied().unwrap_or(0) }) }
            // the message being read (id, sender, chunk reached) was deleted: the shell stops its speech and tells the core
            "deleted" => { let f: Vec<u64> = arg.split(' ').filter_map(|n| n.parse().ok()).collect(); e.playing = false; e.ev(Ev::MessageDeleted { id: f[0], sender: f[1], chunk: Some(f[2] as u32) }) }
            "deaf" => e.deaf = num(arg) as u32,   // the shell ignores that many `Play`s (nothing loaded it can start)
            "voice" => e.ev(Ev::VoiceOn(arg == "1")),
            "urgent" => e.ev(Ev::Urgent { topic: arg.to_string() }),
            "typing" => e.ev(Ev::Dictating(arg == "1")),
            "tap" => e.ev(Ev::Tap(if arg == "pause" { Tap::TogglePause } else { Tap::SendDraft })),
            "logdone" => e.ev(Ev::LogDone { ok: arg == "1" }),
            "cue" => e.ev(Ev::Cue(match arg { "error" => Earcon::Error, "nothing" => Earcon::Nothing, "updated" => Earcon::Updated, "interrupted" => Earcon::Interrupted, "disconnected" => Earcon::Disconnected, "limited" => Earcon::Limited, "notice" => Earcon::Notice, "reload" => Earcon::Reload, _ => Earcon::Tick })),
            "waiting" => e.ev(Ev::Waiting(arg == "1")),
            "conn" => e.ev(Ev::Conn(match arg { "offline" => voice_core::voice::ConnState::Offline, "retrying" => voice_core::voice::ConnState::Retrying, _ => voice_core::voice::ConnState::Live })),
            "queue-end" => { e.playing = false; e.content = false; e.ev(Ev::ChunkEnded { more: false }); e.ev(Ev::QueueEnd) }
            "announce" => e.ev(Ev::Announce(arg.to_string())),
            "thread" => e.ev(Ev::ThreadChanged { name: arg.to_string(), playable: true }),
            _ => panic!("{path}: unknown event {l}"),
        }
    }
    e.after(40_000);
    e.ok();
    for x in expects {
        match x.split_once(' ').unwrap_or((&x, "")) {
            ("send", t) => assert!(e.sent.iter().any(|s| s == t), "{path}: no send {t:?}; sent {:?}\n{}", e.sent, e.acts()),
            ("nosend", _) => assert!(e.sent.is_empty(), "{path}: sent {:?}", e.sent),
            ("sends", n) => assert_eq!(e.sent.len().to_string(), n, "{path}: sent {:?}", e.sent),
            ("act", d) => assert!(e.acts.iter().any(|(_, a)| format!("{a:?}").contains(d)), "{path}: no action {d}\n{}", e.acts()),
            ("actafter", r) => { let (ms, d) = r.split_once(' ').unwrap_or(("0", r)); let ms: u64 = ms.parse().unwrap_or(0); assert!(e.acts.iter().any(|(t, a)| *t >= ms && format!("{a:?}").contains(d)), "{path}: no action {d} at or after {ms}\n{}", e.acts()); }
            ("actbefore", r) => { let (ms, d) = r.split_once(' ').unwrap_or(("0", r)); let ms: u64 = ms.parse().unwrap_or(0); assert!(e.acts.iter().any(|(t, a)| *t < ms && format!("{a:?}").contains(d)), "{path}: no action {d} before {ms}\n{}", e.acts()); }
            ("actexact", r) => { let (ms, d) = r.split_once(' ').unwrap_or(("0", r)); let ms: u64 = ms.parse().unwrap_or(0); assert!(e.acts.iter().any(|(t, a)| *t >= ms && format!("{a:?}") == d), "{path}: no action exactly {d} at or after {ms}\n{}", e.acts()); }
            ("noactafter", r) => { let (ms, d) = r.split_once(' ').unwrap_or(("0", r)); let ms: u64 = ms.parse().unwrap_or(0); assert!(!e.acts.iter().any(|(t, a)| *t >= ms && format!("{a:?}").contains(d)), "{path}: action {d} at or after {ms}\n{}", e.acts()); }
            ("noactbefore", r) => { let (ms, d) = r.split_once(' ').unwrap_or(("0", r)); let ms: u64 = ms.parse().unwrap_or(0); assert!(!e.acts.iter().any(|(t, a)| *t < ms && format!("{a:?}").contains(d)), "{path}: action {d} before {ms}\n{}", e.acts()); }
            ("expectcount", r) | ("count", r) => { let (d, n) = r.rsplit_once(' ').unwrap_or((r, "1")); let got = e.acts.iter().filter(|(_, a)| format!("{a:?}").contains(d)).count(); assert_eq!(got.to_string(), n, "{path}: {d} happened {got} times\n{}", e.acts()); }
            ("noact", d) => assert!(!e.acts.iter().any(|(_, a)| format!("{a:?}").contains(d)), "{path}: unexpected action {d}\n{}", e.acts()),
            ("order", n) => assert_eq!(e.core.thread_names().join(","), n, "{path}: thread order"),
            ("redirect", r) => { let (from, to) = r.split_once("->").unwrap(); let (from, to) = (from.trim(), to.trim()); assert_eq!(e.core.redirect(from).unwrap_or_default(), to, "{path}: redirect of {from}"); }
            ("idle", _) => assert!(e.core.idle(), "{path}: not idle"),
            _ => panic!("{path}: bad expectation {x}"),
        }
    }
}
#[test]
fn traces() {
    let mut files: Vec<_> = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/traces")).expect("traces dir").filter_map(|f| f.ok()).map(|f| f.path()).filter(|p| p.extension().is_some_and(|x| x == "trace")).collect();
    files.sort();
    assert!(!files.is_empty());
    for f in files { replay(f.to_str().unwrap_or_default()); }
}

// ---- fuzzing ----
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 }
    fn below(&mut self, n: u64) -> u64 { self.next() % n }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str { xs[self.below(xs.len() as u64) as usize] }
}
const WORDS: [&str; 31] = ["restore", "hello", "world", "attention", "Attention.", "tomato", "Tomato.", "potato", "Potato,", "tornado", "cancel", "next", "back", "two", "switch", "switchback", "to", "terminal", "viz", "草莓头。", "二天神。", "pause", "resume", "stop", "the", "send", "log", "yes", "number", "one", "this is a sentence"];

fn fuzz(seed: u64) { fuzz_run(seed, false); }
/// How many failing seeds a run looks for before it stops.
const FAILED_SEEDS: usize = 8;
/// `f` for every seed from `SIM_FROM` (1) to `SIM_RUNS` (`runs`), or for `SIM_SEED` alone. Fails with all failing seeds, not only the first: a long run finds rare faults one by one otherwise.
fn each_seed(runs: u64, f: impl Fn(u64) + Sync) {
    let num = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    if let Some(s) = num("SIM_SEED") { return f(s); }
    let (next, last) = (std::sync::atomic::AtomicU64::new(num("SIM_FROM").unwrap_or(1)), num("SIM_RUNS").unwrap_or(runs));
    let failed = std::sync::Mutex::new(vec![]);
    std::thread::scope(|sc| for _ in 0..std::thread::available_parallelism().map_or(1, |n| n.get()).min(4) {
        sc.spawn(|| while failed.lock().unwrap().len() < FAILED_SEEDS {
            let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if seed > last { break; }
            if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(seed))) {
                let m = p.downcast_ref::<String>().cloned().unwrap_or_default();
                failed.lock().unwrap().push(m.lines().take(3).collect::<Vec<_>>().join(" "));
            }
        });
    });
    let failed = failed.into_inner().unwrap();
    assert!(failed.is_empty(), "failing seeds:\n{}", failed.join("\n"));
}
/// One fuzz run; its actions as text. With `swap` the core is restored from its own snapshot all the time.
fn fuzz_run(seed: u64, swap: bool) -> String { let (errs, acts) = fuzz_run_with(seed, swap, None); assert!(errs.is_empty(), "seed {seed}: {:#?}\n{acts}", errs); acts }
/// One fuzz run with a shell that reports its player as `poll` says (`None`: at once); the errors and the actions as text.
fn fuzz_run_with(seed: u64, swap: bool, poll: Option<Poll>) -> (Vec<String>, String) {
    let mut r = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let mut e = env(); e.swap = swap; e.poll = poll; e.prng ^= seed.wrapping_mul(0xD1B54A32D192ED03); e.redirect = r.below(2) == 0; e.start();
    let mut dup_rng = Rng(seed.wrapping_mul(0xD1B54A32D192ED03) | 1);   // its own stream: injecting repeats must not change the events of a seed
    for _ in 0..120 {
        e.run_to(e.now + 1 + r.below(2500));
        match r.below(23) {
            0 => e.kw(match r.below(4) { 0 => Kw::Attention, 1 => Kw::Potato, 2 => Kw::Tornado, _ => Kw::Tomato }),
            1 | 2 | 3 | 4 | 5 => {
                let text: Vec<&str> = (0..1 + r.below(7)).map(|_| r.pick(&WORDS)).collect();
                if std::env::var("DUMPIN").is_ok() { eprintln!("IN t={} {:?}", e.now, text.join(" ")); }
                let full = text.join(" ");
                e.utt += 1; let u = e.utt;
                e.ev(Ev::Onset { utt: u });
                if dup_rng.below(3) == 0 { e.after(100 + dup_rng.below(300)); e.ev(Ev::ClipEnd { utt: u }); }
                for k in 1..=text.len().min(3) { if r.below(2) == 0 { e.after(200); e.ev(Ev::Partial { utt: u, text: text[..k.min(text.len())].join(" ") }); } }
                if r.below(5) > 0 { e.after(300 + r.below(1500)); e.ev(Ev::Final { utt: u, text: full.clone(), speech_ms: 100 + r.below(2000), no_speech: 0.0, logprob: -0.2 }); if dup_rng.below(6) == 0 { e.dup = true; e.ev(Ev::Final { utt: u, text: full.clone(), speech_ms: 100, no_speech: 0.0, logprob: -0.2 }); e.dup = false; } if r.below(4) == 0 { e.ev(Ev::Partial { utt: u, text: full.clone() }); e.ev(Ev::Final { utt: u, text: full, speech_ms: 800, no_speech: 0.0, logprob: -0.2 }); } }
                else if r.below(2) == 0 { e.ev(if r.below(2) == 0 { Ev::Failed { utt: u } } else { Ev::Unheard { utt: u } }); }
            }
            // (a polling shell's chunk lasts at least one poll: a chunk is seconds of speech)
            6 => if e.poll.is_none() || !e.playing || e.was_playing { let more = r.below(2) == 0; e.playing = false; e.content = more; if e.poll.is_none() { e.ev(Ev::ChunkEnded { more }); } },
            7 => { e.msg += 1; let id = e.msg; e.ev(Ev::MessageArrived { here: r.below(2) == 0, own: false, id, sender: 7 + r.below(2) }) }
            8 => e.ev(Ev::Tap(if r.below(2) == 0 { Tap::SendDraft } else { Tap::TogglePause })),
            9 => e.ev(Ev::Dictating(r.below(3) == 0)),
            12 if r.below(2) == 0 => { e.ev(Ev::MicLost { reason: "the recorder ended".into() }); e.after(r.below(3000)); if r.below(2) == 0 { e.ev(Ev::MicBack); } }
            12 => { e.ev(Ev::VoiceOn(false)); e.ev(Ev::VoiceOn(true)); }   // a new take: utterance ids restart
            10 | 11 => e.ev(Ev::Urgent { topic: r.pick(&["garden_plan", "weather_viz"]).to_string() }),
            13 | 14 => e.ev(Ev::LogDone { ok: r.below(2) == 0 }),
            15 | 16 => { let c = [Earcon::Error, Earcon::Nothing, Earcon::Updated, Earcon::Interrupted, Earcon::Disconnected, Earcon::Limited, Earcon::Notice, Earcon::Reload][r.below(8) as usize]; e.ev(Ev::Cue(c)); }
            17 => e.ev(Ev::Waiting(r.below(2) == 0)),
            18 => match r.below(4) { 0 => e.ev(Ev::Conn(ConnState::Offline)), 1 => e.ev(Ev::Conn(ConnState::Retrying)), 2 => e.ev(Ev::Conn(ConnState::Live)), _ => { if !e.playing { e.ev(Ev::QueueEnd) } } },
            // the shell's own player starts the next chunk by itself, whatever the line holds
            19 | 20 => { if e.content && !e.core.session_open() && !e.core.held() && !e.core.suspended() { e.playing = true; if e.poll.is_none() { e.ev(Ev::ChunkStarted); } } }
            // the message being read is deleted; its replacement comes within 6 s, or never
            21 | 22 => if e.playing {
                e.playing = false; e.msg += 1; let id = e.msg; e.msg += 1;
                e.ev(Ev::MessageDeleted { id, sender: 7, chunk: Some(r.below(5) as u32) });
                if r.below(3) > 0 { let at = e.now + r.below(6000); e.later.push((at, Ev::MessageArrived { here: true, own: false, id: id + 1, sender: 7 + r.below(2) })); }
            }
            _ => {}
        }
        assert!(e.sent.len() as u64 <= e.core.sessions_opened(), "seed {seed}: more sends than sessions");
    }
    e.ev(Ev::Dictating(false));
    e.ev(Ev::Waiting(false));
    // calm: every timer runs out (a clip never answered is waited for `REPLY_WAIT_MS`), sounds finish
    e.run_to(e.now + 200_000 + voice_core::voice::REPLY_WAIT_MS);
    let held = e.core.held();
    if poll.is_some() { return (std::mem::take(&mut e.errs), e.acts()); }
    assert!(e.errs.is_empty(), "seed {seed}: {:#?}\n{}", e.errs, e.acts());
    assert!(!e.core.session_open(), "seed {seed}: a session stayed open\n{}", e.acts().lines().filter(|l| !l.contains("Pulse") && !l.contains("Timer")).collect::<Vec<_>>().into_iter().rev().take(14).collect::<Vec<_>>().join("\n"));
    if !e.core.suspended() && !held && !e.core.choice_open() && e.content && e.core.idle() { assert!(e.playing || !e.content, "seed {seed}: reading stuck with no session open\n{}", e.acts()); }
    (vec![], e.acts())
}
/// The flaky-race class of the e2e runs (nvim_zulip 54390bc): the shell learns of its player only every 250 ms, and a switch may resume the new thread's reading
/// at once, between two polls. Every invariant of `fuzz_invariants` holds, and every reading that plays is one the core knows of.
#[test]
fn fuzz_polling_shell() {
    each_seed(300, |seed| { let (errs, acts) = fuzz_run_with(seed, seed % 2 == 0, Some(Poll::Run)); assert!(errs.is_empty(), "seed {seed}: {:#?}\n{acts}", errs); });
}
/// The invariant catches the old polls: before 54390bc a reading that replaced the playing one between two polls was never reported; with 54390bc as it was, a chunk
/// the core paused in its answer to the poll and resumed later was never reported again. Either way it played on unknown to the core.
#[test]
fn old_polls_miss_a_reading_and_are_caught() {
    for rule in [Poll::Edge, Poll::Stale] {
        let caught = (1..=300).filter(|s| fuzz_run_with(*s, false, Some(rule)).0.iter().any(|e| e.contains("does not know of"))).count();
        assert!(caught > 0, "no seed caught the old poll");
    }
}
#[test]
fn fuzz_swap_changes_nothing() {
    let quiet = |t: String| t.lines().filter(|l| !l.contains("Log(\"autoplay:")).collect::<Vec<_>>().join("\n");   // the log of why reading waits is told again after a swap (the last reason is not kept)
    each_seed(100, |seed| { let (plain, swapped) = (quiet(fuzz_run(seed, false)), quiet(fuzz_run(seed, true))); assert!(plain == swapped, "seed {seed}: a swap changed what the core did\n{}", plain.lines().zip(swapped.lines()).find(|(a, b)| a != b).map_or("(lengths differ)".to_string(), |(a, b)| format!("{a}\n  vs\n{b}"))); });
}
#[test]
fn fuzz_invariants() {
    each_seed(300, fuzz);
}

// ---- lost speech ----
/// Cause 1: a finished reply swallowed the rest of its utterance ("...bugs that way, tomato, potato. Switch next." was one utterance).
#[test]
fn lost_speech_reply_then_commands_in_one_utterance() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention);
    let u = e.say(&["Seven boats are red", "Seven boats are red. Tomato.", "Seven boats are red. Tomato. Potato."], "Seven boats are red. Tomato. Potato. Switch next.", 4000);
    e.after(5000);
    assert_eq!(e.sent, ["Seven boats are red."], "{}", e.acts());
    assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::SwitchNext(_))), "the command after the end word was lost\n{}", e.acts());
    e.ev(Ev::Final { utt: u, text: "Seven boats are red. Tomato. Potato. Switch next.".into(), speech_ms: 4000, no_speech: 0.0, logprob: 0.0 });
    assert_eq!(e.sent.len(), 1); e.ok();
}
/// The same, when the end word came as an on-device hit and the transcript's final carries the whole utterance.
#[test]
fn lost_speech_words_after_end_word_become_a_new_reply() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention);
    e.say(&["First reply. Tomato."], "First reply. Tomato. Attention. Second reply. Tomato.", 5000);
    e.after(5000);
    assert_eq!(e.sent, ["First reply.", "Second reply."], "{}", e.acts()); e.ok();
}
/// Cause 3: a replaced utterance replaced the reply text. Unrelated new wording keeps the old words; a dip coming back drops the stash.
#[test]
fn lost_speech_unrelated_wording_keeps_the_old_words() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention);
    let u = e.say(&["Seven boats are red. The harbor has no lamps. Tonight, so."], "Seven boats are red. The harbor has no lamps. Tonight, so.", 3000);
    e.ev(Ev::Partial { utt: u, text: "Switch next.".into() });
    assert!(e.core.session_open());
    e.ev(Ev::Partial { utt: u + 0, text: "Something else entirely different from before here.".into() });
    e.kw(Kw::Tomato); e.speak("and done. Tomato.");
    e.after(3000);
    assert!(e.sent.iter().any(|t| t.contains("Seven boats are red")), "old wording vanished: {:?}", e.sent); e.ok();
}
/// Cause 4: the start word in command mode with no command is a reply, not thrown away.
#[test]
fn lost_speech_start_word_in_command_mode_is_a_reply() {
    let mut e = env(); e.start();
    e.kw(Kw::Potato);
    e.speak("Attention. Please look at the build log. Tomato.");
    e.after(3000);
    assert_eq!(e.sent, ["Please look at the build log."], "{}", e.acts()); e.ok();
}

/// What follows the command word is fed whole: "Potato." then "switch back" heard as `Back.` means the clip began after "switch".
/// The core asks for the command clip to start where the command word ended; a shell that honors it delivers "Switch back."
#[test]
fn command_capture_starts_where_the_command_word_ends() {
    let mut e = env(); e.start();
    e.after(500);
    e.ev(Ev::Keyword { word: Kw::Potato, end_ms: 777 });
    let at = e.acts.iter().position(|(_, a)| matches!(a, Act::CaptureFrom(_))).expect("no CaptureFrom");
    assert_eq!(e.acts[at].1, Act::CaptureFrom(777));
    assert!(e.acts[..at].iter().all(|(_, a)| !matches!(a, Act::Sound { .. })), "the capture request comes before any sound");
    e.speak("Switch back.");   // what the buffered audio from 777 ms yields
    assert!(e.acts.iter().any(|(_, a)| *a == Act::SwitchBack), "{}", e.acts());
    // the clipped hearing stays a navigation, as before
    let mut e = env(); e.start(); e.kw(Kw::Potato); e.speak("Back."); e.after(3000);
    assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(n) if n.dir == -1)));
}

/// The mode is Standby exactly when no session is open, and only Standby→{Input, Command}→Standby happens (also proved for `mode::step` in Verus).
#[test]
fn mode_matches_session() {
    use voice_core::mode::Mode;
    let mut e = env(); e.start();
    assert_eq!(e.core.mode(), Mode::Standby);
    e.kw(Kw::Attention); assert_eq!(e.core.mode(), Mode::Input);
    e.kw(Kw::Tornado); assert_eq!(e.core.mode(), Mode::Standby);
    e.after(2000); e.kw(Kw::Potato); assert_eq!(e.core.mode(), Mode::Command);
}

/// Every voice switch announces its target, by any route and in both apps; a thread change alone (a switch by hand) does not: its shell tells it (`Ev::Announce`).
#[test]
fn voice_switch_announces_the_target() {
    let announced = |e: &Env| e.acts.iter().filter_map(|(_, a)| match a { Act::Sound { sound: Sound::Announce(n), .. } => Some(n.clone()), _ => None }).collect::<Vec<_>>();
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.speak("switch to weather viz"); e.after(5000);
    assert_eq!(announced(&e), ["weather_viz"], "{}", e.acts()); e.ok();
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.speak("switch back"); e.after(5000);
    assert_eq!(announced(&e), ["other"], "{}", e.acts());
    let mut e = env(); e.start();   // a switch not by voice: nothing to announce
    e.ev(Ev::ThreadChanged { name: "human_mgr".into(), playable: true }); e.after(3000);
    assert!(announced(&e).is_empty());
    let mut e = env(); e.redirect = true; e.start();   // redirect: the thread you land on is announced, once per change
    e.kw(Kw::Potato); e.speak("switch to urgent garden plan"); e.after(5000);
    assert!(!announced(&e).is_empty()); e.ok();
}

/// Utterance ids restart with every take of the recorder: whatever was numbered in an earlier take must not make the session of the next one deaf (nvim).
#[test]
fn takes_restart_utterance_ids() {
    let runs: u64 = std::env::var("SIM_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(100);
    for seed in 1..=runs {
        let mut r = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
        let mut e = env();
        for _take in 0..1 + r.below(3) {
            // a finished reply with utterance ids up to n, or a cancelled one
            e.kw(Kw::Attention); e.after(100);
            for _ in 0..1 + r.below(8) { e.speak("some words for the reply"); e.after(300); }
            if r.below(2) == 0 { e.kw(Kw::Tomato); } else { e.kw(Kw::Tornado); }
            e.run_to(e.now + 30_000);
            e.ev(Ev::VoiceOn(false)); e.ev(Ev::VoiceOn(true));
            // the next take: the start word, then one long utterance with growing partials
            e.kw(Kw::Attention);
            e.utt += 1; let u = e.utt; e.ev(Ev::Onset { utt: u });
            for k in 1..=(3 + r.below(6)) { e.after(1500 + r.below(1500)); e.ev(Ev::Partial { utt: u, text: format!("Attention. {}", ["hello world"; 12][..k as usize].join(" ")) }); }
            e.ev(Ev::Final { utt: u, text: "Attention. hello world".into(), speech_ms: 5000, no_speech: 0.0, logprob: -0.1 });
            e.kw(Kw::Tomato);
            e.run_to(e.now + 30_000);
        }
        assert!(e.errs.is_empty(), "seed {seed}: {:#?}\n{}", e.errs, e.acts());
        assert!(!e.sent.is_empty(), "seed {seed}: nothing was sent\n{}", e.acts());
    }
}

/// "potato" right after a command session ends must count: if the spotter misses it and the server hears just "Potato." with low confidence, the noise filter must not drop it. A transcript that starts with the command or start word is the fallback and must act as the keyword.
#[test]
fn low_confidence_control_word_final_opens_the_session_after_a_command() {
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.after(500);
    e.say(&[], "Switch back.", 1200); e.after(3000);
    e.kw(Kw::Tomato); e.after(2500);
    assert!(!e.core.session_open(), "command session over");
    e.utt += 1; let u = e.utt;
    e.ev(Ev::Onset { utt: u }); e.after(400);
    e.ev(Ev::Final { utt: u, text: "Potato.".into(), speech_ms: 300, no_speech: 0.7, logprob: -1.4 });
    assert!(e.core.in_command(), "a low-confidence 'Potato.' opens command mode");
    e.kw(Kw::Tomato); e.after(2500);
    e.utt += 1; let u = e.utt;
    e.ev(Ev::Onset { utt: u }); e.after(400);
    e.ev(Ev::Final { utt: u, text: "Attention. Hello there.".into(), speech_ms: 300, no_speech: 0.7, logprob: -1.4 });
    assert!(e.core.session_open() && !e.core.in_command(), "a low-confidence start word opens input");
    e.ok();
}

/// A burst of urgents must not ring like a phone: it is one notice; the next waits out the gap
#[test]
fn urgent_burst_is_one_notice() {
    let mut e = env(); e.start(); e.kw(Kw::Potato); e.speak("stop"); e.after(3000);
    for i in 0..20 { e.ev(Ev::Urgent { topic: format!("t{}", i % 3) }); e.after(500); }
    e.after(5000);
    let n = |e: &Env| e.acts().matches("Urgent").count();
    assert_eq!(n(&e), 1, "{}", e.acts());
    e.after(voice_core::voice::URGENT_GAP_MS + 2000);
    assert_eq!(n(&e), 2, "the collapsed burst plays once more after the gap: {}", e.acts()); e.ok();
}

/// "switch next" goes to the top of the list, not to the one after the current agent: one order, the core's. The thread `Warm` prepares first is the thread "switch next" goes to: the first of the list that is not the current one.
#[test]
fn switch_next_goes_to_the_top_of_the_list_and_warm_agrees() {
    let mut e = Env::new(Cfg::default(), &["alpha", "beta", "gamma", "delta"]);
    e.ev(Ev::ThreadChanged { name: "gamma".into(), playable: true });
    e.after(10);
    let warm = e.acts.iter().rev().find_map(|(_, a)| if let Act::Warm(n) = a { Some(n.clone()) } else { None }).expect("no Warm");
    assert_eq!(warm[0], "alpha", "{}", e.acts());   // not "delta", the one after gamma
    e.kw(Kw::Potato); e.say(&["switch next"], "Switch next.", 1200); e.after(3000);
    assert!(e.acts.iter().any(|(_, a)| *a == Act::SwitchNext("alpha".into())), "{}", e.acts());
    // when the top is the current thread, the second one
    e.ev(Ev::ThreadChanged { name: "alpha".into(), playable: true }); e.after(10);
    let warm = e.acts.iter().rev().find_map(|(_, a)| if let Act::Warm(n) = a { Some(n.clone()) } else { None }).unwrap();
    assert_eq!(warm[0], "beta");
}

// ---- one sound owner (#531, #541): shell cues and the waiting sound go through the core's queue ----
fn sounds(e: &Env) -> Vec<String> { e.acts.iter().filter_map(|(_, a)| match a { Act::Sound { sound, .. } => Some(format!("{sound:?}")), _ => None }).collect() }
/// A cue asked for by the shell while reading pauses the reading, plays alone, and reading goes on after it; two cues play one after the other.
#[test]
fn cue_waits_its_turn_and_reading_goes_on() {
    let mut e = env(); e.start();
    assert!(e.playing);
    e.ev(Ev::Cue(Earcon::Updated)); e.ev(Ev::Cue(Earcon::Interrupted));
    e.after(5000);
    assert_eq!(sounds(&e), ["Say(Notice(\"The message was updated.\"))", "Say(Notice(\"Playback was interrupted.\"))"], "{}", e.acts());
    assert!(e.playing, "reading did not go on\n{}", e.acts()); e.ok();
}
/// A cue while the human is in a session or speaking is dropped (the screen shows it instead).
#[test]
fn cue_is_dropped_in_a_session() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.after(100);
    e.ev(Ev::Cue(Earcon::Error));
    e.after(500);
    assert!(!sounds(&e).iter().any(|s| s.contains("Something went wrong")), "{}", e.acts()); e.ok();
}
/// The waiting sound plays on an empty line once loading lasts `LOADING_SOUND_AFTER_MS`, never holds reading or other sounds (a cue cuts it first), comes back after them and ends when the shell says so.
#[test]
fn waiting_sound_yields_to_everything() {
    let mut e = env();
    e.ev(Ev::Waiting(true));
    assert!(sounds(&e).is_empty(), "the waiting sound started before {} ms of loading\n{}", voice_core::voice::LOADING_SOUND_AFTER_MS, e.acts());
    e.after(voice_core::voice::LOADING_SOUND_AFTER_MS + 10);
    assert_eq!(sounds(&e), ["Waiting"], "{}", e.acts());
    e.after(3000);
    e.ev(Ev::Cue(Earcon::Updated));
    e.after(2000);
    assert_eq!(sounds(&e), ["Waiting", "Say(Notice(\"The message was updated.\"))", "Waiting"], "{}", e.acts());
    e.ev(Ev::Waiting(false)); e.after(100);
    assert!(e.sound.is_none(), "the waiting sound did not stop\n{}", e.acts()); e.ok();
}
/// An idle app must not keep playing the loading sound: a shell carries out a step's
/// actions in order, and one of them can call back into the core at once (the player reports its state). The nested step's `StopSound` then comes before the shell started
/// the waiting sound the outer step asked for, so no `SoundDone` follows it. The stopped waiting sound frees the sound slot by itself: sounds start and stop again after it.
#[test]
fn waiting_sound_stopped_before_the_shell_started_it_frees_the_slot() {
    let mut e = env();
    e.ev(Ev::Waiting(true)); e.after(voice_core::voice::LOADING_SOUND_AFTER_MS + 10);
    assert_eq!(sounds(&e), ["Waiting"], "{}", e.acts());
    e.sound = None;   // not started yet: the stop below finds nothing playing, so the shell never reports it done
    e.ev(Ev::Waiting(false));
    assert!(e.acts.iter().any(|(_, a)| *a == Act::StopSound), "{}", e.acts());
    e.after(1000);
    e.ev(Ev::Cue(Earcon::Updated)); e.after(100);
    assert_eq!(sounds(&e), ["Waiting", "Say(Notice(\"The message was updated.\"))"], "a sound after the stopped waiting sound never started\n{}", e.acts());
    e.after(3000);
    e.ev(Ev::Waiting(true)); e.after(voice_core::voice::LOADING_SOUND_AFTER_MS + 10);
    assert_eq!(sounds(&e).last().map(String::as_str), Some("Waiting"), "the waiting sound never started again\n{}", e.acts());
    let stops = e.acts.iter().filter(|(_, a)| *a == Act::StopSound).count();
    e.ev(Ev::Waiting(false)); e.after(100);
    assert_eq!(e.acts.iter().filter(|(_, a)| *a == Act::StopSound).count(), stops + 1, "the waiting sound was not stopped\n{}", e.acts());
    assert!(e.sound.is_none(), "{}", e.acts()); e.ok();
}
/// A shell's timer may fire a little early (Firefox in CI: a long silent load): the core looked at its clock, found 149 ms of loading, and nothing
/// asked again. It waits for the rest instead.
#[test]
fn waiting_sound_survives_a_timer_that_fires_early() {
    let mut e = env();
    e.ev(Ev::Waiting(true)); e.after(voice_core::voice::LOADING_SOUND_AFTER_MS - 1);
    e.timers[Timer::Loading as usize] = None; e.ev(Ev::TimerFired(Timer::Loading));
    assert!(sounds(&e).is_empty(), "{}", e.acts());
    e.after(50);
    assert_eq!(sounds(&e), ["Waiting"], "the waiting sound never came\n{}", e.acts());
    e.ev(Ev::Waiting(false)); e.after(100);
    assert!(e.sound.is_none(), "{}", e.acts()); e.ok();
}
/// Loading that ends within `LOADING_SOUND_AFTER_MS` is silent (the shells' own 150 ms timers moved here, migration step 2).
#[test]
fn short_loading_is_silent() {
    let mut e = env();
    e.ev(Ev::Waiting(true)); e.after(100); e.ev(Ev::Waiting(false)); e.after(1000);
    assert!(sounds(&e).is_empty(), "{}", e.acts()); e.ok();
}
/// Speech and reading both cut the waiting sound at once.
#[test]
fn waiting_sound_stops_for_speech_and_reading() {
    let mut e = env();
    e.ev(Ev::Waiting(true)); e.after(1000);
    e.ev(Ev::Onset { utt: 1 }); e.after(10);
    assert!(e.sound.is_none(), "speech did not cut the waiting sound\n{}", e.acts());
    e.ev(Ev::Final { utt: 1, text: "hello".into(), speech_ms: 500, no_speech: 0.0, logprob: -0.1 }); e.after(3000);
    e.start(); e.after(500);
    assert!(e.playing, "{}", e.acts());
    e.ev(Ev::Waiting(false)); e.after(100);   // the audio arrived: the shell stops asking
    assert!(e.playing && e.sound.is_none(), "{}", e.acts()); e.ok();
}

/// The loading sound must play while the next message loads, after a switch or a voice input.
/// The web recorder sends an onset after 180 ms of sound and drops the clip when it holds under 250 ms of speech (a cough, a clank, a breath after the reply): no clip end and no
/// transcript followed, and the core counted the human as speaking for `PENDING_MAX_MS` (30 s), so the waiting sound never started while the next message loaded.
#[test]
fn waiting_sound_plays_after_speech_whose_clip_was_dropped() {
    let mut e = env();
    e.ev(Ev::ThreadChanged { name: "beta".into(), playable: true }); e.after(2000);
    e.ev(Ev::Onset { utt: 7 }); e.after(300);   // a short burst; its clip is dropped: nothing more about utterance 7 ever comes
    e.ev(Ev::Waiting(true));   // the next message's audio is loading
    e.after(voice_core::voice::WAIT_SPEECH_HOLD_MS + 1500);
    assert_eq!(e.sound.map(|(id, _)| e.acts.iter().any(|(_, a)| matches!(a, Act::Sound { id: i, sound: Sound::Waiting } if *i == id))), Some(true), "no waiting sound while loading after a dropped clip\n{}", e.acts());
    e.ok();
}
/// After a voice switch the core itself holds reading while the human (or a noise) speaks: the human waits for the next message, so the waiting sound plays then too,
/// and stops when reading starts.
#[test]
fn waiting_sound_plays_while_reading_is_held_for_speech() {
    let mut e = env();
    e.ev(Ev::Onset { utt: 7 }); e.after(200);   // a noise right after the switch command; its clip is dropped
    e.ev(Ev::ThreadChanged { name: "beta".into(), playable: true });
    e.after(voice_core::voice::WAIT_SPEECH_HOLD_MS + 1500);
    assert!(!e.playing, "{}", e.acts());
    assert!(sounds(&e).iter().any(|s| s == "Waiting"), "silence while reading was held for speech\n{}", e.acts());
    e.after(voice_core::voice::STANDBY_SPEECH_MAX_MS);
    let wait_stop = e.acts.iter().rposition(|(_, a)| matches!(a, Act::StopSound));
    let play = e.acts.iter().rposition(|(_, a)| matches!(a, Act::Play));
    assert!(matches!((wait_stop, play), (Some(s), Some(p)) if s < p), "reading did not start after the speech was over, or the waiting sound stayed over it\n{}", e.acts()); e.ok();
}
/// The same dropped clip never holds the core's own reading for 30 s: outside a session speech with no clip end is over after `STANDBY_SPEECH_MAX_MS`.
#[test]
fn dropped_clip_does_not_hold_reading_for_long() {
    let mut e = env();
    e.ev(Ev::Onset { utt: 7 }); e.after(200);
    assert!(e.core.speaking());
    e.after(voice_core::voice::STANDBY_SPEECH_MAX_MS + 1000);
    assert!(!e.core.speaking(), "speech whose clip never came still counts after {} ms\n{}", voice_core::voice::STANDBY_SPEECH_MAX_MS, e.acts()); e.ok();
}

/// Message chunks are jobs of the one queue: a chunk the shell's player starts while a sound plays is paused in the same step, and plays after the sound.
#[test]
fn chunk_started_over_a_sound_waits_in_the_queue() {
    let mut e = env(); e.start();
    e.ev(Ev::Cue(Earcon::Updated));
    e.ev(Ev::ChunkEnded { more: true }); e.playing = false;
    e.ev(Ev::Cue(Earcon::Interrupted));
    e.playing = true; e.ev(Ev::ChunkStarted);   // the player's own next chunk, while the cue plays
    assert!(!e.playing, "the chunk kept playing over a sound\n{}", e.acts());
    e.after(5000);
    assert!(e.playing, "reading did not go on after the sounds\n{}", e.acts()); e.ok();
}

/// After an agent switch and "resume", what there is to play must play (switch by voice with autoplay left to the shell, then `Play` that the shell could not start; the core stayed on "already reading")
#[test]
fn play_the_shell_cannot_start_is_asked_again() {
    let mut cfg = Cfg::default(); cfg.autoplay = false;
    let mut e = Env::new(cfg, &["weather_viz", "human_mgr"]); e.start();
    e.kw(Kw::Potato); e.speak("switch to weather viz"); e.after(5000);
    assert!(!e.playing, "{}", e.acts());
    e.deaf = 1;
    e.kw(Kw::Potato); e.speak("resume"); e.after(3000);
    assert!(!e.playing && e.core.playing(), "the first Play was to be ignored\n{}", e.acts());
    e.after(6000);
    assert!(e.playing, "no second Play after the first went unanswered\n{}", e.acts()); e.ok();
}

/// With autoplay off, leaving input mode plays nothing: nothing is being read as the
/// input opens, yet something to read in the thread counted as a reading the input had interrupted. However the input ends, nothing starts with autoplay off.
#[test]
fn an_input_starts_no_reading_with_autoplay_off() {
    for end in ["sent", "cancelled", "empty", "command"] {
        let mut cfg = Cfg::default(); cfg.autoplay = false;
        let mut e = Env::new(cfg, &["weather_viz", "human_mgr"]); e.start(); e.after(1000);
        e.ev(Ev::MessageArrived { here: true, own: false, id: 7, sender: 2 }); e.after(1000);
        let asked = |e: &Env| e.acts.iter().filter(|(_, a)| matches!(a, Act::Play | Act::ReadFrom { .. })).count();
        let before = asked(&e);
        e.kw(if end == "command" { Kw::Potato } else { Kw::Attention });
        match end {
            "sent" => { e.speak("please go on"); e.kw(Kw::Tomato); e.speak("tomato"); }
            "cancelled" => { e.speak("please go on"); e.kw(Kw::Tornado); e.speak("tornado"); }
            _ => {}
        }
        e.after(60_000);
        assert_eq!(asked(&e), before, "autoplay is off, yet a reading started after an input that was {end}\n{}", e.acts());
    }
}

/// The other half: a reading the input did interrupt goes on after it, autoplay or not, also one caught between two chunks.
#[test]
fn an_interrupted_reading_goes_on_with_autoplay_off() {
    for between in [false, true] {
        let mut cfg = Cfg::default(); cfg.autoplay = false;
        let mut e = Env::new(cfg, &["weather_viz", "human_mgr"]); e.start(); e.after(1000);
        e.ev(Ev::ChunkStarted); e.playing = true; e.after(1000);
        if between { e.ev(Ev::ChunkEnded { more: true }); e.playing = false; }
        e.kw(Kw::Attention); e.speak("please go on"); e.kw(Kw::Tomato); e.speak("tomato"); e.after(10_000);
        assert!(e.playing, "the reading did not come back (between chunks: {between})\n{}", e.acts());
    }
}

/// 'resume' always asks the shell to play, also when the core believes a reading plays
#[test]
fn resume_always_asks() {
    let mut cfg = Cfg::default(); cfg.autoplay = false;
    let mut e = Env::new(cfg, &["weather_viz", "human_mgr"]); e.start();
    e.deaf = 100;
    e.kw(Kw::Potato); e.speak("resume"); e.after(15_000);
    let asked = e.acts.iter().filter(|(_, a)| matches!(a, Act::Play)).count();
    assert!(!e.core.playing(), "{}", e.acts());
    e.deaf = 0;
    e.kw(Kw::Potato); e.speak("resume"); e.after(3000);
    assert!(e.playing && e.acts.iter().filter(|(_, a)| matches!(a, Act::Play)).count() > asked, "{}", e.acts()); e.ok();
}

/// Agent messages must play, not just the loading sound over and over: each chunk's audio comes after the
/// waiting sound; the shell stopped it (`Waiting(false)`, `StopSound`) and started the chunk at once, so `ChunkStarted` came before the sound's `SoundDone`.
/// The core counted the waiting sound being stopped as a sound reading must not overlap: it paused the new chunk and asked `Play` again after `SoundDone`
/// (nvim restarted the chunk from a stale position: an empty clip, ~0.3 s, and on to the next chunk). The waiting sound never holds reading, also while it ends.
#[test]
fn chunk_started_while_the_waiting_sound_ends_is_not_paused() {
    let mut e = env(); e.start(); e.after(1000);
    e.ev(Ev::ChunkEnded { more: true }); e.playing = false;   // the next chunk loads
    e.ev(Ev::Waiting(true)); e.after(1500);
    assert_eq!(sounds(&e).last().map(String::as_str), Some("Waiting"), "{}", e.acts());
    let n = e.acts.len();
    e.ev(Ev::Waiting(false));   // the audio is ready: the shell stops the sound and starts the chunk in the same turn, before the sound's end is reported
    e.playing = true; e.ev(Ev::ChunkStarted);
    e.after(2000);
    let later: Vec<String> = e.acts[n..].iter().filter(|(_, a)| matches!(a, Act::Pause | Act::Play | Act::ReadFrom { .. })).map(|(_, a)| format!("{a:?}")).collect();
    assert!(later.is_empty(), "the chunk that started was paused or asked again: {later:?}\n{}", e.acts());
    assert!(e.playing, "{}", e.acts()); e.ok();
}

// ---- migration step 2: the core is the only owner of the loading sound, the offline sentence and which notices are tones ----
fn says(e: &Env, t: &str) -> usize { sounds(e).iter().filter(|s| s.contains(t)).count() }
/// A lost connection with no message must not sound like a message loading.
/// So: "connection lost" once, then silence; "reconnected" when it is back. The waiting sound means only "audio is loading".
#[test]
fn lost_connection_is_said_once_not_the_loading_sound() {
    let mut e = env();
    e.ev(Ev::Waiting(true)); e.after(500);
    assert_eq!(sounds(&e), ["Waiting"], "{}", e.acts());
    e.ev(Ev::Conn(ConnState::Retrying)); e.after(2000);
    assert_eq!(says(&e, "Connection lost."), 0, "retrying is not lost\n{}", e.acts());
    e.ev(Ev::Conn(ConnState::Offline)); e.after(5000);
    e.ev(Ev::Conn(ConnState::Retrying)); e.ev(Ev::Conn(ConnState::Offline)); e.ev(Ev::Cue(Earcon::Disconnected)); e.after(20_000);
    assert_eq!(says(&e, "Connection lost."), 1, "{}", e.acts());
    let n = sounds(&e).len();
    assert_eq!(sounds(&e).last().map(String::as_str), Some("Say(Notice(\"Connection lost.\"))"), "a sound after the offline sentence\n{}", e.acts());
    assert!(e.sound.is_none(), "something still sounds while offline\n{}", e.acts());
    e.ev(Ev::Cue(Earcon::Interrupted)); e.after(3000);
    assert_eq!(sounds(&e).len(), n, "an interruption while offline was said again\n{}", e.acts());
    e.ev(Ev::Conn(ConnState::Live)); e.after(3000);
    assert_eq!(says(&e, "Reconnected."), 1, "{}", e.acts());
    assert_eq!(sounds(&e).last().map(String::as_str), Some("Waiting"), "the loading sound did not come back after the reconnect while audio still loads\n{}", e.acts());
    e.ok();
}
/// A short drop that came back before the sentence could be said (the human was in a session) says nothing at all.
#[test]
fn connection_back_before_lost_was_said_says_nothing() {
    let mut e = env();
    e.kw(Kw::Attention); e.after(100);
    e.ev(Ev::Conn(ConnState::Offline)); e.after(500); e.ev(Ev::Conn(ConnState::Live)); e.after(500);
    e.kw(Kw::Tornado); e.after(5000);
    assert_eq!(says(&e, "Connection lost.") + says(&e, "Reconnected."), 0, "{}", e.acts()); e.ok();
}
/// With voice control off, the nvim plugin makes no sound on disconnect, reconnect or reload.
#[test]
fn voice_off_connection_and_reload_are_silent() {
    let mut e = env();
    e.ev(Ev::VoiceOn(false)); e.after(100);
    let n = sounds(&e).len();
    e.ev(Ev::Conn(ConnState::Offline)); e.after(5000); e.ev(Ev::Conn(ConnState::Live)); e.after(5000);
    e.ev(Ev::Cue(Earcon::Reload)); e.after(2000);
    assert_eq!(sounds(&e).len(), n, "a sound with voice control off\n{}", e.acts());
    e.ev(Ev::VoiceOn(true)); e.after(2000);
    assert_eq!(says(&e, "Connection lost.") + says(&e, "Reconnected."), 0, "told late\n{}", e.acts());
    e.ev(Ev::Conn(ConnState::Offline)); e.after(5000); e.ev(Ev::VoiceOn(false)); e.after(100);
    e.ev(Ev::Conn(ConnState::Live)); e.after(5000);
    assert_eq!((says(&e, "Connection lost."), says(&e, "Reconnected.")), (1, 0), "{}", e.acts());
    e.ev(Ev::VoiceOn(true)); e.after(100); e.ev(Ev::Cue(Earcon::Reload)); e.after(2000);
    assert_eq!(says(&e, "The app was reloaded."), 1, "{}", e.acts()); e.ok();
}
/// The end of the messages is a beep, not words: the reading ran out -> the `End` tone, no sentence.
#[test]
fn end_of_messages_is_a_beep() {
    let mut e = env(); e.start(); e.after(1000);
    e.playing = false; e.content = false; e.ev(Ev::ChunkEnded { more: false }); e.ev(Ev::QueueEnd); e.after(2000);
    assert_eq!(sounds(&e), ["Earcon(End)"], "{}", e.acts()); e.ok();
}
/// A vague "something went wrong" sound is useless and each problem should be said in words:
/// a generic error plays nothing; each problem a shell reports by name is its own sentence.
#[test]
fn problems_are_named_sentences_and_a_generic_error_is_silent() {
    let mut e = env();
    e.ev(Ev::Cue(Earcon::Error)); e.after(2000);
    assert!(sounds(&e).is_empty(), "{}", e.acts());
    for (c, t) in [(Earcon::UploadFailed, "The upload failed."), (Earcon::TranscribeFailed, "The transcription failed."), (Earcon::NoPrevious, "There is no previous conversation."), (Earcon::NoOther, "There is no other conversation.")] {
        e.ev(Ev::Cue(c)); e.after(3000);
        assert_eq!(says(&e, t), 1, "{c:?}\n{}", e.acts());
    }
    e.ok();
}
/// Indicator sounds must not vanish. Since dfaa82b problems are 2-3 s sentences, not 0.3 s tones, and any onset
/// (the human, a cough, the room) stopped the sound playing for good. A problem sentence cut by speech is said again once the human is quiet.
#[test]
fn notice_cut_by_speech_is_said_again() {
    let mut e = env();
    e.ev(Ev::Cue(Earcon::Updated)); e.after(300);
    e.ev(Ev::Onset { utt: 1 }); e.after(200); e.ev(Ev::ClipEnd { utt: 1 }); e.ev(Ev::Final { utt: 1, text: "".into(), speech_ms: 300, no_speech: 0.9, logprob: -2.0 });
    e.after(8000);
    assert_eq!(says(&e, "The message was updated."), 2, "the cut sentence was not said again\n{}", e.acts());
    // cut a second time: dropped (no loop)
    e.ev(Ev::Cue(Earcon::Limited)); e.after(300);
    e.ev(Ev::Onset { utt: 2 }); e.after(200); e.ev(Ev::Final { utt: 2, text: "".into(), speech_ms: 300, no_speech: 0.9, logprob: -2.0 }); e.after(500);
    e.ev(Ev::Onset { utt: 3 }); e.after(200); e.ev(Ev::Final { utt: 3, text: "".into(), speech_ms: 300, no_speech: 0.9, logprob: -2.0 }); e.after(8000);
    assert!(says(&e, "rate limited") <= 2, "{}", e.acts()); e.ok();
}
/// The 96b57f3 interleaving (the waiting sound stopped, the chunk started before its `SoundDone`) with a cue arriving meanwhile: the cue is still played.
#[test]
fn cue_while_the_waiting_sound_ends_is_played() {
    let mut e = env(); e.start(); e.after(1000);
    e.ev(Ev::ChunkEnded { more: true }); e.playing = false;
    e.ev(Ev::Waiting(true)); e.after(1500);
    e.ev(Ev::Waiting(false)); e.playing = true; e.ev(Ev::ChunkStarted);
    e.ev(Ev::Cue(Earcon::Updated));
    e.after(6000);
    assert_eq!(says(&e, "The message was updated."), 1, "{}", e.acts());
    assert!(e.playing, "reading did not go on\n{}", e.acts()); e.ok();
}
/// The loading sound plays while the next message loads, after a switch or a voice input.
/// With the shells reporting only that audio loads, the core plays the waiting sound after a voice switch and after a reply.
#[test]
fn loading_sound_after_a_voice_switch_and_after_a_reply() {
    let mut e = Env::new(Cfg::default(), &["weather_viz", "human_mgr"]); e.start();
    e.kw(Kw::Potato); e.speak("switch to human manager"); e.after(2500);
    let n = sounds(&e).len();
    e.playing = false; e.ev(Ev::Waiting(true)); e.after(1000);
    assert!(sounds(&e)[n..].iter().any(|s| s == "Waiting"), "no loading sound after the switch\n{}", e.acts());
    e.ev(Ev::Waiting(false)); e.after(100);
    e.kw(Kw::Attention); e.speak("hello there"); e.kw(Kw::Tomato); e.after(5000);
    let n = sounds(&e).len();
    e.playing = false; e.ev(Ev::Waiting(true)); e.after(1000);
    assert!(sounds(&e)[n..].iter().any(|s| s == "Waiting"), "no loading sound after the reply\n{}", e.acts());
}
/// Switching threads plays no loading sound with voice control off
/// and no message with autoplay off: a switch alone is no wait for audio. With autoplay off (or voice control off) the core neither plays nor sounds after a switch;
/// only a shell that really loads audio (`Waiting`) gets the sound.
#[test]
fn a_switch_with_nothing_to_read_has_no_loading_sound_and_no_play() {
    let mut cfg = Cfg::default(); cfg.autoplay = false;
    let mut e = Env::new(cfg, &["weather_viz", "human_mgr"]);
    e.ev(Ev::VoiceOn(true)); e.after(100);
    e.kw(Kw::Potato); e.speak("switch to human manager"); e.after(4000);
    assert!(!sounds(&e).iter().any(|s| s == "Waiting"), "loading sound after a switch with autoplay off\n{}", e.acts());
    assert!(!e.acts.iter().any(|(_, a)| matches!(a, Act::Play)), "autoplay off, yet the switch asked Play\n{}", e.acts());
    let mut e = env();
    e.ev(Ev::VoiceOn(false));
    e.ev(Ev::ThreadChanged { name: "beta".into(), playable: true }); e.after(4000);
    assert!(sounds(&e).is_empty(), "voice control off: a switch sounded\n{}", e.acts());
}
/// The web's 20 s rule for "playback was interrupted" is the core's: a player breaking off again and again is said once per `INTERRUPT_GAP_MS`.
#[test]
fn interrupted_is_said_at_most_every_20_s() {
    let mut e = env();
    for _ in 0..5 { e.ev(Ev::Cue(Earcon::Interrupted)); e.after(3000); }
    assert_eq!(says(&e, "Playback was interrupted."), 1, "{}", e.acts());
    e.after(voice_core::voice::INTERRUPT_GAP_MS); e.ev(Ev::Cue(Earcon::Interrupted)); e.after(3000);
    assert_eq!(says(&e, "Playback was interrupted."), 2, "{}", e.acts()); e.ok();
}
/// nvim: a cold "Now on beta" took 3.6 s to render and held the core's line, so the waiting sound never started while the next message loaded
/// (so no loading sound was heard after a switch). A slow announce gives way to the waiting sound and is said when loading ends.
#[test]
fn slow_announce_does_not_hold_back_the_loading_sound() {
    let mut e = env();
    e.ev(Ev::VoiceOn(true));
    e.ev(Ev::Announce("beta".into())); e.after(10);
    let id = e.sound.map(|(i, _)| i).unwrap();
    e.sound = Some((id, u64::MAX / 4));   // the shell is still rendering it
    e.ev(Ev::Waiting(true)); e.after(voice_core::voice::ANNOUNCE_SLOW_MS + 200);
    assert_eq!(sounds(&e).last().map(String::as_str), Some("Waiting"), "the slow announce held the loading sound back\n{}", e.acts());
    e.ev(Ev::Waiting(false)); e.after(3000);
    assert_eq!(sounds(&e).iter().filter(|s| s.contains("Announce")).count(), 2, "the announce was not said after loading\n{}", e.acts());
}
/// "Now on <agent>" is said as soon as the switch opens the thread, not after its first message has loaded:
/// a slow announce is said as soon as its speech is made, while the message still loads, and the waiting sound comes back after it.
#[test]
fn slow_announce_is_said_before_loading_ends() {
    let slow = || {
        let mut e = env();
        e.ev(Ev::VoiceOn(true));
        e.ev(Ev::Announce("beta".into())); e.after(10);
        let id = e.sound.map(|(i, _)| i).unwrap();
        e.sound = Some((id, u64::MAX / 4));   // the shell is still rendering it
        e.ev(Ev::Waiting(true)); e.after(voice_core::voice::ANNOUNCE_SLOW_MS + 200);
        e
    };
    let mut e = slow();
    e.ev(Ev::AnnounceReady("alpha".into())); e.after(100);
    assert_eq!(sounds(&e).last().map(String::as_str), Some("Waiting"), "another thread's announce\n{}", e.acts());
    e.ev(Ev::AnnounceReady("beta".into())); e.after(3000);
    let heard = sounds(&e);
    assert!(heard[heard.len() - 2].contains("Announce") && heard[heard.len() - 1] == "Waiting", "{heard:?}\n{}", e.acts());
    e.ev(Ev::Waiting(false)); e.after(3000);
    assert_eq!(sounds(&e).iter().filter(|s| s.contains("Announce")).count(), 2, "said again after loading\n{}", e.acts());
    // speech that is ready but long is heard to its end, once
    let mut e = env();
    e.ev(Ev::VoiceOn(true)); e.ev(Ev::Announce("beta".into())); e.after(10);
    let id = e.sound.map(|(i, _)| i).unwrap(); e.sound = Some((id, e.now + 4000));
    e.ev(Ev::AnnounceReady("beta".into())); e.ev(Ev::Waiting(true)); e.after(3500);
    assert!(!sounds(&e).iter().any(|s| s == "Waiting"), "cut while it was spoken\n{}", e.acts());
    e.after(1000);
    assert_eq!(sounds(&e).last().map(String::as_str), Some("Waiting"), "{}", e.acts());
    // switched on before it was made: the thread left is not announced any more
    let mut e = slow();
    e.ev(Ev::ThreadChanged { name: "gamma".into(), playable: false }); e.ev(Ev::AnnounceReady("beta".into())); e.ev(Ev::Waiting(false)); e.after(3000);
    assert_eq!(sounds(&e).iter().filter(|s| s.contains("beta")).count(), 1, "{}", e.acts());
}

/// Commands must not wait for the end of speech: a partial that already is one complete command runs at once, once;
/// a partial that a longer command extends ("next" -> "next message") waits for more.
#[test]
fn complete_command_runs_from_its_partial() {
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.after(100);
    e.utt += 1; let utt = e.utt;
    e.ev(Ev::Onset { utt });
    e.after(300); e.ev(Ev::Partial { utt, text: "Switch back".into() });
    let at = e.now;
    assert!(e.acts.iter().any(|(t, a)| *t == at && matches!(a, Act::SwitchBack)), "{}", e.acts());
    e.after(1500); e.ev(Ev::Final { utt, text: "Switch back.".into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.1 }); e.after(3000);
    assert_eq!(e.acts.iter().filter(|(_, a)| matches!(a, Act::SwitchBack)).count(), 1, "{}", e.acts());
    // "next" alone runs at once where a partial comes after a pause, and what follows it corrects the move; in a stream it waits for "message" or "agent"
    for (stream, rest) in [(false, "message"), (true, "message"), (false, "agent"), (true, "agent")] {
        let mut e = env(); e.start();
        if stream { e.ev(Ev::Segment { start_ms: 0, text: "Hm.".into() }); }
        e.kw(Kw::Potato); e.after(500);
        e.utt += 1; let utt = e.utt;
        e.ev(Ev::Onset { utt }); e.after(300); e.ev(Ev::Partial { utt, text: "Next".into() }); e.after(300);
        assert_eq!(e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(_) | Act::SwitchNext(_))), !stream, "{}", e.acts());
        assert!(e.core.wants_text(e.now), "the rest of that speech still counts, also when command mode is over: {}", e.acts());
        e.ev(Ev::Final { utt, text: format!("Next {rest}."), speech_ms: 900, no_speech: 0.0, logprob: -0.1 }); e.after(3000);
        let by = |w: bool| e.acts.iter().filter_map(|(_, a)| if let Act::Navigate(n) = a { (n.whole == w).then_some(n.dir * n.count as i32) } else { None }).sum::<i32>();
        let switches = e.acts.iter().filter(|(_, a)| matches!(a, Act::SwitchNext(_))).count();
        if rest == "message" { assert_eq!((by(false), by(true), switches), (0, 1, 0), "{stream} {}", e.acts()); } else { assert_eq!((by(true), switches), (0, 1), "{stream} {}", e.acts()); }
        assert!(!e.acts.iter().any(|(_, a)| matches!(a, Act::Notify(_))), "{}", e.acts());
        e.after(10_000); assert!(!e.core.wants_text(e.now), "all is said: {}", e.acts());
    }
    // its transcript never comes: the large model does not run on for it
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.after(500); e.utt += 1; let utt = e.utt;
    e.ev(Ev::Onset { utt }); e.after(300); e.ev(Ev::Partial { utt, text: "Next".into() }); e.after(60_000);
    assert!(!e.core.wants_text(e.now), "{}", e.acts());
}

/// A switch to a thread whose final message is only a pending-item footer still asks to play, so the end sounds: the web told the core such a thread had nothing to read
/// (`playable` false), so after "Now on X" the core never asked for autoplay; the web's own try came while
/// the human still spoke the command and was dropped, so the footer-only message was never marked read and no end beep came. A thread with unread messages asks for reading
/// after the announce, also when what is unread has nothing to say (the shell's autoplay marks it read and beeps the end).
#[test]
fn switch_to_unread_with_nothing_to_say_still_asks_for_autoplay() {
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.speak("switch to weather viz");
    let n = e.acts.len();
    e.after(5000);
    assert!(e.acts[n..].iter().any(|(_, a)| matches!(a, Act::Sound { sound: Sound::Announce(_), .. })), "{}", e.acts());
    assert!(e.acts[n..].iter().any(|(_, a)| matches!(a, Act::Play)), "no autoplay asked after the announce:\n{}", e.acts());
    // nothing to say: the shell plays nothing and says the reading ended; the end beep comes, no further asks
    e.ev(Ev::ChunkEnded { more: false }); e.ev(Ev::QueueEnd);
    let m = e.acts.len(); e.after(10_000);
    assert!(e.acts[m - 1..].iter().any(|(_, a)| matches!(a, Act::Sound { sound: Sound::Earcon(Earcon::End), .. })), "no end beep:\n{}", e.acts());
    assert!(!e.acts[m..].iter().any(|(_, a)| matches!(a, Act::Play)), "autoplay asked again:\n{}", e.acts());
}

/// nvim e2e `end_word_kws_and_final` on a Mac: the transcript carried the end word while the start tone still played (the reply went, its end tone queued
/// behind the start tone), then the on-device spotter's hit of the same end word came as a control word and cut every sound, so the end tone was never heard.
#[test]
fn end_word_spotted_after_the_transcript_keeps_the_end_tone() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention);   // the start tone plays
    e.utt += 1; let u = e.utt;
    e.ev(Ev::Onset { utt: u });
    e.ev(Ev::Partial { utt: u, text: "please fix the build tomato".into() });   // the reply goes; the start tone is still playing
    assert_eq!(e.sent, ["please fix the build"], "{}", e.acts());
    e.kw(Kw::Tomato);   // the spotter's hit of the same end word
    e.after(3000);
    let done = e.acts.iter().filter(|(_, a)| matches!(a, Act::Sound { sound: Sound::Earcon(Earcon::Done), .. })).count();
    assert_eq!(done, 1, "the end tone must play once\n{}", e.acts());
    e.ok();
}

// ---- two-step keyword check: the spotter hit acts at once, the transcriber confirms it, and it rolls back if not confirmed ----
/// The spotter hears `k` while utterance `text` is being spoken: onset, the hit, then the utterance's final transcript.
fn hit_in(e: &mut Env, k: Kw, text: &str) {
    e.utt += 1; let u = e.utt;
    e.ev(Ev::Onset { utt: u }); e.after(300); e.kw(k); e.after(400);
    e.ev(Ev::Final { utt: u, text: text.into(), speech_ms: 900, no_speech: 0.0, logprob: -0.2 });
}
fn drafts(e: &Env) -> Vec<String> { e.acts.iter().filter_map(|(_, a)| match a { Act::Draft(t) => Some(t.clone()), _ => None }).collect() }
#[test]
fn kw_check_attention() {
    // background speech fired the start word; its transcript has no start word: the session closes silently and reading goes on
    for noise in ["seven paper kites.", "那边有鱼，那边有鱼，那边有鱼。"] {
        let mut e = env(); e.start();
        hit_in(&mut e, Kw::Attention, noise); e.after(3000);
        assert!(!e.core.session_open() && e.playing && e.sent.is_empty(), "{}", e.acts());
        assert!(!sounds(&e).iter().any(|s| s.contains("Cancel") || s.contains("Empty")), "{}", e.acts());
        e.after(30_000); assert!(e.sent.is_empty()); e.ok();
    }
    // a true start word stays
    let mut e = env(); e.start();
    hit_in(&mut e, Kw::Attention, "Attention. Fix the build."); e.after(1000);
    assert!(e.core.session_open(), "{}", e.acts());
    e.kw(Kw::Tomato); e.after(3000);
    assert_eq!(e.sent, ["Fix the build."], "{}", e.acts()); e.ok();
}
#[test]
fn kw_check_potato() {
    // the command word fired on other speech: the command session closes silently, nothing runs, reading goes on
    let mut e = env(); e.start();
    hit_in(&mut e, Kw::Potato, "about lunch then"); e.after(3000);
    assert!(!e.core.session_open() && e.playing && e.sent.is_empty(), "{}", e.acts());
    assert!(!e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(_) | Act::Notify(_))) && drafts(&e).iter().all(|d| d.is_empty()), "{}", e.acts()); e.ok();
    // a true command word runs its command; a transcript that is all known commands counts as one (the transcriber dropped the word)
    for said in ["Potato. Next.", "Next."] {
        let mut e = env(); e.start();
        hit_in(&mut e, Kw::Potato, said); e.after(3000);
        assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(_))), "{said}: {}", e.acts()); e.ok();
    }
}
/// "potato", "back" must not go to the agent as a sentence, when the clip of the spotted command word is misheard as one.
#[test]
fn misheard_command_word_never_becomes_a_reply() {
    for heard in ["I don't know.", "La, la, la, la, la, la, la, la, la, la, la, la,"] {
        let mut e = env(); e.start();
        hit_in(&mut e, Kw::Potato, heard);
        assert!(e.core.in_command(), "{heard}: {}", e.acts());
        e.after(2000); e.speak("Back."); e.after(3000);
        assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(n) if n.dir == -1)), "{heard}: {}", e.acts());
        e.speak("Tomato."); e.after(30_000);
        assert!(e.sent.is_empty() && !e.core.session_open(), "{heard}: {}", e.acts()); e.ok();
    }
    // a sentence that is a command still runs, and one said on its own after the command word is still kept as a reply
    let mut e = env(); e.start();
    hit_in(&mut e, Kw::Potato, "Switch to weather viz."); e.after(3000);
    assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::SwitchThread(_))), "{}", e.acts()); e.ok();
    let mut e = env(); e.start();
    hit_in(&mut e, Kw::Potato, "Potato."); e.speak("Please fix the build now."); e.after(1000);
    assert!(e.core.session_open() && !e.core.in_command(), "{}", e.acts());
}
#[test]
fn kw_check_tomato() {
    // the end sound means the session is over: a transcript without the end word never reopens the reply; its words go with it
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("Please check the logs");
    hit_in(&mut e, Kw::Tomato, "and the tests too"); e.after(5000);
    assert_eq!(e.sent, ["Please check the logs and the tests too"], "{}", e.acts());
    assert!(!e.core.session_open() && !e.acts().contains("false end word"), "{}", e.acts()); e.ok();
    // a true end word sends at once
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("Please check the logs");
    hit_in(&mut e, Kw::Tomato, "and the tests too. Tomato."); e.after(3000);
    assert_eq!(e.sent, ["Please check the logs and the tests too."], "{}", e.acts());
    assert!(!e.core.session_open()); e.ok();
}
#[test]
fn kw_check_tornado() {
    // a false cancel word discarded a reply: the reply comes back with its text (and the words of the utterance), nothing is sent twice
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("Keep this reply");
    hit_in(&mut e, Kw::Tornado, "and keep going"); e.after(1000);
    assert!(e.core.session_open() && e.sent.is_empty(), "{}", e.acts());
    assert_eq!(e.draft, "Keep this reply and keep going", "{}", e.acts());
    e.kw(Kw::Tomato); e.after(3000);
    assert_eq!(e.sent, ["Keep this reply and keep going"], "{}", e.acts()); e.ok();
    // a true cancel word discards the reply for good
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("Throw this away");
    hit_in(&mut e, Kw::Tornado, "Tornado."); e.after(30_000);
    assert!(e.sent.is_empty() && !e.core.session_open() && e.playing, "{}", e.acts()); e.ok();
}
/// A final of `utt`.
fn said(e: &mut Env, utt: u64, text: &str) { e.ev(Ev::Final { utt, text: text.into(), speech_ms: 900, no_speech: 0.0, logprob: -0.2 }); }
/// Speech whose clip was cut; its transcript is still to come. Returns its utterance.
fn clip(e: &mut Env, ms: u64) -> u64 { e.utt += 1; let u = e.utt; e.ev(Ev::Onset { utt: u }); e.after(ms); e.ev(Ev::ClipEnd { utt: u }); u }
/// Cancelling is strict: what the device alone takes for the cancel word does not discard a reply. No speech was being
/// transcribed, or its transcript was empty, a filler, or failed: the reply is open again; then the end word sends it.
#[test]
fn cancel_word_only_the_device_heard_discards_nothing() {
    for how in ["no speech", "empty", "filler", "too short", "upload failed", "never answered"] {
        for swap in [false, true] {
            let mut e = env(); e.swap = swap; e.start();
            e.kw(Kw::Attention); e.speak("Count the boxes in the blue room");
            let u = if how == "no speech" { None } else { e.utt += 1; let u = e.utt; e.ev(Ev::Onset { utt: u }); e.after(400); Some(u) };
            e.kw(Kw::Tornado); e.after(500);
            if let Some(utt) = u { match how { "empty" => said(&mut e, utt, ""), "filler" => said(&mut e, utt, "嗯。"), "too short" => e.ev(Ev::Failed { utt }), "upload failed" => e.ev(Ev::Unheard { utt }), _ => {} } }
            e.after(if how == "never answered" { 40_000 } else { 6000 });
            assert!(e.core.session_open(), "{how}: {}", e.acts());
            assert_eq!(e.draft, "Count the boxes in the blue room", "{how}: {}", e.acts());
            e.kw(Kw::Tomato); e.after(3000);
            assert_eq!(e.sent, ["Count the boxes in the blue room"], "{how}: {}", e.acts()); e.ok();
        }
    }
}
/// An empty reply has nothing to lose: cancelled on the device, it stays closed (web scenario `urgentNoticeWaitsForInputSession`), unless its speech turns out to be words.
#[test]
fn cancel_word_on_an_empty_reply_stands() {
    for how in ["no speech", "empty", "words"] {
        let mut e = env(); e.start();
        e.kw(Kw::Attention); e.after(500);
        if how != "no speech" { e.utt += 1; let u = e.utt; e.ev(Ev::Onset { utt: u }); e.after(300); }
        e.kw(Kw::Tornado); e.after(500);
        let u = e.utt; if how == "empty" { said(&mut e, u, ""); } else if how == "words" { said(&mut e, u, "Count the boxes"); }
        e.after(8000);
        assert_eq!(e.core.session_open(), how == "words", "{how}: {}", e.acts());
        assert_eq!(e.opens, if how == "words" { 2 } else { 1 }, "{how}: {}", e.acts()); e.ok();
    }
}
/// The cancel word the device heard is in a transcript, whichever one: the reply is discarded, and stays so.
#[test]
fn cancel_word_heard_and_transcribed_discards() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("Count the boxes"); e.kw(Kw::Tornado); e.after(1500); e.speak("Tornado."); e.after(60_000);
    assert!(!e.core.session_open() && e.sent.is_empty(), "{}", e.acts()); e.ok();
}
/// The done sound must not be followed by the cancel sound: after the end word
/// the reply goes, whatever the device takes for the cancel word; only a transcript with the word discards it, and "restore" still has it.
#[test]
fn cancel_word_after_the_end_word_needs_a_transcript() {
    for heard in ["", "Tomato.", "failed", "Tornado."] {
        let mut e = env(); e.start();
        e.kw(Kw::Attention); let a = clip(&mut e, 2000); e.kw(Kw::Tomato); e.after(300);
        e.utt += 1; let b = e.utt; e.ev(Ev::Onset { utt: b }); e.after(200); e.kw(Kw::Tornado); e.after(300); e.ev(Ev::ClipEnd { utt: b });
        if heard == "failed" { e.ev(Ev::Failed { utt: b }); } else { said(&mut e, b, heard); }
        e.after(500); said(&mut e, a, "Count the boxes in the blue room. Tomato."); e.after(4000);
        if heard == "Tornado." {
            assert!(e.sent.is_empty() && !e.core.session_open(), "{}", e.acts());
            e.kw(Kw::Potato); e.speak("Restore."); e.after(500);
            assert!(e.core.session_open(), "{}", e.acts());
        } else { assert_eq!(e.sent, ["Count the boxes in the blue room."], "{heard}: {}", e.acts()); }
        e.ok();
    }
}
/// On a slow network a transcript may come long after the speech began: the reply must not be dropped (cancel tone) before it.
#[test]
fn slow_network_loses_no_reply() {
    for (late, swap) in [(27_000, false), (27_000, true), (120_000, false), (240_000, true)] {
        let mut e = env(); e.swap = swap; e.start();
        e.kw(Kw::Attention); let u = clip(&mut e, 16_000); e.kw(Kw::Tomato); e.after(late);
        assert!(e.sent.is_empty(), "{late}: {}", e.acts());
        said(&mut e, u, "Two owls sleep under the wooden bridge. Tomato."); e.after(3000);
        assert_eq!(e.sent, ["Two owls sleep under the wooden bridge."], "{late}: {}", e.acts());
        assert!(!e.acts().contains("Earcon(Cancel)") && e.audio.is_empty(), "{}", e.acts()); e.ok();
    }
    // the same, the reply still open when it comes, and a later part back before an earlier one
    let mut e = env(); e.start();
    e.kw(Kw::Attention); let a = clip(&mut e, 9000); let b = clip(&mut e, 4000); e.after(40_000);
    said(&mut e, b, "then the second part"); e.kw(Kw::Tomato); e.after(40_000);
    said(&mut e, a, "The first part"); e.after(3000);
    assert_eq!(e.sent, ["The first part then the second part"], "{}", e.acts()); e.ok();
}
/// The transcription fails for good: the reply goes with the audio, also when no word of it was transcribed, when it ends by silence, and when nothing answers at all.
#[test]
fn reply_that_cannot_be_transcribed_goes_as_audio() {
    let fail = |e: &mut Env, utt: u64| e.ev(Ev::Unheard { utt });
    let mut e = env(); e.start();
    e.kw(Kw::Attention); let u = clip(&mut e, 5000); e.kw(Kw::Tomato); e.after(20_000); fail(&mut e, u); e.after(3000);
    assert_eq!((&e.sent[..], &e.audio[..]), (&[String::new()][..], &[vec![u]][..]), "{}", e.acts()); e.ok();
    // aside already, with words before it
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("Fix the build"); let u = clip(&mut e, 5000); e.kw(Kw::Tomato); e.after(60_000); assert!(e.sent.is_empty(), "{}", e.acts()); fail(&mut e, u); e.after(3000);
    assert_eq!((&e.sent[..], &e.audio[..]), (&["Fix the build".to_string()][..], &[vec![u]][..]), "{}", e.acts()); e.ok();
    // no end word
    let mut e = env(); e.start();
    e.kw(Kw::Attention); let u = clip(&mut e, 5000); e.after(20_000); fail(&mut e, u); e.after(40_000);
    assert_eq!((e.sent.len(), &e.audio[..]), (1, &[vec![u]][..]), "{}", e.acts()); e.ok();
    // never answered
    let mut e = env(); e.start();
    e.kw(Kw::Attention); let u = clip(&mut e, 5000); e.kw(Kw::Tomato); e.after(400_000);
    assert_eq!((e.sent.len(), &e.audio[..]), (1, &[vec![u]][..]), "{}", e.acts()); e.ok();
    // cancelled, then asked back
    let mut e = env(); e.start();
    e.kw(Kw::Attention); let u = clip(&mut e, 5000); fail(&mut e, u); e.speak("Tornado."); e.after(1000); assert!(!e.core.session_open(), "{}", e.acts());
    e.kw(Kw::Attention); e.speak("Another one"); e.kw(Kw::Tomato); e.after(3000); assert!(e.audio.is_empty(), "{}", e.acts());
    e.kw(Kw::Potato); e.speak("Restore."); e.after(500); e.kw(Kw::Tomato); e.after(3000);
    assert_eq!((e.sent.len(), &e.audio[..]), (2, &[vec![u]][..]), "{}", e.acts()); e.ok();
    // speech outside a reply is nobody's
    let mut e = env(); e.start(); let u = clip(&mut e, 2000); fail(&mut e, u); e.after(3000);
    assert!(e.sent.is_empty() && e.audio.is_empty(), "{}", e.acts()); e.ok();
}
/// The check survives a live swap (snapshot v6).
#[test]
fn kw_check_survives_a_swap() {
    let mut e = env(); e.swap = true; e.start();
    e.kw(Kw::Attention); e.speak("Keep this reply");
    hit_in(&mut e, Kw::Tornado, "and keep going"); e.after(1000);
    assert_eq!(e.draft, "Keep this reply and keep going", "{}", e.acts()); e.ok();
}
/// Review #1: a false cancel word fired in utterance B while utterance A's transcript was still on its way: A's words come back too.
#[test]
fn kw_check_tornado_keeps_an_earlier_pending_utterance() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("Keep this");
    e.utt += 1; let a = e.utt; e.ev(Ev::Onset { utt: a }); e.after(800); e.ev(Ev::ClipEnd { utt: a });
    e.utt += 1; let b = e.utt; e.ev(Ev::Onset { utt: b }); e.after(300); e.kw(Kw::Tornado); e.after(300);
    e.ev(Ev::Final { utt: a, text: "reply part two".into(), speech_ms: 800, no_speech: 0.0, logprob: -0.2 });
    e.after(200);
    e.ev(Ev::Final { utt: b, text: "and keep going".into(), speech_ms: 600, no_speech: 0.0, logprob: -0.2 });
    e.after(500);
    assert_eq!(e.draft, "Keep this reply part two and keep going", "{}", e.acts());
    e.kw(Kw::Tomato); e.after(3000);
    assert_eq!(e.sent, ["Keep this reply part two and keep going"], "{}", e.acts()); e.ok();
}
/// Review #2: a garbled start word with real dictation after it keeps the dictation (the session stays open).
#[test]
fn kw_check_garbled_start_word_keeps_the_dictation() {
    for said in ["Tension. Fix the build before lunch.", "Hattention fix the build before lunch"] {
        let mut e = env(); e.start();
        hit_in(&mut e, Kw::Attention, said); e.after(1000);
        assert!(e.core.session_open() && e.draft.to_lowercase().contains("fix the build before lunch"), "{said}: {}", e.acts());
        e.kw(Kw::Tomato); e.after(3000);
        assert_eq!(e.sent.len(), 1, "{}", e.acts()); e.ok();
        assert!(e.sent[0].to_lowercase().starts_with("fix the build"), "{:?}", e.sent);
    }
    // a start word misheard and followed by "resume" is not posted; and the word itself, said later in the reply, stays
    let mut e = env(); e.start(); hit_in(&mut e, Kw::Attention, "Tension, resume the tests,"); e.after(300); e.speak("Tension is high"); e.kw(Kw::Tomato); e.after(3000);
    assert_eq!(e.sent.len(), 1, "{}", e.acts()); assert!(e.sent[0].starts_with("resume the tests") && e.sent[0].contains("Tension is high"), "{:?}", e.sent); e.ok();
}
/// Review #3: a reply restored after a false cancel word is never sent by the silence timer, only by the end word; on timeout it closes, its draft kept.
#[test]
fn kw_check_restored_reply_never_auto_sends() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("Throw this long");
    hit_in(&mut e, Kw::Tornado, "卷风 and more"); e.after(60_000);
    assert!(e.sent.is_empty() && !e.core.session_open(), "{}", e.acts());
    assert!(!e.draft.is_empty(), "draft kept: {}", e.acts()); e.ok();
}

// ---- dictated words are never lost or doubled (`reply.rs` R1-R4, and the flaky-race class of nvim_zulip 54390bc) ----
// Every word is a unique token, so where each one ended up can be counted: in a sent reply, or in the compose box (a draft kept unsent).
// A token spoken into an open reply (input mode, before the end word) must end up exactly once, unless a real cancel discarded its reply; no token ever ends up twice.
// The run mixes the end word (spotted, in the transcript, both in either order), the silence timer, real and false cancel words, false end words, overlapping
// utterances, snapshot swaps after any step, and a live reload in the middle of an utterance (the shell ends the utterance at the handover: 54390bc).

/// How the shell hands an utterance still going on across a live reload.
#[derive(Clone, Copy, PartialEq)]
enum Handover {
    /// nvim_zulip after 54390bc: the utterance is ended at the handover (its words so far are its final); what follows is a new utterance.
    EndUtterance,
    /// nvim_zulip before 54390bc: the stream kept the utterance open, and after the reload it came again whole under a new id ("please please fix the build").
    Old,
}

struct Dict { e: Env, r: Rng, n: u64, protected: Vec<String>, dropped: Vec<String>, cur: Vec<String>, handover: Handover }
impl Dict {
    fn tok(&mut self) -> String {
        const SYL: [&str; 12] = ["bix", "dov", "fum", "gaz", "hep", "jor", "kel", "lun", "mev", "nop", "rab", "sid"];
        self.n += 1; format!("{}{}", SYL[self.r.below(12) as usize], self.n)
    }
    fn toks(&mut self, k: u64) -> Vec<String> { (0..k).map(|_| self.tok()).collect() }
    /// Words spoken now go into the open reply (protected) or not (before a start word, after the end word, in a command session).
    fn into_reply(&self) -> bool { self.e.core.session_open() && !self.e.core.in_command() && !self.e.core.verifying() }
    fn protect(&mut self, ws: &[String]) { self.protected.extend(ws.iter().cloned()); self.cur.extend(ws.iter().cloned()); }
    /// A real cancel: the words of the reply it ended are discarded (not those already sent or kept: a cancel word after the end word may still catch the reply before it goes).
    fn cancelled(&mut self) {
        let gone: String = self.e.sent.iter().chain(self.e.kept.iter()).cloned().chain(std::iter::once(self.e.compose_box())).collect::<Vec<_>>().join(" ");
        let gone: Vec<&str> = gone.split_whitespace().collect();
        for w in std::mem::take(&mut self.cur) { if !gone.contains(&w.as_str()) { self.dropped.push(w); } }
    }
    fn fin(&mut self, utt: u64, text: String) { self.e.ev(Ev::Final { utt, text, speech_ms: 900, no_speech: 0.0, logprob: -0.1 }); }
    /// One utterance of `ws` with growing partials; `kw`: a spotter hit while it is still being transcribed; `tail`: words of the final after the tokens.
    /// `reload`: a live reload after this many words have come as partials.
    fn utter(&mut self, ws: Vec<String>, kw: Option<(Kw, usize)>, tail: &str, reload: Option<usize>) {
        if self.into_reply() { self.protect(&ws); }
        self.e.utt += 1; let mut u = self.e.utt;
        self.e.ev(Ev::Onset { utt: u });
        let mut from = 0;   // the first word of the utterance going on now
        for k in 1..=ws.len() {
            self.e.after(100 + self.r.below(500));
            self.e.ev(Ev::Partial { utt: u, text: ws[from..k].join(" ") });
            if kw.is_some_and(|(_, at)| at == k) { self.e.kw(kw.unwrap().0); }
            if reload == Some(k) && k < ws.len() {
                match self.handover {
                    Handover::EndUtterance => { self.fin(u, ws[from..k].join(" ")); from = k; }
                    Handover::Old => {}
                }
                self.e.reload();
                if self.handover == Handover::EndUtterance && u % 2 == 0 { self.e.ev(Ev::VoiceOn(true)); self.e.utt = 0; }   // the web page: numbers start again
                self.e.utt += 1; u = self.e.utt;
                self.e.ev(Ev::Onset { utt: u });
                if self.handover == Handover::Old { from = 0; }
            }
        }
        if self.r.below(3) == 0 { self.e.after(50 + self.r.below(200)); self.e.ev(Ev::ClipEnd { utt: u }); }
        self.e.after(200 + self.r.below(1300));
        let text = format!("{} {tail}", ws[from..].join(" ")).trim().to_string();
        self.fin(u, text);
    }
    fn step(&mut self) {
        let open = self.e.core.session_open() && !self.e.core.in_command();
        let reload = (self.r.below(5) == 0).then(|| 1 + self.r.below(3) as usize);
        let k = 1 + self.r.below(4);
        match self.r.below(if open { 15 } else { 3 }) {
            // the start word: spotted alone, or spotted while it is said and confirmed by its transcript, which carries the first words
            0 | 1 if !open => { self.e.kw(Kw::Attention); self.e.after(200 + self.r.below(800)); }
            2 if !open => {
                self.e.utt += 1; let u = self.e.utt; self.e.ev(Ev::Onset { utt: u });
                self.e.after(300); self.e.kw(Kw::Attention);
                let ws = self.toks(k); self.protect(&ws);
                self.e.after(300 + self.r.below(800)); self.fin(u, format!("Attention. {}", ws.join(" ")));
            }
            // dictation
            0..=3 => { let ws = self.toks(k); self.utter(ws, None, "", reload); }
            // two utterances that overlap: the second begins before the first one's transcript is back
            4 => {
                let k2 = 1 + self.r.below(3); let (a, b) = (self.toks(k), self.toks(k2));
                if self.into_reply() { self.protect(&a); self.protect(&b); }
                self.e.utt += 2; let (u1, u2) = (self.e.utt - 1, self.e.utt);
                self.e.ev(Ev::Onset { utt: u1 }); self.e.after(300); self.e.ev(Ev::Partial { utt: u1, text: a[0].clone() });
                self.e.after(200); self.e.ev(Ev::ClipEnd { utt: u1 }); self.e.ev(Ev::Onset { utt: u2 });
                self.e.after(100 + self.r.below(600));
                if self.r.below(2) == 0 { self.fin(u1, a.join(" ")); self.e.after(400); self.fin(u2, b.join(" ")); } else { self.fin(u2, b.join(" ")); self.e.after(100 + self.r.below(500)); self.fin(u1, a.join(" ")); }
            }
            // the end word spotted after the speech
            5 => { self.e.kw(Kw::Tomato); }
            // the end word in the transcript; its own spotter hit may come after it, within the same-word window (the bug of the lost end tone)
            6 => {
                let ws = self.toks(k); self.utter(ws, None, "Tomato.", reload);
                if self.r.below(2) == 0 { self.e.after(self.r.below(1400)); self.e.kw(Kw::Tomato); }
            }
            // the end word spotted while it is said, confirmed by the transcript
            7 => { let ws = self.toks(k); let at = ws.len(); self.utter(ws, Some((Kw::Tomato, at)), "Tomato.", None); }
            // an end word spotted while the human speaks, not in the transcript: the end sound still ends the reply
            8 => { let ws = self.toks(k); let at = 1 + self.r.below(ws.len() as u64) as usize; self.utter(ws, Some((Kw::Tomato, at)), "", None); }
            // a real cancel: spotted after the speech, or spotted while said and in the transcript
            // (the spotter's repeat of a word within `SAME_KW_MS` is the same word again: only a cancel that closed the reply counts)
            9 => { self.e.kw(Kw::Tornado); if !self.e.core.session_open() { self.cancelled(); } }
            10 => { let ws = self.toks(k); let at = ws.len(); self.utter(ws, Some((Kw::Tornado, at)), "Tornado.", None); if !self.e.core.session_open() { self.cancelled(); } }
            // a false cancel: spotted while the human speaks, not in the transcript: the reply comes back
            11 => { let ws = self.toks(k); let at = 1 + self.r.below(ws.len() as u64) as usize; self.utter(ws, Some((Kw::Tornado, at)), "", None); }
            // no input is eaten: the draft sent by hand while an utterance of the reply is still being said or transcribed
            12 => {
                let ws = self.toks(k); let mine = self.into_reply(); if mine { self.protect(&ws); }
                self.e.utt += 1; let u = self.e.utt; self.e.ev(Ev::Onset { utt: u });
                let shown = self.r.below(ws.len() as u64 + 1) as usize;   // words already in the draft as partials when the human sends
                for j in 1..=shown { self.e.after(100 + self.r.below(400)); self.e.ev(Ev::Partial { utt: u, text: ws[..j].join(" ") }); }
                self.e.after(self.r.below(300)); self.e.hand_send();
                for j in shown + 1..=ws.len() { self.e.after(100 + self.r.below(400)); self.e.ev(Ev::Partial { utt: u, text: ws[..j].join(" ") }); }
                if self.r.below(2) == 0 { self.e.ev(Ev::ClipEnd { utt: u }); }
                self.e.after(200 + self.r.below(1500)); self.fin(u, ws.join(" "));
            }
            // the draft sent by hand between utterances
            13 => { self.e.hand_send(); }
            // never to the wrong thread: the end word, then a click on another thread before the reply's last transcript is back
            14 => {
                let ws = self.toks(k); if self.into_reply() { self.protect(&ws); }
                self.e.utt += 1; let u = self.e.utt; self.e.ev(Ev::Onset { utt: u });
                self.e.after(300 + self.r.below(500)); self.e.ev(Ev::ClipEnd { utt: u });
                self.e.kw(Kw::Tomato);
                self.e.after(self.r.below(1500));
                let to = ["human_mgr", "weather_viz", "garden_plan"][self.r.below(3) as usize];
                self.e.ev(Ev::ThreadChanged { name: to.into(), playable: true });
                self.e.after(self.r.below(1500)); self.fin(u, ws.join(" "));
            }
            _ => {}
        }
        // a pause: sometimes long enough for the silence timer (20 s) to send the reply
        let gap = if self.r.below(6) == 0 { 21_000 + self.r.below(5000) } else { self.r.below(2500) };
        self.e.after(gap);
    }
    /// Where every token ended up.
    fn check(&mut self) {
        let mut out: Vec<String> = self.e.sent.clone();
        out.extend(self.e.kept.iter().cloned()); out.push(self.e.compose_box());
        let mut count: std::collections::BTreeMap<String, usize> = Default::default();
        for t in &out { for w in t.split_whitespace() { *count.entry(voice_core::grammar::normalize(w)).or_default() += 1; } }
        for (w, n) in &count { if *n > 1 && w.chars().any(|c| c.is_ascii_digit()) { self.e.err(format!("dictated word {w:?} ended up {n} times (sent {:?}, sent from the box {:?}, box {:?})", self.e.sent, self.e.kept, self.e.compose_box())); } }
        for w in self.protected.clone() { if !self.dropped.contains(&w) && !count.contains_key(&w) { self.e.err(format!("dictated word {w:?} was lost (sent {:?}, sent from the box {:?}, box {:?})", self.e.sent, self.e.kept, self.e.compose_box())); } }
    }
}

impl Env {
    fn compose_box(&self) -> String { format!("{} {}", self.base, self.dict).trim().to_string() }
    /// A live reload: the shell's sounds end with the old modules; the new core is the old one's snapshot, its timers started again.
    fn reload(&mut self) {
        let (c, acts) = Core::load(&self.core.save(), self.now).expect("a live reload's snapshot was refused");
        self.core = c; self.sound = None; self.timers = [None; 9];
        let mut q = vec![];
        for a in acts { self.apply(a, &mut q); }
        while let Some(ev) = q.pop() { self.ev(ev); }
    }
}

fn dictation_run(seed: u64, handover: Handover) -> Vec<String> { dictation_run_acts(seed, handover).0 }
/// The errors of one run, and its actions as text.
fn dictation_run_acts(seed: u64, handover: Handover) -> (Vec<String>, String) {
    let mut r = Rng(seed.wrapping_mul(0x2545F4914F6CDD1D) | 1);
    let mut e = env(); e.swap = r.below(2) == 0; e.start(); e.ev(Ev::ThreadChanged { name: "human_mgr".into(), playable: false });
    let mut d = Dict { e, r, n: 0, protected: vec![], dropped: vec![], cur: vec![], handover };
    for _ in 0..40 { d.step(); }
    d.e.run_to(d.e.now + 60_000);
    d.check();
    if d.e.core.session_open() { d.e.err("a session stayed open".into()); }
    let mut errs = std::mem::take(&mut d.e.errs);
    let acts = d.e.acts();
    if !errs.is_empty() { errs.push(acts.lines().filter(|l| !l.contains("Pulse") && !l.contains("Timer")).collect::<Vec<_>>().join("\n")); }
    (errs, acts)
}
#[test]
fn fuzz_dictated_words_end_up_once() {
    let runs: u64 = std::env::var("SIM_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
    let seeds: Vec<u64> = match std::env::var("SIM_SEED").ok().and_then(|v| v.parse().ok()) { Some(s) => vec![s], None => (1..=runs).collect() };
    let mut all = String::new();
    for seed in &seeds { let (errs, acts) = dictation_run_acts(*seed, Handover::EndUtterance); assert!(errs.is_empty(), "seed {seed}: {}", errs.join("\n")); all.push_str(&acts); }
    // the runs reach every way a reply ends or comes back
    if seeds.len() > 100 {
        for what in ["end word: sending now", "end word (heard on device): sending now", "end timer: sending now", "false cancel word", "draft kept", "cancel: reply discarded", "Send(", "words said before the draft was sent by hand: a new reply", "where it was dictated (the thread shown changed after the end word)"] {
            assert!(all.contains(what), "no run reached {what:?}");
        }
    }
}
/// The invariant catches the old handover (nvim_zulip before 54390bc): an utterance carried across a reload and delivered again whole doubles its first words.
#[test]
fn old_reload_handover_doubles_words_and_is_caught() {
    let caught = (1..=200).filter(|s| dictation_run(*s, Handover::Old).iter().any(|e| e.contains("ended up 2 times"))).count();
    assert!(caught > 0, "no seed caught the old handover");
}

/// Opening a thread while a sound plays must not lose "Now on X": a switch by hand reaches the core as two messages from two places of the shell
/// (the announce from the load, the thread change from a poll), in either order and moments apart, while sounds play or wait and reading goes on.
/// Whatever the order, "Now on X" is said once the human is quiet (no session, speech or dictation in these runs).
#[test]
fn fuzz_hand_switch_announce_in_either_order() {
    let runs: u64 = std::env::var("SIM_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
    let seeds: Vec<u64> = match std::env::var("SIM_SEED").ok().and_then(|v| v.parse().ok()) { Some(s) => vec![s], None => (1..=runs).collect() };
    let names = ["human_mgr", "weather_viz", "garden_plan"];
    for seed in seeds {
        let mut r = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
        let mut e = env(); e.poll = (r.below(2) == 0).then_some(Poll::Run); e.start();
        for _ in 0..12 {
            // something holds the line or waits in it: a sentence, the end beep, an urgent notice, the waiting sound, a reading
            for _ in 0..r.below(3) {
                match r.below(5) {
                    0 => e.ev(Ev::Cue([Earcon::Nothing, Earcon::Updated, Earcon::Limited, Earcon::Notice][r.below(4) as usize])),
                    1 => if !e.playing { e.ev(Ev::QueueEnd) },
                    2 => e.ev(Ev::Urgent { topic: "weather_viz".into() }),
                    3 => e.ev(Ev::Waiting(r.below(2) == 0)),
                    _ => e.ev(Ev::MessageArrived { here: true, own: false, id: 0, sender: 0 }),
                }
                e.after(r.below(400));
            }
            let name = names[r.below(3) as usize].to_string();
            let from = e.acts.len();
            let gap = r.below(150);
            if r.below(2) == 0 { e.ev(Ev::Announce(name.clone())); e.after(gap); e.ev(Ev::ThreadChanged { name: name.clone(), playable: true }); }
            else { e.ev(Ev::ThreadChanged { name: name.clone(), playable: true }); e.after(gap); e.ev(Ev::Announce(name.clone())); }
            e.after(6000 + r.below(3000));
            let said = e.acts[from..].iter().any(|(_, a)| matches!(a, Act::Sound { sound: Sound::Announce(n), .. } if *n == name));
            if !said { e.err(format!("a switch by hand to {name} never said \"Now on {name}\"")); }
        }
        e.after(60_000);
        assert!(e.errs.is_empty(), "seed {seed}: {:#?}\n{}", e.errs, e.acts());
    }
}
#[test]
fn end_sound_waits_for_a_slow_transcript_of_the_reply() {
    // web scenario endSoundEndsTheSessionForGood under load: the reply's speech began before the start word, the end word was spotted at once,
    // and its transcript (no end word in it) came 2.6 s later, past the grace: the reply waits for it, sends it, and never reopens
    let mut e = env(); e.start();
    e.ev(Ev::Onset { utt: 1 }); e.after(10_000);
    e.ev(Ev::Onset { utt: 2 }); e.after(450);
    e.ev(Ev::ClipEnd { utt: 1 }); e.ev(Ev::Failed { utt: 1 });
    e.after(2640); e.kw(Kw::Attention); e.after(116); e.kw(Kw::Tomato);
    e.after(30); e.ev(Ev::ClipEnd { utt: 2 }); e.after(80); e.ev(Ev::Onset { utt: 3 });
    e.after(2500);
    e.ev(Ev::Final { utt: 2, text: "the weather is nice today".into(), speech_ms: 3380, no_speech: 0.0, logprob: 0.0 });
    e.after(10_000);
    assert_eq!(e.sent, ["the weather is nice today"], "{}", e.acts());
    assert!(!e.core.session_open() && !e.acts().contains("false end word"), "{}", e.acts());
}

/// A switch by hand is announced with "Now on" and the agent (the web once
/// sent the core only the thread change, since 32317e0): a switch by hand is announced by the shell's `Announce`; a shell that tells it for every switch gets one "Now on X" for a voice switch too.
#[test]
fn announce_told_for_every_switch_is_said_once() {
    let announced = |e: &Env| e.acts.iter().filter_map(|(_, a)| match a { Act::Sound { sound: Sound::Announce(n), .. } => Some(n.clone()), _ => None }).collect::<Vec<_>>();
    // by hand: the thread change, then the announce (web order)
    let mut e = env(); e.start();
    e.ev(Ev::ThreadChanged { name: "human_mgr".into(), playable: true }); e.ev(Ev::Announce("human_mgr".into())); e.after(5000);
    assert_eq!(announced(&e), ["human_mgr"], "{}", e.acts()); e.ok();
    // by voice: the core announces at the change; the shell's announce of the same thread is not said again
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.speak("switch to weather viz");
    while e.shown_thread != "weather_viz" { e.after(10); }   // the shell tells the announce right after the change (web `announceSwitch`)
    e.ev(Ev::Announce("weather_viz".into())); e.after(5000);
    assert_eq!(announced(&e), ["weather_viz"], "{}", e.acts()); e.ok();
}

/// An utterance began in the open reply,
/// the human sent the draft by hand while saying it, and its transcript came after the send: it was taken as standby speech with no start word and dropped.
/// Now it opens a new reply (the words are kept, reply.rs R3), less the words that already went in the draft (R1).
#[test]
fn hand_send_mid_utterance_keeps_its_words() {
    let mut e = env(); e.start();
    e.ev(Ev::ThreadChanged { name: "weather_viz".into(), playable: false });
    e.kw(Kw::Attention); e.after(500);
    e.say(&[], "The blue kite is stuck. We need a long pole.", 2000);
    e.after(500);
    e.ev(Ev::Onset { utt: 2 }); e.after(1500);
    e.ev(Ev::Partial { utt: 2, text: "Bring it before".into() }); e.after(1000);
    e.hand_send();
    assert!(!e.core.session_open());
    e.after(100); e.ev(Ev::ClipEnd { utt: 2 }); e.after(2500);
    e.ev(Ev::Final { utt: 2, text: "Bring it before the rain starts. Seven clouds are over that hill.".into(), speech_ms: 2489, no_speech: 0.0, logprob: -0.1 });
    assert!(e.core.session_open(), "{}", e.acts());
    assert_eq!(e.draft, "the rain starts. Seven clouds are over that hill.", "{}", e.acts());
    e.after(30_000);
    assert_eq!(e.kept, ["The blue kite is stuck. We need a long pole. Bring it before"], "{}", e.acts());
    assert_eq!(e.sent, ["the rain starts. Seven clouds are over that hill."], "{}", e.acts());
    e.ok();
}
#[test]
fn failed_clip_follows_the_manual_send_to_its_thread() {
    let mut e = env();
    e.start();
    e.ev(Ev::ThreadChanged { name: "first".into(), playable: false });
    e.kw(Kw::Attention);
    e.speak("Please check the build");
    let utt = clip(&mut e, 3000);
    e.hand_send();
    e.ev(Ev::ThreadChanged { name: "second".into(), playable: false });
    e.ev(Ev::Unheard { utt });
    assert_eq!(e.sent_to, ["first"], "{}", e.acts());
    assert_eq!(e.audio, [vec![utt]]);
    e.ok();
}
/// The same for its words: they never open or join a reply in the thread shown now, not after a live swap either.
#[test]
fn late_words_follow_the_manual_send_to_its_thread() {
    for how in ["nothing open", "a reply open", "a reply sent", "typing", "swap"] {
        let mut e = env();
        e.start();
        e.ev(Ev::ThreadChanged { name: "first".into(), playable: false });
        e.kw(Kw::Attention);
        e.speak("Please check the build");
        let utt = clip(&mut e, 3000);
        e.hand_send();
        e.ev(Ev::ThreadChanged { name: "second".into(), playable: false });
        e.swap = how == "swap";
        if how == "a reply open" || how == "a reply sent" { e.kw(Kw::Attention); e.speak("This is for the second one"); }
        if how == "a reply sent" { e.kw(Kw::Tomato); e.after(8000); }
        if how == "typing" { e.ev(Ev::Dictating(true)); }
        let n = e.sent_to.len();
        said(&mut e, utt, "and the tests on the server, tomato.");
        assert_eq!(e.sent_to[n..], ["first"], "{how}: {}", e.acts());
        assert_eq!(e.sent.last().map(String::as_str), Some("and the tests on the server,"), "{how}");
        assert!(!e.draft.contains("tests on the server"), "{how}: {}", e.draft);
        if how == "nothing open" || how == "swap" { assert!(!e.core.session_open(), "{how}"); }
        if how == "a reply open" { assert!(e.draft.contains("second one"), "{how}: {}", e.draft); }
    }
}
/// A hand send with nothing of the reply still being said leaves nothing owed: later speech without the start word is standby speech, as before.
#[test]
fn hand_send_between_utterances_owes_nothing() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.after(300); e.speak("typed instead"); e.hand_send(); e.after(1000);
    e.speak("just talking to someone else"); e.after(30_000);
    assert!(e.sent.is_empty() && !e.core.session_open(), "{}", e.acts()); e.ok();
}
/// A reply never goes to a thread clicked after the end word:
/// the end word was heard in one thread, the human clicks another thread while the reply's last transcript is on its way, and the reply must not be posted there.
/// Once the end word is heard the reply belongs to the thread it was dictated in; a click neither moves nor cuts it.
#[test]
fn click_after_the_end_word_keeps_the_reply_in_its_thread() {
    let mut e = env(); e.start();
    e.ev(Ev::ThreadChanged { name: "weather_viz".into(), playable: false });
    e.kw(Kw::Attention); e.after(500);
    e.say(&[], "Is the blue kettle on the shelf?", 3000);
    e.ev(Ev::Onset { utt: 2 }); e.after(3000); e.ev(Ev::ClipEnd { utt: 2 });
    e.kw(Kw::Tomato); e.after(2600);
    e.ev(Ev::ThreadChanged { name: "garden_plan".into(), playable: true }); e.after(600);
    e.ev(Ev::Final { utt: 2, text: "Put three cups beside it and a spoon.".into(), speech_ms: 3000, no_speech: 0.0, logprob: -0.1 });
    e.after(5000);
    assert_eq!(e.sent, ["Is the blue kettle on the shelf? Put three cups beside it and a spoon."], "{}", e.acts());
    assert_eq!(e.sent_to, ["weather_viz"], "{}", e.acts());
    e.ok();
}
/// A thread switch before the end word still moves the open reply (the agent shown always equals the agent a reply is sent to).
#[test]
fn click_before_the_end_word_moves_the_reply() {
    let mut e = env(); e.start();
    e.ev(Ev::ThreadChanged { name: "weather_viz".into(), playable: false });
    e.kw(Kw::Attention); e.after(500); e.speak("hello there");
    e.ev(Ev::ThreadChanged { name: "garden_plan".into(), playable: true }); e.after(500);
    e.speak("and more Tomato."); e.after(5000);
    assert_eq!(e.sent_to, ["garden_plan"], "{}", e.acts()); e.ok();
}
/// Two clips of the reply are still uploading (a network error, retried) when the end word's 8 s check runs out:
/// the reply must not go without their words. A reply waits for the transcripts of its own ended clips (or their failure: the shell then sends their audio).
#[test]
fn end_word_waits_for_clips_still_uploading() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.after(500);
    e.ev(Ev::Onset { utt: 1 }); e.after(4000); e.ev(Ev::ClipEnd { utt: 1 });
    e.ev(Ev::Onset { utt: 2 }); e.after(2000); e.ev(Ev::ClipEnd { utt: 2 });
    e.kw(Kw::Tomato);
    e.after(14_000);
    assert!(e.sent.is_empty(), "sent before the transcripts came: {}", e.acts());
    e.ev(Ev::Final { utt: 1, text: "the first part of what I said".into(), speech_ms: 3977, no_speech: 0.0, logprob: -0.1 });
    e.after(500);
    e.ev(Ev::Final { utt: 2, text: "and the second".into(), speech_ms: 1849, no_speech: 0.0, logprob: -0.1 });
    e.after(5000);
    assert_eq!(e.sent, ["the first part of what I said and the second"], "{}", e.acts()); e.ok();
}
/// Speech that is still going on (no clip end) does not hold the reply past `VERIFY_MS` (a noisy room).
#[test]
fn end_word_does_not_wait_for_endless_speech() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.after(300); e.speak("short reply");
    e.ev(Ev::Onset { utt: 9 }); e.kw(Kw::Tomato); e.after(10_000);
    assert_eq!(e.sent, ["short reply"], "{}", e.acts());
}

/// A command is not ignored: a streaming recognizer ends the command's utterance only after a silence, 8 s after the command word;
/// its partials kept changing meanwhile, so the window waits for the final instead of closing with nothing run.
#[test]
fn command_window_waits_for_a_streamed_command() {
    let mut e = env(); e.start();
    e.utt += 1; let u = e.utt;
    e.kw(Kw::Potato);
    for p in ["Potato.", "Potato. Switch.", "Potato. Switch to weather", "Potato. Switch to weather viz"] { e.after(2000); e.ev(Ev::Partial { utt: u, text: p.into() }); }
    e.after(2500);
    e.ev(Ev::Final { utt: u, text: "Potato. Switch to weather viz.".into(), speech_ms: 4000, no_speech: 0.0, logprob: -0.2 });
    e.after(500);
    let sw = e.acts.iter().position(|(_, a)| matches!(a, Act::SwitchThread(n) if n == "weather_viz")).unwrap_or_else(|| panic!("no switch: {}", e.acts()));
    assert!(!e.acts[..sw].iter().any(|(_, a)| matches!(a, Act::Sound { sound: Sound::Earcon(Earcon::Done), .. })), "the window closed before the command arrived: {}", e.acts()); e.ok();
}
/// Speaking is not cut off: the start word transcribed as a lone filler ("嗯。") keeps the reply open.
#[test]
fn kw_check_filler_transcript_keeps_the_reply() {
    let mut e = env(); e.start();
    hit_in(&mut e, Kw::Attention, "嗯。"); e.after(500);
    assert!(e.core.session_open(), "{}", e.acts());
    e.speak("Fix the build"); e.kw(Kw::Tomato); e.after(3000);
    assert_eq!(e.sent, ["Fix the build"], "{}", e.acts()); e.ok();
}
/// Only text after the input mode start word is taken: the recognizer invented
/// words while the laptop spoke; the start word was spotted inside that running utterance (its transcript missed the word); only what follows is the reply.
#[test]
fn words_before_the_spotted_start_word_stay_out_of_the_reply() {
    let mut e = env(); e.start();
    e.utt += 1; let u = e.utt;
    e.ev(Ev::Onset { utt: u });
    e.ev(Ev::Partial { utt: u, text: "Blue herons eat fish, mostly.".into() }); e.after(1500);
    e.kw(Kw::Attention); e.after(1500);
    e.ev(Ev::Partial { utt: u, text: "Blue herons eat fish, mostly. Fix the build.".into() }); e.after(1500);
    e.ev(Ev::Final { utt: u, text: "Blue herons eat fish, mostly. Fix the build.".into(), speech_ms: 4000, no_speech: 0.0, logprob: -0.2 });
    e.after(500); e.kw(Kw::Tomato); e.after(3000);
    assert_eq!(e.sent, ["Fix the build."], "{}", e.acts()); e.ok();
}
/// No junk in the input: the transcript lags, so the words invented just before the spotted start word come after the hit,
/// in the start word's own utterance; only what follows the start word is the reply.
#[test]
fn late_words_before_the_start_word_stay_out_of_the_reply() {
    let mut e = env(); e.start();
    e.utt += 1; let u = e.utt;
    e.ev(Ev::Onset { utt: u }); e.after(300);
    e.kw(Kw::Attention); e.after(800);
    e.ev(Ev::Partial { utt: u, text: "The kettle is warm.".into() }); e.after(1500);
    e.ev(Ev::Partial { utt: u, text: "The kettle is warm. Attention! Plant two trees".into() }); e.after(1500);
    e.ev(Ev::Final { utt: u, text: "The kettle is warm. Attention! Plant two trees.".into(), speech_ms: 4000, no_speech: 0.0, logprob: -0.2 });
    e.after(500); e.kw(Kw::Tomato); e.after(3000);
    assert_eq!(e.sent, ["Plant two trees."], "{}", e.acts()); e.ok();
}
/// Not cut off: the start word is spotted while the running utterance reads "La la."; the recognizer then
/// rewrote it to "Attention." and the reply The words after the start word are the reply: the session never times out as empty.
#[test]
fn rewritten_utterance_after_the_spotted_start_word_is_the_reply() {
    let mut e = env(); e.start();
    e.utt += 1; let u = e.utt;
    e.ev(Ev::Onset { utt: u });   // the plugin sends it with the utterance's first words
    for p in ["Okay.", "Two ducks.", "La la."] { e.ev(Ev::Partial { utt: u, text: p.into() }); e.after(2000); }
    e.kw(Kw::Attention);
    for p in ["Attention.", "Attention. Where is the?", "Attention! Where is the ladder? The roof has.", "Attention! Where is the ladder? The roof has seven tiles, one is.", "Attention! Where is the ladder? The roof has seven tiles, one is loose.", "Attention! Where is the ladder? The roof has seven tiles, one is loose. Today."] { e.after(1500); e.ev(Ev::Partial { utt: u, text: p.into() }); }
    assert!(e.core.session_open(), "the reply closed while the human spoke: {}", e.acts());
    e.after(1500);
    e.ev(Ev::Final { utt: u, text: "Attention! Where is the ladder? The roof has seven tiles, one is loose today.".into(), speech_ms: 9000, no_speech: 0.0, logprob: -0.2 });
    e.after(500); e.kw(Kw::Tomato); e.after(3000);
    assert_eq!(e.sent.len(), 1, "{}", e.acts());
    assert!(e.sent[0].contains("Where is the ladder"), "{}", e.acts()); e.ok();
}
/// The front of a reply is not cut off: the start word is spotted while the running utterance reads other words;
/// the recognizer rewrote it to "Attention." and the reply, and the whole reply is sent, not only its tail.
#[test]
fn rewritten_one_word_before_the_start_word_keeps_the_reply_front() {
    let mut e = env(); e.start();
    e.utt += 1; let u = e.utt;
    e.ev(Ev::Onset { utt: u });
    for p in ["Okay.", "The天使。"] { e.ev(Ev::Partial { utt: u, text: p.into() }); e.after(1000); }
    e.kw(Kw::Attention);
    for p in ["Attention.", "Attention! Paint every fence.", "Attention. Paint every fence. The.", "Attention. Paint every fence. The green boat.", "Attention. Paint every fence. The green boat waits near an.", "Attention. Paint every fence. The green boat waits near an old mill.", "Attention. Paint every fence. The green boat waits near an old mill, so bring three.", "Attention. Paint every fence. The green boat waits near an old mill, so bring three warm hats."] { e.after(1500); e.ev(Ev::Partial { utt: u, text: p.into() }); }
    e.after(1500);
    e.kw(Kw::Tomato);
    e.ev(Ev::Partial { utt: u, text: "Attention. Paint every fence. The green boat waits near an old mill, so bring three warm hats, tomato.".into() });
    e.after(4000);
    assert_eq!(e.sent.len(), 1, "{}", e.acts());
    assert!(e.sent[0].starts_with("Paint every fence"), "{:?}\n{}", e.sent, e.acts()); e.ok();
}
/// No loading sound without end when there is nothing to play:
/// the core held a message as unread that the shell had nothing to read for; the shell's answer to `Play` is "the reading ended, nothing more", after which
/// the core neither asks again nor plays the waiting sound.
#[test]
fn nothing_to_read_answer_stops_the_asking_and_the_waiting_sound() {
    let mut e = env();
    e.content = false;   // the shell finds nothing to read for the message the core counts as unread
    e.ev(Ev::MessageArrived { here: true, own: false, id: 0, sender: 0 });
    let n = 0;
    for _ in 0..10 { if e.acts.iter().any(|(_, a)| matches!(a, Act::Play)) { break; } e.after(100); }
    e.ev(Ev::ChunkEnded { more: false });   // nvim_zulip's answer to that Play
    let n = e.acts.len().max(n);
    e.after(20_000);
    let later: Vec<String> = e.acts[n..].iter().filter(|(_, a)| matches!(a, Act::Play | Act::Sound { sound: Sound::Waiting, .. })).map(|(t, a)| format!("{t} {a:?}")).collect();
    assert!(later.is_empty(), "{later:?}\n{}", e.acts()); e.ok();
}
/// Words said right after the start word, during its start sound, are not cut off:
/// the spotter reports the start word after the recognizer has already transcribed the first words said
/// after it; they must not be closed off as said before the word. Words transcribed less than `SPOT_LAG_MS` before the hit stay; older ones (the recognizer's inventions
/// while the laptop spoke, `words_before_the_spotted_start_word_stay_out_of_the_reply`) still go.
#[test]
fn words_transcribed_just_before_the_spotted_start_word_are_the_reply() {
    for (partials, fin) in [(&["I want"][..], "I want to switch the plan to the other one."), (&["Attention.", "Attention. I want"][..], "Attention. I want to switch the plan to the other one.")] {
        let mut e = env(); e.start();
        e.utt += 1; let u = e.utt;
        e.ev(Ev::Onset { utt: u });
        for p in partials { e.after(300); e.ev(Ev::Partial { utt: u, text: p.to_string() }); }
        e.kw(Kw::Attention);
        e.after(1500); e.ev(Ev::Partial { utt: u, text: fin.into() });
        e.after(1500); e.ev(Ev::Final { utt: u, text: fin.into(), speech_ms: 5000, no_speech: 0.0, logprob: -0.2 });
        e.after(500); e.kw(Kw::Tomato); e.after(3000);
        assert_eq!(e.sent, ["I want to switch the plan to the other one."], "{partials:?}\n{}", e.acts()); e.ok();
    }
}
/// The same for the command word: "switch next", transcribed before the hit, is the command.
#[test]
fn command_transcribed_just_before_the_spotted_command_word_runs() {
    let mut e = env(); e.start();
    e.utt += 1; let u = e.utt;
    e.ev(Ev::Onset { utt: u });
    e.after(300); e.ev(Ev::Partial { utt: u, text: "switch next".into() });
    e.kw(Kw::Potato);
    e.after(800); e.ev(Ev::Final { utt: u, text: "switch next".into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.2 });
    e.after(3000);
    assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::SwitchNext(_))), "{}", e.acts()); e.ok();
}
/// The command and input start words act at once: the spotter misses some words; the first
/// partial that begins with the word opens the mode in the same step, not the utterance's final seconds later, and nothing said after the word is lost.
#[test]
fn missed_word_opens_its_mode_at_the_first_partial() {
    for (partials, fin, mode) in [(&["Potato."][..], "Potato. Switch next.", Kw::Potato), (&["Potato. Potato."][..], "Potato. Potato. Switch next.", Kw::Potato), (&["Potato. Switch next."][..], "Potato. Switch next.", Kw::Potato),
        (&["Attention."][..], "Attention. Fix the build now.", Kw::Attention), (&["Attention. Fix the"][..], "Attention. Fix the build now.", Kw::Attention)] {
        let mut e = env(); e.start();
        e.utt += 1; let u = e.utt;
        e.ev(Ev::Onset { utt: u }); e.after(700);
        e.ev(Ev::Partial { utt: u, text: partials[0].into() });
        assert!(e.core.session_open() && e.core.in_command() == (mode == Kw::Potato), "{partials:?} opened nothing\n{}", e.acts());
        e.after(1500); e.ev(Ev::Partial { utt: u, text: fin.into() });
        e.after(1500); e.ev(Ev::Final { utt: u, text: fin.into(), speech_ms: 3000, no_speech: 0.0, logprob: -0.2 });
        if mode == Kw::Attention { e.kw(Kw::Tomato); }
        e.after(4000);
        if mode == Kw::Attention { assert_eq!(e.sent, ["Fix the build now."], "{partials:?}\n{}", e.acts()); }
        else { assert_eq!(e.acts.iter().filter(|(_, a)| matches!(a, Act::SwitchNext(_))).count(), 1, "{partials:?}\n{}", e.acts()); }
        e.ok();
    }
}
/// The recognizer delivers an utterance again after its session ended, still beginning with the word (the session must not open over and over): the word acts once.
#[test]
fn a_word_that_acted_does_not_act_again() {
    for spotted in [true, false] {
        let mut e = env(); e.start();
        e.utt += 1; let u = e.utt;
        e.ev(Ev::Onset { utt: u });
        if spotted { e.kw(Kw::Potato); } else { e.ev(Ev::Partial { utt: u, text: "Potato.".into() }); }
        e.after(1200); e.kw(Kw::Tornado);
        assert!(!e.core.session_open(), "{}", e.acts());
        let opened = e.core.sessions_opened();
        for t in ["Potato. Tornado.", "Potato. Tornado."] { e.after(700); e.ev(Ev::Partial { utt: u, text: t.into() }); }
        assert_eq!(e.core.sessions_opened(), opened, "spotted {spotted}\n{}", e.acts()); e.ok();
    }
}
#[test]
fn a_partial_with_the_word_inside_a_sentence_waits_for_the_final() {
    let mut e = env(); e.start();
    e.utt += 1; let u = e.utt;
    e.ev(Ev::Onset { utt: u });
    e.ev(Ev::Partial { utt: u, text: "I said potato salad.".into() });
    assert!(!e.core.session_open(), "{}", e.acts()); e.ok();
}

/// A cancel word said by mistake loses nothing: a command restores the previous input.
#[test]
fn restore_brings_a_cancelled_reply_back() {
    for (how, command) in [("spotted", "Restore."), ("spotted", "Restore my previous input."), ("spotted", "Undo."), ("text", "Restore previous input."), ("one utterance", "Restore."), ("text", "Undo the cancel.")] {
        let mut e = env(); e.start();
        e.kw(Kw::Attention); e.speak("Fix the build first");
        match how {
            "spotted" => { e.kw(Kw::Tornado); e.speak("Tornado."); }
            "text" => e.speak("Tornado."),
            _ => { e.say(&["Then run the"], "Then run the tests. Tornado.", 2000); }
        }
        e.after(1500); assert!(!e.core.session_open() && e.sent.is_empty());
        e.after(20_000);
        e.kw(Kw::Potato); e.speak(command); e.after(500);
        let want = if how == "one utterance" { "Fix the build first Then run the tests." } else { "Fix the build first" };
        assert_eq!(e.draft, want, "{how} {command}\n{}", e.acts());
        assert!(e.core.session_open() && !e.core.in_command());
        e.speak("and tell me"); e.kw(Kw::Tomato); e.speak("Tomato."); e.after(5000);
        assert_eq!(e.sent, [format!("{want} and tell me")], "{how} {command}\n{}", e.acts());
        // it was sent: nothing is left to restore
        e.kw(Kw::Potato); e.speak("Restore."); e.after(8000);
        assert!(!e.core.session_open()); assert_eq!(e.sent.len(), 1); e.ok();
    }
}
/// The words still being transcribed when the cancel word came (the web sends pieces of up to 20 s) are part of what comes back, whether their transcript arrives before "restore" or after it.
#[test]
fn restore_keeps_words_transcribed_after_the_cancel() {
    for late in [false, true] {
        let mut e = env(); e.start();
        e.kw(Kw::Attention); e.speak("Fix the build first");
        e.utt += 1; let slow = e.utt; e.ev(Ev::Onset { utt: slow }); e.after(3000);
        let last = |e: &mut Env| e.ev(Ev::Final { utt: slow, text: "Then run the tests. Tornado.".into(), speech_ms: 3000, no_speech: 0.0, logprob: -0.1 });
        e.kw(Kw::Tornado); e.after(1000);
        if !late { last(&mut e); }
        e.after(3000); assert!(!e.core.session_open());
        e.kw(Kw::Potato); e.speak("Restore."); e.after(300);
        if late { last(&mut e); }
        e.after(300);
        assert_eq!(e.draft, "Fix the build first Then run the tests.", "late {late}\n{}", e.acts());
        e.kw(Kw::Tomato); e.speak("Tomato."); e.after(5000);
        assert_eq!(e.sent, ["Fix the build first Then run the tests."]); e.ok();
    }
}
/// Cancelled again, it can come back again; an empty input cancelled in between does not take its place; it survives a page or plugin reload.
#[test]
fn restore_after_a_second_cancel_and_a_reload() {
    let mut e = env(); e.swap = true; e.start();
    e.kw(Kw::Attention); e.speak("Fix the build first"); e.kw(Kw::Tornado); e.speak("Tornado."); e.after(1000);
    e.kw(Kw::Potato); e.speak("Restore."); e.after(300);
    e.speak("and tell me"); e.kw(Kw::Tornado); e.speak("Tornado."); e.after(1000);
    e.kw(Kw::Attention); e.after(500); e.kw(Kw::Tornado); e.speak("Tornado."); e.after(1000);
    e.ev(Ev::VoiceOn(false)); e.ev(Ev::VoiceOn(true)); e.after(1000);
    e.kw(Kw::Potato); e.speak("Restore."); e.after(300);
    assert_eq!(e.draft, "Fix the build first and tell me", "{}", e.acts()); e.ok();
}
#[test]
fn restore_with_nothing_cancelled_says_so() {
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.speak("Restore."); e.after(200);
    assert!(e.acts().contains("Nothing to restore."), "{}", e.acts());
    e.after(8000); assert!(!e.core.session_open() && e.playing, "{}", e.acts()); e.ok();
}

/// The command word and the cancel word can be swapped: which is which is a setting; the spotter only names the word it heard.
#[test]
fn the_settings_say_what_a_spotted_word_does() {
    let swapped = || { let mut c = Cfg::default(); (c.command, c.cancel) = ("tornado".into(), "potato".into()); Env::new(c, &["weather_viz", "human_mgr"]) };
    let mut e = swapped(); e.start();
    e.kw(Kw::Tornado); assert!(e.core.in_command(), "{}", e.acts()); e.speak("Tornado. Pause."); e.after(2000);
    assert!(e.core.suspended(), "{}", e.acts());
    e.kw(Kw::Tornado); e.speak("resume"); e.after(3000);
    // the cancel word discards the reply, "restore" brings it back
    e.kw(Kw::Attention); e.speak("We turned it off and turned it on"); e.kw(Kw::Potato); e.speak("Potato."); e.after(2000);
    assert!(!e.core.session_open() && e.sent.is_empty(), "{}", e.acts());
    e.kw(Kw::Tornado); e.speak("Restore."); e.after(300);
    e.speak("and it turned out fine. Tomato."); e.after(5000);
    // a word that only sounds a bit like the command word cuts nothing off
    assert_eq!(e.sent, ["We turned it off and turned it on and it turned out fine."], "{}", e.acts());
    // the cancel word in standby does nothing
    e.kw(Kw::Potato); e.speak("Potato."); e.after(2000); assert!(!e.core.session_open());
    // a word with no role does nothing
    let mut c = Cfg::default(); c.command = "banana".into();
    let mut e = Env::new(c, &["weather_viz"]); e.start();
    e.kw(Kw::Potato); e.after(500); assert!(!e.core.session_open()); e.ok();
}

/// A sentence heard in command mode that is not a command must not be thrown away, also in one breath with the command word, whether the spotter
/// caught the words or not; with the end word it goes.
#[test]
fn a_sentence_in_one_breath_with_the_command_word_is_a_reply() {
    for spotted in [true, false] { for end in [true, false] {
        let mut e = env(); e.start();
        if spotted { e.kw(Kw::Potato); }
        e.utt += 1; let u = e.utt; e.ev(Ev::Onset { utt: u }); e.after(1500);
        if spotted && end { e.kw(Kw::Tomato); e.after(200); }
        e.ev(Ev::Final { utt: u, text: format!("Potato, please tell me how the build is going{}", if end { ". Tomato." } else { "." }), speech_ms: 3000, no_speech: 0.0, logprob: -0.1 });
        e.after(300);
        if !end { assert!(e.core.session_open() && !e.core.in_command(), "{}", e.acts()); e.kw(Kw::Tomato); e.speak("Tomato."); }
        e.after(6000);
        assert_eq!(e.sent, ["please tell me how the build is going."], "spotted {spotted}, end {end}\n{}", e.acts()); e.ok();
    } }
    // a command before the end word still runs
    let mut e = env(); e.start(); e.kw(Kw::Potato); e.speak("Potato. Pause. Tomato."); e.after(2000);
    assert!(e.core.suspended() && !e.core.session_open(), "{}", e.acts());
}
/// The pause key of a shell whose own player pauses (Neovim): the core hears of it and starts nothing until the human resumes (and does not undo it at once).
#[test]
fn a_pause_told_by_the_shell_holds() {
    for in_sound in [false, true] {
        let mut e = env(); e.start(); e.after(1000); assert!(e.playing);
        if in_sound { e.ev(Ev::Announce("weather_viz".into())); e.after(50); }
        let before = e.acts.len();
        e.playing = false; e.ev(Ev::Tap(Tap::Hold(true))); e.ev(Ev::ChunkEnded { more: true });
        e.ev(Ev::MessageArrived { here: true, own: false, id: 9, sender: 2 }); e.after(60_000);
        assert!(!e.playing && !e.acts[before..].iter().any(|(_, a)| matches!(a, Act::Play | Act::ReadFrom { .. })), "{}", e.acts());
        // an input in between does not undo it either
        e.kw(Kw::Attention); e.speak("Go on please. Tomato."); e.after(10_000); assert!(!e.playing, "{}", e.acts());
        e.ev(Ev::Tap(Tap::Hold(false))); e.playing = true; e.ev(Ev::ChunkStarted); e.after(1000); assert!(e.playing);
        e.kw(Kw::Potato); e.speak("pause"); e.after(2000); e.kw(Kw::Potato); e.speak("resume"); e.after(3000); assert!(e.playing, "{}", e.acts()); e.ok();
    }
}
/// Parts of a reply cut at pauses are heard again as one recording: taken when it says the same, never when it loses or adds something.
#[test]
fn parts_heard_again_as_one() {
    let go = |joined: &str| {
        let mut e = env(); e.start(); e.kw(Kw::Attention); let first = e.utt + 1;
        e.speak("Attention. Stack the crates behind the barn."); let last = e.utt + 1; e.speak("Door, then sweep around them.");
        e.ev(Ev::Joined { first, last, text: joined.into() }); e.after(300);
        e.kw(Kw::Tomato); e.speak("Now. Tomato."); e.after(6000); e.ok(); assert_eq!(e.sent.len(), 1, "{}", e.acts()); e.sent[0].clone()
    };
    assert_eq!(go("Stack the crates behind the barn door, then sweep around them."), "Stack the crates behind the barn door, then sweep around them. Now.");
    assert_eq!(go("Attention. Stack the crates behind the barn door, then sweep around them."), "Stack the crates behind the barn door, then sweep around them. Now.");
    let parts = "Stack the crates behind the barn. Door, then sweep around them. Now.";
    for bad in ["", "Thank you.", "Stack the crates.", "Stack the crates behind the barn door, then sweep around them. Potato next.", "Stack the crates behind the barn door, then sweep around them and thank you all for watching this video today."] { assert_eq!(go(bad), parts, "{bad}"); }
    // after the reply was sent nothing happens
    let mut e = env(); e.start(); e.kw(Kw::Attention); let first = e.utt + 1; e.speak("Fix the build please."); let last = e.utt + 1; e.speak("It is red. Tomato."); e.after(6000);
    let n = e.sent.len(); e.ev(Ev::Joined { first, last, text: "Fix the build please, it is red.".into() }); e.after(6000); assert_eq!(e.sent.len(), n); assert!(!e.core.session_open());
}
/// The same when the recognizer names the words, not the utterances: its segments begin and end elsewhere (Neovim). No word around them is lost or said twice.
#[test]
fn words_heard_again_as_one() {
    let go = |parts: &[&str], old: &str, new: &str| {
        let mut e = env(); e.start(); e.kw(Kw::Attention);
        for p in parts { e.speak(p); }
        e.ev(Ev::JoinedText { old: old.into(), new: new.into() }); e.after(300);
        e.kw(Kw::Tomato); e.speak("Now. Tomato."); e.after(6000); e.ok(); assert_eq!(e.sent.len(), 1, "{}", e.acts()); e.sent[0].clone()
    };
    let parts = ["Attention. First look. Stack the crates", "behind the barn. Door, then", "sweep around them. And stop."];
    let kept = go(&parts, "", "");
    let (old, new) = ("Stack the crates behind the barn. Door, then sweep around them.", "Stack the crates behind the barn door, then sweep around them.");
    assert_eq!(go(&parts, old, new), "First look. Stack the crates behind the barn door, then sweep around them. And stop. Now.");
    assert_eq!(go(&["Attention. Stack the crates behind the barn.", "Door, then sweep around them."], &format!("Attention. {old}"), &format!("Attention. {new}")), format!("{new} Now."));
    // the reply holds an earlier hearing of one word: still the one place that fits
    assert_eq!(go(&["First look. Stack the crates behind a barn.", "Door, then sweep around them. And stop."], old, new), "First look. Stack the crates behind the barn door, then sweep around them. And stop. Now.");
    for (old, new) in [("Look at the other file. Then close it.", "Look at the other file then close it."), (old, "Thank you."), (old, "Stack the crates behind the barn door, then sweep around them. Potato next."), ("look", "Look")] { assert_eq!(go(&parts, old, new), kept, "{old} -> {new}"); }
    // an apostrophe or hyphen makes two words of one, and the sentence begins with a word said often (M3 log, 2027-01-01)
    assert_eq!(go(&["I think I didn't tell him.", "So. Maybe I should say that I'm in the well-known lab."], "I think I didn't tell him. So. Maybe I should say that I'm in the well-known lab.", "I think I didn't tell him. So maybe I should say that I'm in the well-known lab."),
        "I think I didn't tell him. So maybe I should say that I'm in the well-known lab. Now.");
    // said twice: the newest
    assert_eq!(go(&["Fix the. Build now.", "Yes.", "Fix the. Build now."], "Fix the. Build now.", "Fix the build now."), "Fix the. Build now. Yes. Fix the build now. Now.");
    // after the reply was sent nothing happens
    let mut e = env(); e.start(); e.kw(Kw::Attention); e.speak("Fix the build please."); e.speak("It is red. Tomato."); e.after(6000);
    let n = e.sent.len(); e.ev(Ev::JoinedText { old: "Fix the build please. It is red.".into(), new: "Fix the build please, it is red.".into() }); e.after(6000); assert_eq!(e.sent.len(), n); assert!(!e.core.session_open());
}
/// Chinese has no spaces between words: a full stop that goes is no other word, and what stands around the joined words keeps its place without a space.
#[test]
fn chinese_words_heard_again_as_one() {
    let go = |parts: &[&str], joins: &[(&str, &str)]| {
        let mut e = env(); e.start(); e.kw(Kw::Attention);
        for p in parts { e.speak(p); }
        for (old, new) in joins { e.ev(Ev::JoinedText { old: (*old).into(), new: (*new).into() }); e.after(300); }
        e.kw(Kw::Tomato); e.speak("好了。 Tomato."); e.after(6000); e.ok(); assert_eq!(e.sent.len(), 1, "{}", e.acts()); e.sent[0].clone()
    };
    let (old, new) = ("我们把木箱放在。红色谷仓后面。", "我们把木箱放在红色谷仓后面。");
    assert_eq!(go(&["我们把木箱放在。", "红色谷仓后面。"], &[(old, new)]), "我们把木箱放在红色谷仓后面。 好了。");
    // the core cut elsewhere: the words before and after stay where they are
    assert_eq!(go(&["先看一下。我们把木箱放在。红色", "谷仓后面。然后扫地。"], &[(old, new)]), "先看一下。我们把木箱放在红色谷仓后面。 然后扫地。 好了。");
    assert_eq!(go(&["先看一下。我们把木箱放在。红色谷仓后面。然后扫地。"], &[(old, new)]), "先看一下。我们把木箱放在红色谷仓后面。然后扫地。 好了。");
    // English words among them
    assert_eq!(go(&["然后重启server。", "再看 the barn door。"], &[("然后重启server。 再看 the barn door。", "然后重启server，再看 the barn door。")]), "然后重启server，再看 the barn door。 好了。");
    // a longer one after a shorter one that heard its first character differently
    assert_eq!(go(&["我们把木箱放在。", "红色谷仓后面。", "然后扫地。"], &[(old, "他们把木箱放在红色谷仓后面。"), ("我们把木箱放在。红色谷仓后面。然后扫地。", "我们把木箱放在红色谷仓后面，然后扫地。")]), "我们把木箱放在红色谷仓后面，然后扫地。 好了。");
    // other words are still refused
    assert_eq!(go(&["我们把木箱放在。", "红色谷仓后面。"], &[(old, "谢谢大家观看。")]), "我们把木箱放在。 红色谷仓后面。 好了。");
}
/// The recognizer hears an ever longer stretch again, always from the same first segment, and names it by its first hearing: a word that an earlier join changed does not stop the later ones.
/// What is not taken says why.
#[test]
fn words_heard_again_as_one_that_grows() {
    let grow = |parts: &[&str], joins: &[&str]| {
        let mut e = env(); e.start(); e.kw(Kw::Attention);
        for p in parts { e.speak(p); }
        for (i, j) in joins.iter().enumerate() { e.ev(Ev::JoinedText { old: parts[..i + 2].join(" "), new: (*j).into() }); e.after(300); }
        e.kw(Kw::Tomato); e.speak("Now. Tomato."); e.after(6000); e.ok(); assert_eq!(e.sent.len(), 1, "{}", e.acts()); e.sent[0].clone()
    };
    let parts = ["Stack the crates.", "Behind the barn.", "Then sweep around them.", "Before the rain comes."];
    let last = "Stack the crates behind the barn, then sweep around them before the rain comes.";
    for (first, second) in [("Stack the crates behind the barn.", "Stack the crates behind the barn, then sweep around them."), ("Stacks the crates behind the barn.", "Stacked the crates behind the barn, then sweep around them."),
        ("Stacks the crates behind the farm.", "Stack the crates behind the barn, then sweep around it.")] {
        assert_eq!(grow(&parts, &[first, second, last]), format!("{last} Now."), "{first} / {second}");
    }
    // one that is refused in between keeps the earlier one, and the next is still taken
    assert_eq!(grow(&parts, &["Stacks the crates behind the barn.", "Something else was heard here."]), "Stacks the crates behind the barn. Then sweep around them. Before the rain comes. Now.");
    assert_eq!(grow(&parts, &["Stacks the crates behind the barn.", "Something else was heard here.", last]), format!("{last} Now."));
    // the reasons
    let mut e = env(); e.start();
    let why = |e: &mut Env, old: &str, new: &str| { let n = e.acts.len(); e.ev(Ev::JoinedText { old: old.into(), new: new.into() });
        e.acts[n..].iter().find_map(|(_, a)| match a { Act::Log(m) if m.contains("heard again as one") => Some(m.clone()), _ => None }).unwrap_or_default() };
    assert!(why(&mut e, "Fix it. Now.", "Fix it now.").ends_with("no reply is open"));
    e.kw(Kw::Attention); e.speak("Stack the crates."); e.speak("Behind the barn.");
    for (old, new, says) in [("Stack the crates. Behind the barn.", "Stack the crates behind the barn. Potato next.", "a control word is in it"), ("Stack the crates. Behind the barn.", "Thank you.", "too many other words"),
        ("Crates.", "Crates", "a single word"), ("Paint the fence. Green please.", "Paint the fence green please.", "or in several places"), ("Stack the crates. Behind the barn.", "Stack the crates behind the barn.", "taken")] {
        let m = why(&mut e, old, new); assert!(m.ends_with(says), "{old} -> {new}: {m}");
    }
    // a new reply knows nothing of the joins before
    e.kw(Kw::Tomato); e.speak("Now. Tomato."); e.after(6000); e.kw(Kw::Attention); e.speak("Look."); assert!(why(&mut e, "Stack the crates. Behind the barn.", "Stack the crates behind the barn.").ends_with("or in several places"));
}
/// A number attached to a command counts, and a move does not wait for it: the words arrive one by one ("back." -> "back three."): it moves at the first, then by what is added.
#[test]
fn a_number_after_a_move_counts() {
    for (parts, count, whole) in [(vec!["back."], 1, false), (vec!["back.", "back three."], 3, false), (vec!["Next.", "Next 2.", "Next 2 messages."], 2, true), (vec!["skip", "skip forward", "skip forward twenty", "skip forward twenty five"], 25, false),
                                  (vec!["back.", "back three.", "back three. Okay."], 3, false)] {
        let mut e = env(); e.start(); e.kw(Kw::Potato); e.after(100); e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt });
        let heard_first = e.now + 900;
        for p in &parts { e.after(900); e.ev(Ev::Partial { utt, text: p.to_string() }); }
        e.after(900); e.ev(Ev::Final { utt, text: parts.last().unwrap().to_string(), speech_ms: 1500, no_speech: 0.0, logprob: -0.1 }); e.after(3000);
        let navs: Vec<_> = e.acts.iter().filter_map(|(t, a)| if let Act::Navigate(n) = a { Some((*t, n.dir * n.count as i32, n.whole)) } else { None }).collect();
        let sum = |w: bool| navs.iter().filter(|n| n.2 == w).map(|n| n.1).sum::<i32>().unsigned_abs();
        assert_eq!((sum(whole), sum(!whole)), (count, 0), "{parts:?}\n{}", e.acts());
        assert!(parts[0].starts_with("skip") || parts[0] == "Next 2." || navs[0].0 < heard_first + 900, "waited for more words: {parts:?}\n{}", e.acts()); e.ok();
    }
}
/// A command after the command word is not ignored: words invented over our reading, used up when the command word was spotted, are rewritten into the command itself.
#[test]
fn a_command_in_the_place_of_invented_words_runs() {
    for texts in [["Back three.", "Back three. Okay."], ["Potato. Back three.", "Potato. Back three. Okay."], ["Potato.", "Potato. Back three."]] {
        let mut e = env(); e.start(); e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt });
        e.ev(Ev::Partial { utt, text: "not a man.".into() }); e.after(900); e.ev(Ev::Partial { utt, text: "not so sure.".into() }); e.after(1100);
        e.kw(Kw::Potato); e.after(1000);
        for t in texts { e.ev(Ev::Partial { utt, text: t.into() }); e.after(1000); }
        e.ev(Ev::Final { utt, text: texts[1].into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.1 }); e.after(3000);
        assert_eq!(e.acts.iter().filter(|(_, a)| matches!(a, Act::Navigate(n) if n.count == 3)).count(), 1, "{texts:?}\n{}", e.acts()); e.ok();
    }
    // the invented words themselves, still there or only reworded, are no command
    let mut e = env(); e.start(); e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.ev(Ev::Partial { utt, text: "Oh, go back.".into() }); e.after(1200);
    e.kw(Kw::Potato); e.after(500); e.ev(Ev::Partial { utt, text: "Oh, go back.".into() }); e.ev(Ev::Final { utt, text: "Oh, go back.".into(), speech_ms: 900, no_speech: 0.0, logprob: -0.1 }); e.after(500);
    assert!(!e.acts.iter().any(|(_, a)| matches!(a, Act::SwitchBack | Act::Navigate(_))), "{}", e.acts());
}
/// Start and end sounds are played: the control word stops a sound, its tone waits for that sound's end, and the human speaks on.
#[test]
fn a_tone_waiting_for_a_stopped_sound_is_not_lost_to_speech() {
    for (word, tone) in [(Kw::Attention, Earcon::Ready), (Kw::Potato, Earcon::Command), (Kw::Tomato, Earcon::Done), (Kw::Tornado, Earcon::Cancel)] {
        let mut e = env(); e.start();
        if matches!(word, Kw::Tomato | Kw::Tornado) { e.kw(Kw::Attention); e.after(2000); e.say(&["attention fix"], "attention fix the build", 900); e.after(300); }
        for _ in 0..200 { if e.sound.is_some() { break; } if matches!(word, Kw::Tomato | Kw::Tornado) { e.after(100); } else { e.ev(Ev::Cue(Earcon::Notice)); } }
        assert!(e.sound.is_some(), "a sound plays\n{}", e.acts());
        let n = e.acts.len();
        e.kw(word); e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.after(1500);
        assert_eq!(e.acts[n..].iter().filter(|(_, a)| matches!(a, Act::Sound { sound: Sound::Earcon(t), .. } if *t == tone)).count(), 1, "{tone:?}\n{}", e.acts());
    }
}
/// Two commands in quick succession: the spotter's second hit falls within the time in which it is taken for the first word heard twice; the transcript tells that it was said again.
#[test]
fn a_second_command_right_after_the_first_runs() {
    for gap in [100, 400, 900, 1400] {
        let mut e = env(); e.start();
        e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.kw(Kw::Potato); e.after(200);
        e.ev(Ev::Partial { utt, text: "potato pause".into() }); e.ev(Ev::Final { utt, text: "potato pause".into(), speech_ms: 600, no_speech: 0.0, logprob: -0.1 });
        assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::Pause)), "{gap}\n{}", e.acts());
        e.after(gap); let n = e.acts.len();
        e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.kw(Kw::Potato); e.after(200);
        for _ in 0..2 { e.ev(Ev::Partial { utt, text: "potato resume".into() }); e.after(300); }
        e.ev(Ev::Final { utt, text: "potato resume".into(), speech_ms: 600, no_speech: 0.0, logprob: -0.1 }); e.after(6000);
        assert!(!e.core.suspended() && e.acts[n..].iter().any(|(_, a)| matches!(a, Act::Play | Act::ReadFrom { .. })), "{gap}\n{}", e.acts()); e.ok();
    }
}
/// Playtest: words that repeat the end of the last reply were dropped, or the whole reply was.
#[test]
fn words_of_the_last_reply_said_again_are_kept() {
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("attention measure it twice"); e.kw(Kw::Tomato); e.after(5000);
    e.kw(Kw::Attention); e.speak("attention fix the build"); e.after(1000); e.speak("measure it twice"); e.kw(Kw::Tomato); e.after(5000);
    e.kw(Kw::Attention); e.speak("attention measure it twice"); e.kw(Kw::Tomato); e.after(8000);
    let sent: Vec<String> = e.sent.iter().map(|s| s.to_lowercase()).collect();
    assert_eq!(sent, ["measure it twice", "fix the build measure it twice", "measure it twice"], "{}", e.acts()); e.ok();
}
/// "Send voice to server" is a command, not a reply: it sends the log, with which the recent voice goes.
#[test]
fn send_voice_sends_the_log() {
    for t in ["Send voice to server.", "send the recording", "Send my voice.", "Send log to server."] {
        let mut e = env(); e.start(); e.kw(Kw::Potato); e.speak(t); e.after(1000);
        assert_eq!(e.acts.iter().filter(|(_, a)| matches!(a, Act::UploadLog)).count(), 1, "{t}\n{}", e.acts()); assert!(e.sent.is_empty());
    }
}

/// A command whose transcription fails is answered (no connection), never silence.
#[test]
fn command_lost_to_no_connection_is_answered() {
    let mut e = env(); e.start();
    e.kw(Kw::Potato); e.ev(Ev::Onset { utt: 1 }); e.after(800); e.ev(Ev::Failed { utt: 1 }); e.after(3000);
    assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::Sound { sound: Sound::Say(voice_core::voice::Prompt::NoConn), .. })), "{}", e.acts()); e.ok();
}

fn switches(e: &Env) -> Vec<String> { e.acts.iter().filter_map(|(_, a)| match a { Act::SwitchThread(n) => Some(n.clone()), _ => None }).collect() }
fn asked_which(e: &Env) -> bool { sounds(e).iter().any(|s| s.contains("Which")) }
/// "switch to" waits for the name instead of asking at once which agent:
/// the clip ends after "switch to" and the name, which comes in the next one, must not be dropped.
#[test]
fn a_pause_after_switch_to_waits_for_the_name() {
    for name in ["Weather viz.", "To weather viz.", "Switch to weather viz."] {
        let mut e = env(); e.start();
        hit_in(&mut e, Kw::Potato, "Potato. Switch to."); e.after(1300);
        assert!(e.core.in_command() && !asked_which(&e), "{}", e.acts());
        e.speak(name); e.after(3000);
        assert_eq!(switches(&e), ["weather_viz"], "{name}: {}", e.acts());
        assert!(!asked_which(&e) && e.sent.is_empty(), "{}", e.acts()); e.ok();
    }
    // no name at all: the question comes, and a name that fits several threads offers them
    let mut e = Env::new(Cfg::default(), &["garden_review", "garden_plan", "human_mgr"]); e.start();
    hit_in(&mut e, Kw::Potato, "Potato. Switch to."); e.after(8000);
    assert!(asked_which(&e), "{}", e.acts());
    e.speak("garden"); e.after(3000);
    assert!(sounds(&e).iter().any(|s| s.contains("Choices")), "{}", e.acts());
    e.speak("one"); e.after(3000);
    assert_eq!(switches(&e).len(), 1, "{}", e.acts()); e.ok();
    // another command instead of the name is that command
    let mut e = env(); e.start();
    hit_in(&mut e, Kw::Potato, "Potato. Switch to."); e.after(500); e.speak("Next."); e.after(3000);
    assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(_))) && switches(&e).is_empty(), "{}", e.acts()); e.ok();
}
/// Command mode takes the end word, just like input mode, and ends as soon as it hears it.
#[test]
fn the_end_word_in_command_mode_cuts_at_once_and_the_command_runs() {
    for said in ["Potato. Switch to weather viz. Tomato.", "Switch to weather viz.", "Potato, switch to weather viz tomato"] {
        let mut e = env(); e.start();
        e.utt += 1; let utt = e.utt;
        e.ev(Ev::Onset { utt }); e.after(400); e.kw(Kw::Potato); e.after(1500);
        e.kw(Kw::Tomato);
        assert!(matches!(e.acts.iter().rev().find(|(_, a)| matches!(a, Act::Flush)), Some((t, _)) if *t == e.now), "the clip is cut at the word: {}", e.acts());
        e.after(900);
        assert!(switches(&e).is_empty());
        e.ev(Ev::Final { utt, text: said.into(), speech_ms: 1800, no_speech: 0.0, logprob: -0.2 });
        assert_eq!(switches(&e), ["weather_viz"], "{said}: {}", e.acts());
        assert!(!e.core.session_open()); e.after(5000); assert!(e.sent.is_empty(), "{}", e.acts()); e.ok();
        assert_eq!(sounds(&e).iter().filter(|s| s.contains("Done")).count(), 1, "{}", e.acts());
    }
    // the end word alone leaves at once; without a name after "switch to" it asks; what is said after it is no command
    let mut e = env(); e.start();
    hit_in(&mut e, Kw::Potato, "Potato."); e.after(1500);
    e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.after(400); e.kw(Kw::Tomato);
    assert!(!e.core.session_open(), "{}", e.acts());
    e.ev(Ev::Final { utt, text: "Tomato.".into(), speech_ms: 500, no_speech: 0.0, logprob: -0.2 }); e.after(5000); e.ok();
    let mut e = env(); e.start();
    e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.after(400); e.kw(Kw::Potato); e.after(1500); e.kw(Kw::Tomato); e.after(300);
    e.speak("switch to human manager");
    assert!(switches(&e).is_empty(), "{}", e.acts());
    e.ev(Ev::Final { utt, text: "Potato next message tomato".into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.2 }); e.after(3000);
    assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(_))) && switches(&e).is_empty() && !e.core.session_open(), "{}", e.acts()); e.ok();
    // its transcript never comes back: command mode still ends
    let mut e = env(); e.start();
    e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.after(400); e.kw(Kw::Potato); e.after(1500); e.kw(Kw::Tomato); e.after(300);
    e.ev(Ev::Failed { utt }); e.after(100);
    assert!(!e.core.session_open(), "{}", e.acts());
}
/// What was said before the command word in the same clip is no command (the web keeps the clip open across the word, so nothing after it is cut).
#[test]
fn words_before_the_command_word_are_no_command() {
    let mut e = env(); e.start();
    hit_in(&mut e, Kw::Potato, "Put the ladder back by the shed. Potato. Switch to weather viz."); e.after(3000);
    assert_eq!(switches(&e), ["weather_viz"], "{}", e.acts());
    assert!(!e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(_))), "{}", e.acts()); e.ok();
}
/// Switching agents is quick: a partial with the whole name of one thread switches without waiting for the silence; a name that may go on waits.
#[test]
fn a_whole_name_switches_from_a_partial() {
    let mut e = Env::new(Cfg::default(), &["human", "human_mgr", "weather_viz"]); e.start();
    e.kw(Kw::Potato); e.after(600); e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.after(900);
    for t in ["switch", "Switch to weather"] { e.ev(Ev::Partial { utt, text: t.into() }); assert!(switches(&e).is_empty(), "{t}"); }
    e.ev(Ev::Partial { utt, text: "Switch to weather viz".into() });
    assert_eq!(switches(&e), ["weather_viz"], "{}", e.acts());
    e.after(500); e.ev(Ev::Final { utt, text: "Switch to weather viz.".into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.2 }); e.after(3000);
    assert_eq!(switches(&e).len(), 1, "{}", e.acts()); e.ok();
    let mut e = Env::new(Cfg::default(), &["human", "human_mgr"]); e.start();
    e.kw(Kw::Potato); e.after(600); e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.after(900);
    e.ev(Ev::Partial { utt, text: "switch to human".into() });
    assert!(switches(&e).is_empty(), "{}", e.acts());
}
/// Found by the fuzz (seed 401): "resume" together with a "switch to" that has no name let the reading start inside the command session that waited for the name.
#[test]
fn another_command_with_a_nameless_switch_does_not_wait() {
    let mut e = env(); e.start();
    hit_in(&mut e, Kw::Potato, "Potato. Resume. Switch to."); e.after(6000);
    assert!(!e.core.session_open() && asked_which(&e), "{}", e.acts()); e.ok();
}

/// No lag on leaving input or command mode: the reading goes on right after the done tone; the reply follows when its last transcript is there.
#[test]
fn reading_goes_on_at_the_end_word() {
    for autoplay in [true, false] {
        let mut cfg = Cfg::default(); cfg.autoplay = autoplay;
        let mut e = Env::new(cfg, &["human_mgr", "weather_viz"]); e.start(); if !autoplay { e.playing = true; e.ev(Ev::ChunkStarted); }
        assert!(e.playing, "{}", e.acts());
        e.kw(Kw::Attention); e.after(500); assert!(!e.playing);
        e.speak("Please check the logs");
        e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.after(1500); e.kw(Kw::Tomato); e.ev(Ev::ClipEnd { utt });
        e.after(1000);
        assert!(e.playing && e.core.session_open() && e.sent.is_empty(), "autoplay {autoplay}: {}", e.acts());
        e.after(2000); e.ev(Ev::Final { utt, text: "and the tests too. Tomato.".into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.2 });
        e.after(3000);
        assert_eq!(e.sent, ["Please check the logs and the tests too."], "{}", e.acts());
        assert!(e.playing, "autoplay {autoplay}: {}", e.acts());
        assert_eq!(e.acts.iter().filter(|(_, a)| matches!(a, Act::Play)).count(), if autoplay { 2 } else { 1 }, "the send started or stopped the reading again: {}", e.acts());
        e.ok();
    }
    // the start word right then opens a new reply and stops the reading
    let mut e = env(); e.start();
    e.kw(Kw::Attention); e.speak("First reply"); e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.after(1200); e.kw(Kw::Tomato); e.ev(Ev::ClipEnd { utt }); e.after(800);
    assert!(e.playing); e.kw(Kw::Attention); e.after(500);
    assert!(!e.playing && e.core.session_open() && !e.core.verifying(), "{}", e.acts());
}

/// A command word soon after the end word must not send the reply before its last piece is transcribed, dropping those words.
#[test]
fn a_command_word_right_after_the_end_word_loses_no_words() {
    for (first, word) in [("Please check the logs", Kw::Attention), ("Please check the logs", Kw::Potato), ("", Kw::Attention)] {
        for swap in [false, true] {
            let mut e = env();
            e.kw(Kw::Attention); e.after(500);
            if !first.is_empty() { e.speak(first); }
            e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.after(1500); e.kw(Kw::Tomato); e.ev(Ev::ClipEnd { utt }); e.after(1900);
            e.kw(word); e.after(500);
            assert!(e.sent.is_empty(), "{}", e.acts());
            if swap { let (c, _) = Core::load(&e.core.save(), e.now).expect("loads"); e.core = c; }
            e.ev(Ev::Final { utt, text: "and the tests too. Tomato.".into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.2 });
            assert_eq!(e.sent, [format!("{first} and the tests too.").trim()], "{}", e.acts());
            assert!(e.core.session_open(), "the new session stays: {}", e.acts());
            if word == Kw::Attention { e.after(500); e.speak("A second reply"); e.kw(Kw::Tomato); e.after(12_000); assert_eq!(e.sent.len(), 2, "{}", e.acts()); assert!(e.sent[1].contains("econd reply") && !e.sent[1].contains("tests"), "{:?}", e.sent); }
        }
    }
    // the transcription fails: what there is goes
    let mut e = env(); e.kw(Kw::Attention); e.speak("Please check the logs");
    e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.after(1500); e.kw(Kw::Tomato); e.ev(Ev::ClipEnd { utt }); e.after(900); e.kw(Kw::Attention);
    e.ev(Ev::Failed { utt }); assert_eq!(e.sent.len(), 1, "{}", e.acts());
}

/// Neovim: reading must not wait after the send for the stream's silence (it holds the utterance open), nor a reply whose end word is misheard for much longer.
#[test]
fn a_stream_exit_does_not_wait_for_the_silence() {
    let stream = || { let mut e = env(); e.start(); e.ev(Ev::Segment { start_ms: 0, text: "Attention.".into() }); e.kw(Kw::Attention); e.after(500); e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); (e, utt) };
    let (mut e, utt) = stream();
    e.ev(Ev::Partial { utt, text: "Please check the logs".into() }); e.after(1000); e.kw(Kw::Tomato); e.after(400);
    e.ev(Ev::Partial { utt, text: "Please check the logs. Tomato.".into() }); assert_eq!(e.sent, ["Please check the logs."]);
    e.after(700); assert!(e.playing, "reading at once: {}", e.acts());
    e.ev(Ev::Final { utt, text: "Please check the logs. Tomato.".into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.2 }); e.after(500);
    assert_eq!(e.sent.len(), 1); assert!(e.playing);
    let (mut e, utt) = stream();
    e.ev(Ev::Partial { utt, text: "Please check the logs".into() }); e.after(1000); e.kw(Kw::Tomato); e.after(3100);
    e.ev(Ev::Final { utt, text: "Please check the logs to my toe.".into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.2 });
    e.after(1800); assert_eq!(e.sent.len(), 1, "{}", e.acts());
}

/// "switch next" goes to the highest on the list: priorities below 0 must not count as none, or the newest thread comes first.
#[test]
fn switch_next_goes_to_the_top_priority_below_zero() {
    let t = |name: &str, max_id, prio| Topic { name: name.into(), max_id, prio, ..Default::default() };
    let mut e = env(); e.start();
    e.ev(Ev::Threads(vec![t("newest", 9, None), t("low", 8, Some(3)), t("mid", 7, Some(-12)), t("top", 1, Some(-5000))]));
    let (c, _) = Core::load(&e.core.save(), e.now).expect("loads"); e.core = c;
    assert_eq!(e.core.thread_names(), ["top", "mid", "low", "newest"]);
    e.kw(Kw::Potato); e.speak("switch next"); e.after(2500);
    assert!(e.acts().contains("SwitchNext(\"top\")"), "{}", e.acts());
}

/// Old sessions are retired only explicitly: retired threads are out of "switch next" and of the names offered; saying the name of one still opens it.
#[test]
fn retired_threads_are_switched_to_only_by_name() {
    let t = |name: &str, max_id, closed| Topic { name: name.into(), max_id, closed, ..Default::default() };
    let mut e = env(); e.start();
    e.ev(Ev::Threads(vec![t("human_mgr", 9, false), t("voice_core", 8, false), t("voice_tests", 3, true), t("garden_plan", 2, true)]));
    assert_eq!(e.core.thread_names(), ["human_mgr", "voice_core"]);
    let (c, _) = Core::load(&e.core.save(), e.now).expect("loads"); e.core = c;
    let mut say = |text: &str| { e.acts.clear(); e.kw(Kw::Potato); e.speak(text); e.after(2500); e.acts.iter().filter_map(|(_, a)| match a { Act::SwitchThread(n) => Some(n.clone()), _ => None }).collect::<Vec<_>>() };
    assert_eq!(say("switch to garden plan"), ["garden_plan"]);
    assert_eq!(say("switch to voice"), ["voice_core"], "the retired one is not offered beside the open one");
}

/// After "which agent" the next thing said must count, without starting over.
#[test]
fn an_answer_to_which_agent_always_gets_a_response() {
    let asked = || { let mut e = Env::new(Cfg::default(), &["paper_review", "weather_viz", "human_mgr"]); e.start(); hit_in(&mut e, Kw::Potato, "Potato. Switch to."); e.after(8000); assert!(asked_which(&e), "{}", e.acts()); e.acts.clear(); e };
    for (name, to) in [("The weather one please.", "weather_viz"), ("Which agent? Weather viz.", "weather_viz"), ("I said weather viz.", "weather_viz")] {
        let mut e = asked(); e.speak(name); e.after(3000); assert_eq!(switches(&e), [to], "{name}: {}", e.acts()); e.ok();
    }
    // a name that fits nothing: said so, and the next name still counts, without the command word
    let mut e = asked(); e.speak("Banana bread."); e.after(4000);
    assert!(sounds(&e).iter().any(|s| s.contains("NoAgent") && s.contains("Which")), "{}", e.acts());
    let (c, _) = Core::load(&e.core.save(), e.now).expect("loads"); e.core = c;
    e.speak("Weather viz."); e.after(3000); assert_eq!(switches(&e), ["weather_viz"], "{}", e.acts()); e.ok();
    // the same right after "switch to" with an unknown name
    let mut e = Env::new(Cfg::default(), &["paper_review", "weather_viz", "human_mgr"]); e.start();
    hit_in(&mut e, Kw::Potato, "Potato. Switch to banana bread."); e.after(5000); e.speak("Weather viz."); e.after(3000); assert_eq!(switches(&e), ["weather_viz"], "{}", e.acts());
    // our own question heard, or a faint noise: no answer, no second question
    let mut e = asked(); e.speak("Which agent?"); e.after(1000); assert!(sounds(&e).is_empty() && e.core.choice_open(), "{}", e.acts());
    // it ends: three answers that fit nothing, or silence
    let mut e = asked(); for _ in 0..3 { e.speak("Banana bread."); e.after(4000); } assert!(!e.core.choice_open(), "{}", e.acts());
    // an answer begun as the time runs out is waited for
    let mut e = asked(); e.after(14_000); e.utt += 1; let utt = e.utt; e.ev(Ev::Onset { utt }); e.after(1000); e.ev(Ev::ClipEnd { utt }); e.after(6000);
    e.ev(Ev::Final { utt, text: "Weather viz.".into(), speech_ms: 900, no_speech: 0.0, logprob: -0.2 }); e.after(2000); assert_eq!(switches(&e), ["weather_viz"], "{}", e.acts());
}

/// A full spoken name such as "M1, weather vids" switches without asking to confirm.
#[test]
fn a_name_said_in_full_asks_nothing() {
    for (said, to) in [("M1, weather vids.", "m1_weather_viz"), ("M1 weather viz", "m1_weather_viz"), ("em one weather viz", "m1_weather_viz"), ("weather viz", "weather_viz"), ("weather vids", "weather_viz"), ("voice M1", "voice_m1")] {
        for first in [true, false] {
            let names = ["m1_weather_viz", "weather_viz", "voice_m1", "voice_core", "human_mgr"];
            let mut e = Env::new(Cfg::default(), &if first { names.to_vec() } else { names.iter().rev().copied().collect::<Vec<_>>() }); e.start();
            hit_in(&mut e, Kw::Potato, &format!("Potato. Switch to {said}")); e.after(4000);
            assert_eq!(switches(&e), [to], "{said}: {}", e.acts()); e.ok();
        }
    }
    // a word that several names share still asks
    let mut e = Env::new(Cfg::default(), &["m1_weather_viz", "weather_viz", "human_mgr"]); e.start();
    hit_in(&mut e, Kw::Potato, "Potato. Switch to weather."); e.after(4000);
    assert!(switches(&e).is_empty() && sounds(&e).iter().any(|s| s.contains("Choices")), "{}", e.acts());
}

/// Only the small model runs all the time, the large one only for input and command mode: text is wanted from the word that opens a mode until
/// everything that still takes words is over, and not in between.
#[test]
fn text_is_wanted_only_while_words_are_used() {
    let wants = |e: &Env| e.core.wants_text(e.now);
    let mut e = env(); e.start();
    assert!(!wants(&e), "standby");
    e.kw(Kw::Attention); assert!(wants(&e), "a reply is open");
    e.speak("Attention. Fix the build."); e.kw(Kw::Tomato);
    assert!(wants(&e) || !e.sent.is_empty(), "the end word is checked: {}", e.acts());
    e.speak("Tomato."); e.after(8000);
    assert_eq!(e.sent.len(), 1, "{}", e.acts());
    assert!(!wants(&e), "the reply is sent: {}", e.acts());
    // a command, to its end
    e.kw(Kw::Potato); assert!(wants(&e), "command mode");
    e.speak("Potato. Pause."); e.after(12_000);
    assert!(!wants(&e), "paused, no mode open: the spotter's command word resumes: {}", e.acts());
    e.ok();
    // an empty reply that timed out: speech in the next 3 s is still the reply
    let mut e = env(); e.start(); e.kw(Kw::Attention);
    for _ in 0..400 { if !e.core.session_open() { break; } e.after(100); }
    assert!(!e.core.session_open() && wants(&e), "just timed out: {}", e.acts());
    e.after(4000); assert!(!wants(&e), "{}", e.acts());
    e.ok();
}
/// The recognizer sleeps in standby, so no speech is known when the spotter hears the word: the shell reports the speech first, then the word. The words before it are not the
/// reply, a false hit closes again, and what follows the word is kept whole.
#[test]
fn a_word_spotted_in_standby_wakes_the_recognizer() {
    let hit = |k: Kw| { let mut e = env(); e.start(); e.utt += 1; let u = e.utt; e.ev(Ev::Onset { utt: u }); e.kw(k); (e, u) };
    let text = |e: &mut Env, utt: u64, t: &str| { e.after(900); e.ev(Ev::Partial { utt, text: t.into() }); e.after(900); e.ev(Ev::Final { utt, text: t.into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.1 }); };
    let (mut e, u) = hit(Kw::Attention);
    text(&mut e, u, "so I said yes. Attention. Fix the build now.");
    e.kw(Kw::Tomato); e.speak("Tomato."); e.after(6000);
    assert_eq!(e.sent, ["Fix the build now."], "{}", e.acts()); e.ok();
    let (mut e, u) = hit(Kw::Attention);
    text(&mut e, u, "Mhm."); e.after(200);
    let (mut f, u) = hit(Kw::Potato);
    text(&mut f, u, "well then. Tornado, pause."); 
    e.ok(); f.ok();
}
/// With `wstt --standby` on a slow machine the text comes seconds after the start word, and the reply must not be cut short or lost. A recognizer that says how far it is
/// (`Transcribed`) is waited for, and once it is past the end word nothing more is.
#[test]
fn the_reply_waits_for_a_slow_recognizer() {
    let fin = |e: &mut Env, utt: u64, t: &str| e.ev(Ev::Final { utt, text: t.into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.1 });
    let slow = |upto: u64| { let mut e = env(); e.start(); e.ev(Ev::Transcribed { to_ms: upto }); e.ev(Ev::Onset { utt: 1 }); e.ev(Ev::Keyword { word: Kw::Attention, end_ms: 12_000 }); e.after(4000); e };
    // half of it is there at the end word, the rest 10 s later
    let mut e = slow(9500);
    fin(&mut e, 1, "Attention, please."); e.after(1000);
    e.ev(Ev::Keyword { word: Kw::Tomato, end_ms: 17_000 }); e.ev(Ev::Transcribed { to_ms: 13_100 }); e.after(10_000);
    assert!(e.sent.is_empty(), "{}", e.acts());
    e.ev(Ev::Onset { utt: 2 }); fin(&mut e, 2, "move the chair."); e.ev(Ev::Transcribed { to_ms: 17_100 }); e.after(700);
    assert_eq!(e.sent, ["please. move the chair."], "{}", e.acts()); e.ok();
    // nothing is there at the end word
    let mut e = slow(9500);
    e.ev(Ev::Keyword { word: Kw::Tomato, end_ms: 17_000 }); e.after(12_000);
    assert!(e.sent.is_empty() && e.core.wants_text(e.now), "{}", e.acts());
    fin(&mut e, 1, "Attention! Move the chair. Tomato."); e.after(700);
    assert_eq!(e.sent, ["Move the chair."], "{}", e.acts()); e.ok();
    // one that never gets there does not hold the reply for ever
    let mut e = slow(9500);
    fin(&mut e, 1, "Attention, please."); e.ev(Ev::Keyword { word: Kw::Tomato, end_ms: 17_000 }); e.after(30_000);
    assert_eq!(e.sent, ["please."], "{}", e.acts()); e.ok();
}
/// The same for a command: command mode stays open until its words are there, with the end word said or not; what was said before the command word is no command.
#[test]
fn a_command_waits_for_a_slow_recognizer() {
    for end in [false, true] {
        for before in ["", "so I said yes. "] {
            let mut e = env(); e.start();
            e.ev(Ev::Transcribed { to_ms: 9500 }); e.ev(Ev::Onset { utt: 1 }); e.ev(Ev::Keyword { word: Kw::Potato, end_ms: 12_000 }); e.after(3000);
            if end { e.ev(Ev::Keyword { word: Kw::Tomato, end_ms: 15_000 }); }
            e.after(8000);
            assert!(e.core.in_command(), "end word {end}: closed before the words came: {}", e.acts());
            e.ev(Ev::Partial { utt: 1, text: format!("{before}Potato. Switch to weather viz.{}", if end { " Tomato." } else { "" }) }); e.ev(Ev::Transcribed { to_ms: 15_100 });
            e.after(1500);
            e.ev(Ev::Final { utt: 1, text: format!("{before}Potato. Switch to weather viz.{}", if end { " Tomato." } else { "" }), speech_ms: 2000, no_speech: 0.0, logprob: -0.1 });
            e.after(12_000);
            assert_eq!(switches(&e), ["weather_viz"], "end word {end}, {before:?}: {}", e.acts());
            assert!(!e.core.session_open() && e.sent.is_empty(), "{}", e.acts());
            assert_eq!(e.core.sessions_opened(), 1, "opened again by the word already acted on: {}", e.acts()); e.ok();
        }
    }
}

fn answers(e: &Env) -> Vec<String> {
    e.acts.iter().filter_map(|(_, a)| if let Act::Sound { sound: Sound::Say(voice_core::voice::Prompt::Many(ps)), .. } = a { ps.iter().find_map(|p| if let voice_core::voice::Prompt::Help(t) = p { Some(t.clone()) } else { None }) } else { None }).collect()
}
fn threads(unread_here: u32, unread_other: u32) -> Ev {
    Ev::Topics(vec![Topic { name: "weather_viz".into(), max_id: 2, unread: unread_here, ..Default::default() }, Topic { name: "human_mgr".into(), max_id: 1, unread: unread_other, ..Default::default() }])
}
/// "status" says why nothing is read as it was before the command, which itself holds the reading, and the way out; reading then goes on as before.
#[test]
fn status_says_what_voice_control_is_doing() {
    let ask = |e: &mut Env| { let n = answers(e).len(); e.kw(Kw::Potato); e.speak("status"); e.after(8000); let a = answers(e); assert_eq!(a.len(), n + 1, "{}", e.acts()); assert!(!e.core.session_open(), "{}", e.acts()); a[n].clone() };
    let here = |e: &mut Env, playable: bool| e.ev(Ev::ThreadChanged { name: "weather_viz".into(), playable });

    let mut e = env(); e.start(); assert!(e.playing);
    assert!(ask(&mut e).starts_with("Reading "), "{}", e.acts());
    assert!(e.playing, "the reading goes on: {}", e.acts()); e.ok();
    e.kw(Kw::Potato); e.speak("pause"); e.after(4000);
    assert!(ask(&mut e).starts_with("Paused, "), "{}", e.acts());
    assert!(!e.playing && e.core.suspended(), "asking does not resume: {}", e.acts());

    let mut e = Env::new(Cfg { autoplay: false, ..Cfg::default() }, &["weather_viz"]);
    here(&mut e, true); e.ev(threads(4, 0)); e.after(3000);
    assert_eq!(ask(&mut e), "Autoplay is off, 4 unread. Say autoplay on.");
    assert!(!e.playing, "asking starts no reading: {}", e.acts());

    let mut e = env(); here(&mut e, false); e.ev(threads(0, 2)); e.after(3000);
    assert_eq!(ask(&mut e), "Idle. Nothing to read in weather viz. 1 other agent has unread messages. Say next agent.");
}
/// "find command WORDS" names commands by related words and runs none of them, not even one whose own word is in the question.
#[test]
fn find_command_names_and_runs_nothing() {
    let mut e = env(); e.start();
    for (said, named) in [("find command undo", "restore: "), ("Find commands for switch back.", "switch back: ")] {
        let n = e.acts.len();
        e.kw(Kw::Potato); e.speak(said); e.after(20_000);
        assert!(answers(&e).last().is_some_and(|a| a.starts_with(named)), "{said}: {:?}", answers(&e));
        assert!(!e.acts[n..].iter().any(|(_, a)| matches!(a, Act::SwitchBack | Act::SwitchNext(_) | Act::SwitchThread(_) | Act::Navigate(_) | Act::Notify(_))), "{said}: {}", e.acts());
    }
    e.ok();
}
/// "back" moves the reading after a tick, with no spoken "back 1" before it, which had to be made and heard first.
#[test]
fn back_and_next_say_nothing() {
    for said in ["back", "next two", "previous message"] {
        let mut e = env(); e.start(); e.kw(Kw::Potato);
        let n = e.acts.len();
        e.speak(said); e.after(3000);
        assert!(e.acts[n..].iter().any(|(_, a)| matches!(a, Act::Navigate(_))) && !e.acts[n..].iter().any(|(_, a)| matches!(a, Act::Sound { sound: Sound::Say(_), .. })), "{said}: {}", e.acts());
        e.ok();
    }
}
/// The waiting sound does not begin between a spoken switch and the agent's name, which would cut it off at once; it plays after the name while the speech loads.
#[test]
fn no_waiting_sound_is_cut_by_the_name() {
    let mut e = env(); e.start(); e.ev(Ev::Waiting(true)); e.after(1000);
    e.kw(Kw::Potato); let n = e.acts.len(); e.speak("switch to human mgr");
    e.ev(Ev::Waiting(true)); e.after(voice_core::voice::ANNOUNCE_SLOW_MS + 500);
    assert!(e.acts.iter().any(|(t, a)| *t > 2000 && matches!(a, Act::Sound { sound: Sound::Waiting, .. })), "silent while the name is made: {}", e.acts());
    e.after(8000);
    let sounds: Vec<_> = e.acts[n..].iter().filter_map(|(_, a)| if let Act::Sound { sound, .. } = a { Some(sound.clone()) } else { None }).collect();
    let at = sounds.iter().position(|s| matches!(s, Sound::Announce(_))).unwrap_or_else(|| panic!("{}", e.acts()));
    assert!(!sounds[..at].iter().any(|s| matches!(s, Sound::Waiting)), "{}", e.acts());
}
/// What is said after a move that ran early still runs, once: "back", then "stop".
#[test]
fn commands_after_an_early_move_run() {
    for (all, want) in [("Back. Stop.", "Paused"), ("Back, switch to human mgr.", "SwitchThread"), ("Back, next.", "Navigate(Nav { dir: 1")] {
        let mut e = env(); e.start(); e.kw(Kw::Potato); e.after(500); e.utt += 1; let utt = e.utt;
        e.ev(Ev::Onset { utt }); e.after(300); e.ev(Ev::Partial { utt, text: "Back.".into() }); e.after(400);
        let n = e.acts.len();
        assert_eq!(e.acts.iter().filter(|(_, a)| matches!(a, Act::Navigate(_))).count(), 1, "{}", e.acts());
        e.ev(Ev::Partial { utt, text: all.into() }); e.after(200);
        e.ev(Ev::Final { utt, text: all.into(), speech_ms: 1500, no_speech: 0.0, logprob: -0.1 }); e.after(3000);
        assert_eq!(e.acts[n..].iter().filter(|(_, a)| format!("{a:?}").contains(want)).count(), 1, "{all}: {}", e.acts());
    }
}

/// A skip with nothing to go to was silent, so it seemed to hang. The shell's answer is said also when the command ran from its partial, and the rest of that speech still counts.
#[test]
fn a_skip_that_finds_nothing_says_so() {
    for (cue, words) in [(Earcon::Nothing, "nothing new to play"), (Earcon::NoEarlier, "no earlier message")] {
        for (rest, switches) in [("Next.", 0), ("Next agent.", 1)] {
            let mut e = env(); e.start();
            e.kw(Kw::Potato); e.after(500);
            e.utt += 1; let utt = e.utt;
            e.ev(Ev::Onset { utt }); e.after(300); e.ev(Ev::Partial { utt, text: "Next".into() }); e.after(300);
            assert!(e.acts.iter().any(|(_, a)| matches!(a, Act::Navigate(_))), "{}", e.acts());
            e.ev(Ev::Cue(cue)); e.after(100);
            e.ev(Ev::Final { utt, text: rest.into(), speech_ms: 600, no_speech: 0.0, logprob: -0.1 }); e.after(6000);
            assert_eq!(e.acts.iter().filter(|(_, a)| matches!(a, Act::Sound { sound: Sound::Say(_), .. }) && format!("{a:?}").contains(words)).count(), 1, "{}", e.acts());
            assert_eq!(e.acts.iter().filter(|(_, a)| matches!(a, Act::SwitchNext(_))).count(), switches, "{}", e.acts());
        }
    }
}

/// Several empty skips in a row queued the same sentence again and again, and the reading asked for next waited behind them.
#[test]
fn empty_skips_in_a_row_are_answered_once() {
    let mut e = env(); e.start();
    let said = |e: &Env| e.acts.iter().filter(|(_, a)| matches!(a, Act::Sound { sound: Sound::Say(_), .. }) && format!("{a:?}").contains("nothing new to play")).count();
    for _ in 0..4 { e.ev(Ev::Cue(Earcon::Nothing)); e.after(100); }
    e.after(10_000);
    assert_eq!(said(&e), 1, "{}", e.acts());
    e.ev(Ev::Cue(Earcon::Nothing)); e.after(10_000);
    assert_eq!(said(&e), 2, "the next one is answered again: {}", e.acts());
}
