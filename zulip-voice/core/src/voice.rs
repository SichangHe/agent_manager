//! Voice control as one pure state machine: events in (keyword hit, transcript partial/final with an utterance id, speech onset, chunk started/ended,
//! message arrived, thread changed, tap, timer fired, sound done), actions out (play/pause, sounds, draft, send, switch thread, navigate, notify, timers, upload log).
//! All logic belongs here, kept largely pure so that a simulator can drive it.
//! No I/O, no clock (every event carries `now`, in ms), no randomness. Shells own the microphone, the recognizer, the speaker and the UI; see `../DESIGN.md`.
//! Port of `../v2/voicecontrol.mjs` (web) and `lua/zulip/handsfree.lua` (nvim_zulip), unified; not Verus-verified itself: `tests/voice_sim.rs` simulates it.
//! Every reply opens, ends, is cancelled, restored or closed through the Verus-checked ledger (`reply::step`: sent at most once, sent only by the end word or the timer,
//! dictated words never dropped, a false cancel rolled back); the moves between modes go through the Verus-checked `mode::step`.
use crate::grammar::*;
pub use crate::mode::Mode;
use crate::mode::{self, Move};
use crate::reply::{self, Ledger, Verdict, Why};
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kw { Attention, Potato, Tornado, Tomato }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timer { Empty = 0, End = 1, Command = 2, Choice = 3, Verify = 4, Pulse = 5, PlayAck = 6, Replace = 7,
    /// The reading's audio has been loading `LOADING_SOUND_AFTER_MS`: the waiting sound may start (not kept in a snapshot: the shell reports loading again).
    Loading = 8 }
/// Loading that ends sooner is silent; after this long the waiting sound starts (web `LOADING_SOUND_AFTER_MS`, nvim `player.LOADING_SOUND_AFTER_MS` before they moved here).
pub const LOADING_SOUND_AFTER_MS: u64 = 150;
/// "Playback was interrupted" at most once per this gap.
pub const INTERRUPT_GAP_MS: u64 = 20_000;
/// A "Now on X" still holding the line this long while the reading's audio loads gives way to the waiting sound and is said once its speech is made
/// (`AnnounceReady`; the name should be said as soon as the thread opens), at the latest when loading ends
/// (a cold "Now on beta" can take several seconds to render, so a switch was silent while the next message loaded).
pub const ANNOUNCE_SLOW_MS: u64 = 400;   // the waiting sound does not begin before the name (`start_waiting`), so this is how long a switch can be silent
const URGENT_POLL_MS: u64 = 1000;
/// So that notices do not ring on and on: at most one urgent notice per this gap; urgents arriving meanwhile collapse into one.
pub const URGENT_GAP_MS: u64 = 30_000;
/// Reading must work after a switch and on "resume": a `Play` the shell cannot carry out (nothing loaded to continue) left `playing` true for good: no earlier word was given when nothing starts, so the core waits this long for `ChunkStarted`, then says reading is not on and tries again.
const PLAY_ACK_MS: u64 = 3000;
const PLAY_TRIES: u8 = 3;
/// How long reading waits for the replacement of a deleted message before it goes on with what comes after.
pub const REPLACE_WAIT_MS: u64 = 4000;
const TIMERS: [Timer; 9] = [Timer::Empty, Timer::End, Timer::Command, Timer::Choice, Timer::Verify, Timer::Pulse, Timer::PlayAck, Timer::Replace, Timer::Loading];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Earcon { Ready, Command, Done, Cancel, Empty, Tick, PulseInput, PulseCommand,
    /// Asked by a shell (`Ev::Cue`): a problem, nothing to read, a message changed, playback broke off, connection lost, rate limited, a notice, the app reloaded.
    Error, Nothing, Updated, Interrupted, Disconnected, Limited, Notice, Reload,
    /// A beep, not words: the reading ran out (`Ev::QueueEnd`); a tone, wire name `end`.
    End,
    /// Problems the shell reports by name; each is said as its own sentence (so that the human knows which problem it is).
    UploadFailed, TranscribeFailed, NoPrevious, NoOther,
    /// A move back with no message before this one.
    NoEarlier,
    /// Autoplay turned off unnoticed must not look like a fault. A switch then says why nothing plays, and a change of autoplay is said.
    AutoplayHeld, AutoplayOff, AutoplayOn }
/// Spoken prompts, rendered (language, wording) by the shell. `Unrecognized` is only shown (toast and log), never spoken; `Help` carries its text, from the core's command table in the interface language.
#[derive(Clone, Debug, PartialEq)]
pub enum Prompt { NoConn, Unrecognized(String), DidYouMean(String), TryHelp, Help(String), Notice(String), NotCommand(String), Which, SwitchTo(String), Choices(Vec<String>), NoAgent(String), Paused, Playing, SendingLog, LogFailed, MicLost(String), Ignored(String), Many(Vec<Prompt>) }
#[derive(Clone, Debug, PartialEq)]
pub enum Sound {
    Earcon(Earcon),
    Say(Prompt),
    /// 🧑 after a voice switch the core announces the target; every shell speaks only its name (same in both apps; "Now on X" in these files is this announcement).
    Announce(String),
    /// An urgent message arrived in `topic`: three high beeps, then (`speak`) the topic said. Unsolicited, so the core releases it only when the human is neither speaking nor in a session.
    Urgent(String, bool),
    /// The waiting sound (a quiet ringback) the shell loops until `StopSound`. The shell asks for it while reading waits for its audio (`status` loading counts as reading for the core), so it may play over a reading that has no sound yet; it holds nothing and blocks nothing: any other sound, speech or a session cuts it.
    Waiting,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tap { SendDraft, TogglePause,
    /// The shell's own player was paused (`true`) or resumed by the human: told, so that nothing here starts it again (Neovim, whose player decides the pause key itself).
    Hold(bool) }
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ConnState { #[default] Live, Retrying, Offline }

#[derive(Clone, Debug)]
pub enum Ev {
    Config(Cfg), Topics(Vec<Topic>),
    /// The thread list with unread counts, priorities and closed flags: the core orders it (`rank_threads`) and keeps it ordered. `Topics` stays for shells that order it themselves.
    Threads(Vec<Topic>),
    /// Voice control switched on or off; `Dictating`: the human types or dictates by hand, voice control stays out.
    VoiceOn(bool), Dictating(bool),
    /// The on-device spotter heard a control word.
    /// `end_ms`: when the spoken word ended (the shell's audio clock, ms), which can be earlier than the hit's arrival.
    Keyword { word: Kw, end_ms: u64 },
    /// Speech began (utterance `utt`, ids rise).
    Onset { utt: u64 },
    /// The recorder cut the clip of `utt`: the speech is over (the transcript is still to come, ~1.5 s). A new `Onset` is new speech.
    ClipEnd { utt: u64 },
    /// The microphone (the recorder) is lost for `reason`: voice control stays on, the human hears why once, and the shell recovers by itself. `MicBack`: it did.
    MicLost { reason: String }, MicBack,
    Partial { utt: u64, text: String },
    Final { utt: u64, text: String, speech_ms: u64, no_speech: f64, logprob: f64 },
    /// `utt` is over without a transcript, and nothing of it is missed (too short, a clip not uploaded, a command that acted already).
    Failed { utt: u64 },
    /// The transcription of `utt` failed for good and the shell keeps its audio: a reply it belongs to goes with that audio (`Act::Unheard`).
    Unheard { utt: u64 },
    ChunkStarted, ChunkEnded { more: bool },
    /// A message arrived; `here`: in the thread being read. `id` and `sender` (0: unknown) let the core tell a replacement from any other message.
    MessageArrived { here: bool, own: bool, id: u64, sender: u64 },
    /// Reading must survive a replacement: a message of the thread shown was deleted (an agent replaces a message by deleting it and posting the new text). `chunk`: the chunk of it being read, `None` when it was not being read. The shell has stopped its speech already.
    MessageDeleted { id: u64, sender: u64, chunk: Option<u32> },
    /// The thread shown changed (any reason); `playable`: it has unread messages from others, also ones with nothing to say (an amh footer alone): the core then asks for
    /// autoplay, whose answer (`nav.rs` over `plan.rs`) reads them or marks them read and ends with the end beep (a last message with nothing to say must still be finished).
    ThreadChanged { name: String, playable: bool },
    Tap(Tap),
    TimerFired(Timer),
    SoundDone(u64),
    /// All sounds are the core's: a shell asks for an earcon (`Updated`, `Interrupted`, `Disconnected`, ...) instead of playing it. It joins the one queue; it is dropped while the human is in a session, speaks or dictates.
    Cue(Earcon),
    /// The reading's audio is loading or retrying (the player waits for audio it will play). Tag 21 (`waiting`, older shells) and tag 27 (`loading`) both say this.
    /// The core decides the rest: the waiting sound starts after `LOADING_SOUND_AFTER_MS`, never while offline, in a session, while dictating or speaking.
    Waiting(bool),
    /// The connection to Zulip (tag 28): the core says "connection lost" once when it goes offline, then nothing; "reconnected" when it is back.
    Conn(ConnState),
    /// The reading ran out by itself (tag 29): the end-of-messages beep.
    QueueEnd,
    /// The shell switched the thread by hand (a click, a key) and wants "Now on `name`" said, like after a voice switch; dropped while the human is in a session, speaks or dictates.
    Announce(String),
    /// The shell has the speech of "Now on X" (made now or ahead). It is not cut for the waiting sound any more; one stopped while it was made is said at once.
    AnnounceReady(String),
    /// The thread shown when the shell starts (no switch: nothing is said, nothing stops); fills the core's thread only while it is unknown. A reply's end word binds it to this thread (`Act::Send`).
    Here(String),
    /// Utterances `first..=last` of the open reply, each transcribed already, transcribed again as one recording: their text is replaced where the new one says the same (`rejoin`).
    Joined { first: u64, last: u64, text: String },
    /// The same from a recognizer that cuts the take into its own segments, not the core's utterances (`wstt record --join`): `old` is what those segments said, `new` the text heard as one.
    JoinedText { old: String, new: String },
    /// The recognizer changed its wording of utterance `utt` after its final (`stream.rs`): `old` is what the final said.
    Revised { utt: u64, old: String, new: String },
    /// An urgent message arrived in `topic` (any thread but the one shown).
    Urgent { topic: String },
    /// The log upload the core asked for (`UploadLog`) ended; a failure is said through the same sound queue as everything else (it never overlaps reading or another sound).
    LogDone { ok: bool },
    /// A committed segment of the recognizer's take began at `start_ms` of the audio clock (the clock of `Keyword.end_ms`) and says `text`.
    Segment { start_ms: u64, text: String },
    /// A streaming recognizer has transcribed everything said before `to_ms` on the audio clock: its words, if there were any, came before this event (`done: T` of wstt).
    Transcribed { to_ms: u64 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Start or resume reading (nothing when there is nothing to read).
    Play,
    /// Read message `id` from chunk `chunk` (the shell clamps it to the message's last chunk), then the ones after it; sent only after `MessageDeleted` and the replacement's `MessageArrived`.
    ReadFrom { id: u64, chunk: u32 },
    Pause,
    /// Play sound `id` now and report `SoundDone(id)`; never two at once, never over reading.
    Sound { id: u64, sound: Sound },
    /// Cut the sound playing short; its `SoundDone` still follows.
    StopSound,
    /// The command clip starts at this time of the shell's audio clock, taken from buffered audio, and everything spoken after it goes to the parser (no clipped "switch").
    CaptureFrom(u64),
    /// A line for the shell's log (what the core decided and why).
    Log(String),
    /// Cut the recording here and deliver it as a final transcript.
    Flush,
    /// The dictated text so far; the shell puts it after the draft it had when the session opened. Empty: nothing dictated.
    Draft(String),
    /// Send `text` (`.0`) to thread `.1`: the thread shown when the end word was heard, where the reply was dictated (so that a reply does not land elsewhere:
    /// a click on another thread while the core waited for the reply's last transcript moved the reply there). Empty: the thread shown now.
    Send(String, String),
    /// Just before a `Send`: utterances of that reply with no transcript, whose audio goes with it.
    Unheard(Vec<u64>),
    /// Speech of a reply the human sent by hand before it was transcribed, for the thread `to` that reply went to: its words, or the audio of `utts` when it could not be
    /// transcribed. It goes by itself: the box, and any reply open now, may belong to another thread.
    SendLate { to: String, text: String, utts: Vec<u64> },
    SwitchThread(String), SwitchBack,
    /// "Switch next": the top of the list as the shell gave it (`Topics`) that is not the current thread; the name is empty when there is none. The shells go where the core says; the same rule picks what `Warm` prepares.
    SwitchNext(String),
    Navigate(Nav),
    Notify(Prompt),
    /// Threads whose "Now on X" and first chunks the shell should keep ready on the device (at most 2: the next in order, then the previous). Low priority: proactive work.
    Warm(Vec<String>),
    StartTimer(Timer, u64), CancelTimer(Timer),
    UploadLog,
    /// Turn autoplay on or off, keep it, and answer with the cue `autoplay_on` or `autoplay_off`.
    Autoplay(bool),
    /// The preview, decided here and shown by each app in its own way: what the microphone heard, in every state (also with no session open): a control word (`HEARD_KW` prefix) or the transcript so far. The shell shows it; it changes nothing.
    Heard(String),
}

#[derive(Clone, Debug)]
pub struct Cfg {
    /// Control words in their internal tokens (a Chinese word is matched through `zh` and acts as its role's token).
    pub start: String, pub command: String, pub end: String, pub cancel: String,
    pub zh: Vec<(String, String)>,
    pub chinese_ui: bool, pub autoplay: bool, pub switch_confirm: bool, pub long_silence_ms: u64,
}
impl Default for Cfg {
    fn default() -> Self { Cfg { start: "attention".into(), command: "potato".into(), end: "tomato".into(), cancel: "tornado".into(), zh: vec![], chinese_ui: false, autoplay: true, switch_confirm: false, long_silence_ms: 20_000 } }
}

const EMPTY_MS: u64 = 8000;
pub const EMPTY_HOLD_MS: u64 = 3000;
const EMPTY_RETRY_MS: u64 = 2000;
const COMMAND_MS: u64 = 8000;
/// "Switch to", then a pause: how long the name may take before the question "Which agent?".
const SWITCH_NAME_MS: u64 = 4000;
/// Speech that began this shortly before the end word was spotted is the end word itself: nothing else was said, command mode ends at once.
const END_WORD_ONLY_MS: u64 = 700;
/// After the end word in command mode: how long a streaming recognizer may take to deliver the words before it.
const COMMAND_END_MS: u64 = 3000;
const SPEECH_MS_PER_CHAR: u64 = 70;
/// The best agent name must score this to be offered as "did you mean switch to NAME".
const SUGGEST_MIN: f64 = 0.6;
const CHOICE_MS: u64 = 20_000;
const CHOICE_TRIES: u8 = 3;
/// An answer said this recently is waited for when the question's time is up.
const CHOICE_ANSWER_MS: u64 = 10_000;
const VERIFY_MS: u64 = 8000;
/// The longest the reply waits after the end word for the transcript of a clip of its own that has ended (an upload retried twice, `voicecontrol.mjs`), within `PENDING_MAX_MS`.
const TRANSCRIBE_WAIT_MS: u64 = 25_000;
/// After the recognizer said that it is past the end word: a moment for the shell to report the utterance that ends with it.
const CAUGHT_UP_MS: u64 = 300;
/// Speech of a reply whose clip has ended is waited for this long, on a network however slow (else a transcript that comes late no longer counts, and the
/// reply goes to nobody). After `TRANSCRIBE_WAIT_MS` the reply waits aside (`Late`), then goes with the audio of what is still missing.
pub const REPLY_WAIT_MS: u64 = 300_000;
const VERIFY_GRACE_MS: u64 = 1500;   // after the end sound: a transcript without the end word may be followed by the utterance that holds the last words
const PULSE_MS: u64 = 5000;
/// A stream delivers the words said before the spotted end word about this much later.
const STREAM_LAG_MS: u64 = 2000;
const END_QUIET_MS: u64 = 1000;
/// How long the spoken end word lasts: its audio began this long before the spotter's end time.
const END_WORD_MS: u64 = 700;
const GRACE_MS: u64 = 3000;
pub const NOISY_SPEAKING_MS: u64 = 2000;
/// Longest a queued announce or resume waits for the human to stop speaking: a room that never goes quiet must not freeze the queue.
const GATE_MAX_MS: u64 = 3000;
const SAME_KW_MS: u64 = 1500;
/// How long the keyword spotter may take to report a word after it was said: transcribed words that arrived later than this before the hit may follow the word.
pub const SPOT_LAG_MS: u64 = 1000;
/// The transcript of a spotted word comes within this long.
pub const SPOT_WAIT_MS: u64 = 5000;
const SWITCH_WINDOW_MS: u64 = 3000;
/// Reading of the old thread stays quiet this long after a voice switch, waiting for the new thread (then it resumes: the switch went nowhere).
const SWITCH_WAIT_MS: u64 = 1500;
pub const PENDING_MAX_MS: u64 = 30_000;
/// Outside a session a clip is cut after at most 10 s of audio (web `MAX_CLIP_S`): speech with no clip end or transcript after this long is over (its clip was dropped).
pub const STANDBY_SPEECH_MAX_MS: u64 = 12_000;
/// The waiting sound holds off this long after speech began (an onset cuts it at once), then plays again unless a session opened.
pub const WAIT_SPEECH_HOLD_MS: u64 = 3000;
const DUP_MS: u64 = 120_000;
/// Up to this many words can be a recognizer's wrong first guess; more are kept when unrelated words replace them (`piece_set`).
const FIRST_GUESS_WORDS: usize = 3;
const MIN_SPEECH_MS: u64 = 250;
const MAX_NO_SPEECH: f64 = 0.6;
const MIN_LOGPROB: f64 = -1.0;

#[derive(Clone, Debug)]
struct Session { fixed: String, stash: Vec<(u64, String)>, pieces: BTreeMap<u64, (String, bool)>, verifying: bool, verify_at: u64, unconfirmed: bool, shown: String,
    /// Committed segments (start, text) and where the spotter's end word began: speech from there on is not the reply.
    segs: Vec<(u64, String)>, cut: Option<u64>, opened: u64, done_played: bool,
    /// Utterances whose speech began after the end word.
    after: Vec<u64>,
    /// The thread the reply goes to once the end word was heard (`start_end_check`); empty before.
    to: String }
/// The keyword check in two steps: the hit acts immediately, and is undone when the transcriber does not bear it out.
/// A spotter hit that acted while the human was speaking (utterance `utt` had speech and no transcript yet): its transcript confirms the word, or the act is undone.
/// `n`: the session count when the hit acted (a later session makes the check stale); `denied`: the transcript came, with words and without the keyword;
/// `undo`: for the cancel word, the reply it discarded, its mode and the floor before it.
#[derive(Clone, Debug)]
/// `held`: finals of other utterances of the discarded reply that arrived while the cancel word waited for its transcript (replayed if the cancel is undone).
struct KwCheck { kw: Kw, utt: u64, n: u64, denied: bool, undo: Option<(Session, Mode, u64)>, held: Vec<(u64, String)> }
/// A cancel by mistake must be recoverable: the last reply with words a cancel
/// discarded. `s`: its words; `wait`: its utterances whose transcript was not back, with the words of each used before the reply; `back`: the command "restore" opened it again
/// (session count), kept only until those transcripts are in.
#[derive(Clone, Debug)]
struct Lost { s: Session, wait: Vec<(u64, usize)>, back: Option<u64> }
/// A reply ended by the end word whose last clips were not transcribed yet when a start or command word opened the next session (else the reply is sent
/// before its last piece comes back): it goes to `to` when they are in, at the latest `REPLY_WAIT_MS` after `at`, with the audio of what is missing.
#[derive(Clone, Debug)]
struct Late { s: Session, to: String, wait: Vec<u64>, at: u64 }
#[derive(Clone, Debug)]
/// `tries`: answers that fitted nothing so far.
struct Choice { names: Vec<String>, confirm: bool, tries: u8 }
/// One queue owns all audio: a sound, a reading (message chunks: `Play`), or an action that waits its turn.
const NOTHING_HERE: (&str, &str) = ("There is nothing new to play here.", "这里没有新的消息可播放。");
const NO_EARLIER: (&str, &str) = ("There is no earlier message.", "没有更早的消息。");
/// It answers a move in the thread shown then: once cut, it is not said again (after a switch it would be about the wrong thread).
fn only_now(p: &Prompt) -> bool { matches!(p, Prompt::Notice(t) if [NOTHING_HERE, NO_EARLIER].iter().any(|(en, zh)| t == en || t == zh)) }
enum Job { Sound(Sound), Chunk, Then(Act) }
/// The answer to a control word: the start, command, done, cancel and timed-out tones. The human's speech neither cuts nor drops them.
fn is_cue(s: &Sound) -> bool { matches!(s, Sound::Earcon(Earcon::Ready | Earcon::Command | Earcon::Done | Earcon::Cancel | Earcon::Empty)) }

impl Default for Mode { fn default() -> Self { Mode::Standby } }
#[derive(Default)]
pub struct Core {
    cfg: Cfg, topics: Vec<Topic>, all_threads: Vec<Topic>, last_final: Option<(u64, String)>, on: bool, dictating: bool,
    playing: bool, content: bool, resume_pending: bool, user_held: bool, suspended: bool, voice_switch: Option<u64>, switching: bool, want_play: bool,
    /// Standby exactly when `s` is None; changed only through `mode::step`.
    mode: Mode, s: Option<Session>, choice: Option<Choice>,
    /// Command mode, "switch to" was said and its name is still to come (it listens for the name before asking which agent).
    name_due: bool,
    /// Command mode, the end word was spotted (command mode takes the end word as input mode does): when, the newest utterance then (later ones are no command),
    /// and whether a transcript came since. The command said before it runs as soon as its transcript is there; then command mode ends.
    cmd_end: Option<(u64, u64, bool)>,
    /// The command offered by "did you mean ...?", run when the next utterance agrees; and whether "say help" was already said since voice control went on.
    /// `status_text` as the open command session began: opening it holds the reading, which would hide why nothing was read.
    before: String,
    suggest: Option<String>, hinted: bool, mic_lost: bool,
    jobs: VecDeque<Job>, cur_sound: Option<u64>, next_id: u64, urgent: Vec<String>, last_urgent: Option<u64>,
    armed: [bool; 9], armed_at: [u64; 9], armed_ms: [u64; 9],
    /// The message being read was deleted and its replacement may still come (`Timer::Replace`): `(id, sender, chunk reached)`.
    replace: Option<(u64, u64, u32)>,
    /// Where the next `Play` starts when it must read a given message: `(id, chunk)`; it goes out as `Act::ReadFrom`.
    resume_at: Option<(u64, u32)>,
    /// The latest message that arrived in the thread shown: `(id, sender, ms)`; a deletion that comes after its replacement finds it here (not kept in a snapshot).
    last_arrival: Option<(u64, u64, u64)>,
    /// Plays asked of the shell since a chunk last started (the snapshot does not keep it: a swap forgets the watch).
    play_tries: u8,
    /// Utterances with speech began and no transcript yet: `utt -> onset ms`.
    pending: BTreeMap<u64, u64>,
    /// Pending utterances whose clip was cut: the human is no longer speaking them, only the transcript is awaited.
    clipped: std::collections::BTreeSet<u64>,
    max_utt: u64, floor_utt: u64, done_cmd: Vec<u64>, cur_thread: String,
    /// The utterance whose first `.1` words were already used (a reply sent, a command run): a streaming recognizer keeps one utterance running, the words after those are new.
    closed: Option<(u64, usize)>, cur_utt: u64, cur_ntok: usize,
    /// The last command-mode partial that changed (utt, text, when): a streaming recognizer only ends an utterance after a silence, so a command still being transcribed holds the 8 s window.
    cmd_heard: (u64, String, u64),
    /// The utterance and word count closed off at a spotted start word: a recognizer that rewrites those words ("La la." -> "Attention. What ...") is cut after the start word instead.
    pre_kw: Option<(u64, usize)>, pre_words: Vec<String>, cur_words: Vec<String>,
    /// When the running utterance's transcript reached each word count (time, count after the words already used): a spotted start or command word closes off only
    /// the words transcribed at least `SPOT_LAG_MS` before the hit; newer ones may have been said after the word (they must not be cut off).
    ntok_at: Vec<(u64, usize)>,
    /// The utterance the spotted start word was heard in: its words before the start word stay out of the reply.
    start_utt: Option<u64>,
    /// The utterance whose start or command word can no longer open a session from a partial: it served one, or the spotter caught the word.
    word_done_utt: u64,
    /// When the spotter caught a start or command word whose transcript has not come yet.
    spotted_ms: Option<u64>,
    /// A reading that had started is between two chunks: `playing` is false, yet an input that opens now interrupts it.
    midway: bool,
    lost: Option<Lost>,
    /// The utterance that said "restore": the words of the phrase after it ("restore previous input") are not the reply.
    restore_utt: Option<u64>,
    last_speech_ms: u64, empty_closed_at: Option<u64>, last_reply: (String, u64), kw_ms: [Option<u64>; 4],
    out: Vec<Act>, now: u64, n_opened: u64,
    /// A thread was just arrived on and its reading has not started; why it has not (`None`: it may).
    cur_urgent: Option<String>, cur_spoken: bool,
    /// The sound playing is the answer to a control word (start, command, done, cancel): speech does not cut it.
    cur_cue: bool, cur_cmd_cue: bool, early_cmd: Option<(u64, String)>,
    /// The utterance whose move by sentence ran before it had surely ended, and how far it moved (back: negative).
    jumped: Option<(u64, i64)>, gate_since: Option<u64>, want_wait: bool, cur_waiting: bool, wait_id: u64,
    arrived: bool, last_why: Option<&'static str>,
    /// Reading is due and held only until the human's speech or a switch settles: the human waits for the next message (the waiting sound plays).
    held_for_speech: bool,
    /// Consecutive transcripts with no words: a noisy room, whose onsets must not hold reading for ever.
    empty_run: u32,
    /// Transcripts of speech that began after the end word, held until the reply has gone.
    held_late: Vec<(u64, String, bool, Option<(u64, f64, f64)>)>,
    /// So that no input is lost: utterances whose speech began in a reply the human then sent by hand, with the words of each already in the draft that went.
    /// And the thread it went to. Their transcript comes after the send: it opens a new reply (dictated words are never dropped, reply.rs R3), less the words already sent (R1).
    hand_late: Vec<(u64, usize, String)>,
    late: Vec<Late>,
    /// Utterances of replies not sent yet whose transcription failed (`Ev::Unheard`): each has an empty piece in its reply.
    unheard: Vec<u64>,
    /// The shell's recognizer streams (it reports `Segment`s, nvim): its transcripts lag the speech and an utterance is numbered only when its first words arrive.
    stream_seen: bool,
    /// The text being added starts with the start word (`add_text`): the utterance's earlier wording was that start word, never kept as unsure text.
    restarted: bool,
    /// Since the spotter heard the end word, a transcript carrying it arrived.
    end_heard: bool,
    /// An utterance ended without the end word `STREAM_LAG_MS` or more after it was spotted: the recognizer has caught up and misheard it, no transcript with it is to come.
    end_misheard: bool,
    /// An ended utterance of the reply was just given other words (`revised`): the running one may have lost them to it, so its old wording is not kept beside the new.
    words_moved: bool,
    /// What `rejoin_text` replaced in this reply, oldest first: the recognizer's words, and the joined ones in the reply now. The recognizer names its first words also when a longer stretch is heard again.
    rejoined: Vec<(Vec<String>, Vec<String>)>,
    /// Joins (the recognizer's words, the joined text) whose words are not in the final parts yet, oldest first: tried again when a part becomes final or is worded anew, and when the reply goes.
    joins_waiting: Vec<(String, String)>,
    /// Since when the reading's audio is loading (`Waiting(true)`), `None` when it is not.
    loading_since: Option<u64>,
    /// How far the recognizer is (`Ev::Transcribed`; `None`: it does not say, and a snapshot does not keep it: the next one says it again), and the end word of the command mode ending.
    transcribed: Option<u64>, cmd_end_ms: u64,
    /// The connection is offline: no waiting sound (offline is not loading).
    offline: bool,
    /// "Connection lost" was said and "reconnected" has not been yet.
    lost_said: bool,
    /// A connection sentence still to be said once the human is out of a session (`Some(true)`: lost, `Some(false)`: back).
    conn_note: Option<bool>,
    /// The problem sentence playing now, and sentences cut by the human's speech, said again once (no indicator may go missing).
    cur_notice: Option<(Prompt, bool)>, notices_again: Vec<Prompt>, retold: Vec<Prompt>,
    /// When "playback was interrupted" was said last.
    last_interrupt: Option<u64>,
    /// The "Now on X" playing (or still being rendered by the shell) since when; an announce put off for the waiting sound, said when loading ends.
    cur_announce: Option<(String, u64)>, announce_after: Option<String>,
    /// The last "Now on X" whose speech the shell has: it is never slow again, only long.
    announce_made: Option<String>,
    /// The spotter hit waiting for its transcript (`KwCheck`).
    check: Option<KwCheck>,
    /// The reply ledger (`reply.rs`, Verus-checked): every open, end, cancel, restore and close of a session goes through it, and its verdict decides a send.
    ledger: Ledger,
    /// The newest utterance whose words the last sent reply used: a reply with words from a newer one is new speech, never a replay (`reply::Text::new_speech`).
    last_reply_utt: u64,
}

impl Core {
    pub fn new() -> Core { Core { cfg: Cfg::default(), ..Default::default() } }
    pub fn session_open(&self) -> bool { self.s.is_some() }
    /// The thread list in the order `switch next` and the picker use.
    pub fn thread_names(&self) -> Vec<String> { self.topics.iter().map(|t| t.name.clone()).collect() }
    /// Where opening `name` goes when it is an urgent-channel thread of an existing thread (`redirect_of`).
    pub fn redirect(&self, name: &str) -> Option<String> { redirect_of(name, if self.all_threads.is_empty() { &self.topics } else { &self.all_threads }) }
    /// The mode of the open session, fixed when it opened.
    pub fn in_command(&self) -> bool { self.mode == Mode::Command }
    pub fn mode(&self) -> Mode { self.mode }
    pub fn suspended(&self) -> bool { self.suspended }
    /// Whether voice control is on: only `VoiceOn` changes it, never a lost microphone.
    pub fn voice_on(&self) -> bool { self.on }
    /// Whether the core believes a reading plays (the shell's `ChunkStarted` or its own `Play`, not yet ended).
    pub fn playing(&self) -> bool { self.playing }
    pub const PLAY_ACK_MS: u64 = PLAY_ACK_MS;
    /// Words of a reply are still being transcribed, or their audio waits in the shell for the reply to go: a shell that replaces itself now would lose them.
    pub fn reply_unfinished(&self) -> bool { !self.late.is_empty() || !self.hand_late.is_empty() || self.cancel_open() || self.has_unheard() || self.clipped.iter().any(|u| self.reply_speech(*u)) }
    pub fn choice_open(&self) -> bool { self.choice.is_some() }
    /// The large model is for dictation and commands alone: whether words are needed now. False: only the keyword
    /// spotter has to listen, and the shell may stop the recognizer. Everything that still takes words counts, not only an open mode: a question, the last words of a reply or a command,
    /// a cancel word not confirmed yet, and speech soon after an empty session closed (it is the reply, `standby_final`).
    pub fn wants_text(&self, now: u64) -> bool {
        let grace = self.empty_closed_at.is_some_and(|t| now < t + GRACE_MS || self.pending.values().any(|o| (t..t + GRACE_MS).contains(o)));
        let move_grows = self.jumped.is_some_and(|j| self.pending.contains_key(&j.0));   // "next" ran early and closed command mode; the rest of that speech still counts
        self.on && (self.s.is_some() || self.choice.is_some() || self.cmd_end.is_some() || self.reply_unfinished() || move_grows || grace)
    }
    /// How many sessions were opened so far (a send needs one each).
    pub fn sessions_opened(&self) -> u64 { self.n_opened }
    /// The reply ledger, for the simulation's check that it agrees with the session.
    pub fn ledger(&self) -> Ledger { self.ledger }
    /// The verifying flag of the open session (the end word heard on the device, the reply being checked).
    pub fn verifying(&self) -> bool { self.s.as_ref().is_some_and(|s| s.verifying) }
    fn reply(&mut self, e: reply::Ev) -> Verdict { let (l, v) = reply::step(self.ledger, e); self.ledger = l; v }
    pub fn held(&self) -> bool { self.user_held }
    /// A deleted message's replacement is awaited or about to be read: a shell starts no reading of its own meanwhile.
    pub fn replacing(&self) -> bool { self.replace.is_some() || self.resume_at.is_some() }
    /// Two transcripts in a row had no words: only speech that began in the last `NOISY_SPEAKING_MS` counts as the human speaking.
    pub fn noisy_room(&self) -> bool { self.empty_run >= 2 }
    /// The waiting sound never counts, also while it ends (stopped, its `SoundDone` not yet back: else the chunk that started then was paused and replayed empty).
    pub fn sound_busy(&self) -> bool { self.cur_sound.is_some_and(|id| id != self.wait_id) || !self.jobs.is_empty() }
    /// Nothing for the core to do until the next event.
    pub fn idle(&self) -> bool { self.s.is_none() && self.choice.is_none() && !self.sound_busy() }

    /// One event at time `now` (ms) -> the actions the shell carries out, in order.
    pub fn step(&mut self, ev: Ev, now: u64) -> Vec<Act> {
        self.now = now;
        // (a stream has no uploads to wait for)
        let owed: Vec<u64> = self.clipped.iter().filter(|u| !self.stream_seen && self.reply_speech(**u)).copied().collect();
        self.pending.retain(|u, t| now.saturating_sub(*t) < if owed.contains(u) { REPLY_WAIT_MS } else { PENDING_MAX_MS }); self.clipped.retain(|u| self.pending.contains_key(u));
        self.on_event(ev);
        self.settle_cancel();
        self.send_late(false);
        // one owner of audio: a chunk the shell's player started while a sound owns the line is paused at once (sounds and chunks are one queue)
        if self.playing && self.cur_sound.is_some_and(|id| id != self.wait_id) { self.pause_msg(); }
        self.release_urgent();
        self.release_notes();
        self.pump();
        self.settle_command_end();
        self.settle();
        self.start_waiting();
        // speech whose transcript never comes expires after PENDING_MAX_MS; something must look again then
        if (!self.pending.is_empty() || !self.jobs.is_empty() || self.switch_wait() || !self.late.is_empty() || self.cancel_open()) && (self.s.is_none() || !self.late.is_empty()) && !self.armed[Timer::Pulse as usize] { self.arm(Timer::Pulse, URGENT_POLL_MS); }
        std::mem::take(&mut self.out)
    }

    /// The one rule for unsolicited sound: the system speaks only in Standby while the human is not speaking (nor typing or dictating, nor holding everything with "pause"), and never over a reading; otherwise it waits here.
    pub fn may_speak(&self) -> bool { self.mode == Mode::Standby && !self.cancel_open() && self.s.is_none() && self.choice.is_none() && !self.dictating && !self.suspended && self.pending.is_empty() && !self.playing }
    fn release_urgent(&mut self) {
        if self.urgent.is_empty() { return; }
        if self.may_speak() && !self.sound_busy() && self.last_urgent.is_none_or(|t| self.now.saturating_sub(t) >= URGENT_GAP_MS) {
            let topic = self.urgent.remove(0); self.urgent.clear(); self.last_urgent = Some(self.now);
            self.sound(Sound::Urgent(topic, self.on));
            if self.urgent.is_empty() { self.disarm(Timer::Pulse); }
        } else if !self.armed[Timer::Pulse as usize] { self.arm(Timer::Pulse, URGENT_POLL_MS); }
    }

    /// Connection sentences and problem sentences cut by speech wait here for a moment the human is out of a session and silent.
    fn release_notes(&mut self) {
        // Voice control off: a drop or reconnect is silent, and is not told late when voice control comes on.
        if !self.on && self.conn_note.take().is_some() { self.lost_said = false; self.log("connection sentence not said: voice control is off"); }
        if self.dictating || self.s.is_some() || self.choice.is_some() || self.speaking() { return; }
        if let Some(lost) = self.conn_note.take() {
            self.lost_said = lost;
            let (en, zh) = if lost { ("Connection lost.", "连接断开了。") } else { ("Reconnected.", "已重新连接。") };
            self.say(Prompt::Notice(if self.cfg.chinese_ui { zh } else { en }.into()));
        }
        for p in std::mem::take(&mut self.notices_again) { self.retold.push(p.clone()); self.sound(Sound::Say(p)); }
    }
    fn word_is(&self, w: &str, role: &str) -> bool { normalize(w) == role }
    fn zh_fix(&self, t: &str) -> String { canon_zh(t, &self.cfg.zh) }

    fn on_event(&mut self, ev: Ev) {
        match ev {
            Ev::Config(c) => self.cfg = c,
            Ev::Topics(t) => { self.topics = t; self.all_threads.clear(); }
            Ev::Threads(t) => { self.all_threads = t; self.topics = rank_threads(&self.all_threads, &self.cur_thread); }
            // utterance ids restart with every take of the recorder: what was numbered before belongs to the old take
            Ev::VoiceOn(on) => { self.transcribed = None; self.send_late(true); self.lost_new_ids(); self.open_new_ids(); self.unheard.clear(); self.last_final = None; self.last_reply_utt = 0; self.start_utt = None; self.on = on; self.hinted = false; if !on { self.close_all(); } self.max_utt = 0; self.floor_utt = 0; self.word_done_utt = 0; self.spotted_ms = None; self.done_cmd.clear(); self.closed = None; self.ntok_at.clear(); self.pending.clear(); self.clipped.clear(); self.held_late.clear(); self.hand_late.clear(); self.cur_utt = 0; self.cur_ntok = 0; self.check = None; }
            Ev::Dictating(d) => self.dictating = d,
            Ev::Keyword { word, end_ms } => { self.out.push(Act::Heard(format!("[{word:?}]").to_uppercase())); self.last_final = None; if let Some(role) = self.role_of(word) { self.on_keyword(role, end_ms) } }
            Ev::Onset { utt } => { self.last_final = None; self.on_onset(utt) }
            // reading resumes quickly once a reply ends: noise clips must not each hold it until their transcript comes back. Speech ends at the clip's end, so reading is held no longer than the speech.
            Ev::MicLost { reason } => { if !std::mem::replace(&mut self.mic_lost, true) { self.log(&format!("microphone lost: {reason}")); self.say(Prompt::MicLost(reason)); } }
            Ev::MicBack => { if std::mem::replace(&mut self.mic_lost, false) { self.earcon(Earcon::Ready); } }
            Ev::ClipEnd { utt } => { if self.pending.contains_key(&utt) { self.clipped.insert(utt); } }
            Ev::Partial { utt, text } => { if !text.trim().is_empty() { self.out.push(Act::Heard(text.clone())); }
                if self.mode == Mode::Command && self.s.is_some() && !normalize(&text).is_empty() && (self.cmd_heard.0 != utt || self.cmd_heard.1 != *text) { self.cmd_heard = (utt, text.clone(), self.now); } self.on_text(utt, text.clone(), false, None); self.on_missed_word(utt, &text, false); }
            // idempotent: the same final delivered again straight away (a shell retry) changes nothing
            Ev::Final { utt, text, speech_ms, no_speech, logprob } => { if !text.trim().is_empty() { self.out.push(Act::Heard(text.clone())); } if self.last_final.as_ref() != Some(&(utt, text.clone())) { self.last_final = Some((utt, text.clone())); self.on_text(utt, text.clone(), true, Some((speech_ms, no_speech, logprob))); self.on_missed_word(utt, &text, true); } }
            Ev::Failed { utt } => { for l in &mut self.late { l.wait.retain(|u| *u != utt); } if let Some(c) = &mut self.cmd_end { if utt <= c.1 { c.2 = true; } } self.hand_late.retain(|h| h.0 != utt); if self.check.as_ref().is_some_and(|c| c.utt == utt && c.undo.is_none()) { self.check = None; } self.pending.remove(&utt); self.clipped.remove(&utt); self.note_transcript_end(); if self.s.is_some() { self.service_noconn(); } }
            Ev::Unheard { utt } => { self.keep_unheard(utt); self.on_event(Ev::Failed { utt }); }
            Ev::ChunkStarted => {
                let asked = self.playing;
                self.playing = true; self.content = true; self.play_tries = 0; self.disarm(Timer::PlayAck);
                // a reading that starts ends the wait for a replacement: nothing is silent any more
                if self.replace.take().is_some() { self.disarm(Timer::Replace); }
                self.resume_at = None;
                // speech must not overlap the next message: no message audio while a prompt is pending or playing; the shell's chunk is paused and `Play` is queued behind the prompt
                // a shell that polls its player reports a start late, also one that began before a session opened (voice sim `fuzz_polling_shell`, seed 8754):
                // inside a session the reading never plays, nor waits in the line to play there; it goes on when the session ends
                if self.sound_busy() { self.pause_msg(); if !self.user_held && !self.jobs.iter().any(|j| matches!(j, Job::Chunk)) { if self.s.is_some() && !self.reply_tail() { self.resume_pending = true; } else { self.chunk(); } } }
                else if !asked && self.s.is_some() && !self.reply_tail() { self.pause_msg(); if !self.user_held { self.resume_pending = true; } self.log("a reading the shell started is inside a session: paused, it goes on after"); }
            }
            // the shell's poll also reports a reading dropped while nothing played (a switch): that says nothing about the thread's unread messages
            Ev::ChunkEnded { more } => {
                // a `Play` still unanswered is no reading that had started (the web answers `more` when nothing came of it)
                self.midway = more && (self.midway || (self.playing && !self.armed[Timer::PlayAck as usize]));
                self.disarm(Timer::PlayAck); if self.playing || more || !self.arrived { self.content = more; } self.playing = false; }
            Ev::MessageArrived { here, own, id, sender } => { if here { if !own { self.content = true; }   // the human's own message is nothing to read: it arriving must not restart a reading that ended (the last agent message played again after every reply)
                 if id > 0 { self.last_arrival = Some((id, sender, self.now)); } self.on_replacement(id, sender); } }
            Ev::MessageDeleted { id, sender, chunk } => self.on_deleted(id, sender, chunk),
            Ev::ThreadChanged { name, playable } => self.on_thread(name, playable),
            Ev::Tap(t) => self.on_tap(t),
            Ev::TimerFired(t) => { if std::mem::take(&mut self.armed[t as usize]) { self.on_timer(t); } }
            Ev::Segment { start_ms, text } => { self.stream_seen = true; if let Some(s) = &mut self.s { s.segs.push((start_ms, text)); } }
            Ev::Transcribed { to_ms } => {
                self.transcribed = Some(to_ms);
                // everything said before the end word is there, and no transcript held the word (else the reply had gone): it goes now
                if let Some(c) = self.s.as_ref().filter(|s| s.verifying).and_then(|s| s.cut) { if !self.behind(c + END_WORD_MS) { self.end_misheard = true; self.arm(Timer::Verify, CAUGHT_UP_MS); } }
            }
            Ev::LogDone { ok } => { if ok { self.earcon(Earcon::Done); } else { self.say(Prompt::LogFailed); } }
            Ev::Urgent { topic } => { if self.urgent.is_empty() { self.urgent.push(topic); } }
            Ev::SoundDone(id) => { if self.cur_sound == Some(id) { self.cur_sound = crate::sound::done(self.cur_sound, id); self.cur_urgent = None; self.cur_spoken = false; self.cur_cue = false; self.cur_cmd_cue = false; self.cur_waiting = false; self.cur_notice = None; self.cur_announce = None; self.run_early_cmd(); self.pump(); } }
            // an older shell's cue for a lost connection is the connection's state
            Ev::Cue(Earcon::Disconnected) => self.on_conn(ConnState::Offline),
            Ev::Cue(Earcon::Interrupted) if self.offline => self.log("cue Interrupted not played: the connection is lost (said once)"),
            // a player that keeps breaking off is said once per `INTERRUPT_GAP_MS` (the web's own 20 s rule before it moved here); the waiting sound says the rest
            Ev::Cue(Earcon::Interrupted) if self.last_interrupt.is_some_and(|t| self.now.saturating_sub(t) < INTERRUPT_GAP_MS) => self.log("cue Interrupted not played: said less than 20 s ago"),
            Ev::Cue(Earcon::Interrupted) if !(self.dictating || self.s.is_some() || self.speaking()) => { self.last_interrupt = Some(self.now); self.earcon(Earcon::Interrupted); }
            // a generic error sound tells nothing: a problem is said by name (`UploadFailed`, ...), never as a generic error
            Ev::Cue(Earcon::Error) => self.log("cue Error not played: a generic error says nothing (the shell names the problem)"),
            Ev::Cue(Earcon::Reload) if !self.on => self.log("cue Reload not played: voice control is off"),
            // Several empty skips in a row: once is enough, and the reading asked for next must not wait behind repetitions.
            Ev::Cue(Earcon::Nothing | Earcon::NoEarlier) if self.cur_sound.is_some() && self.cur_notice.as_ref().is_some_and(|(p, _)| only_now(p)) || self.jobs.iter().any(|j| matches!(j, Job::Sound(Sound::Say(p)) if only_now(p))) => self.log("cue not played: it is being said"),
            Ev::Cue(e) => { if self.dictating || self.s.is_some() || self.speaking() { self.log(&format!("cue {e:?} not played: the human is in an input session")); } else { self.earcon(e); } }
            Ev::Conn(c) => self.on_conn(c),
            Ev::QueueEnd => { if self.dictating || self.s.is_some() || self.speaking() { self.log("end of messages: no beep, the human is in an input session"); } else { self.sound(Sound::Earcon(Earcon::End)); } }
            // a shell may tell the announce of every switch, also one the core announces itself (a voice switch: web `announceSwitch`): an announce of the same thread already queued or playing is it
            Ev::Joined { first, last, text } => self.rejoin(first, last, &text),
            Ev::JoinedText { old, new } => self.rejoin_text(&old, &new),
            Ev::Revised { utt, old, new } => self.revised(utt, &old, &new),
            Ev::Here(name) => { if self.cur_thread.is_empty() && !name.is_empty() { self.cur_thread = name; if !self.all_threads.is_empty() { self.topics = rank_threads(&self.all_threads, &self.cur_thread); } } }
            Ev::Announce(name) => { if !self.on { self.log(&format!("announce of {name} not said: voice control is off")); } else if self.announcing(&name) { self.log(&format!("announce of {name}: already said")); } else if !(self.dictating || self.s.is_some() || self.speaking()) { self.sound(Sound::Announce(name)); } }
            Ev::AnnounceReady(name) => { let put_off = self.announce_after.as_ref() == Some(&name); self.announce_made = Some(name); if put_off { self.say_put_off(); } }
            Ev::Waiting(on) => {
                self.want_wait = on;
                if !on { self.loading_since = None; self.disarm(Timer::Loading); self.stop_waiting(); self.say_put_off(); }
                else if self.loading_since.is_none() { self.loading_since = Some(self.now); self.arm(Timer::Loading, LOADING_SOUND_AFTER_MS); }
            }
        }
    }

    /// Loading and a lost connection must sound different.
    /// The human's choice: "connection lost" said once, then silence (no waiting sound while offline); "reconnected" when it is back. Retrying says nothing.
    fn on_conn(&mut self, c: ConnState) {
        match c {
            ConnState::Offline => {
                if self.offline { return; }
                self.offline = true; self.stop_waiting();
                if self.conn_note == Some(false) { self.conn_note = None; } else if !self.lost_said { self.conn_note = Some(true); }
                self.log("connection lost");
            }
            ConnState::Live => {
                if !self.offline && self.conn_note.is_none() { return; }
                self.offline = false;
                if self.conn_note == Some(true) { self.conn_note = None; } else if self.lost_said { self.conn_note = Some(false); }
                self.log("connection back");
            }
            ConnState::Retrying => {}
        }
    }

    // ---- effects ----
    fn log(&mut self, m: &str) { self.out.push(Act::Log(m.to_string())); }
    fn arm(&mut self, t: Timer, ms: u64) { self.armed[t as usize] = true; self.armed_at[t as usize] = self.now; self.armed_ms[t as usize] = ms; self.out.push(Act::StartTimer(t, ms)); }
    fn disarm(&mut self, t: Timer) { if std::mem::take(&mut self.armed[t as usize]) { self.out.push(Act::CancelTimer(t)); } }
    /// Every timer of the sessions; the wait for a `Play`'s answer belongs to the reading and stays.
    fn disarm_all(&mut self) { for t in TIMERS { if !matches!(t, Timer::PlayAck | Timer::Replace | Timer::Loading) { self.disarm(t); } } }
    fn pause_msg(&mut self) { if self.playing { self.playing = false; self.disarm(Timer::PlayAck); self.out.push(Act::Pause); } }
    /// Tells the shell to start reading; `ChunkStarted` must follow within `PLAY_ACK_MS`.
    fn ask_play(&mut self, a: Act) { self.playing = true; self.out.push(a); self.arm(Timer::PlayAck, PLAY_ACK_MS); }
    fn play(&mut self) { if self.cur_waiting { self.chunk(); return; } self.resume_pending = false; self.want_play = false; let a = self.play_act(); self.ask_play(a); }
    /// What starts the reading: a replacement is read from the chunk its predecessor had reached (once), anything else resumes.
    fn play_act(&mut self) -> Act { self.resume_at.take().map_or(Act::Play, |(id, chunk)| Act::ReadFrom { id, chunk }) }
    /// Reading never ends in silence when the message being read is deleted. The shell stopped the speech (the text is gone); the core waits `REPLACE_WAIT_MS` for a message of the same sender, which is read from the chunk reached, else reading goes on with what comes after.
    fn on_deleted(&mut self, id: u64, sender: u64, chunk: Option<u32>) {
        let Some(chunk) = chunk else { return };
        self.playing = false; self.disarm(Timer::PlayAck);
        self.replace = Some((id, sender, chunk)); self.resume_at = None;
        self.log(&format!("message {id} being read was deleted at chunk {chunk}: waiting {REPLACE_WAIT_MS} ms for its replacement"));
        self.arm(Timer::Replace, REPLACE_WAIT_MS);
        if let Some((new, from, at)) = self.last_arrival { if from == sender && self.now.saturating_sub(at) <= REPLACE_WAIT_MS { self.on_replacement(new, from); } }   // the replacement came first
    }
    fn on_replacement(&mut self, id: u64, sender: u64) {
        let Some((old, from, chunk)) = self.replace else { return };
        if sender == 0 || sender != from || id <= old { return; }
        self.replace = None; self.disarm(Timer::Replace);
        self.log(&format!("message {id} replaces {old}: reading it from chunk {chunk}"));
        self.resume_at = Some((id, chunk)); self.read_again();
    }
    /// Queues the reading unless the human holds it or is in a session or typing (then it comes back by itself with `resume_pending`).
    fn read_again(&mut self) {
        if self.playing { return; }   // something reads already (the shell's own player started one meanwhile)
        if self.s.is_none() && !self.user_held && !self.suspended && !self.dictating { self.chunk(); } else { self.resume_pending = true; }
    }
    /// Queue a sound; the line plays one at a time, and reading is paused first.
    /// While paused only the pause itself, its end and the answer to "status" are heard.
    fn sound(&mut self, s: Sound) { if self.suspended && !matches!(s, Sound::Earcon(Earcon::Command | Earcon::Tick) | Sound::Say(Prompt::Paused | Prompt::Playing)) && !matches!(&s, Sound::Say(Prompt::Many(ps)) if ps.iter().all(|p| matches!(p, Prompt::Help(_)))) { return; } self.jobs.push_back(Job::Sound(s)); self.stop_waiting(); self.pump(); }
    /// The waiting sound starts when the shell waits for audio and the line is empty and the human is silent (after `settle`, so a reading that starts first is not cut at once).
    /// It also plays while the core holds reading that is due for the human's speech or a switch (else it is silent after a switch or a reply until reading begins).
    /// Silent here: no speech began in the last `WAIT_SPEECH_HOLD_MS` without its clip ending. An onset cuts the sound at once; speech that goes on longer outside a session is not
    /// someone talking to the app (no start word, else a session is open), so the sound comes back (also after a switch or voice input).
    fn start_waiting(&mut self) {
        let loading = self.loading_since.is_some_and(|t| self.now.saturating_sub(t) >= LOADING_SOUND_AFTER_MS);
        if loading && !self.offline && self.jobs.is_empty() {
            if let Some((n, t)) = self.cur_announce.clone().filter(|(n, _)| self.announce_made.as_ref() != Some(n)) {
                let held = self.now.saturating_sub(t);
                if held >= ANNOUNCE_SLOW_MS { self.cur_announce = None; self.announce_after = Some(n); self.cur_spoken = false; self.out.push(Act::StopSound); self.log("announce still not heard while audio loads: the waiting sound until its speech is made"); }
                else if !self.armed[Timer::Loading as usize] { self.arm(Timer::Loading, ANNOUNCE_SLOW_MS - held); }
            }
        }
        if (!loading && !self.held_for_speech) || self.offline { self.stop_waiting(); }
        if (loading || self.held_for_speech) && !self.offline && self.cur_sound.is_none() && self.jobs.is_empty() && (self.s.is_none() || self.reply_tail()) && self.choice.is_none() && !self.dictating && !self.suspended && !self.speech_recent()
            && !self.switch_wait() {   // the name of the agent comes in a moment and would cut it off
            self.next_id += 1; let id = self.next_id; self.cur_sound = crate::sound::start(self.cur_sound, id); self.cur_waiting = true; self.wait_id = id; self.out.push(Act::Sound { id, sound: Sound::Waiting });
        }
    }
    fn stop_waiting(&mut self) { if self.cur_waiting { self.cur_waiting = false; self.out.push(Act::StopSound); self.free_waiting(); } }
    /// No waiting sound while idle: the waiting sound, once stopped, frees the sound slot at once, without waiting for its `SoundDone`.
    /// A shell that performs a step's actions in order can carry out a nested step's `StopSound` before it started the waiting sound of the outer step; no `SoundDone`
    /// then ever came, the slot stayed taken by a sound the core no longer called waiting, and no sound (the waiting one included) could start or be stopped again.
    fn free_waiting(&mut self) { if self.cur_sound == Some(self.wait_id) { self.cur_sound = crate::sound::done(self.cur_sound, self.wait_id); } }
    // problems are spoken in words, not beeped
    fn earcon(&mut self, e: Earcon) {
        let words = match e {
            Earcon::Nothing => Some(NOTHING_HERE),
            Earcon::Updated => Some(("The message was updated.", "消息已更新。")),
            Earcon::Interrupted => Some(("Playback was interrupted.", "播放中断了。")),
            Earcon::Disconnected => Some(("The connection was lost.", "连接断开了。")),
            Earcon::Limited => Some(("The service is rate limited. Please wait.", "服务请求过于频繁，请稍等。")),
            Earcon::Notice => Some(("There is a new notification.", "有新通知。")),
            Earcon::Reload => Some(("The app was reloaded.", "应用已重新加载。")),
            Earcon::UploadFailed => Some(("The upload failed.", "上传失败了。")),
            Earcon::TranscribeFailed => Some(("The transcription failed.", "转写失败了。")),
            Earcon::NoPrevious => Some(("There is no previous conversation.", "没有上一个对话。")),
            Earcon::NoEarlier => Some(NO_EARLIER),
            Earcon::NoOther => Some(("There is no other conversation.", "没有其他对话。")),
            Earcon::AutoplayHeld => Some(("There are new messages, but autoplay is off.", "有新消息，但自动播放已关闭。")),
            Earcon::AutoplayOff => Some(("Autoplay is off.", "自动播放已关闭。")),
            Earcon::AutoplayOn => Some(("Autoplay is on.", "自动播放已开启。")),
            Earcon::Error => { self.log("generic error: not played"); return; }
            _ => None,
        };
        match words {
            Some((en, zh)) => self.say(Prompt::Notice(if self.cfg.chinese_ui { zh } else { en }.into())),
            None => self.sound(Sound::Earcon(e)),
        }
    }
    fn say(&mut self, p: Prompt) { self.sound(Sound::Say(p)); }
    /// Runs `a` once the sounds queued before it are done (a navigation waits for its spoken confirmation).
    /// Queue a reading: message chunks play only when the line before them is done (the same queue as sounds).
    fn chunk(&mut self) { self.jobs.push_back(Job::Chunk); self.stop_waiting(); self.pump(); }
    fn then(&mut self, a: Act) { self.jobs.push_back(Job::Then(a)); self.stop_waiting(); self.pump(); }
    fn pump(&mut self) {
        while self.cur_sound.is_none() {
            match self.jobs.pop_front() {
                // nothing talks over the human: reading or the announce of a switch waits for the human to stop speaking
                Some(j) if self.speaking_now() && matches!(j, Job::Chunk | Job::Sound(Sound::Announce(_))) && self.gate_since.get_or_insert(self.now).saturating_add(GATE_MAX_MS) > self.now => { self.jobs.push_front(j); break; }
                Some(Job::Sound(sound)) => {
                    self.gate_since = None; self.pause_msg(); self.next_id += 1; let id = self.next_id; self.cur_sound = crate::sound::start(self.cur_sound, id);
                    self.cur_urgent = if let Sound::Urgent(t, _) = &sound { Some(t.clone()) } else { None };
                    self.cur_spoken = matches!(sound, Sound::Say(_) | Sound::Announce(_));
                    self.cur_cue = is_cue(&sound);
                    self.cur_cmd_cue = matches!(sound, Sound::Earcon(Earcon::Command));
                    self.cur_announce = if let Sound::Announce(n) = &sound { Some((n.clone(), self.now)) } else { None };
                    self.cur_notice = if let Sound::Say(p @ Prompt::Notice(_)) = &sound { let again = self.retold.iter().position(|r| r == p).map(|i| self.retold.remove(i)).is_some() || only_now(p); Some((p.clone(), again)) } else { None };
                    self.out.push(Act::Sound { id, sound });
                }
                Some(Job::Chunk) => { self.gate_since = None; self.user_held = false; let a = self.play_act(); self.ask_play(a); }
                Some(Job::Then(a)) => {
                    self.gate_since = None; if matches!(a, Act::Navigate(_) | Act::Play) { self.user_held = false; self.ask_play(a); } else { self.out.push(a); } }
                None => { self.gate_since = None; break; }   // nothing waits at the gate: its clock starts afresh with the next job
            }
        }
    }
    /// Guarantee: a switch never plays the command earcon; the one still queued from opening this command session is dropped (the announce is the cue).
    fn drop_command_earcon(&mut self) { self.jobs.retain(|j| !matches!(j, Job::Sound(Sound::Earcon(Earcon::Command)))); }
    /// Drops every queued sound and stops the one playing.
    /// A problem sentence cut by the human is said again once they are done (once: a second cut drops it).
    fn keep_notices(&mut self) { if let Some((p, false)) = self.cur_notice.take() { self.notices_again.push(p); } }
    fn keep_queued_notices(&mut self) {
        for j in &self.jobs { if let Job::Sound(Sound::Say(p @ Prompt::Notice(_))) = j { if !only_now(p) && !self.notices_again.contains(p) && !self.retold.contains(p) { self.notices_again.push(p.clone()); } } }
    }
    fn interrupt(&mut self) {
        if self.jobs.iter().any(|j| matches!(j, Job::Then(Act::Navigate(_)))) { self.jumped = None; }   // the move is dropped with the queue: nothing to correct
        if self.cur_sound.is_some() { self.keep_notices(); } self.keep_queued_notices();
        // an urgent notice cut by the human is not lost: it comes again when they are quiet
        if self.cur_sound.is_some() { if let Some(t) = self.cur_urgent.take() { if self.urgent.is_empty() { self.urgent.push(t); } } } if self.jobs.iter().any(|j| matches!(j, Job::Chunk)) { self.resume_pending = true; self.user_held = false; } self.jobs.clear(); if self.cur_sound.is_some() { self.out.push(Act::StopSound); if std::mem::take(&mut self.cur_waiting) { self.free_waiting(); } self.cur_announce = None; } }   // a stopped announce is no longer being said (`announcing`)
    /// A control word cuts the sounds. An end or cancel word with nothing to end or cancel gives no tone of its own, so the tone still waiting to say how the last session ended stays.
    fn interrupt_for(&mut self, k: Kw) {
        let nothing = matches!(k, Kw::Tomato | Kw::Tornado) && self.s.is_none() && self.choice.is_none();
        let answers: Vec<Job> = if nothing { std::mem::take(&mut self.jobs).into_iter().filter(|j| matches!(j, Job::Sound(s) if is_cue(s))).collect() } else { vec![] };
        self.interrupt();
        self.jobs.extend(answers);
        self.pump();
    }
    fn show(&mut self) {
        let Some(s) = &self.s else { return };
        // a reply bound to its thread (the end word was heard there) is not drafted into another thread shown since: it goes to its own (`Act::Send`)
        if s.verifying && !s.to.is_empty() && s.to != self.cur_thread { return; }
        let text = Self::compose(s);
        if text != s.shown { self.out.push(Act::Draft(text.clone())); if let Some(s) = &mut self.s { s.shown = text; } }
    }
    /// A spotted end word is decisive: when the spotter heard the end word, what began at or after its audio is not the reply, in whatever script it was transcribed
    /// (a segment that starts after it, else a short run of Han characters at the tail of a reply that is otherwise not Chinese).
    fn cut_end_word(s: &Session, raw: String) -> String {
        let Some(cut) = s.cut else { return raw };
        let late = s.segs.iter().filter(|x| x.0 >= cut).map(|x| x.1.as_str()).collect::<Vec<_>>().join(" ");
        let late = late.trim();
        let mut t = raw.trim_end().to_string();
        if !late.is_empty() { if let Some(h) = t.strip_suffix(late) { t = h.trim_end().to_string(); } }
        match drop_foreign_tail(&t) { Some(h) => h.to_string(), None => t }
    }
    fn compose(s: &Session) -> String { join(&s.fixed, s.stash.iter().map(|x| x.1.as_str()).chain(s.pieces.values().map(|p| p.0.as_str()))) }
    fn text(&self) -> String { self.s.as_ref().map(Self::compose).unwrap_or_default() }
    /// Reading resumes by itself when nothing else holds it.
    fn settle(&mut self) {
        let why = if !self.on { Some("voice control is off") } else if !(self.cfg.autoplay || self.resume_pending) { Some("autoplay is off") } else if !self.content { Some("nothing to read") }
            else if self.playing { Some("already reading") } else if self.replace.is_some() { Some("waiting for the replacement of a deleted message") } else if !(self.idle() || self.reply_tail() && self.choice.is_none() && !self.sound_busy()) { Some("a sound or session is open") } else if self.speaking_now() { Some("the human is speaking") }
            else if self.switch_wait() { Some("switching") } else if self.suspended { Some("paused by voice") } else if self.user_held { Some("the human paused") } else if self.dictating { Some("the human is typing") } else { None };
        // a reading that does not start must not go unexplained: after arriving on a thread the core says why it reads or not (once per reason)
        if self.arrived && self.last_why != why { self.last_why = why; self.log(&match why { None => format!("autoplay: reading {}", self.cur_thread), Some(w) => format!("autoplay: not reading {}: {w}", self.cur_thread) }); }
        self.held_for_speech = matches!(why, Some("the human is speaking") | Some("switching"));
        if why.is_none() { self.arrived = false; self.play(); }
    }
    /// What voice control is doing now, in one or two short sentences: the first reason that applies, and the way out of it.
    fn status_text(&self) -> String {
        let zh = self.cfg.chinese_ui;
        let say = |en: String, cn: String| if zh { cn } else { en };
        let name = self.cur_thread.rsplit(" > ").next().unwrap_or("").replace(['_', '-'], " ");
        let here = self.topics.iter().find(|t| t.name == self.cur_thread).map_or(0, |t| t.unread);
        let others = self.topics.iter().filter(|t| t.name != self.cur_thread && t.unread > 0).count();
        let elsewhere = match (others, zh) { (0, _) => String::new(), (1, false) => " 1 other agent has unread messages. Say next agent.".into(), (n, false) => format!(" {n} other agents have unread messages. Say next agent."), (n, true) => format!("另有{n}个智能体有未读消息。说下一个智能体。") };
        if self.offline { return say("No connection.".into(), "没有连接。".into()); }
        if self.switch_wait() { return say("Switching to another agent.".into(), "正在切换智能体。".into()); }
        if self.suspended || self.user_held { return say(format!("Paused, {here} unread. Say play."), format!("已暂停，{here}条未读。说继续。")); }
        if self.dictating { return say("Waiting while you type.".into(), "正在等你打字。".into()); }
        if self.pending.keys().any(|u| *u != self.cur_utt && self.clipped.contains(u)) { return say("Still working on what you said before.".into(), "还在处理你之前说的话。".into()); }
        if self.replace.is_some() { return say("Waiting for a message that is being replaced.".into(), "正在等待一条消息被替换。".into()); }
        if self.loading_since.is_some() { return say(format!("Loading the speech of {name}."), format!("正在加载{name}的语音。")); }
        if self.playing || self.resume_pending && self.midway { return say(format!("Reading {name}."), format!("正在朗读{name}。")); }
        if !self.cfg.autoplay && here > 0 { return say(format!("Autoplay is off, {here} unread. Say autoplay on."), format!("自动播放已关闭，{here}条未读。说打开自动播放。")); }
        if self.content && self.cfg.autoplay { return say(format!("About to read {name}."), format!("即将朗读{name}。")); }
        let off = if self.cfg.autoplay { "" } else if zh { "自动播放已关闭。" } else { " Autoplay is off." };
        say(format!("Idle. Nothing to read in {name}.{off}"), format!("空闲。{name}没有可朗读的内容。{off}")) + &elsewhere
    }
    fn switch_wait(&self) -> bool { self.switching && self.voice_switch.is_some_and(|t| self.now.saturating_sub(t) < SWITCH_WAIT_MS) }
    fn close_all(&mut self) { self.close_session(); self.choice = None; self.disarm_all(); self.interrupt(); }

    // ---- keywords ----
    /// What the word the device spotted does. The command and cancel words can be swapped: the spotter names the word it heard ("potato" is `Kw::Potato`), the settings say which word
    /// is the command word and which cancels; past this point `Kw::Potato` is the command word and `Kw::Tornado` the cancel word, whatever they sound like. A word with neither role does nothing.
    fn role_of(&self, k: Kw) -> Option<Kw> {
        let word = match k { Kw::Potato => "potato", Kw::Tornado => "tornado", _ => return Some(k) };
        if self.word_is(&self.cfg.command, word) { Some(Kw::Potato) } else if self.word_is(&self.cfg.cancel, word) { Some(Kw::Tornado) } else { None }
    }
    fn on_keyword(&mut self, k: Kw, end_ms: u64) {
        let i = k as usize;
        if !self.on || self.dictating { return; }
        if self.kw_ms[i].is_some_and(|t| self.now - t < SAME_KW_MS) {   // the same word again: a spoken prompt still stops, our own earcon for the first hit does not
            if self.cur_urgent.is_some() || self.cur_spoken { self.interrupt_for(k); }
            return;
        }
        // only a hit that acts keeps the transcript from acting on the word (`on_missed_word`): "potato pause", "potato resume" within the 1.5 s lost the resume (e2e relay_hung_local_voice)
        if matches!(k, Kw::Attention | Kw::Potato) { self.spotted_ms = Some(self.now); }
        if self.suspended && k != Kw::Potato { return; }
        self.kw_ms[i] = Some(self.now);
        // no cancel sound right after the end sound: the reply is said;
        // only the cancel word in a transcript discards it now, not a sound the device took for it
        if k == Kw::Tornado && self.s.as_ref().is_some_and(|s| s.verifying) { self.log("the device heard the cancel word after the end word: only a transcript with it cancels the reply"); return; }
        // 🧑 a control word cuts every sound and prompt at once
        if self.cur_sound.is_some() || !self.jobs.is_empty() { self.interrupt_for(k); }
        // a start or command word right after the end word: the reply goes now and the word opens its own session, never swallowed
        if matches!(k, Kw::Attention | Kw::Potato) && self.s.as_ref().is_some_and(|s| s.verifying) { self.send(Why::ControlAfterEnd); }
        // a question ("Which agent?") that the start or command word answers by opening its session
        if matches!(k, Kw::Attention | Kw::Potato) && self.choice.is_some() { self.choice = None; self.disarm(Timer::Choice); }
        // the same in command mode: the command before the end word gives way to the new session
        if matches!(k, Kw::Attention | Kw::Potato) && self.cmd_end.is_some() { self.log("a control word right after the end word: the command before it is not waited for"); self.end_command(); }
        let mode = self.s.as_ref().map(|s| (self.mode, s.verifying));
        // the utterance the word was heard in: the newest one with speech and no transcript yet (none: the speech is over, nothing will confirm it, the hit stands)
        let bind = self.pending.iter().filter(|(u, _)| **u > self.floor_utt).map(|(u, _)| *u).max();
        let acted = match (k, mode) {
            (Kw::Attention, None) if self.choice.is_none() && self.word_is(&self.cfg.start, "attention") => { self.open(Mode::Input); true }
            (Kw::Tomato, None) if self.choice.is_some() => { self.cancel_choice(); false }   // nothing to end: the open question is dropped
            (Kw::Tornado, _) => {
                if let (Some(s), Mode::Input) = (&self.s, self.mode) {
                    let undo = (s.clone(), self.mode, self.floor_utt);
                    self.cancel_session();
                    // nothing being transcribed: the transcript to come next must hold the word
                    self.check = Some(KwCheck { kw: k, utt: bind.unwrap_or(self.max_utt + 1), n: self.n_opened, denied: false, undo: Some(undo), held: vec![] });
                    false
                } else { if self.s.is_some() { self.cancel_session(); } else if self.choice.is_some() { self.cancel_choice(); } false }
            }
            (Kw::Potato, None) if self.choice.is_none() => { self.open(Mode::Command); self.out.push(Act::CaptureFrom(end_ms)); if let Some(s) = &mut self.s { s.unconfirmed = true; } self.enter_command(""); true }
            (Kw::Tomato, Some((Mode::Command, _))) => { self.cmd_end_ms = end_ms; self.start_command_end(); false }
            (Kw::Tomato, Some((Mode::Input, false))) if self.word_is(&self.cfg.end, "tomato") => { if let Some(s) = &mut self.s { s.cut = Some(end_ms.saturating_sub(END_WORD_MS)); } self.start_end_check(); true }
            _ => false,
        };
        if acted && k == Kw::Attention { self.start_utt = bind; }
        // this word of `bind` is done: a transcript that brings the word, the whole command and the end word at once ends the session, and must not open it again
        if acted && matches!(k, Kw::Attention | Kw::Potato) { if let Some(u) = bind { self.word_done_utt = u; } }
        if acted { if let Some(utt) = bind { self.check = Some(KwCheck { kw: k, utt, n: self.n_opened, denied: false, undo: None, held: vec![] }); } }
        // only what follows the start or command word belongs to the session.
        // the stream keeps one utterance running, so the words already transcribed when the start or command word is spotted were said before it (the
        // transcript lags the speech); while the speaker plays they are the recognizer's inventions. They are used up: only later words reach the session.
        // words said right after the start sound must not be cut off: the spotter can be
        // slower than the recognizer, so words said right after the word may be transcribed before the hit. Only words transcribed `SPOT_LAG_MS` before the hit are closed off.
        let before = self.ntok_at.iter().rev().find(|(t, _)| self.now.saturating_sub(*t) >= SPOT_LAG_MS).map_or(0, |x| x.1).min(self.cur_ntok);
        if acted && matches!(k, Kw::Attention | Kw::Potato) && bind == Some(self.cur_utt) && self.cur_ntok > 0 {
            let word = if k == Kw::Attention { "start" } else { "command" };
            if before < self.cur_ntok { self.log(&format!("{} words transcribed less than {SPOT_LAG_MS} ms before the {word} word may follow it: kept", self.cur_ntok - before)); }
            if before > 0 {
                self.log(&format!("{before} words heard before the {word} word are not part of the session"));
                self.close_utt(before);
                self.pre_words = self.cur_words.iter().take(before).cloned().collect();
                self.pre_kw = Some((self.cur_utt, before));
            }
        }
    }
    /// Command mode must open without delay once the word is recognized: the spotter misses some words, and
    /// standby acts on finals only, which a streaming recognizer gives seconds later. A partial whose first word is the start or command word is that word heard: it acts
    /// as a spotter hit, which this very transcript then confirms. Once per utterance: the recognizer delivers it again after its session ended, still beginning with the word.
    fn on_missed_word(&mut self, utt: u64, text: &str, fin: bool) {
        if !self.on || self.dictating { return; }
        let idle = self.s.is_none() && self.choice.is_none();
        if !idle || self.spotted_ms.take().is_some_and(|t| self.now.saturating_sub(t) < SPOT_WAIT_MS) { self.word_done_utt = utt; }
        if fin || !idle || self.word_done_utt == utt || utt <= self.floor_utt { return; }
        let said = normalize(text);
        let word = match said.split(' ').next() { Some(w) if w == self.cfg.command => Kw::Potato, Some(w) if w == self.cfg.start => Kw::Attention, _ => return };
        self.word_done_utt = utt;
        self.log("the transcript begins with the word the spotter missed: it acts now");
        self.kw_ms[word as usize] = None;   // said again, not one word spotted twice: this utterance begins with it and nothing was done for it
        self.on_keyword(word, 0);
        self.spotted_ms = None;
    }
    /// `text` begins with the start word cut at its front ("Tension, resume", "Hattention"). Only for the utterance the spotter heard "attention" in:
    /// elsewhere these are words of their own.
    fn garbled_start(&self, text: &str) -> bool {
        self.word_is(&self.cfg.start, "attention") && normalize(text).split(' ').next().is_some_and(|w| w.ends_with("tension") || w.ends_with("tention"))
    }
    /// The transcript `text` holds control word `kw` (as the transcript side matches it everywhere: sound-alikes, Chinese hearings).
    fn kw_heard(&self, kw: Kw, text: &str) -> bool {
        let c = &self.cfg;
        let t = self.zh_fix(text);
        if kw == Kw::Attention && self.garbled_start(&t) { return true; }
        let alts = [t.clone(), zh_to_en(&t), zh_end_to_en(&t, &c.end)];
        alts.iter().any(|t| {
            let ws: Vec<&str> = t.split_whitespace().collect();
            match kw {
                Kw::Attention => (0..ws.len()).any(|i| after_start(&ws[i..].join(" "), &c.start).is_some()),
                Kw::Potato => ws.iter().any(|w| is_command_word(w, &c.command)) || is_command_alone(t, &c.command),
                Kw::Tomato => strip_end(t, &c.end).is_some() || split_end(t, &c.end, &c.command).is_some() || ws.iter().any(|w| { let n = normalize(w); n == c.end || sounds_like(&c.end, &[&n]) || (c.end == "tomato" && tomato_by_sound(&n)) }),
                Kw::Tornado => has_cancel_word(t, &c.cancel),
            }
        })
    }
    /// A transcript of the utterance a spotter hit was bound to (`KwCheck`): the keyword in it confirms the hit; a final with words and without it undoes what the hit did.
    /// Returns true when the transcript was used up by the undo (it is not heard as anything else).
    fn check_kw(&mut self, utt: u64, text: &str, fin: bool) -> bool {
        // the cancel word in any transcript since the reply opened confirms it
        if self.check.as_ref().is_some_and(|c| c.kw == Kw::Tornado && c.undo.as_ref().is_some_and(|u| utt > u.2)) && self.kw_heard(Kw::Tornado, text) { self.check = None; return false; }
        let Some(c) = self.check.clone().filter(|c| c.utt == utt && !c.denied) else { return false };
        // the end word in another script (a later segment, a short Han tail: `cut_end_word`) is the end word too
        let end_cut = c.kw == Kw::Tomato && self.s.as_ref().is_some_and(|s| Self::cut_end_word(s, text.to_string()).trim() != text.trim());
        if end_cut || self.kw_heard(c.kw, text) { self.check = None; return false; }
        if !fin { return false; }
        // a transcript without words says nothing about the hit (a streaming recognizer often ends an utterance empty): the hit stands (a cancel does not: `settle_cancel`)
        let none = |c: &mut Core| { if c.check.as_ref().is_some_and(|k| k.undo.is_none()) { c.check = None; } false };
        if normalize(text).is_empty() { return none(self); }
        // speech is not to be cut off: a start word transcribed as a lone filler ("嗯。") says nothing about the hit either: it stands
        if normalize(&drop_han(text)).is_empty() && text.chars().filter(|c| c.is_alphanumeric()).count() <= 2 { return none(self); }
        let same = self.n_opened == c.n;
        match c.kw {
            Kw::Attention => {
                self.check = None;
                let alone = self.s.as_ref().is_some_and(|s| s.fixed.trim().is_empty() && s.stash.is_empty() && s.pieces.iter().all(|(u, p)| *u == utt || p.0.trim().is_empty()) && !s.verifying);
                let others = self.pending.keys().any(|u| *u > self.floor_utt && *u != utt);
                if !(same && self.mode == Mode::Input && alone) { return false; }
                // review: a garbled start word ("Tension. Fix the build.") with real dictation after it: the dictation is kept, the reply stays open
                if Self::real_content(text) { self.log(&format!("start word not in the transcript ({text:?}), but it holds dictation: the reply stays open")); return false; }
                // 🧑 never lose dictated words: speech after it may be the reply the start word opened, so the session stays
                if others { self.log(&format!("start word not in the transcript ({text:?}), but more speech follows: the reply stays open")); return false; }
                self.log(&format!("false start word: not in the transcript ({text:?}): the session closes, reading goes on"));
                self.close_session();
                self.out.push(Act::Draft(String::new()));
                self.drop_utt(utt);
                true
            }
            Kw::Potato => {
                self.check = None;
                if !(same && self.mode == Mode::Command) || self.done_cmd.contains(&utt) || after_start(text, &self.cfg.start).is_some() { return false; }
                // a transcript that is all known commands is the command the spotter heard, its word dropped by the transcriber
                let heard = normalize(&zh_to_en(&self.zh_fix(text)));
                if parse_commands(&heard, &self.cfg.command, &self.cfg.cancel).iter().any(|c| !matches!(c, Cmd::Unknown(_))) { return false; }
                // the clip of a spotted command word can be transcribed as unrelated words; taken as a reply, they would get the next command posted to
                // the agent as text. The transcriber misheard the command word: the hit stands, its words are shown, never sent, and the window waits for the command.
                if Self::real_content(text) {
                    self.log(&format!("command word misheard as {text:?}: not a reply, command mode goes on"));
                    self.out.push(Act::Notify(Prompt::Unrecognized(text.to_string())));
                    if let Some(s) = &mut self.s { s.unconfirmed = false; }
                    self.arm(Timer::Command, COMMAND_MS);
                    self.drop_utt(utt);
                    return true;
                }
                self.log(&format!("false command word: not in the transcript ({text:?}): the command session closes, reading goes on"));
                self.close_session();
                self.drop_utt(utt);
                true
            }
            Kw::Tornado => {
                self.undo_cancel(&format!("not in the transcript ({text:?})"));
                false
            }
            // the end sound means the session is over: a transcript without the end word never takes it back; its words join the reply that goes
            // (an earlier version reopened the reply here, against that rule: web scenario endSoundEndsTheSessionForGood passed only while a repeated VoiceOn lost the utterance)
            Kw::Tomato => { self.check = None; false }
        }
    }
    /// The reply a false cancel word discarded is open again, unless another session opened since (then it stays kept for "restore").
    fn undo_cancel(&mut self, why: &str) {
        let Some(c) = self.check.take() else { return };
        let Some((s, mode, floor)) = c.undo else { return };
        if !(self.n_opened == c.n && self.s.is_none() && self.choice.is_none()) { return; }
        self.log(&format!("false cancel word: {why}: the reply comes back"));
        if !self.open_as(mode, reply::Ev::Undo) { return; }
        self.lost = None;   // it is open again: nothing to restore
        self.s = Some(Session { verifying: false, cut: None, done_played: false, after: vec![], to: String::new(), shown: String::new(), ..s });
        self.floor_utt = floor.min(self.floor_utt);
        // a restored reply is sent only by the end word, never by the silence timer (a misheard cancel word may be a real cancel): the ledger's `restored`
        for (u, t) in c.held { self.on_text(u, t, true, None); }
        self.show();
        self.arm_session_timer();
    }
    /// A cancel word heard on the device that no transcript confirmed yet.
    fn cancel_open(&self) -> bool { self.check.as_ref().is_some_and(|c| c.undo.is_some()) }
    /// A cancel must not happen by accident: after every event, a cancel word heard on the device that no transcript holds by the time the
    /// transcripts are in gives the reply back.
    fn settle_cancel(&mut self) {
        let Some(c) = self.check.as_ref().filter(|c| c.undo.is_some()) else { return };
        if self.n_opened != c.n || !self.on { self.check = None; return; }
        let floor = c.undo.as_ref().map_or(0, |u| u.2);
        let waits = self.pending.keys().any(|u| *u > floor && *u <= c.utt);
        // nothing said, nothing to lose: it stays closed
        let bare = c.held.is_empty() && c.undo.as_ref().is_some_and(|(s, _, _)| normalize(&Self::compose(s)).is_empty() && self.unheard_in(s).is_empty());
        if bare && !waits { self.check = None; return; }
        if waits || self.kw_ms[Kw::Tornado as usize].is_some_and(|t| self.now.saturating_sub(t) < SPOT_WAIT_MS) { return; }
        self.undo_cancel("no transcript holds it");
    }
    /// Speech of a reply that is open, waits for its last words, was sent by hand, or was discarded by a cancel word not confirmed yet.
    fn reply_speech(&self, utt: u64) -> bool {
        (self.mode == Mode::Input && utt > self.floor_utt && self.s.as_ref().is_some_and(|s| !s.after.contains(&utt))) || self.owed(utt)
            || self.late.iter().any(|l| l.wait.contains(&utt)) || self.hand_late.iter().any(|h| h.0 == utt)
            || self.check.as_ref().is_some_and(|c| utt <= c.utt && c.undo.as_ref().is_some_and(|u| utt > u.2))
    }
    /// `utt` will have no transcript: its reply keeps an empty piece in its place, and its audio goes with the reply.
    fn keep_unheard(&mut self, utt: u64) {
        if let Some((_, _, to)) = self.hand_late.iter().find(|h| h.0 == utt) {
            let to = to.clone();
            self.log("speech of the reply sent by hand could not be transcribed: its audio goes by itself");
            self.out.push(Act::SendLate { to, text: String::new(), utts: vec![utt] });
            return;
        }
        if self.dictating || !self.reply_speech(utt) { return; }
        let pieces = if let Some(l) = self.late.iter_mut().find(|l| l.wait.contains(&utt)) { &mut l.s.pieces }
            else if let Some((s, _, _)) = self.check.as_mut().filter(|c| utt <= c.utt).and_then(|c| c.undo.as_mut()) { &mut s.pieces }
            else if let Some(s) = &mut self.s { &mut s.pieces } else { return };
        // a preview of it had words: they stay, and the audio goes too
        pieces.entry(utt).or_default().1 = true;
        self.unheard.push(utt);
        self.log(&format!("speech {utt} could not be transcribed: its audio goes with the reply"));
    }
    /// The words of `utt` after the first `used`, for the thread `to` that the reply they belong to was sent to by hand.
    fn send_late_words(&mut self, utt: u64, text: &str, used: usize, to: String) {
        self.drop_utt(utt);
        let rest = self.zh_fix(&text.split_whitespace().skip(used).collect::<Vec<_>>().join(" "));
        if has_cancel_word(&rest, &self.cfg.cancel) { self.log("the rest of the reply sent by hand has the cancel word: not sent"); return; }
        let body = split_end(&rest, &self.cfg.end, &self.cfg.command).map_or(rest, |(b, _)| b);
        let words: Vec<&str> = body.split_whitespace().filter(|w| !is_command_word(w, &self.cfg.command)).collect();
        let text = clean(&words.join(" "), &self.cfg);
        if normalize(&text).is_empty() { self.log("the rest of the reply sent by hand had no new words"); return; }
        self.log(&format!("words said before the draft was sent by hand go to {to}, where it was sent"));
        self.out.push(Act::SendLate { to, text, utts: vec![] });
    }
    /// The utterances of `s` that go as audio.
    fn unheard_in(&self, s: &Session) -> Vec<u64> { self.unheard.iter().filter(|u| s.pieces.contains_key(u)).copied().collect() }
    fn has_unheard(&self) -> bool { self.s.as_ref().is_some_and(|s| !self.unheard_in(s).is_empty()) }
    fn send_out(&mut self, text: String, to: String, unheard: Vec<u64>) {
        self.unheard.retain(|u| !unheard.contains(u));
        if !unheard.is_empty() { self.out.push(Act::Unheard(unheard)); }
        self.out.push(Act::Send(text, to));
    }
    /// More than 3 words outside Han script: dictation, not a stray noise (background Chinese stays noise).
    fn real_content(text: &str) -> bool { normalize(&drop_han(text)).split_whitespace().count() > 3 }
    /// The transcript of `utt` is used up: its speech is over and later wording of it is dropped.
    fn drop_utt(&mut self, utt: u64) { self.pending.remove(&utt); self.clipped.remove(&utt); self.floor_utt = self.floor_utt.max(utt); }

    /// Recording stops at once on a detected end word; should the server disagree, the message is handed back.
    fn start_end_check(&mut self) {
        // 🧑 the end word on an empty reply: Cancel only, never Done
        self.disarm(Timer::End); self.disarm(Timer::Empty);
        let now = self.now;
        let to = self.cur_thread.clone();
        if let Some(s) = &mut self.s { s.verifying = true; s.verify_at = now; s.to = to; }
        self.reply(reply::Ev::EndHeard);
        self.end_heard = false; self.end_misheard = false;
        self.out.push(Act::Flush);
        // 🧑 the end word on an empty reply plays Cancel only, never Done: when nothing was heard (the recorder may still hold speech: the flush brings it) the Done waits for the reply, and the send decides
        let likely = !normalize(&self.text()).is_empty() || self.has_pending() || self.s.as_ref().is_some_and(|s| self.last_speech_ms >= s.opened);
        if likely { self.earcon(Earcon::Done); if let Some(s) = &mut self.s { s.done_played = true; } }
        self.arm(Timer::Verify, if self.has_pending() { VERIFY_MS } else { VERIFY_GRACE_MS });   // nothing being transcribed: only a moment for a follow-on utterance
    }
    /// The end word in command mode. A command still being said or transcribed is not lost with it: the shell cuts the recording now (no wait for a silence), and the command runs when its
    /// transcript is there. With nothing said before the word, command mode ends at once.
    fn start_command_end(&mut self) {
        if self.cmd_end.is_some() { return; }
        let said = self.pending.iter().any(|(u, t)| *u > self.floor_utt && self.now.saturating_sub(*t) >= END_WORD_ONLY_MS) || self.stream_seen;
        if !said { self.end_command(); return; }
        self.cmd_end = Some((self.now, self.max_utt, false));
        self.out.push(Act::Flush);
        if !self.suspended { self.earcon(Earcon::Done); }
        self.arm(Timer::Command, COMMAND_END_MS);
    }
    /// The recognizer says how far it is (`Transcribed`), and that is before `end_ms`: words said before it may still come.
    fn behind(&self, end_ms: u64) -> bool { self.transcribed.is_some_and(|t| t < end_ms) }
    fn command_end_pending(&self) -> bool { self.cmd_end.is_some_and(|(_, newest, _)| self.pending.keys().any(|u| *u > self.floor_utt && *u <= newest)) }
    /// After every event: the transcripts of the command before the end word are in, so command mode is over.
    fn settle_command_end(&mut self) {
        let Some((at, _, heard)) = self.cmd_end else { return };
        if !self.in_command() { self.cmd_end = None; return; }
        let slow = self.behind(self.cmd_end_ms) && self.now.saturating_sub(at) < TRANSCRIBE_WAIT_MS;
        if heard && !slow && !self.command_end_pending() && self.early_cmd.is_none() { self.end_command(); }
    }
    /// 🧑 the end sound means the session is over: it never reopens. Transcripts that arrive meanwhile (the same utterance, or the next one holding its last words) join the reply;
    /// when the last one is in (or the grace is up) the reply goes. What arrives after the send is dropped by the floor.
    fn end_check_done(&mut self) {
        let Some(s) = &self.s else { return };
        if !s.verifying { return; }
        // speech that goes on for ever (a noisy room) cannot hold the reply back: after VERIFY_MS it goes
        // clips still uploading (a network retry) when VERIFY_MS runs out must not be left out of the reply.
        // Speech whose clip has ended is being transcribed, not going on for ever: the reply waits for its transcript or its failure (then the shell sends its audio), up to TRANSCRIBE_WAIT_MS.
        let waited = self.now.saturating_sub(s.verify_at);
        // On a slow machine the words come many seconds late, and the reply must not go without them (or as nothing at all). A recognizer that says how far it is needs no guess from the text
        if s.cut.is_some_and(|c| self.behind(c + END_WORD_MS)) && waited < TRANSCRIBE_WAIT_MS { self.arm(Timer::Verify, VERIFY_GRACE_MS); return; }
        let transcribing = self.pending.keys().any(|u| *u > self.floor_utt && !s.after.contains(u) && self.clipped.contains(u));
        if self.has_pending() && (waited < VERIFY_MS || (transcribing && waited < TRANSCRIBE_WAIT_MS)) { self.arm(Timer::Verify, VERIFY_GRACE_MS); return; }
        // a streaming recognizer delivers the words said before the end word about 2 s after it was spotted; the reply waits for the
        // transcript that carries the end word (at most VERIFY_MS), else "Is that window blue, Tomato?" was sent without "Is that window blue"
        // (to avoid a long lag when no transcript carries the word, the reply goes once an utterance ended without it)
        if self.stream_seen && !self.end_heard && !self.end_misheard && self.now.saturating_sub(s.verify_at) < VERIFY_MS { self.arm(Timer::Verify, VERIFY_GRACE_MS); return; }
        self.send(Why::EndHeard);
    }

    // ---- session ----
    fn open(&mut self, kind: Mode) { self.open_as(kind, reply::Ev::Open); }
    /// `ev`: `Open`, or `Undo` for the reply a false cancel word discarded (the caller puts its session back).
    fn open_as(&mut self, kind: Mode, ev: reply::Ev) -> bool {
        if self.reply(ev) != Verdict::Opened { self.log("reply ledger: the session could not open"); return false; }
        self.n_opened += 1;
        if ev == reply::Ev::Open { self.rejoined.clear(); self.joins_waiting.clear(); }
        self.mode = mode::step(self.mode, Move::Close);
        self.mode = mode::step(self.mode, if kind == Mode::Command { Move::OpenCommand } else { Move::OpenInput });
        let quiet = kind == Mode::Command;
        if quiet { self.before = self.status_text(); }
        self.interrupt(); self.disarm_all();
        // reading that was going on, or held by a switch, comes back when the session ends
        // with autoplay off, leaving input mode must not start playback: something to read in the thread is no
        // interrupted reading; with autoplay off only one that had started, or a spoken "resume" not yet carried out, comes back
        self.resume_pending = self.resume_pending || self.playing || ((self.midway || self.want_play || (self.cfg.autoplay && self.content)) && !self.user_held);
        self.pause_msg();
        self.empty_closed_at = None;
        self.s = Some(Session { fixed: String::new(), stash: vec![], pieces: BTreeMap::new(), verifying: false, verify_at: 0, unconfirmed: false, shown: String::new(), segs: vec![], cut: None, opened: self.now, done_played: false, after: vec![], to: String::new() });
        if !quiet { self.earcon(Earcon::Ready); }
        self.arm(Timer::Empty, EMPTY_MS);
        self.arm(Timer::Pulse, PULSE_MS);
        true
    }
    fn close_session(&mut self) { self.reply(reply::Ev::Close); self.s = None; self.suggest = None; self.name_due = false; self.cmd_end = None; self.mode = mode::step(self.mode, Move::Close); self.disarm_all(); }
    fn cancel_session(&mut self) {
        self.log("cancel: reply discarded");
        self.keep_lost();
        self.reply(reply::Ev::Cancel);
        self.close_session();
        self.held_late.clear();
        self.floor_utt = self.max_utt;
        self.out.push(Act::Draft(String::new()));
        self.earcon(Earcon::Cancel);
    }
    /// The reply about to be discarded is kept for "restore"; one with nothing in it (and nothing still being transcribed) leaves an earlier one in place.
    fn keep_lost(&mut self) {
        let (Some(s), Mode::Input) = (&self.s, self.mode) else { return };
        // speech after the end word is no part of it
        let wait: Vec<(u64, usize)> = self.pending.keys().filter(|u| (**u > self.floor_utt || self.owed(**u)) && !s.after.contains(u)).map(|u| (*u, self.closed.filter(|c| c.0 == *u).map_or(0, |c| c.1))).collect();
        if normalize(&Self::compose(s)).is_empty() && self.unheard_in(s).is_empty() && (wait.is_empty() || self.lost.as_ref().is_some_and(|l| l.back.is_none() && !normalize(&Self::compose(&l.s)).is_empty())) { return; }
        self.lost = Some(Lost { s: s.clone(), wait, back: None });
    }
    /// Utterance ids start again: the kept reply no longer waits for transcripts by id; its words stay.
    fn lost_new_ids(&mut self) {
        self.restore_utt = None;
        let Some(mut l) = self.lost.take_if(|l| l.back.is_none()) else { self.lost = None; return };
        l.s.fixed = Self::compose(&l.s); l.s.stash.clear(); l.s.pieces.clear(); l.wait.clear();
        self.lost = Some(l);
    }
    /// The same for the reply open now: its words so far come before every utterance of the new numbers
    /// (after a live update "fix the build" + "right now" was posted as "right now fix the build", or the first part was lost).
    fn open_new_ids(&mut self) {
        if let Some(s) = &mut self.s { s.fixed = Self::compose(s); s.stash.clear(); s.pieces.clear(); s.after.clear(); }
    }
    /// An utterance of a restored reply (older than the floor) whose transcript is still to come.
    fn owed(&self, utt: u64) -> bool { self.lost.as_ref().is_some_and(|l| l.back == Some(self.n_opened) && l.wait.iter().any(|w| w.0 == utt)) }
    /// The final transcript of an utterance of the kept (or already restored) reply: its words before the cancel word join it.
    fn lost_final(&mut self, utt: u64, text: &str) {
        let Some(l) = &mut self.lost else { return };
        let Some(i) = l.wait.iter().position(|w| w.0 == utt) else { return };
        let (_, skip) = l.wait.remove(i);
        let back = l.back;
        let heard = zh_end_to_en(&self.zh_fix(text), &self.cfg.end);
        let heard = heard.split_whitespace().skip(skip).collect::<Vec<_>>().join(" ");
        let t = clean(&before_cancel(&self.new_words(&heard), &self.cfg.cancel), &self.cfg);
        match back {
            None => if let Some(l) = &mut self.lost { if !t.is_empty() { l.s.pieces.insert(utt, (t, true)); } }
            Some(n) if n == self.n_opened && self.s.is_some() => { if !t.is_empty() { self.piece_set(utt, t, true); } }
            Some(_) => {}
        }
        if self.lost.as_ref().is_some_and(|l| l.back.is_some() && l.wait.is_empty()) { self.lost = None; }
    }
    /// The command "restore": the last cancelled reply is open again, as a new reply (its words were never sent, so they go at most once: the ledger's rule); the human goes on speaking, sends or cancels it.
    fn restore(&mut self) {
        self.close_session();
        let kept = self.lost.take_if(|l| l.back.is_none()).filter(|l| !normalize(&Self::compose(&l.s)).is_empty() || !l.wait.is_empty() || !self.unheard_in(&l.s).is_empty());
        let Some(l) = kept else {
            self.log("restore: no cancelled reply");
            self.say(Prompt::Help(if self.cfg.chinese_ui { "没有可以恢复的内容" } else { "Nothing to restore." }.into()));
            return;
        };
        self.log("restore: the cancelled reply is open again");
        if !self.open_as(Mode::Input, reply::Ev::Open) { self.lost = Some(l); return; }
        let waits = |u: &u64| l.wait.iter().any(|w| w.0 == *u) || self.unheard.contains(u);
        let fixed = join(&l.s.fixed, l.s.stash.iter().map(|x| x.1.as_str()).chain(l.s.pieces.iter().filter(|p| !waits(p.0)).map(|p| p.1.0.as_str())));
        if let Some(s) = &mut self.s { s.fixed = fixed; s.pieces = l.s.pieces.iter().filter(|p| waits(p.0)).map(|(u, p)| (*u, (p.0.clone(), false))).collect(); }
        self.restore_utt = Some(self.cur_utt);
        if !l.wait.is_empty() { self.lost = Some(Lost { back: Some(self.n_opened), ..l }); }
        self.show(); self.arm_session_timer();
    }
    fn arm_session_timer(&mut self) {
        let Some(s) = &self.s else { return };
        if s.verifying || self.mode == Mode::Command { return; }
        self.disarm(Timer::End); self.disarm(Timer::Empty);
        let text = self.text();
        let empty = normalize(&text).is_empty() && !self.has_unheard();
        if self.has_pending() { self.arm(if empty { Timer::Empty } else { Timer::End }, EMPTY_RETRY_MS); return; }   // speech in progress: its transcript re-arms, the retry is the backstop
        if !empty {
            let ms = if strip_end(&text, &self.cfg.end).is_some() { END_QUIET_MS } else { self.cfg.long_silence_ms };
            if ms > 0 { self.arm(Timer::End, ms); }
        } else { self.arm(Timer::Empty, EMPTY_MS); }
    }
    /// The human is speaking: speech began and its transcript is not back. In a noisy room (two transcripts in a row without words) only speech that began moments ago counts.
    /// The utterances with speech and no transcript yet (for the sim's guarantee check).
    pub fn pending_utts(&self) -> Vec<u64> { self.pending.keys().copied().collect() }
    /// The loading sound must not be held back after a switch or voice input: outside a session, speech whose clip never came
    /// (the web recorder drops a 180-250 ms burst after its onset; a cough, a clank) is over after `STANDBY_SPEECH_MAX_MS`, not after `PENDING_MAX_MS`: it held the waiting sound and reading for 30 s.
    pub fn speaking(&self) -> bool {
        let standby = self.s.is_none() && self.choice.is_none();
        let live = self.pending.iter().filter(|(u, t)| !self.clipped.contains(u) && !(standby && self.now.saturating_sub(**t) >= STANDBY_SPEECH_MAX_MS));
        if self.empty_run >= 2 { return live.into_iter().any(|(_, t)| self.now.saturating_sub(*t) < NOISY_SPEAKING_MS); }
        live.into_iter().next().is_some()
    }
    /// The reply is said, its last clip cut, and only its transcript is awaited: nothing more of the microphone belongs to it, so reading goes on at once
    /// (waiting the 2-4 s of the transcription would be a large lag). Not with a streaming recognizer:
    /// it still hears the last words from the open microphone, and the reading would get into them.
    pub fn reply_tail(&self) -> bool { self.mode == Mode::Input && !self.stream_seen && self.s.as_ref().is_some_and(|s| s.verifying && s.done_played) }
    /// The human is speaking: in `reply_tail`, only speech that began after the end word.
    fn speaking_now(&self) -> bool {
        if !self.reply_tail() { return self.speaking(); }
        self.s.as_ref().is_some_and(|s| s.after.iter().any(|u| !self.clipped.contains(u) && self.pending.get(u).is_some_and(|t| self.now.saturating_sub(*t) < STANDBY_SPEECH_MAX_MS)))
    }
    /// Speech began moments ago and its clip has not ended: the waiting sound holds off.
    fn speech_recent(&self) -> bool { self.pending.iter().any(|(u, t)| !self.clipped.contains(u) && self.now.saturating_sub(*t) < WAIT_SPEECH_HOLD_MS) }
    fn has_pending(&self) -> bool { self.pending.keys().any(|u| (*u > self.floor_utt || self.owed(*u)) && !self.s.as_ref().is_some_and(|s| s.after.contains(u))) }
    fn note_transcript_end(&mut self) { if self.s.is_some() && !self.has_pending() { self.arm_session_timer(); } }

    fn on_onset(&mut self, utt: u64) {
        self.max_utt = self.max_utt.max(utt);
        self.last_speech_ms = self.now;
        if self.dictating || (self.suspended && self.s.is_none()) { return; }
        self.pending.insert(utt, self.now); self.clipped.remove(&utt);
        // 🧑 the human's speech wins at once: whatever the app is saying stops
        // (not an urgent notice: a noisy room would cut it for ever; a control word still does)
        // (nor the start, command, done, cancel or timed-out sound: the answer to the control word just said, cut by the speech that holds it, or the start sound goes missing)
        if self.cur_sound.is_some() && self.cur_urgent.is_none() && !self.cur_cue { self.out.push(Act::StopSound); if std::mem::take(&mut self.cur_waiting) { self.free_waiting(); } self.keep_notices(); }
        self.keep_queued_notices();
        // the sounds go, what they were announcing (a navigation, reading) still happens; so does the answer to a control word, which waits here while the sound that word stopped ends
        // (start and end sounds must not be lost)
        self.jobs.retain(|j| match j { Job::Then(_) => true, Job::Sound(s) => is_cue(s), Job::Chunk => false });
        // speech that began after the end word; not from a recognizer that is still before that word (its utterances begin when their text comes): that is the rest of the reply
        let rest = self.s.as_ref().and_then(|s| s.cut).is_some_and(|c| self.behind(c + END_WORD_MS));
        if let Some(s) = &mut self.s { if s.verifying && !rest { s.after.push(utt); } }
        if self.s.is_some() { self.arm_session_timer(); }
    }

    fn on_timer(&mut self, t: Timer) {
        match t {
            Timer::Empty => {
                if self.s.is_none() || self.mode == Mode::Command || !normalize(&self.text()).is_empty() || self.has_unheard() { return; }
                // input is never cut off and half thrown out: still talking (or a transcript not back) never closes the session
                if self.has_pending() || self.now.saturating_sub(self.last_speech_ms) < EMPTY_HOLD_MS { self.arm(Timer::Empty, EMPTY_RETRY_MS); return; }
                self.close_session();
                self.log("empty session timed out");
                self.empty_closed_at = Some(self.now);
                self.earcon(Earcon::Empty);
            }
            Timer::End => { if self.s.is_none() { return; } if self.has_pending() { self.arm(Timer::End, 1500); }
                else { self.send(Why::Timer); } }
            // command mode has to be usable: the window never closes on someone still speaking (the clip of a slow command arrives after the 8 s)
            Timer::Command if self.cmd_end.is_some() => {
                let waited = self.cmd_end.map_or(0, |c| self.now.saturating_sub(c.0));
                if self.command_end_pending() && waited < TRANSCRIBE_WAIT_MS { self.arm(Timer::Command, EMPTY_RETRY_MS); } else { self.end_command(); }
            }
            Timer::Command if self.name_due && !self.has_pending() && self.now.saturating_sub(self.cmd_heard.2) >= EMPTY_RETRY_MS => { self.close_session(); self.drop_command_earcon(); self.switch_to(""); }
            Timer::Command => { if self.s.is_some() && (self.pending.keys().any(|u| !self.late.iter().any(|l| l.wait.contains(u))) || (self.now.saturating_sub(self.cmd_heard.2) < EMPTY_HOLD_MS && self.s.as_ref().is_some_and(|s| self.now.saturating_sub(s.opened) < 30_000))) { self.arm(Timer::Command, EMPTY_RETRY_MS); } else { self.end_command(); } }
            // the answer is being said or transcribed
            Timer::Choice if self.pending.values().any(|t| self.now.saturating_sub(*t) < CHOICE_ANSWER_MS) => self.arm(Timer::Choice, EMPTY_RETRY_MS),
            Timer::Choice => self.cancel_choice(),
            Timer::Verify => self.end_check_done(),
            // guarantee: reading never stays stuck: a `Play` nothing answered is not reading; with something to read and nobody holding it, it is asked again (up to `PLAY_TRIES`; a `Resume` always asks)
            // `start_waiting` after this event starts the sound; a shell's timer that fired a little early waits for the rest (else the sound never came)
            Timer::Loading => {
                let held = self.loading_since.map_or(LOADING_SOUND_AFTER_MS, |t| self.now.saturating_sub(t));
                if held < LOADING_SOUND_AFTER_MS { self.arm(Timer::Loading, LOADING_SOUND_AFTER_MS - held); }
            }
            Timer::Replace => {
                if self.replace.take().is_none() { return; }
                self.log("no replacement came: reading on with what comes after");
                self.read_again();
            }
            Timer::PlayAck => {
                if !self.playing { return; }
                self.playing = false;
                self.log("play: no chunk started within 3 s of the Play");
                if self.play_tries < PLAY_TRIES { self.play_tries += 1; self.resume_pending = true; self.settle(); }
            }
            Timer::Pulse => {
                self.release_urgent();
                let Some(s) = &self.s else { return };
                // the mode indicators sound even while the human talks, to show which mode is on: only our own sounds and the reading hold the beat back
                let quiet = !self.sound_busy() && !self.playing;
                let e = if self.mode == Mode::Command { Earcon::PulseCommand } else { Earcon::PulseInput };
                if quiet && !self.suspended && !s.verifying { self.earcon(e); }
                self.arm(Timer::Pulse, PULSE_MS);
            }
        }
    }

    // ---- transcripts ----
    fn service_noconn(&mut self) {
        if !self.suspended && self.in_command() { self.earcon(Earcon::Empty); self.out.push(Act::Notify(Prompt::NoConn)); self.say(Prompt::NoConn); }
        self.arm_session_timer();
    }
    fn on_text(&mut self, utt: u64, text: String, fin: bool, q: Option<(u64, f64, f64)>) {
        self.max_utt = self.max_utt.max(utt);
        if let Some(l) = self.late.iter_mut().find(|l| l.wait.contains(&utt)) {
            if !fin { return; }
            l.wait.retain(|u| *u != utt); l.s.pieces.insert(utt, (text, true));
            self.pending.remove(&utt); self.clipped.remove(&utt); self.note_transcript_end();
            return;
        }
        if !self.dictating && self.check_kw(utt, &text, fin) { self.note_transcript_end(); return; }
        if fin { self.lost_final(utt, &text); }
        // a final of the reply a cancel word discarded, while that word waits for its transcript: kept, in case the cancel is undone
        if fin && !self.dictating && self.s.is_none() && utt <= self.floor_utt {
            if let Some(c) = self.check.as_mut().filter(|c| c.kw == Kw::Tornado && c.utt != utt && c.undo.as_ref().is_some_and(|u| utt > u.2)) {
                c.held.push((utt, text)); self.pending.remove(&utt); self.clipped.remove(&utt); return;
            }
        }
        // speech that began after the end word is not the reply: held until the reply has gone, then heard as a new utterance
        // (a later utterance that carries the end word itself is the reply's tail: as in "neovim, tomato.")
        // the stream numbers an utterance when its first words arrive, so words said just before the spotted end word can come as an utterance
        // that began "after" it; one whose text (partial or final) carries the end word is the reply's tail: it joins, and the send waits for its final
        if self.s.as_ref().is_some_and(|s| s.verifying) && strip_end(&text, &self.cfg.end).is_some() { self.end_heard = true; }
        if self.s.as_ref().is_some_and(|s| s.verifying && s.after.contains(&utt)) {
            if strip_end(&text, &self.cfg.end).is_some() { if let Some(s) = &mut self.s { s.after.retain(|u| *u != utt); } }
            // the cancel word said after the end word, while the reply waits for its last words
            else if fin && has_cancel_word(&self.zh_fix(&text), &self.cfg.cancel) { self.pending.remove(&utt); self.clipped.remove(&utt); self.cancel_session(); return; }
            else { self.held_late.push((utt, text, fin, q)); return; }
        }
        let onset = if fin { self.clipped.remove(&utt); self.pending.remove(&utt) } else { None };
        // speech that began after the end word is no command; a stream numbers an utterance late, so there the one that carries the end word still is
        if let Some((at, newest, _)) = self.cmd_end {
            if utt > newest && !(self.stream_seen && strip_end(&text, &self.cfg.end).is_some()) { if fin { self.log(&format!("said after the end word, not a command: {text:?}")); } return; }
            if fin { self.cmd_end = Some((at, newest, true)); }
        }
        let skip = self.closed.filter(|c| c.0 == utt).map_or(0, |c| c.1);
        // the thread shown changed since the send by hand (or the box is in use, or a later reply has ended): the words go to the thread of that send, never into a reply here
        if let Some(i) = self.hand_late.iter().position(|h| h.0 == utt && (self.dictating || utt <= self.floor_utt || (!h.2.is_empty() && h.2 != self.cur_thread))) {
            if fin { let (_, used, to) = self.hand_late.remove(i); self.send_late_words(utt, &text, used, to); self.note_transcript_end(); }
            return;
        }
        if (utt <= self.floor_utt && skip == 0) || self.dictating { if fin { self.note_transcript_end(); } return; }   // the reply this belongs to was already sent or discarded
        if let Some(i) = self.hand_late.iter().position(|h| h.0 == utt) {
            if !fin { return; }   // its partials: the final decides
            let (_, used, _) = self.hand_late.remove(i);
            let rest: Vec<&str> = text.split_whitespace().skip(used).collect();
            if rest.is_empty() || normalize(&rest.join(" ")).is_empty() { self.log("the rest of the reply sent by hand had no new words"); return; }
            if self.s.is_none() && self.open_as(Mode::Input, reply::Ev::Open) {
                self.log("words said before the draft was sent by hand: a new reply");
                (self.cur_utt, self.cur_ntok) = (utt, rest.len());
                let r = rest.join(" ");
                self.add_text(utt, &r, true);
                return;
            }
            if self.s.is_some() && self.mode == Mode::Input { let r = rest.join(" "); self.add_text(utt, &r, true); return; }
        }
        // paused: only "{command} resume" acts. The spotter opens command mode for it; without one (start word heard in the text only) the words themselves do
        if self.suspended && self.s.is_none() && !(fin && self.says_resume(&text)) { return; }
        if self.s.is_none() && self.jumped.is_some_and(|j| j.0 == utt) {
            let whole = self.zh_fix(&text);
            self.grow_jump(utt, &zh_to_en(&whole), fin);
            // the move is all that was said, unless a reply follows it
            if !normalize(&whole).split(' ').any(|w| sounds_like(&self.cfg.start, &[w])) { if fin { self.note_transcript_end(); } return; }
        }
        let mut heard = self.zh_fix(&text);
        if has_han(&heard) {
            // a closed session's leftover words (skip > 0) were handled, Han dropped, when first delivered: a repeated final must not turn their Chinese tail (二天神) into a start word (fuzz seed 1125)
            let in_reply = self.mode == Mode::Input || (skip > 0 && self.s.is_some());
            // an utterance that opens the reply itself and ends with a Chinese end word ends the reply, as when it is delivered a second time inside the session (fuzz seed 396)
            // and its Chinese words are the reply ("{start} 好的，谢谢 {end}" was never posted with the on-device words off)
            let opens = !in_reply && self.s.is_none() && after_start(&heard, &self.cfg.start).is_some();
            if opens { heard = zh_end_to_en(&heard, &self.cfg.end); }
            // (a start word heard as Chinese, "二天神", opens nothing with an English interface)
            if opens && skip == 0 && !self.cfg.chinese_ui && after_start(&drop_han(&text), &self.cfg.start).is_some() {
                // up to the end word; what follows it is noise as before
                let ws: Vec<&str> = heard.split_whitespace().collect();
                let n = ws.iter().position(|w| normalize(w) == self.cfg.end).map_or(ws.len(), |i| i + 1);
                let (reply, tail) = (ws[..n].join(" "), drop_han(&ws[n..].join(" ")));
                heard = format!("{} {tail}", if has_han(&reply) { reply } else { drop_han(&reply) }).trim_end().to_string();
            } else if !self.cfg.chinese_ui && !in_reply { heard = drop_han(&heard); } else if han_filler(&heard) { heard.clear(); }
        }
        let cmd_ctx = self.in_command() || self.choice.is_some() || normalize(&heard).split(' ').next().is_some_and(|w| is_command_word(w, &self.cfg.command));
        if cmd_ctx && has_han(&heard) { heard = zh_to_en(&heard); }
        if skip > 0 {   // what follows the words already used is a new utterance
            // speech must not be cut off when the words closed off at the spotted start word are rewritten into the
            // start word itself and more: what follows the start word is the reply, whatever the count
            let rewritten = self.pre_kw.is_some_and(|p| p.0 == utt && p.1 == skip) && self.mode == Mode::Input;
            if let Some(rest) = rewritten.then(|| after_start(&heard, &self.cfg.start)).flatten() {
                self.closed = Some((utt, heard.split_whitespace().count() - rest.split_whitespace().count()));
                heard = rest;
                // the front of a reply must survive: the start word is cut here already; a sound-alike later in the
                // dictation is the reply, not another start word for the cut below
                self.start_utt = None;
            } else if let Some(n) = self.rewritten_command(utt, skip, &heard) {
                self.closed = Some((utt, n)); self.pre_kw = None;
                heard = heard.split_whitespace().skip(n).collect::<Vec<_>>().join(" ");
            } else {
            let ws: Vec<&str> = heard.split_whitespace().collect();
            if ws.len() <= skip { if fin { self.note_transcript_end(); } return; }
            heard = ws[skip..].join(" ");
            if !fin && self.stream_seen { self.clipped.remove(&utt); }   // more speech in it
            }
        }
        if utt != self.cur_utt { self.ntok_at.clear(); }
        (self.cur_utt, self.cur_ntok) = (utt, heard.split_whitespace().count());
        self.cur_words = heard.split_whitespace().map(normalize).collect();
        if self.ntok_at.last().is_none_or(|x| x.1 != self.cur_ntok) { self.ntok_at.push((self.now, self.cur_ntok)); }
        // only the newest count older than `SPOT_LAG_MS` is ever looked at
        while self.ntok_at.len() > 1 && self.now.saturating_sub(self.ntok_at[1].0) >= SPOT_LAG_MS { self.ntok_at.remove(0); }
        // no junk in the input: the transcript lags, so words the recognizer invented just before the spotted start word
        // arrive after it, in the same utterance as the start word ("The kettle is warm. Attention! Plant two"): what comes before the start word is not the reply
        if self.start_utt == Some(utt) && self.mode == Mode::Input && self.s.is_some() {
            let ws: Vec<&str> = heard.split_whitespace().collect();
            // kept from the start word on: `add_text` drops the word itself, and a wording that starts with it replaces the earlier wording (no stash)
            if let Some(i) = (1..ws.len()).find(|&i| after_start(&ws[i..].join(" "), &self.cfg.start).is_some()) {
                if fin { self.log(&format!("{i} words before the start word are not part of the reply")); }
                heard = ws[i..].join(" ");
            } else if after_start(&heard, &self.cfg.start).is_none() && self.garbled_start(&heard) {
                if fin { self.log(&format!("{:?} is the spotted start word, misheard: not part of the reply", ws[0])); }
                heard = ws[1..].join(" ");
            }
        }
        // A transcript that starts with the command word or the start word is not noise whatever its confidence ("Potato." alone scores low): the keyword spotter may have missed it, and this is the fallback.
        let control_first = normalize(&heard).split(' ').next().is_some_and(|w| is_command_word(w, &self.cfg.command)) || after_start(&heard, &self.cfg.start).is_some();
        let weak = q.is_some_and(|(sp, ns, lp)| sp < MIN_SPEECH_MS || ns > MAX_NO_SPEECH || lp < MIN_LOGPROB);
        // (a short name is a whole answer: `answer_choice` decides)
        if weak && self.s.is_none() && self.choice.is_none() && !control_first && !normalize(&heard).is_empty() { return; }
        if fin { if normalize(&heard).is_empty() { self.empty_run += 1; } else { self.empty_run = 0; } }
        if normalize(&heard).is_empty() {
            if let (Some(s), Mode::Input) = (&mut self.s, self.mode) { s.pieces.insert(utt, (String::new(), fin)); }
            if fin { self.after_final_while_verifying(); self.note_transcript_end(); }
            self.show();
            return;
        }
        if self.choice.is_some() && fin && self.answer_choice(&heard, weak) { return; }
        if self.s.is_none() { if fin { self.standby_final(&heard, onset); } return; }
        let (mode, unconfirmed) = (self.mode, self.s.as_ref().is_some_and(|s| s.unconfirmed));
        if fin { if let Some(s) = &mut self.s { s.unconfirmed = false; } }
        if mode == Mode::Command {
            // the clip the command word was spotted in goes on with the command (what follows the word is kept exactly): what was said before the word is no command
            if unconfirmed && skip == 0 {
                let ws: Vec<&str> = heard.split_whitespace().collect();
                if let Some(i) = ws.iter().position(|w| is_command_word(&normalize(w), &self.cfg.command)).filter(|i| *i > 0) { heard = ws[i..].join(" "); }
            }
            // so that commands do not start seconds late, a partial that already is one complete command, which no longer command extends ("next" waits for "next message"), runs now; its final is then skipped (`done_cmd`)
            if !fin { if after_start(&heard, &self.cfg.start).is_none() && self.complete_command(&heard) { self.clipped.insert(utt); if self.cur_cmd_cue { self.early_cmd = Some((utt, heard)); } else { self.command_early(utt, &heard); } } return; }   // the command is said: its speech no longer holds sounds (the waiting sound after a switch)
            let first_is_cmd = normalize(&heard).split(' ').next().is_some_and(|w| is_command_word(w, &self.cfg.command));
            // The spotter mistook the start word for the command word, or a reply follows the start word: never a mode switch inside a session; this one ends and a new input session opens.
            // the start word in command mode with no command is a reply, never thrown away
            let only_unknown = parse_commands(&heard, &self.cfg.command, &self.cfg.cancel).iter().all(|c| matches!(c, Cmd::Unknown(_)));
            let started = after_start(&heard, &self.cfg.start).is_some_and(|r| !r.trim().is_empty());
            // the spotter can fire the command word and the start word almost together on one "Attention."; command mode would take
            // a long dictation after it as commands. The clip of an unconfirmed command word that is only the start word opens a reply instead.
            let start_only = after_start(&heard, &self.cfg.start).is_some_and(|r| r.trim().is_empty());
            if start_only && unconfirmed && !self.suspended && self.cmd_end.is_none() {
                self.log("the command word was the start word: reply opened");
                self.close_session();
                self.open(Mode::Input);
                return;
            }
            if started && !self.suspended && self.cmd_end.is_none() && ((unconfirmed && !first_is_cmd) || only_unknown) {
                self.close_session();
                self.standby_final(&heard, None);
                return;
            }
            self.command_final(utt, &heard);
            return;
        }
        self.add_text(utt, &heard, fin);
    }

    /// Command mode: the words closed off when the command word was spotted (inventions of the recognizer over our own reading) were rewritten into the command itself: how many words of the new
    /// wording come before the command. The command must survive when another hearing of the same length replaces the words, which would leave nothing of it.
    fn rewritten_command(&self, utt: u64, skip: usize, heard: &str) -> Option<usize> {
        if self.mode != Mode::Command || self.pre_kw.as_ref().is_none_or(|p| p.0 != utt || p.1 != skip) { return None; }
        let ws: Vec<String> = heard.split_whitespace().map(normalize).collect();
        if let Some(i) = ws.iter().take(skip).rposition(|w| is_command_word(w, &self.cfg.command)) { return Some(i + 1); }
        let gone = !ws.iter().take(skip).any(|w| self.pre_words.contains(w));
        let command = !matches!(parse_commands(heard, &self.cfg.command, &self.cfg.cancel).first(), None | Some(Cmd::Unknown(_)));
        (gone && command).then_some(0)
    }

    /// Text in input mode (a growing piece's partial or final transcript).
    fn add_text(&mut self, utt: u64, heard: &str, fin: bool) {
        if self.s.is_none() { return; }
        let cancel = self.cfg.cancel.clone();
        if has_cancel_word(heard, &cancel) {
            // the words said before the cancel word are kept with the rest of the reply (`Lost`)
            let t = clean(&before_cancel(&self.new_words(heard), &cancel), &self.cfg);
            if let Some(s) = &mut self.s { s.pieces.insert(utt, (t, fin)); }
            self.cancel_session(); self.close_utt(self.cur_ntok); return;
        }
        let mut body = self.new_words(heard);
        if self.restore_utt == Some(utt) { body = after_restore(&body); }
        // wording of this utterance that now starts with the start word shows its earlier wording was a hearing of that start word
        self.restarted = after_start(heard, &self.cfg.start).is_some();
        let (head, rest) = match split_end(&body, &self.cfg.end, &self.cfg.command) { Some((b, r)) => (b, Some(r)), None => (body, None) };
        let mut ws: Vec<&str> = head.split_whitespace().collect();
        // 🧑 standing rule: input mode and command mode never switch into each other: the command word in dictation is dropped, never a command, never text
        ws.retain(|w| !is_command_word(w, &self.cfg.command));
        self.disarm(Timer::Empty);
        let verifying = self.s.as_ref().is_some_and(|s| s.verifying);
        if let Some(rest) = rest {
            self.piece_set(utt, clean(&ws.join(" "), &self.cfg), fin);
            // the spotter's hit of this same end word may come just after: it is that word again, not a new control word, so it must not cut the end tone queued by the send
            if self.word_is(&self.cfg.end, "tomato") { self.kw_ms[Kw::Tomato as usize] = Some(self.now); }
            self.send(Why::EndWord);
            self.close_utt(self.cur_ntok - rest.split_whitespace().count());
            // a stream still has the utterance open for the silence after it (else reading comes back seconds after the send): the speech is over until more words come
            if !fin && rest.trim().is_empty() && self.pending.contains_key(&utt) { self.clipped.insert(utt); }
            if fin && !rest.trim().is_empty() { self.cur_ntok = rest.split_whitespace().count(); self.standby_final(&rest, None); }
            return;
        }
        self.piece_set(utt, clean(&ws.join(" "), &self.cfg), fin);
        if verifying { if fin { self.after_final_while_verifying(); } return; }
        self.arm_session_timer();
    }
    /// A final transcript arrived while the end sound is being checked: wait a moment for what follows it, then send.
    fn after_final_while_verifying(&mut self) { if let Some(at) = self.s.as_ref().filter(|s| s.verifying).map(|s| s.verify_at) { self.end_misheard |= self.now.saturating_sub(at) >= STREAM_LAG_MS; self.arm(Timer::Verify, VERIFY_GRACE_MS); } }
    /// 🧑 a reply holds only words spoken after the start word that opened its session: what the stream's window carries from before it, or what an earlier send already used, never goes out again.
    fn new_words(&self, heard: &str) -> String {
        if let Some(r) = after_start(heard, &self.cfg.start) { return self.without_sent_tail(&r); }
        let ws: Vec<&str> = heard.split_whitespace().collect();
        let last: Vec<&str> = self.last_reply.0.split(' ').filter(|w| !w.is_empty()).collect();
        for i in 1..ws.len() {
            if let Some(r) = after_start(&ws[i..].join(" "), &self.cfg.start) {
                let pre: Vec<String> = normalize(&ws[..i].join(" ")).split(' ').filter(|w| !w.is_empty()).map(String::from).collect();
                // the words before the start word are the tail of what was already sent
                if !pre.is_empty() && pre.len() <= last.len() && last[last.len() - pre.len()..].iter().zip(&pre).all(|(a, b)| a == b) { return self.without_sent_tail(&r); }
                break;
            }
        }
        self.without_sent_tail(heard)
    }
    /// Words at the start of `t` that are the end of the last sent reply (3 or more of them, within a minute of that send) are the stream's window, not new speech.
    fn without_sent_tail(&self, t: &str) -> String {
        // 🧑 never lose dictated words (words that repeat the last reply are words too): an utterance that began
        // after the one the last reply came from is new speech; the stream repeats old words only before a start word (`from_start`) or in an utterance it had already begun
        if self.cur_utt > self.last_reply_utt || self.now.saturating_sub(self.last_reply.1) > 60_000 { return t.to_string(); }
        let last: Vec<&str> = self.last_reply.0.split(' ').filter(|w| !w.is_empty()).collect();
        let ws: Vec<&str> = t.split_whitespace().collect();
        let norm: Vec<String> = ws.iter().map(|w| normalize(w)).collect();
        for k in (3..=ws.len().min(last.len())).rev() {
            let tail = &last[last.len() - k..];
            if norm[..k].iter().zip(tail).all(|(a, b)| a == b) { return ws[k..].join(" "); }
        }
        t.to_string()
    }
    /// The words of this utterance up to `consumed` (from the current start) are used up: later wording of the same utterance counts as a new one.
    fn close_utt(&mut self, consumed: usize) { self.ntok_at.clear(); let skip = self.closed.filter(|c| c.0 == self.cur_utt).map_or(0, |c| c.1); self.closed = Some((self.cur_utt, skip + consumed)); }
    /// In doubt the words are kept: a piece replaced by unrelated wording keeps the old wording; it goes again if the later wording starts with it (a dip coming back).
    fn piece_set(&mut self, utt: u64, t: String, fin: bool) {
        if let Some(s) = &mut self.s {
            if s.pieces.get(&utt).is_some_and(|p| p.1) && !fin { return; }
            let new = normalize(&t);
            s.stash.retain(|x| x.0 != utt || !new.starts_with(&normalize(&x.1)));
            if let Some((old, _)) = s.pieces.get(&utt).filter(|p| !p.0.is_empty() && !t.is_empty()) {
                let (o, n): (Vec<String>, Vec<String>) = (normalize(old).split(' ').map(String::from).collect(), new.split(' ').map(String::from).collect());
                let shared = n.iter().filter(|w| o.contains(w)).count();
                // a few words that become other words were a first guess from too little audio ("Witch cloak." for "Which clock ..."): replies dictated in Neovim often
                // began with such a scrap
                let guess = o.len() <= FIRST_GUESS_WORDS || std::mem::take(&mut self.words_moved);
                if !guess && !self.restarted && !new.starts_with(&normalize(old)) && shared * 3 < n.len() && !s.stash.iter().any(|x| x.1 == *old) { s.stash.push((utt, old.clone())); }
            }
            s.pieces.insert(utt, (t, fin));
        }
        if fin { self.retry_joins(false); }
        self.show();
    }

    /// 🧑 full stops in the middle of dictated sentences: parts cut at pauses, heard again as one. Taken only when it loses nothing: every part is final and still in the reply, and
    /// three quarters of the words agree both ways (a hallucination, a cut or a control word heard in it leaves the parts as they are).
    fn rejoin(&mut self, first: u64, last: u64, text: &str) {
        let said = after_start(text, &self.cfg.start).unwrap_or_else(|| text.to_string());   // the first part holds the start word
        let t = clean(&said, &self.cfg);
        let Some(s) = self.s.as_mut().filter(|_| self.mode == Mode::Input) else { return };
        let whole = normalize(&t) == normalize(&said) && first < last && (first..=last).all(|u| s.pieces.get(&u).is_some_and(|p| p.1)) && !s.stash.iter().any(|x| (first..=last).contains(&x.0));
        let (o, n) = (words(&join("", s.pieces.range(first..=last).map(|p| p.1.0.as_str()))), words(&t));
        if !whole || !agree(&o, &n) { self.log(&format!("parts {first}-{last} heard again as one: not taken ({} words, {} new)", o.len(), n.len())); return; }
        for u in first..=last { s.pieces.insert(u, (if u == first { t.clone() } else { String::new() }, true)); }
        self.log(&format!("parts {first}-{last} heard again as one: taken"));
        self.show();
    }

    /// `rejoin` where the words must first be found in the reply (`find_said`): only in pieces that are final, and only when the words agree as there.
    fn rejoin_text(&mut self, old: &str, new: &str) {
        match self.try_join(old, new, false) {
            Ok(()) => self.show(),
            Err((n, why, wait)) => {
                self.log(&format!("{n} words heard again as one: {}: {why}", if wait { "waits" } else { "not taken" }));
                if wait { self.joins_waiting.push((old.to_string(), new.to_string())); }
            }
        }
    }
    /// The joins that waited, in the order they came. `going`: the reply is being sent, its open parts hold all they will, and what fits nowhere now never will.
    fn retry_joins(&mut self, going: bool) {
        for (old, new) in std::mem::take(&mut self.joins_waiting) {
            if let Err((n, why, _)) = self.try_join(&old, &new, going) {
                if going { self.log(&format!("{n} words heard again as one: not taken: {why}")); } else { self.joins_waiting.push((old, new)); }
            }
        }
    }
    /// `Err`: how many words, why not, and whether it can still fit later. `going` (the reply is being sent): also in parts that are not final, and where a few words differ.
    fn try_join(&mut self, old: &str, new: &str, going: bool) -> Result<(), (usize, &'static str, bool)> {
        let strip = |t: &str| after_start(t, &self.cfg.start).unwrap_or_else(|| t.to_string());   // the first segment holds the start word
        let (old, said) = (strip(old), strip(new));
        let t = clean(&said, &self.cfg);
        let (o, n) = (words(&old), words(&t));
        let Some(s) = self.s.as_mut().filter(|_| self.mode == Mode::Input) else { return Err((o.len(), "no reply is open", false)) };
        let whole = normalize(&t) == normalize(&said) && normalize(&clean(&old, &self.cfg)) == normalize(&old);
        // each written word with its piece; a piece still open is a word that is never found
        let written: Vec<(u64, String, bool)> = s.pieces.iter().flat_map(|(u, p)| if p.1 || going { written_words(&p.0).into_iter().map(|(w, space)| (*u, w, space)).collect() } else { vec![(*u, String::new(), true)] }).collect();
        // the words to compare, each with its written one: "didn't" is two; "" (an open piece) is never found
        let (of, spoken): (Vec<usize>, Vec<String>) = written.iter().enumerate()
            .flat_map(|(i, w)| if w.1.is_empty() { vec![(i, String::new())] } else { normalize(&w.1).split_whitespace().map(|x| (i, x.to_string())).collect() }).unzip();
        // only the very words until the reply goes: it lags behind the recognizer's wording, and a looser match then ended a word early or late, so that word stood twice
        let open = !going && s.pieces.values().any(|p| !p.1);
        // as the recognizer said them; else with what an earlier join made of them, the last join first
        let find = || find_said(&spoken, &o, !going).or_else(|| self.rejoined.iter().rev().find_map(|(was, is)| {
            let i = o.windows(was.len()).position(|w| w == was)?;
            find_said(&spoken, &[&o[..i], is, &o[i + was.len()..]].concat(), !going)
        }));
        let found = if !whole { Err("a control word is in it") } else if !agree(&o, &n) { Err("too many other words") } else if o.len() < 2 { Err("a single word") }
            else { find().ok_or(if open { "its words are not in the reply, a part of which is not final" } else { "its words are not in the reply, or in several places" }) };
        let (from, to) = match found { Ok((a, b)) => (of[a], of[b - 1] + 1), Err(why) => return Err((o.len(), why, !going && why.starts_with("its words"))) };
        let (first, last) = (written[from].0, written[to - 1].0);
        for u in s.pieces.range(first..=last).map(|p| *p.0).collect::<Vec<_>>() {
            let part = |keep: &dyn Fn(usize) -> bool| written.iter().enumerate().filter(|(i, w)| w.0 == u && keep(*i)).map(|(_, w)| if w.2 { format!(" {}", w.1) } else { w.1.clone() }).collect::<String>();
            let (before, after) = (part(&|i| i < from), part(&|i| i >= to));
            let gap = |i: usize| if written.get(i).is_some_and(|w| w.0 == u && !w.2) { "" } else { " " };
            let text = if u == first { format!("{before}{}{t}{}{}", gap(from), gap(to), after.trim_start()) } else { after }.trim().to_string();
            if let Some(p) = s.pieces.get_mut(&u) { p.0 = text; }
        }
        self.log(&format!("{} words heard again as one: taken", o.len()));
        // a shorter one within it would bring back the full stop at its end
        let start = &self.cfg.start;
        self.joins_waiting.retain(|w| { let w = words(&after_start(&w.0, start).unwrap_or_else(|| w.0.clone())); w.len() >= o.len() || !o.windows(w.len()).any(|x| x == w) });
        self.rejoined.push((o, n));
        Ok(())
    }

    /// A final part of the open reply takes the recognizer's later wording (an open part only loses all its words, to the part before). Words only: no control word acts from here, no timer moves, and a reply that went is not touched.
    fn revised(&mut self, utt: u64, old: &str, new: &str) {
        let words = |t: &str| normalize(t).split(' ').filter(|w| !w.is_empty()).map(String::from).collect::<Vec<_>>();
        let strip = |t: &str| after_start(t, &self.cfg.start);
        let Some(s) = self.s.as_ref().filter(|_| self.mode == Mode::Input) else { return };
        let Some((piece, fin)) = s.pieces.get(&utt).cloned().filter(|p| p.1 || new.is_empty()) else { return };
        let (o, p) = (words(&strip(old).unwrap_or_else(|| old.to_string())), words(&piece));
        // the part holds the utterance's words, or its last ones: what came before was used otherwise (the start word, a reply that went)
        let used = o.len().checked_sub(p.len()).filter(|&k| (!p.is_empty() || o.is_empty()) && o[k..] == p[..]);
        let rest = used.and_then(|k| match strip(new) {
            Some(r) if k > 0 => Some(r),   // the words before were a hearing of the start word
            r => {
                let (r, mut n) = (r.unwrap_or_else(|| new.to_string()), 0);
                let ws: Vec<&str> = r.split_whitespace().collect();
                let skip = if k == 0 { 0 } else { ws.iter().position(|w| { n += words(w).len(); n >= k })? + 1 };
                (words(&ws[..skip].join(" ")) == o[..k]).then(|| ws[skip..].join(" "))
            }
        });
        let taken = rest.map(|r| (clean(&r, &self.cfg), r)).filter(|(t, r)| {
            // also words that do not resemble the old ones: the first hearing of a sentence is often wrong ("Witch cloak." for "Which clock")
            normalize(t) == normalize(r) && !has_cancel_word(t, &self.cfg.cancel)
        });
        let Some((t, _)) = taken else { self.log(&format!("utterance {utt} worded differently later: not taken")); return };
        self.words_moved |= normalize(&t) != normalize(&piece);
        if let Some(s) = self.s.as_mut() { s.pieces.insert(utt, (t, fin)); }
        self.retry_joins(false);
        self.show();
    }

    fn standby_final(&mut self, heard: &str, onset: Option<u64>) {
        let first_cmd = normalize(heard).split(' ').next().is_some_and(|w| is_command_word(w, &self.cfg.command)) || is_command_alone(heard, &self.cfg.command);
        // 🧑 speech right after an empty session timed out must not be dropped: it counts as the reply
        let grace = self.empty_closed_at.is_some_and(|t| onset.unwrap_or(self.now) < t + GRACE_MS);
        let rest = after_start(heard, &self.cfg.start);
        if grace && !first_cmd { self.open(Mode::Input); self.empty_closed_at = None; let r = rest.unwrap_or_else(|| heard.to_string()); self.add_text(self.max_utt, &r, true); return; }
        if first_cmd && rest.is_none() {
            self.open(Mode::Command);
            let r = heard.split_whitespace().skip(1).collect::<Vec<_>>().join(" ");
            self.enter_command(&r);
            self.close_utt(self.cur_ntok);
            return;
        }
        let Some(r) = rest else { self.out.push(Act::Notify(Prompt::Ignored(heard.chars().take(60).collect()))); return };
        self.open(Mode::Input);
        if !r.trim().is_empty() { self.add_text(self.max_utt, &r, true); }
    }

    // ---- command mode ----
    /// Makes the session just opened a command session (the mode of a session is fixed when it opens).
    fn enter_command(&mut self, rest: &str) {
        if self.s.is_none() { return; }
        self.disarm(Timer::End); self.disarm(Timer::Empty);
        self.earcon(Earcon::Command);
        self.arm(Timer::Command, COMMAND_MS);
        if !rest.trim().is_empty() { self.run_line(rest, rest); }
    }
    /// A command session ends; it never turns into input mode.
    fn end_command(&mut self) {
        if !self.in_command() { return; }
        let told = self.cmd_end.is_some();   // the end word was answered when it was spotted
        self.close_session();
        if !self.suspended && !told { self.earcon(Earcon::Done); }
    }

    /// `heard` (a command-mode partial) is exactly one known command that no longer phrase starts with and that takes no name.
    fn complete_command(&self, heard: &str) -> bool {
        let body = normalize(&after_start(heard, &self.cfg.start).unwrap_or_else(|| heard.to_string()));
        let ws: Vec<&str> = body.split(' ').filter(|w| !w.is_empty() && !is_command_word(w, &self.cfg.command)).collect();
        if ws.is_empty() { return false; }
        let body = ws.join(" ");
        // the end word is said: everything before it is there
        if strip_end(&body, &self.cfg.end).is_some() { return true; }
        let body = self.with_switch(&body);
        let cmds = parse_commands(&body, &self.cfg.command, &self.cfg.cancel);
        // switching agents must be quick: the whole name of one thread, which no other thread's name goes on from, needs no silence after it
        if let [Cmd::SwitchTo(name)] = &cmds[..] { return self.whole_name(name); }
        if cmds.len() != 1 || matches!(cmds[0], Cmd::Unknown(_) | Cmd::Find(_)) { return false; }   // what to find can go on
        // a move by sentence runs at once although it can go on ("back" -> "back three" -> "back three messages"): `grow_jump` moves by what is added.
        // Without a number only the words "back" and "next" do ("skip backward" is waiting for its number), and "next" not in a stream: there a partial comes in the middle of "next agent"
        // (no shorter wait: in real use the second word came 0.85 to 1.23 s after a partial that was only "next", the final 0.12 to 0.93 s after that)
        if let Cmd::Nav(n) = &cmds[0] { if by_sentence(n) { return n.count > 1 || body == "back" || body == "next" && !self.stream_seen; } }
        let prefix = format!("{body} ");
        !crate::grammar::COMMANDS.iter().any(|d| d.en.starts_with(&prefix))
    }

    /// What is said after "switch to" and a pause is the name, unless it is a command of its own.
    fn with_switch(&self, body: &str) -> String {
        if !self.name_due || parse_commands(body, &self.cfg.command, &self.cfg.cancel).iter().any(|c| !matches!(c, Cmd::Unknown(_))) { return body.to_string(); }
        let name = body.split(' ').filter(|w| !is_command_word(w, &self.cfg.command)).collect::<Vec<_>>().join(" ");
        format!("switch to {}", name.strip_prefix("to ").unwrap_or(&name))
    }
    /// `said` is the full name of a thread and no longer name starts with it.
    fn whole_name(&self, said: &str) -> bool {
        let said = normalize(said).replace(' ', "");
        let flat = |t: &Topic| normalize(&t.name.replace(['_', '-'], " ")).replace(' ', "");
        !said.is_empty() && self.topics.iter().filter(|t| flat(t).starts_with(&said)).count() == 1 && self.topics.iter().any(|t| flat(t) == said)
    }

    /// A command said while the command earcon still plays runs when it ends: a switch run under it found the sound slot busy, so no waiting sound came while beta loaded (e2e loading_sound_after_switch).
    fn run_early_cmd(&mut self) {
        let Some((utt, heard)) = self.early_cmd.take() else { return };
        if self.mode == Mode::Command && self.s.is_some() { self.command_early(utt, &heard); }
    }
    /// Runs a command before its speech has surely ended.
    fn command_early(&mut self, utt: u64, heard: &str) {
        let new = !self.done_cmd.contains(&utt);
        self.command_final(utt, heard);
        if let (true, [Cmd::Nav(n)]) = (new, &self.commands_in(heard)[..]) { if by_sentence(n) { self.jumped = Some((utt, n.dir as i64 * n.count as i64)); } }
    }
    /// The commands said after the last command word of `heard`, or in all of it.
    fn commands_in(&self, heard: &str) -> Vec<Cmd> {
        let t = normalize(heard);
        let ws: Vec<&str> = t.split(' ').collect();
        let from = ws.iter().rposition(|w| is_command_word(w, &self.cfg.command)).map_or(0, |i| i + 1);
        parse_commands(&ws[from..].join(" "), &self.cfg.command, &self.cfg.cancel)
    }
    /// The words of a move that ran early have changed: moves on by the difference, so "back", then "two", is two sentences in all, never three.
    fn grow_jump(&mut self, utt: u64, heard: &str, fin: bool) {
        let Some((_, done)) = self.jumped else { return };
        if fin { self.jumped = None; }
        let by = |n: i64| Act::Navigate(Nav { dir: n.signum() as i32, whole: false, count: n.unsigned_abs() as u32, unread: false, restart: false, end: false });
        let mut cmds = self.commands_in(heard).into_iter();
        match cmds.next() {
            Some(Cmd::Nav(n)) if by_sentence(&n) => {
                let all = n.dir as i64 * n.count as i64;
                if !fin { self.jumped = Some((utt, all)); }
                if all != done { self.earcon(Earcon::Tick); self.then(by(all - done)); }
            }
            // "back three", then "messages": back to where it was, then by messages (once it is all said)
            Some(Cmd::Nav(n)) => { if !fin { return; } self.earcon(Earcon::Tick); self.then(by(-done)); self.then(Act::Navigate(n)); }
            // "next", then "agent"
            Some(Cmd::NextAgent) => { self.jumped = None; self.run_ended("next agent", heard, true); return; }
            _ => return,
        }
        // "back", then "stop": what follows the move runs too, once it is all said
        let rest: Vec<Cmd> = cmds.filter(|c| !matches!(c, Cmd::Unknown(_))).collect();
        if fin && !rest.is_empty() { self.run_cmds(rest, heard, true); }
    }

    fn command_final(&mut self, utt: u64, heard: &str) {
        if self.done_cmd.contains(&utt) { return; }   // each utterance runs once; ids need not arrive in order (an on-device hit takes the next id before the clip it overlaps finishes)
        self.done_cmd.push(utt); if self.done_cmd.len() > 64 { self.done_cmd.remove(0); }
        let body = normalize(&after_start(heard, &self.cfg.start).unwrap_or_else(|| heard.to_string()));
        // after "Did you mean <command>?" a yes runs it, and anything else continues command mode as usual
        if let Some(cmd) = self.suggest.take() {
            if positive(&body) { self.run(&cmd, ""); self.close_utt(self.cur_ntok); return; }
            if matches!(body.as_str(), "no" | "nope" | "negative") { self.arm(Timer::Command, COMMAND_MS); self.close_utt(self.cur_ntok); return; }
        }
        let named = strip_end(&body, &self.cfg.end).map_or_else(|| self.with_switch(&body), |b| if normalize(&b).is_empty() { body.clone() } else { format!("{} {}", self.with_switch(&b), self.cfg.end) });
        // the end word was spotted and this is the last of the command: it counts also when the transcript has it wrong
        let named = if self.cmd_end.is_some() && !self.command_end_pending() && strip_end(&named, &self.cfg.end).is_none() { format!("{named} {}", self.cfg.end) } else { named };
        self.run_line(&named, heard);
        self.close_utt(self.cur_ntok);
    }
    /// What was said in command mode, perhaps with the end word: that word ends command mode after what came before it has run; a sentence before it is a reply (`unknown`) and goes
    /// (`sentence_with_end_word_in_command_mode`: the end word threw the sentence away).
    fn run_line(&mut self, body: &str, raw: &str) {
        let before = strip_end(body, &self.cfg.end).filter(|_| !has_cancel_word(body, &self.cfg.cancel));
        let Some(before) = before else { return self.run(body, raw) };
        if normalize(&before).split(' ').any(|w| !w.is_empty() && !is_command_word(w, &self.cfg.command)) { self.run_ended(&before, &strip_end(raw, &self.cfg.end).unwrap_or_else(|| raw.to_string()), true); }
        if self.in_command() { self.end_command(); } else if self.s.is_some() && self.mode == Mode::Input { self.send(Why::EndWord); }
    }

    /// `text` begins with the command word and holds "resume" or "play".
    fn says_resume(&self, text: &str) -> bool {
        let t = zh_to_en(&self.zh_fix(text));
        normalize(&t).split(' ').next().is_some_and(|w| is_command_word(w, &self.cfg.command)) && parse_commands(&t, &self.cfg.command, &self.cfg.cancel).contains(&Cmd::Play)
    }

    /// Words after the command word, executed in order. Unknown words are ignored; nothing here becomes reply text.
    fn run(&mut self, text: &str, raw: &str) { self.run_ended(text, raw, false); }
    /// `ended`: the end word followed, so nothing more comes.
    fn run_ended(&mut self, text: &str, raw: &str, ended: bool) {
        let cmds = parse_commands(text, &self.cfg.command, &self.cfg.cancel);
        self.run_cmds(cmds, raw, ended);
    }
    fn run_cmds(&mut self, mut cmds: Vec<Cmd>, raw: &str, ended: bool) {
        if self.suspended {   // only resume counts; everything else is ignored without a sound
            // paused is one answer to "why is nothing read", so the status is said too
            let Some(c) = cmds.into_iter().find(|c| matches!(c, Cmd::Play | Cmd::Status)) else { self.arm(Timer::Command, COMMAND_MS); return };
            cmds = vec![c];
        }
        let (mut said, mut navs, mut ignored, mut done, mut pausing, mut forced, mut wait_ms) = (vec![], vec![], vec![], 0, false, false, COMMAND_MS);
        let (mut left, mut waiting) = (false, false);
        let mut once: Vec<Cmd> = vec![];
        let mut it = cmds.into_iter();
        while let Some(c) = it.next() {
            // a command said twice must not upload the log twice: a command with a side effect runs once per session
            if matches!(c, Cmd::SendLog | Cmd::Autoplay(_) | Cmd::NextAgent | Cmd::SwitchBack | Cmd::SwitchTo(_)) { if once.contains(&c) { continue; } once.push(c.clone()); }
            match c {
                Cmd::SendLog => { done += 1; self.earcon(Earcon::Tick); self.out.push(Act::UploadLog); said.push(Prompt::SendingLog); }
                // the shell keeps the setting and says it (`Earcon::AutoplayOn`); on: what waits here is read as the session ends
                Cmd::Autoplay(on) => { done += 1; let on = on.unwrap_or(!self.cfg.autoplay); self.cfg.autoplay = on; self.out.push(Act::Autoplay(on)); }
                Cmd::NextAgent => { done += 1; self.close_session(); self.drop_command_earcon(); let n = self.next_name(); self.out.push(Act::SwitchNext(n)); self.voice_switch = Some(self.now); self.switching = true; left = true; }
                Cmd::SwitchBack => { done += 1; self.close_session(); self.drop_command_earcon(); self.out.push(Act::SwitchBack); self.voice_switch = Some(self.now); self.switching = true; left = true; }
                Cmd::SwitchTo(name) if !name.is_empty() && normalize(&name) == normalize(&self.cur_thread) => {}   // already there (an on-device false hit): nothing happens, the session stays open for the real command
                Cmd::SwitchTo(name) if name.is_empty() && done == 0 && !self.suspended && self.cmd_end.is_none() && !ended => { self.name_due = true; self.log("switch to: waiting for the name"); wait_ms = SWITCH_NAME_MS; waiting = true; }
                Cmd::SwitchTo(name) => { done += 1; self.close_session(); self.drop_command_earcon(); self.switch_to(&name); left = true; }
                Cmd::Cancel => { self.cancel_session(); return; }
                Cmd::Restore => { self.restore(); return; }
                // a tick, not its words: a spoken "back 2" had to be made and heard before the reading moved
                Cmd::Nav(n) => { done += 1; self.earcon(Earcon::Tick); navs.push(n); }
                Cmd::Status => { done += 1; let t = self.before.clone(); if self.offline { self.out.push(Act::Notify(Prompt::Help(t.clone()))); } said.push(Prompt::Help(t)); }   // offline speech may not be made: also shown
                Cmd::Find(q) => { let t = find_text(&q, self.cfg.chinese_ui); wait_ms += t.len() as u64 * SPEECH_MS_PER_CHAR; said.push(Prompt::Help(t)); }
                Cmd::Pause | Cmd::Stop => { done += 1; self.want_play = false; self.pause_msg(); self.user_held = true; if c == Cmd::Stop { self.earcon(Earcon::Tick); } said.push(Prompt::Paused); pausing |= c == Cmd::Pause; }
                Cmd::Play => { done += 1; self.want_play = true; if self.suspended { self.suspended = false; } self.user_held = false; self.earcon(Earcon::Tick); said.push(Prompt::Playing); forced = true; }
                // commands must be discoverable by voice: help speaks the command list and the command window stays open for "help <group>"
                Cmd::Help(g) => { let t = help_text(g, self.cfg.chinese_ui, [&self.shown(&self.cfg.start), &self.shown(&self.cfg.end), &self.shown(&self.cfg.cancel)]); wait_ms += t.len() as u64 * SPEECH_MS_PER_CHAR; self.hinted = true; said.push(Prompt::Help(t)); }
                Cmd::Unknown(w) => ignored.push(w),
            }
            if left {   // what was said after a switch is for a thread not yet loaded: it is not done, and the log says so
                if it.next().is_some() { self.log(&format!("only the switch of {raw:?} is done")); }
                break;
            }
        }
        if done == 0 && !ignored.is_empty() && !self.suspended && !left { if self.unknown(&ignored, raw) { return; } }
        if !said.is_empty() && !left { self.say(Prompt::Many(said)); }
        for n in navs { self.then(Act::Navigate(n)); }
        if forced { self.chunk(); }
        if done > 0 && !left && !waiting { self.close_session(); left = true; }   // command mode ends once its commands are run
        if pausing { self.suspended = true; self.choice = None; self.disarm(Timer::Choice); }
        if !left && self.s.is_some() { self.arm(Timer::Command, wait_ms); }
    }
    /// A control word as the human says it: its Chinese word in a Chinese interface.
    fn shown(&self, token: &str) -> String { self.cfg.zh.iter().find(|(t, _)| self.cfg.chinese_ui && t == token).map_or_else(|| token.to_string(), |x| x.1.clone()) }
    /// Nothing understood: a bare agent name switches; a real sentence joins the reply; else say so. Returns true when the command line is fully handled.
    fn unknown(&mut self, ignored: &[String], raw: &str) -> bool {
        let spoken = ignored.join(" ");
        let heard = spoken.clone();
        let name = ["to ", "a ", "an ", "the ", "agent "].iter().fold(spoken, |n, p| n.strip_prefix(p).map(str::to_string).unwrap_or(n));
        let ranked = if name.is_empty() { vec![] } else { self.match_threads(&name) };
        if clear_winner(&ranked) { self.close_session(); let n = ranked[0].0.name.clone(); self.switch_to(&n); return true; }
        // speech that is no command is not lost: at least 3 words (or 6 Han characters) join the reply
        // the command word it was said after, in one breath, is no part of it (`clean` cuts a reply at the command word: the whole sentence was dropped)
        let said = raw.split_whitespace().skip_while(|w| is_command_word(w, &self.cfg.command)).collect::<Vec<_>>().join(" ");
        let kept0 = clean(&after_start(&said, &self.cfg.start).unwrap_or(said), &self.cfg);
        let sentence = |t: &str| t.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric)).count() >= 3 || t.chars().filter(|c| is_han(*c)).count() >= 6;
        if sentence(&kept0) && self.cur_utt > self.floor_utt && self.closed.is_none_or(|c| c.0 != self.cur_utt) {
            // (matrix) "Kept in your reply" must be true: a sentence heard in command mode becomes the start of a reply (command mode ends, input mode opens through Standby)
            let kept0 = self.without_sent_tail(&kept0);   // what an earlier reply already used is not kept again
            self.log(&format!("not a command, kept as a reply: {kept0:?}"));
            self.close_session(); self.open(Mode::Input);
            if let Some(s) = &mut self.s { s.fixed = kept0; }
            self.show(); self.arm_session_timer();
            return true;
        } else {
            // no spoken "not recognized" hint: what was heard is shown, never spoken; the closest command is offered, else a short earcon and "say help" once
            self.out.push(Act::Notify(Prompt::Unrecognized(heard.clone()))); self.log(&format!("not a command: {heard:?}"));
            let zh = self.cfg.chinese_ui;
            let guess = closest_command(&heard).map(|d| (d.en.to_string(), d.phrase(zh).to_string()))
                .or_else(|| ranked.first().filter(|r| r.1 >= SUGGEST_MIN).map(|r| (format!("switch to {}", r.0.name), format!("{} {}", if zh { "切换到" } else { "switch to" }, r.0.name))));
            if let Some((run, shown)) = guess { self.suggest = Some(run); self.say(Prompt::DidYouMean(shown)); }
            else { self.earcon(Earcon::Empty); if !std::mem::replace(&mut self.hinted, true) { self.say(Prompt::TryHelp); } }
        }
        self.arm(Timer::Command, COMMAND_MS);
        true
    }

    // ---- switching ----
    fn retired(&self) -> Vec<Topic> { self.all_threads.iter().filter(|t| t.closed).cloned().collect() }
    /// The threads that fit a spoken name: the open ones; the retired ones (closed by the human or their manager, never by age) only when no open one fits well and a retired one does.
    fn match_threads(&self, name: &str) -> Vec<(Topic, f64)> {
        let recent = rank_topics(&self.topics, name);
        if recent.first().is_some_and(|r| r.1 >= 1.0) { return recent; }
        let old = rank_topics(&self.retired(), name);
        // a retired thread said in full is meant, not the open one that only has its words ("weather viz", "m1_weather_viz")
        if recent.first().is_some_and(|r| r.1 >= 0.8) { return if old.first().is_some_and(|r| r.1 >= 1.0) { old } else { recent }; }
        if old.first().is_some_and(|r| r.1 >= 0.8) { old } else { recent }
    }
    fn switch_to(&mut self, spoken: &str) {
        if normalize(spoken).is_empty() {
            let names = self.topics.iter().take(3).map(|t| t.name.clone()).collect();
            self.ask(Prompt::Which, names, false, 0); return;
        }
        let ranked = self.match_threads(spoken);
        if ranked.is_empty() {
            // the name can be said again at once, without the command word
            let names = self.topics.iter().take(3).map(|t| t.name.clone()).collect();
            self.ask(Prompt::Many(vec![Prompt::NoAgent(spoken.to_string()), Prompt::Which]), names, false, 1); return;
        }
        let clear = clear_winner(&ranked);
        // one candidate switches at once, like a clear winner
        let one = clear || ranked.len() == 1;
        let names: Vec<String> = if one { vec![ranked[0].0.name.clone()] } else { ranked.iter().take(3).map(|x| x.0.name.clone()).collect() };
        if one && !self.cfg.switch_confirm { self.voice_switch = Some(self.now); self.switching = true; self.drop_command_earcon(); self.out.push(Act::SwitchThread(names[0].clone())); return; }
        self.ask(if one { Prompt::SwitchTo(names[0].clone()) } else { Prompt::Choices(names.clone()) }, names, one, 0);
    }
    /// Asks which thread; the next words are the answer.
    fn ask(&mut self, p: Prompt, names: Vec<String>, confirm: bool, tries: u8) { self.choice = Some(Choice { names, confirm, tries }); self.arm(Timer::Choice, CHOICE_MS); self.say(p); }
    /// `weak`: so faint or unsure that outside a question it would count as noise; it answers only when it fits.
    fn answer_choice(&mut self, heard: &str, weak: bool) -> bool {
        let Some(ch) = self.choice.clone() else { return false };
        let w = normalize(&after_start(heard, &self.cfg.start).unwrap_or_else(|| heard.to_string()));
        // said over the question, the microphone may have heard the question too
        let Some(w) = said_after_question(&w) else { self.log(&format!("the question itself was heard: {heard:?}")); return self.s.is_none() };
        let fits = |w: &str| choice_answer(w, &ch.names, ch.confirm, &self.topics).or_else(|| choice_answer(w, &[], ch.confirm, &self.retired()))
            .or_else(|| if ch.confirm { choice_answer(w, &[], false, &self.topics) } else { None });   // "Switch to X?" answered with another name
        if let Some(name) = fits(&w).or_else(|| fits(&bare_answer(&w))) {
            self.choice = None; self.disarm(Timer::Choice); self.close_session();
            self.voice_switch = Some(self.now); self.switching = true; self.drop_command_earcon(); self.out.push(Act::SwitchThread(name)); return true;
        }
        if negative(&w) || leaves_command(&w, &self.cfg.cancel) { self.cancel_choice(); self.close_session(); return true; }
        if self.s.is_none() {
            // a name said twice after "Which agent?" can fit more than one thread: those threads are offered
            let q = ["switch to ", "go to ", "to ", "agent "].iter().fold(w.clone(), |q, p| q.strip_prefix(p).map(str::to_string).unwrap_or(q));
            let names: Vec<String> = self.match_threads(&q).iter().filter(|r| r.1 >= SUGGEST_MIN).take(3).map(|r| r.0.name.clone()).collect();
            if !q.is_empty() && !names.is_empty() && names != ch.names { let one = names.len() == 1; self.ask(if one { Prompt::SwitchTo(names[0].clone()) } else { Prompt::Choices(names.clone()) }, names, one, ch.tries); }
            else if weak { self.log(&format!("no answer to the question, too faint to ask again: {heard:?}")); }
            // an answer that fits no thread must not end in silence, with everything to be said over: only showing it is not enough.
            // The question is asked again, up to `CHOICE_TRIES` answers (a noisy room would keep it open for ever)
            else if ch.tries + 1 >= CHOICE_TRIES { self.log(&format!("no answer to the question, {CHOICE_TRIES} times: {heard:?}")); self.out.push(Act::Notify(Prompt::Unrecognized(heard.to_string()))); self.cancel_choice(); }
            else {
                self.log(&format!("no answer to the question, asked again: {heard:?}"));
                let again = if ch.confirm { Prompt::SwitchTo(ch.names[0].clone()) } else { Prompt::Which };
                self.ask(Prompt::Many(vec![Prompt::NoAgent(q), again]), ch.names, ch.confirm, ch.tries + 1);
            }
        }
        self.s.is_none()   // while the question is open, speech outside a session is not a start
    }
    fn cancel_choice(&mut self) { if self.choice.take().is_some() { self.disarm(Timer::Choice); self.earcon(Earcon::Cancel); } }
    /// Goes to the head of the list, whatever follows this thread: the first thread of the list that is not this one.
    fn next_name(&self) -> String { self.topics.iter().find(|t| t.name != self.cur_thread).map(|t| t.name.clone()).unwrap_or_default() }
    /// The likely next switches: the thread after this one in order ("switch next") and the one just left ("switch back").
    fn warm(&mut self, prev: &str) {
        let n = self.topics.len();
        let next = (n > 0).then(|| self.next_name()).filter(|x| !x.is_empty());
        let mut names: Vec<String> = vec![];
        // an urgent thread sends you to the thread it is about (`redirect`): that is the thread announced, so that is the one rendered ahead
        for t in next.into_iter().chain((!prev.is_empty()).then(|| prev.to_string())).map(|t| self.redirect(&t).unwrap_or(t)) { if t != self.cur_thread && !names.contains(&t) { names.push(t); } }
        if !names.is_empty() { self.out.push(Act::Warm(names)); }
    }
    /// Says the "Now on X" that gave way to the waiting sound, under the same conditions as one just told (`Ev::Announce`).
    fn say_put_off(&mut self) {
        if let Some(n) = self.announce_after.take() { if !(self.dictating || self.s.is_some() || self.speaking()) { self.sound(Sound::Announce(n)); } }
    }
    /// "Now on `name`" is playing, queued or put off.
    fn announcing(&self, name: &str) -> bool { self.cur_announce.as_ref().is_some_and(|(n, _)| n == name) || self.announce_after.as_deref() == Some(name) || self.jobs.iter().any(|j| matches!(j, Job::Sound(Sound::Announce(n)) if n == name)) }
    /// "Now on X" after a switch; reading follows by itself (autoplay).
    fn on_thread(&mut self, name: String, playable: bool) {
        // BUGS "opening a thread while a sound played could lose Now on X": a shell's "Now on X" for a switch by hand can reach the core before the change
        // to X itself (two messages from two places of the shell, in either order): the change to X does not cut the announce of X, it is said after it
        let announced = self.announcing(&name);
        self.announce_after = None;   // of the thread left, or said again below
        let prev = std::mem::replace(&mut self.cur_thread, name.clone());
        if !self.all_threads.is_empty() { self.topics = rank_threads(&self.all_threads, &self.cur_thread); }
        if self.on { self.warm(&prev); }
        // the agent shown is always the one a reply goes to: the open reply's draft is shown again, so the shell puts it in the thread now shown
        // once the end word was heard the reply is bound to the thread it was dictated in (`Session::to`): a click elsewhere while its last transcript comes neither moves nor cuts it
        if let Some(s) = self.s.as_mut().filter(|s| self.mode != Mode::Command && !s.verifying) { s.shown.clear(); }
        self.show();
        self.interrupt(); self.pause_msg();
        self.replace = None; self.resume_at = None; self.disarm(Timer::Replace);
        // reading must not stay stopped after a switch: a switch (any way) ends the spoken "pause" like it ends the hold: the new thread plays and voice commands work again
        self.content = playable; self.midway = false; self.user_held = false; self.suspended = false; self.resume_pending &= self.want_play; self.arrived = playable; self.last_why = Some("");
        if let Some(c) = self.choice.take() { let _ = c; self.disarm(Timer::Choice); }
        // a redirect (an urgent thread sending you back) is a second change within moments: the thread you land on is the one announced
        self.switching = false;
        let confirmed = self.voice_switch.is_some_and(|t| self.now.saturating_sub(t) < SWITCH_WINDOW_MS);
        if announced && !(self.dictating || self.s.is_some() || self.speaking()) { self.log(&format!("the announce of {name} came before the change to it: said after it")); self.sound(Sound::Announce(name)); return; }
        if !self.on || self.suspended || self.s.is_some() || !confirmed { return; }
        self.sound(Sound::Announce(name));
    }

    /// The draft was sent by hand: a later timer must not send it again. Speech that began in the reply and is still being transcribed is the reply's:
    /// its transcript opens a new reply instead of being taken as standby speech (no start word: dropped).
    fn hand_sent(&mut self) {
        let input = self.mode == Mode::Input;
        let owed: Vec<_> = if !input { vec![] } else {
            let s = self.s.as_ref().unwrap_or_else(|| unreachable!());
            self.pending.keys().filter(|u| **u > self.floor_utt && !s.after.contains(u))
                .map(|u| (*u, s.pieces.get(u).map_or(0, |p| p.0.split_whitespace().count()), self.cur_thread.clone())).collect()
        };
        if input { let t = normalize(&self.text()); if !t.is_empty() { self.last_reply = (t, self.now); } }
        let unheard = self.s.as_ref().map(|s| self.unheard_in(s)).unwrap_or_default();
        self.close_session();
        if !unheard.is_empty() {
            self.unheard.retain(|u| !unheard.contains(u));
            self.out.push(Act::SendLate { to: self.cur_thread.clone(), text: String::new(), utts: unheard });
        }
        if !owed.is_empty() { self.log(&format!("draft sent by hand while {} utterance(s) of the reply were still being transcribed: their words come as a new reply", owed.len())); }
        self.hand_late.extend(owed);
        self.hear_held();
    }
    fn on_tap(&mut self, t: Tap) {
        match t {
            // a reply bound to another thread (the end word was heard there) is not in the box sent by hand here: it goes on to its own thread
            Tap::SendDraft => { if self.s.as_ref().is_some_and(|s| !(s.verifying && !s.to.is_empty() && s.to != self.cur_thread)) { self.hand_sent(); } }
            // 🧑 a pause tap is a hold that outlives any sound or session: nothing resumes by itself after it; a second tap lifts it
            Tap::Hold(true) => { self.user_held = true; self.resume_pending = false; self.want_play = false; self.midway = false; self.playing = false; self.disarm(Timer::PlayAck); self.jobs.retain(|j| !matches!(j, Job::Chunk)); }
            Tap::Hold(false) => { self.user_held = false; if self.s.is_some() { self.resume_pending = true; } }
            Tap::TogglePause => {
                let intent = !self.user_held && (self.playing || self.resume_pending || self.jobs.iter().any(|j| matches!(j, Job::Chunk)) || (self.cfg.autoplay && self.content));
                if intent {
                    self.user_held = true; self.resume_pending = false; self.pause_msg();
                    self.jobs.retain(|j| !matches!(j, Job::Chunk));
                } else if self.s.is_some() { self.user_held = false; self.resume_pending = true; }
                else { self.user_held = false; if self.content { self.chunk(); } }
            }
        }
    }

    // ---- sending ----
    /// The one place a reply leaves: once per session, never with control words in it. The ledger (`reply::step`) decides; this computes what it is told of the text and carries out its verdict.
    fn send(&mut self, why: Why) {
        if self.s.is_none() { return; }
        self.retry_joins(true);
        self.send_reply(why);
        self.hear_held();
    }
    /// The reply has gone: what was said after its end word is heard now, as new utterances.
    fn hear_held(&mut self) { for (utt, text, fin, q) in std::mem::take(&mut self.held_late) { self.on_text(utt, text, fin, q); } }
    /// Sends the replies whose last words are in (`all`: every one, with the words there are).
    fn send_late(&mut self, all: bool) {
        // in the order they were said: a later reply waits for the one before it
        while self.late.first().is_some_and(|l| all || l.wait.is_empty() || self.now.saturating_sub(l.at) >= REPLY_WAIT_MS) {
            let mut l = self.late.remove(0);
            for u in &l.wait { self.pending.remove(u); self.clipped.remove(u); }
            let mut unheard = self.unheard_in(&l.s); unheard.append(&mut l.wait);
            let raw = Self::cut_end_word(&l.s, Self::compose(&l.s));
            let text = clean(&raw, &self.cfg);
            if has_cancel_word(&raw, &self.cfg.cancel) { self.log("the late reply ends with the cancel word: not sent"); l.s.verifying = false; self.lost = Some(Lost { s: l.s, wait: vec![], back: None }); continue; }
            if normalize(&text).is_empty() && unheard.is_empty() { self.log("the late reply has no words: not sent"); continue; }
            self.log("the last words are in: sending the reply that waited for them");
            self.last_reply = (normalize(&text), self.now);
            self.send_out(text, l.to, unheard);
        }
    }
    fn send_reply(&mut self, why: Why) {
        let Some(s) = &self.s else { return };
        let raw = Self::cut_end_word(s, Self::compose(s));
        let text = clean(&raw, &self.cfg);
        let key = normalize(&text);
        // the newest utterance the reply's words came from (none: only words kept from a command session)
        let src = s.pieces.keys().chain(s.stash.iter().map(|x| &x.0)).copied().max();
        let to = if s.verifying && !s.to.is_empty() { s.to.clone() } else { self.cur_thread.clone() };
        // the reply's clips still being transcribed (a stream has none: its words come from the open microphone)
        let wait: Vec<u64> = if !self.stream_seen { self.pending.keys().filter(|u| (why != Why::EndWord || **u < self.cur_utt) && (**u > self.floor_utt || self.owed(**u)) && self.clipped.contains(u) && !s.after.contains(u)).copied().collect() } else { vec![] };
        let unheard = self.unheard_in(s);
        let facts = reply::Text { empty: key.is_empty() && wait.is_empty() && unheard.is_empty(), cancel_word: has_cancel_word(&raw, &self.cfg.cancel),
            same_as_last: self.last_reply.0 == key && self.now.saturating_sub(self.last_reply.1) < DUP_MS, new_speech: !wait.is_empty() || !unheard.is_empty() || src.is_some_and(|u| u > self.last_reply_utt) };
        let why_s = match why { Why::EndWord => "end word", Why::EndHeard => "end word (heard on device)", Why::ControlAfterEnd => "a control word after the end word", Why::Timer => "end timer" };
        if facts.cancel_word { self.keep_lost(); }
        let verdict = self.reply(reply::Ev::Finish(why, facts));
        if verdict == Verdict::None { self.log(&format!("{why_s}: the reply ledger does not end this reply")); return; }
        let Some(s) = self.s.take() else { return };
        self.suggest = None;
        self.mode = mode::step(self.mode, Move::Close);
        self.disarm_all();
        if verdict == Verdict::Keep { self.log("a reply restored after a false cancel word is not sent by the timer: closed, draft kept"); self.earcon(Earcon::Empty); return; }
        self.log(&format!("{why_s}: sending now"));
        self.floor_utt = s.after.iter().min().map_or(self.max_utt, |u| u - 1);   // speech that began after the end word is a new utterance
        self.out.push(Act::Draft(String::new()));
        match verdict {
            Verdict::Send => {
                self.last_reply = (key, self.now); self.last_reply_utt = wait.iter().copied().chain(src).max().unwrap_or(self.cur_utt);
                if !s.done_played { self.earcon(Earcon::Done); }
                if to != self.cur_thread { self.log(&format!("the reply goes to {to}, where it was dictated (the thread shown changed after the end word)")); }
                if wait.is_empty() { self.send_out(text, to, unheard); }
                else { self.log(&format!("its last words are still being transcribed ({}): it goes when they are there", wait.len())); self.late.push(Late { s, to, wait, at: self.now }); }
            }
            // the very words of the reply just sent, from no newer utterance: a replay, not sent twice
            Verdict::Duplicate => self.earcon(Earcon::Empty),
            _ => self.earcon(Earcon::Cancel),
        }
    }
}

/// Words no sentence ends with: the full stop after one, where a pause cut the audio, is the recognizer's (it closes every clip it is given with one).
const NOT_LAST: &[&str] = &["a", "an", "the", "and", "or", "but", "because", "if", "to", "of", "with", "from", "into", "than", "my", "your", "our", "their"];
/// The recognizer's capital at the start of a clip is taken back only from words that are never names.
const NOT_NAMES: &[&str] = &["a", "an", "the", "and", "or", "but", "because", "if", "to", "of", "with", "from", "into", "than", "my", "your", "our", "their", "it", "is", "are", "was", "then", "so", "that", "this", "these", "those", "we", "you", "they", "he", "she", "in", "on", "at", "for", "not", "when", "what", "how", "where", "which", "as", "do", "does", "can", "would", "should", "there"];
/// The parts of a reply as one text. A recognizer ends each part with a full stop, also in the middle of a sentence: "Row to the island, and." "The gulls fly to."
fn join<'a>(first: &'a str, rest: impl IntoIterator<Item = &'a str>) -> String {
    let mut t = String::new();
    for p in std::iter::once(first).chain(rest).map(str::trim).filter(|s| !s.is_empty()) {
        let bare = t.trim_end_matches('.').len();
        let open = bare < t.len() && t[..bare].rsplit(char::is_whitespace).next().is_some_and(|w| NOT_LAST.contains(&w.to_lowercase().as_str()));
        if open { t.truncate(bare); }
        if !t.is_empty() { t.push(' '); }
        let w = p.split(|c: char| !c.is_alphanumeric() && c != '\'').next().unwrap_or("");
        if open && NOT_NAMES.contains(&w.to_lowercase().as_str()) { t.push_str(&w.to_lowercase()); t.push_str(&p[w.len()..]); } else { t.push_str(p); }
    }
    t
}
#[cfg(test)]
mod join_tests {
    use super::join;
    #[test]
    fn a_pause_in_a_sentence_leaves_no_full_stop() {
        assert_eq!(join("Row to the island, and.", ["The gulls fly to.", "Nobody sings there.", "It is noon."]), "Row to the island, and the gulls fly to Nobody sings there. It is noon.");
        assert_eq!(join("We ask the.", ["Paris does.", "I am. I'm."]), "We ask the Paris does. I am. I'm.");
        assert_eq!(join("", ["", "Fix it and."]), "Fix it and.");
        assert_eq!(join("我们先看 the.", ["然后。"]), "我们先看 the 然后。");
    }
}
/// Reply text without control words: no start word anywhere (the human's invariant: the start word never reaches a sent text), no end word anywhere ("Tomato." mid-reply is a command, never text), and the text from a command word on is dropped.
/// 🧑 the start word (also as 二天神) must never be sent
/// The words of `t` as they are compared: Chinese has no spaces, so each of its characters is a word (else one full stop less makes other words of a whole sentence).
fn words(t: &str) -> Vec<String> { written_words(&normalize(t)).into_iter().map(|w| w.0).collect() }
/// `t` in the same words as written, each with the signs behind it, and whether a space stands before it.
fn written_words(t: &str) -> Vec<(String, bool)> {
    let mut all = vec![];
    for token in t.split_whitespace() {
        let (mut w, mut space, mut last) = (String::new(), true, None);   // `last`: whether the last letter was Chinese
        for c in token.chars() {
            if c.is_alphanumeric() {
                if last.is_some_and(|han| han || is_han(c)) { all.push((std::mem::take(&mut w), space)); space = false; }
                last = Some(is_han(c));
            }
            w.push(c);
        }
        all.push((w, space));
    }
    all
}
/// Three quarters of the words agree, counted both ways.
fn agree(a: &[String], b: &[String]) -> bool {
    let mut left = b.to_vec();
    let same = a.iter().filter(|w| left.iter().position(|x| x == *w).map(|i| left.swap_remove(i)).is_some()).count();
    !a.is_empty() && same * 4 >= a.len() * 3 && same * 4 >= b.len() * 3
}

/// Where `said` stands in the words `spoken`, as `from..to`: word for word, the newest place; else a run that begins and ends with the same words, is as long to a fifth, and agrees,
/// if only one place does (the core closes an utterance on an earlier hearing than the recognizer's last).
fn find_said(spoken: &[String], said: &[String], exact: bool) -> Option<(usize, usize)> {
    let n = said.len();
    if n < 2 { return None; }
    if let Some(i) = (0..(spoken.len() + 1).saturating_sub(n)).rev().find(|&i| spoken[i..i + n] == *said) { return Some((i, i + n)); }
    if exact { return None; }
    let mut places = (0..spoken.len()).filter(|&i| spoken[i] == said[0])
        .flat_map(|i| (n - n / 5..=n + n / 5).map(move |k| (i, i + k)))
        .filter(|&(i, j)| j <= spoken.len() && j > i && spoken[j - 1] == said[n - 1] && spoken[i..j].iter().all(|w| !w.is_empty()) && agree(&spoken[i..j], said));
    let place = places.next()?;
    places.next().is_none().then_some(place)
}

fn clean(t: &str, cfg: &Cfg) -> String {
    let mut t = t.trim().to_string();
    while let Some(r) = after_start(&t, &cfg.start) { t = r; }
    let ws: Vec<&str> = t.split_whitespace().collect();
    let cut = ws.iter().position(|w| is_command_word(w, &cfg.command)).unwrap_or(ws.len());
    let ws = &ws[..cut];
    let ws = if cfg.end == "tomato" { remove_control(ws, "tomato") } else { ws.iter().map(|s| s.to_string()).collect() };
    let ws: Vec<&str> = ws.iter().map(String::as_str).collect();
    let ws = if cfg.start == "attention" { remove_control(&ws, "attention") } else { ws.iter().map(|s| s.to_string()).collect() };
    START_ZH.iter().fold(ws.join(" "), |t, z| t.replace(z, "")).split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---- save and restore: a live swap of the web app hands this state to the next build ----

/// Fields joined by `\x1f`, a string escaped (`%` as `%p`, the separator as `%s`, newline as `%n`). Not a stable API: only `SNAPSHOT_VERSION` is compared, a snapshot of another version is refused.
struct W(Vec<String>);
impl W {
    fn u(&mut self, x: u64) { self.0.push(x.to_string()); }
    fn b(&mut self, x: bool) { self.u(x as u64); }
    fn s(&mut self, x: &str) { self.0.push(x.replace('%', "%p").replace('\x1f', "%s").replace('\n', "%n")); }
    fn o(&mut self, x: Option<u64>) { self.b(x.is_some()); self.u(x.unwrap_or(0)); }
    fn f(&mut self, x: f64) { self.u(x.to_bits()); }
    fn list<T>(&mut self, xs: &[T], mut each: impl FnMut(&mut W, &T)) { self.u(xs.len() as u64); for x in xs { each(self, x); } }
}
struct R<'a>(std::str::Split<'a, char>);
impl R<'_> {
    fn u(&mut self) -> Option<u64> { self.0.next()?.parse().ok() }
    fn b(&mut self) -> Option<bool> { Some(self.u()? != 0) }
    fn s(&mut self) -> Option<String> { Some(self.0.next()?.replace("%n", "\n").replace("%s", "\x1f").replace("%p", "%")) }
    fn o(&mut self) -> Option<Option<u64>> { let some = self.b()?; let v = self.u()?; Some(some.then_some(v)) }
    fn f(&mut self) -> Option<f64> { Some(f64::from_bits(self.u()?)) }
    fn list<T>(&mut self, mut each: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> { let n = self.u()?; (0..n).map(|_| each(self)).collect() }
}
const SNAPSHOT_VERSION: u64 = 7;
/// Version 6: before the reply ledger (`reply.rs`) and the utterance of the last sent reply.
const SNAPSHOT_V6: u64 = 6;
/// Version 5: before the spotter hit waiting for its transcript (`KwCheck`).
const SNAPSHOT_V5: u64 = 5;
/// Version 4: before the loading sound, the connection sentences and the notices said again were the core's (migration step 2).
const SNAPSHOT_V4: u64 = 4;
/// Version 3 (before `Timer::Replace`) is still loaded: it has one timer fewer.
const SNAPSHOT_V3: u64 = 3;
/// Version 2 (before `Timer::PlayAck`) is still loaded: it has one timer fewer.
const SNAPSHOT_V2: u64 = 2;
fn w_session(w: &mut W, s: &Session) {
    w.s(&s.fixed); w.list(&s.stash, |w, (u, t)| { w.u(*u); w.s(t); });
    let pieces: Vec<_> = s.pieces.iter().collect(); w.list(&pieces, |w, (u, (t, f))| { w.u(**u); w.s(t); w.b(*f); });
    w.b(s.verifying); w.u(s.verify_at); w.b(s.unconfirmed); w.s(&s.shown); w.list(&s.segs, |w, (u, t)| { w.u(*u); w.s(t); }); w.o(s.cut); w.u(s.opened); w.b(s.done_played); w.list(&s.after, |w, u| w.u(*u));
}
fn r_session(r: &mut R) -> Option<Session> {
    Some(Session { fixed: r.s()?, stash: r.list(|r| Some((r.u()?, r.s()?)))?, pieces: r.list(|r| Some((r.u()?, (r.s()?, r.b()?))))?.into_iter().collect(), verifying: r.b()?, verify_at: r.u()?, unconfirmed: r.b()?, shown: r.s()?,
        segs: r.list(|r| Some((r.u()?, r.s()?)))?, cut: r.o()?, opened: r.u()?, done_played: r.b()?, after: r.list(|r| r.u())?, to: String::new() })
}
const KWS: [Kw; 4] = [Kw::Attention, Kw::Potato, Kw::Tornado, Kw::Tomato];
fn mode_u(m: Mode) -> u64 { match m { Mode::Standby => 0, Mode::Input => 1, Mode::Command => 2 } }
fn u_mode(u: u64) -> Mode { match u { 1 => Mode::Input, 2 => Mode::Command, _ => Mode::Standby } }
fn w_topic(w: &mut W, t: &Topic) { w.s(&t.name); w.u(t.max_id); w.u(t.unread as u64); w.o(t.prio.map(|p| p as u64)); w.b(t.closed); w.b(t.urgent); }
fn r_topic(r: &mut R) -> Option<Topic> { Some(Topic { name: r.s()?, max_id: r.u()?, unread: r.u()? as u32, prio: r.o()?.map(|p| p as i64), closed: r.b()?, urgent: r.b()? }) }

/// A plain move by sentences ("back", "next 3").
fn by_sentence(n: &Nav) -> bool { n.dir != 0 && !n.whole && !n.unread && !n.restart && !n.end }

impl Core {
    /// The state a swap must keep: configuration, thread list, the open session and question, what was heard and done. Not kept: sounds queued or playing (a swap cuts them), the actions not yet taken. Whether reading plays is kept: the next shell carries on the reading, or reports it ended.
    pub fn save(&self) -> String {
        let mut w = W(vec![]);
        w.u(SNAPSHOT_VERSION);
        let c = &self.cfg;
        w.s(&c.start); w.s(&c.command); w.s(&c.end); w.s(&c.cancel); w.list(&c.zh, |w, (a, b)| { w.s(a); w.s(b); }); w.b(c.chinese_ui); w.b(c.autoplay); w.b(c.switch_confirm); w.u(c.long_silence_ms);
        w.list(&self.topics, w_topic); w.list(&self.all_threads, w_topic);
        w.o(self.last_final.as_ref().map(|f| f.0)); w.s(self.last_final.as_ref().map_or("", |f| f.1.as_str()));
        w.b(self.on); w.b(self.dictating); w.b(self.playing); w.b(self.content); w.b(self.resume_pending); w.b(self.user_held); w.b(self.suspended); w.o(self.voice_switch); w.b(self.switching); w.b(self.want_play);
        w.u(match self.mode { Mode::Standby => 0, Mode::Input => 1, Mode::Command => 2 });
        w.b(self.s.is_some());
        if let Some(s) = &self.s { w_session(&mut w, s); }
        w.b(self.choice.is_some());
        if let Some(c) = &self.choice { w.list(&c.names, |w, n| w.s(n)); w.b(c.confirm); }
        w.s(self.suggest.as_deref().unwrap_or("")); w.b(self.suggest.is_some()); w.b(self.hinted);
        w.u(self.next_id); w.list(&self.urgent, |w, t| w.s(t)); w.o(self.last_urgent);
        for i in 0..8 { w.b(self.armed[i]); w.u(self.armed_at[i]); w.u(self.armed_ms[i]); }
        let pending: Vec<_> = self.pending.iter().collect(); w.list(&pending, |w, (u, t)| { w.u(**u); w.u(**t); });
        let clipped: Vec<_> = self.clipped.iter().collect(); w.list(&clipped, |w, u| w.u(**u));
        w.u(self.max_utt); w.u(self.floor_utt); w.list(&self.done_cmd, |w, u| w.u(*u)); w.s(&self.cur_thread);
        w.o(self.closed.as_ref().map(|c| c.0)); w.u(self.closed.as_ref().map_or(0, |c| c.1 as u64)); w.u(self.cur_utt); w.u(self.cur_ntok as u64);
        w.u(self.last_speech_ms); w.o(self.empty_closed_at); w.s(&self.last_reply.0); w.u(self.last_reply.1); for k in self.kw_ms { w.o(k); }
        w.u(self.now); w.u(self.n_opened); w.b(self.want_wait); w.b(self.arrived); w.u(self.empty_run as u64);
        w.list(&self.held_late, |w, (u, t, fin, q)| { w.u(*u); w.s(t); w.b(*fin); w.b(q.is_some()); let q = q.unwrap_or((0, 0.0, 0.0)); w.u(q.0); w.f(q.1); w.f(q.2); });
        w.u(self.play_tries as u64); w.b(self.mic_lost);
        w.b(self.replace.is_some()); let (a, b, c) = self.replace.unwrap_or_default(); w.u(a); w.u(b); w.u(c as u64);
        w.b(self.resume_at.is_some()); let (a, b) = self.resume_at.unwrap_or_default(); w.u(a); w.u(b as u64);
        w.b(self.last_arrival.is_some()); let (a, b, d) = self.last_arrival.unwrap_or_default(); w.u(a); w.u(b); w.u(d);
        let note = |p: &Prompt| if let Prompt::Notice(t) = p { t.clone() } else { String::new() };
        w.o(self.loading_since); w.b(self.offline); w.b(self.lost_said); w.u(match self.conn_note { None => 0, Some(true) => 1, Some(false) => 2 });
        w.b(self.armed[8]); w.u(self.armed_at[8]); w.u(self.armed_ms[8]);
        w.b(self.cur_notice.is_some()); let (p, again) = self.cur_notice.clone().unwrap_or((Prompt::Notice(String::new()), false)); w.s(&note(&p)); w.b(again);
        w.list(&self.notices_again, |w, p| w.s(&note(p))); w.list(&self.retold, |w, p| w.s(&note(p))); w.o(self.last_interrupt); w.b(self.cur_announce.is_some()); let (n, t) = self.cur_announce.clone().unwrap_or_default(); w.s(&n); w.u(t); w.s(self.announce_after.as_deref().unwrap_or("")); w.b(self.announce_after.is_some());
        w.b(self.check.is_some());
        if let Some(c) = &self.check { w.u(c.kw as u64); w.u(c.utt); w.u(c.n); w.b(c.denied); w.b(c.undo.is_some()); if let Some((s, m, f)) = &c.undo { w_session(&mut w, s); w.u(mode_u(*m)); w.u(*f); } w.list(&c.held, |w, (u, t)| { w.u(*u); w.s(t); }); }
        w.o((self.ledger.open && self.ledger.restored).then_some(self.ledger.n));
        let l = &self.ledger;
        for x in [l.n, l.open as u64, l.lineage, l.verifying as u64, l.restored as u64, l.sent_hi, l.cancelled as u64, l.cancelled_lineage, l.cancelled_at, self.last_reply_utt] { w.u(x); }
        // added within version 7, at the end: an older v7 snapshot has none of them
        w.s(self.s.as_ref().map_or("", |s| s.to.as_str())); w.list(&self.hand_late, |w, (u, n, _)| { w.u(*u); w.u(*n as u64); });
        w.u(self.cmd_heard.0); w.s(&self.cmd_heard.1); w.u(self.cmd_heard.2);
        w.o(self.start_utt);
        w.list(&self.ntok_at, |w, (t, n)| { w.u(*t); w.u(*n as u64); });
        w.u(self.word_done_utt); w.o(self.spotted_ms);
        w.b(self.midway);
        w.b(self.lost.is_some());
        if let Some(l) = &self.lost { w_session(&mut w, &l.s); w.list(&l.wait, |w, (u, n)| { w.u(*u); w.u(*n as u64); }); w.o(l.back); }
        w.o(self.restore_utt);
        w.b(self.name_due); w.b(self.cmd_end.is_some()); let (at, newest, heard) = self.cmd_end.unwrap_or_default(); w.u(at); w.u(newest); w.b(heard);
        w.list(&self.late, |w, l| { w_session(w, &l.s); w.s(&l.to); w.list(&l.wait, |w, u| w.u(*u)); w.u(l.at); });
        w.b(self.end_misheard);
        w.list(&[] as &[u64], |w, u| w.u(*u));   // was: the old threads, by age
        w.u(self.choice.as_ref().map_or(0, |c| c.tries) as u64);
        w.list(&self.unheard, |w, u| w.u(*u));
        w.list(&self.hand_late, |w, (_, _, to)| w.s(to));
        w.s(&self.before); w.b(self.jumped.is_some()); let (u, n) = self.jumped.unwrap_or_default(); w.u(u); w.u(n as u64);
        w.0.join("\x1f")
    }

    /// Restores a `save` at time `now`: `None` for a snapshot of another version or a damaged one (the caller keeps a fresh core). The actions returned start again the timers that were pending, with what remained of them.
    pub fn load(text: &str, now: u64) -> Option<(Core, Vec<Act>)> {
        let mut r = R(text.split('\x1f'));
        let ver = r.u()?; if ver != SNAPSHOT_VERSION && ver != SNAPSHOT_V6 && ver != SNAPSHOT_V5 && ver != SNAPSHOT_V4 && ver != SNAPSHOT_V3 && ver != SNAPSHOT_V2 { return None; }
        let mut c = Core::new();
        c.cfg = Cfg { start: r.s()?, command: r.s()?, end: r.s()?, cancel: r.s()?, zh: r.list(|r| Some((r.s()?, r.s()?)))?, chinese_ui: r.b()?, autoplay: r.b()?, switch_confirm: r.b()?, long_silence_ms: r.u()? };
        c.topics = r.list(r_topic)?; c.all_threads = r.list(r_topic)?;
        let (has, id, text) = (r.b()?, r.u()?, r.s()?); c.last_final = has.then_some((id, text));
        c.on = r.b()?; c.dictating = r.b()?; c.playing = r.b()?; c.content = r.b()?; c.resume_pending = r.b()?; c.user_held = r.b()?; c.suspended = r.b()?; c.voice_switch = r.o()?; c.switching = r.b()?; c.want_play = r.b()?;
        c.mode = match r.u()? { 1 => Mode::Input, 2 => Mode::Command, _ => Mode::Standby };
        if r.b()? { c.s = Some(r_session(&mut r)?); }
        if r.b()? { c.choice = Some(Choice { names: r.list(|r| r.s())?, confirm: r.b()?, tries: 0 }); }
        let (sug, has) = (r.s()?, r.b()?); c.suggest = has.then_some(sug); c.hinted = r.b()?;
        c.next_id = r.u()?; c.urgent = r.list(|r| r.s())?; c.last_urgent = r.o()?;
        for i in 0..match ver { SNAPSHOT_V2 => 6, SNAPSHOT_V3 => 7, _ => 8 } { c.armed[i] = r.b()?; c.armed_at[i] = r.u()?; c.armed_ms[i] = r.u()?; }
        c.pending = r.list(|r| Some((r.u()?, r.u()?)))?.into_iter().collect();
        c.clipped = r.list(|r| r.u())?.into_iter().collect();
        c.max_utt = r.u()?; c.floor_utt = r.u()?; c.done_cmd = r.list(|r| r.u())?; c.cur_thread = r.s()?;
        let (has, a, b) = (r.b()?, r.u()?, r.u()?); c.closed = has.then_some((a, b as usize)); c.cur_utt = r.u()?; c.cur_ntok = r.u()? as usize;
        c.last_speech_ms = r.u()?; c.empty_closed_at = r.o()?; c.last_reply = (r.s()?, r.u()?); for i in 0..4 { c.kw_ms[i] = r.o()?; }
        let saved_now = r.u()?; c.n_opened = r.u()?; c.want_wait = r.b()?; c.arrived = r.b()?; c.empty_run = r.u()? as u32;
        c.held_late = r.list(|r| { let (u, t, fin, has, a, b, d) = (r.u()?, r.s()?, r.b()?, r.b()?, r.u()?, r.f()?, r.f()?); Some((u, t, fin, has.then_some((a, b, d)))) })?;
        if ver != SNAPSHOT_V2 { c.play_tries = r.u()? as u8; c.mic_lost = r.b().unwrap_or(false); }
        if ver >= SNAPSHOT_V4 {
            let (has, a, b, d) = (r.b()?, r.u()?, r.u()?, r.u()?); c.replace = has.then_some((a, b, d as u32));
            let (has, a, b) = (r.b()?, r.u()?, r.u()?); c.resume_at = has.then_some((a, b as u32));
            let (has, a, b, d) = (r.b()?, r.u()?, r.u()?, r.u()?); c.last_arrival = has.then_some((a, b, d));
        }
        if ver >= SNAPSHOT_V5 {
            c.loading_since = r.o()?; c.offline = r.b()?; c.lost_said = r.b()?; c.conn_note = match r.u()? { 1 => Some(true), 2 => Some(false), _ => None };
            c.armed[8] = r.b()?; c.armed_at[8] = r.u()?; c.armed_ms[8] = r.u()?;
            let (has, t, again) = (r.b()?, r.s()?, r.b()?); c.cur_notice = has.then_some((Prompt::Notice(t), again));
            c.notices_again = r.list(|r| r.s())?.into_iter().map(Prompt::Notice).collect(); c.retold = r.list(|r| r.s())?.into_iter().map(Prompt::Notice).collect(); c.last_interrupt = r.o()?; let (has, n, t) = (r.b()?, r.s()?, r.u()?); c.cur_announce = has.then_some((n, t)); let (n, has) = (r.s()?, r.b()?); c.announce_after = has.then_some(n);
        }
        if ver >= SNAPSHOT_V6 && r.b()? {
            let (kw, utt, n, denied) = (KWS.get(r.u()? as usize).copied()?, r.u()?, r.u()?, r.b()?);
            let undo = if r.b()? { Some((r_session(&mut r)?, u_mode(r.u()?), r.u()?)) } else { None };
            let held = r.list(|r| Some((r.u()?, r.s()?)))?;
            c.check = Some(KwCheck { kw, utt, n, denied, undo, held });
        }
        let restored = if ver >= SNAPSHOT_V6 { r.o()? } else { None };
        if ver >= SNAPSHOT_VERSION {
            let mut x = [0u64; 10]; for v in x.iter_mut() { *v = r.u()?; }
            c.ledger = Ledger { n: x[0], open: x[1] != 0, lineage: x[2], verifying: x[3] != 0, restored: x[4] != 0, sent_hi: x[5], cancelled: x[6] != 0, cancelled_lineage: x[7], cancelled_at: x[8] };
            c.last_reply_utt = x[9];
        } else {
            // an older snapshot: the ledger as the session stands (nothing of the open or cancelled reply was sent); the last reply's utterance unknown, so every one counts as a replay (the old rule)
            let n = c.n_opened.max(1); let open = c.s.is_some();
            let cancelled = c.check.as_ref().is_some_and(|k| k.undo.is_some()) && !open;
            c.ledger = Ledger { n, open, lineage: n, verifying: c.s.as_ref().is_some_and(|s| s.verifying), restored: open && restored == Some(c.n_opened), sent_hi: 0, cancelled, cancelled_lineage: n, cancelled_at: n };
            c.n_opened = n.max(c.n_opened); c.last_reply_utt = c.max_utt;
        }
        if ver >= SNAPSHOT_VERSION {
            if let Some(to) = r.s() { if let Some(s) = &mut c.s { s.to = to; } }
            c.hand_late = r.list(|r| Some((r.u()?, r.u()? as usize, c.cur_thread.clone()))).unwrap_or_default();
            if let (Some(u), Some(t), Some(at)) = (r.u(), r.s(), r.u()) { c.cmd_heard = (u, t, at); }
            if let Some(u) = r.o() { c.start_utt = u; }
            c.ntok_at = r.list(|r| Some((r.u()?, r.u()? as usize))).unwrap_or_default();
            if let (Some(u), Some(t)) = (r.u(), r.o()) { (c.word_done_utt, c.spotted_ms) = (u, t); }
            c.midway = r.b().unwrap_or(false);
            if r.b().unwrap_or(false) { c.lost = Some(Lost { s: r_session(&mut r)?, wait: r.list(|r| Some((r.u()?, r.u()? as usize)))?, back: r.o()? }); }
            c.restore_utt = r.o().flatten();
            c.name_due = r.b().unwrap_or(false);
            if let (Some(true), Some(at), Some(newest), Some(heard)) = (r.b(), r.u(), r.u(), r.b()) { c.cmd_end = Some((at, newest, heard)); }
            c.late = r.list(|r| Some(Late { s: r_session(r)?, to: r.s()?, wait: r.list(|r| r.u())?, at: r.u()? })).unwrap_or_default();
            c.end_misheard = r.b().unwrap_or(false);
            r.list(|r| r.s());
            let tries = r.u(); if let (Some(c), Some(n)) = (&mut c.choice, tries) { c.tries = n as u8; }
            c.unheard = r.list(|r| r.u()).unwrap_or_default();
            if let Some(topics) = r.list(|r| r.s()) {
                for (h, to) in c.hand_late.iter_mut().zip(topics) { h.2 = to; }
            }
            c.before = r.s().unwrap_or_default();
            if let (Some(true), Some(u), Some(n)) = (r.b(), r.u(), r.u()) { c.jumped = Some((u, n as i64)); }
        }
        // a damaged snapshot whose ledger breaks its invariant is refused (the caller keeps a fresh core)
        let l = &c.ledger;
        if !(l.sent_hi <= l.n && (!l.open || (l.sent_hi < l.lineage && l.lineage <= l.n)) && (!l.cancelled || (l.sent_hi < l.cancelled_lineage && l.cancelled_lineage <= l.cancelled_at && l.cancelled_at <= l.n)) && (l.open || (!l.verifying && !l.restored)) && !(l.open && l.cancelled)) { return None; }
        if l.open != c.s.is_some() { return None; }
        // the clock of the next shell is not the old one's: times kept in the state move by the difference, so "3 s ago" stays 3 s ago
        let shift = now as i64 - saved_now as i64;
        let mv = |t: u64| (t as i64 + shift).max(0) as u64;
        c.now = now;
        for t in c.pending.values_mut() { *t = mv(*t); }
        for x in c.ntok_at.iter_mut() { x.0 = mv(x.0); }
        c.cmd_end = c.cmd_end.map(|(at, u, h)| (mv(at), u, h)); for l in &mut c.late { l.at = mv(l.at); }
        c.loading_since = c.loading_since.map(mv); c.last_interrupt = c.last_interrupt.map(mv); c.cur_announce = c.cur_announce.map(|(n, t)| (n, mv(t))); c.last_speech_ms = mv(c.last_speech_ms); c.cmd_heard.2 = mv(c.cmd_heard.2); c.last_urgent = c.last_urgent.map(mv); c.empty_closed_at = c.empty_closed_at.map(mv); c.spotted_ms = c.spotted_ms.map(mv); c.voice_switch = c.voice_switch.map(mv); c.last_arrival = c.last_arrival.map(|(a, b, t)| (a, b, mv(t))); c.last_reply.1 = mv(c.last_reply.1);
        for k in c.kw_ms.iter_mut() { *k = k.map(mv); }
        if let Some(s) = &mut c.s { s.verify_at = mv(s.verify_at); s.opened = mv(s.opened); }
        if let Some((s, _, _)) = c.check.as_mut().and_then(|k| k.undo.as_mut()) { s.verify_at = mv(s.verify_at); s.opened = mv(s.opened); }
        let mut acts = vec![];
        for (i, t) in TIMERS.iter().enumerate() {
            if !c.armed[i] { continue; }
            c.armed_at[i] = mv(c.armed_at[i]);
            acts.push(Act::StartTimer(*t, (c.armed_at[i] + c.armed_ms[i]).saturating_sub(now).max(1)));
        }
        Some((c, acts))
    }
}
