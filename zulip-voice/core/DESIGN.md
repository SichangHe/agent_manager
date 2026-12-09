# voice-core design: one pure core, thin shells
(authored by agents unless marked 🧑)

Status (2026-12-05): on `main`; there is no old code beside it. Decision by the human: everything but platform I/O moves into the core, in whatever order minimizes risk, with no shadow mode.
Done: voice control (`voice.rs`), the hold policy of nvim's player (`hold.rs`), the audio actor, the play machine, the outbox, the connection, the rate cap and utterance tracking of a streaming recognizer (`stream.rs`). The outgoing queue (`send.rs`, 2026-12-05) is one machine: draft, send, posted or refused or offline-retry, deduplicated by local id, one retry timer, order per thread, what survives a restart. Thread order and urgent redirect (`grammar.rs` `rank_threads`, `redirect_of`; event tag 18, `vs_threads`, `vs_redirect`, 2026-12-06) are the core's; the web and nvim send the raw list. Not yet moved (still in shells): which message plays next inside a thread (web `player.mjs`, nvim `player.lua`), `dictation.mjs` and `app.mjs` policy, the web relay's `service/relay.mjs`.

## What the human asked

- 🧑 Dec 2: "As I said before. Everything should be in the Rust core and call. Interfaces to use the web UI or NeoVim. I O and. Tools like S T T. The Rust core should also be. Mostly pure, so that we can hook it up into a simulation. environment to do simulation tests. And we can catch bugs that way,"
- 🧑 Nov 29: "Rust core design: the core sends actions over a channel that the shells carry out (e.g. after a chunk plays, move the cursor to its end)"
- 🧑 Nov 30: "Web + Neovim share almost all code; only I/O and 'tool use' (notifications, audio, UI) differ per shell, e.g. a generic notify action → web banner / Neovim notification"
- 🧑 Dec 1: "After switching. If autoplay is on, of course it should automatically play. I think there might be some. Overcomplicated logic inside your app that you can streamline"
- 🧑 (via the coordinator, Dec 2): "We should open a new branch and develop there. And as it's a rewrite, we should try to make it clean. And at the same time, we should keep the old branch and fix any bugs there." and "it clean."

## The one state machine

`voice::Core::step(event, now_ms) -> Vec<Act>`. Everything voice control decides is in it. The core has no I/O, no clock (each event carries `now`), no randomness, no threads. The web app (WASM) and nvim_zulip (native, LuaJIT FFI) load the same code through the same C ABI (`ffi.rs`, handles, `vs_*` functions; text crosses as pointer + length).

Inputs (`voice::Ev`), each with a time:
- `Keyword(Attention | Potato | Tornado | Tomato)`: the on-device spotter heard a control word
- `Onset{utt}`: speech began (utterance ids rise)
- `Partial{utt, text}`, `Final{utt, text, speech_ms, no_speech, logprob}`, `Failed{utt}`: transcripts of an utterance
- `ChunkStarted`, `ChunkEnded{more}`: reading progress
- `MessageArrived{here}`, `ThreadChanged{name, playable}`
- `Tap(SendDraft | TogglePause)`: the human did it by hand (key or tap)
- `TimerFired(t)`, `SoundDone(id)`
- `Config`, `Topics`, `VoiceOn`, `Dictating`

Outputs (`voice::Act`), in order:
- `Play`, `Pause`: reading
- `Sound{id, Earcon | Say(Prompt)}`, `StopSound`: the shell plays it and answers `SoundDone(id)`. The core serializes: one sound at a time, reading paused first
- `Draft(text)`: the dictated text so far (the shell puts it after the draft it had when the session opened)
- `Send(text)`, `SwitchThread`, `SwitchBack`, `SwitchNext`, `Navigate(nav)`, `UploadLog`
- `Notify(Prompt)`: generic notice (web banner / Neovim notification)
- `StartTimer(t, ms)`, `CancelTimer(t)`: the shell owns timers; a fired timer the core no longer wants is ignored
- `Flush`: cut the recording here and deliver it as a `Final`

Shells own: the microphone, recorder and speech spotter, the speech-to-text calls (and utterance ids), the speaker (earcon wave forms, spoken prompts, wording and language of each `Prompt`), the draft box or buffer, Zulip, timers. Shells do not decide anything about voice control.

## Rules that make the known bugs impossible

- One send per session: `send` takes the session; every later transcript with an utterance id at or below the high-water mark `floor_utt` (set at send and at cancel) is dropped. Partials with the end word, repeated finals and late finals cannot re-send
- Partials never run commands; a command line runs once, from its final transcript, once per utterance id
- The empty-session timer never closes a session while speech began and its transcript is not back (or speech was heard within 3 s). Speech starting within 3 s after an empty session closed is the reply, with or without the start word
- Every sound queues behind the one playing and behind reading's pause; a navigation or `Play` queued after its spoken confirmation runs only when the line is empty. Opening a session or a keyword hit drops all queued sounds
- After any thread change the core clears its hold; if autoplay is on and nothing holds, it plays. `resume`/`play` in command mode always emits `Play`
- Reading starts again by itself (`settle`) whenever: autoplay on, something to read, no session, no open question, not suspended, not held by `stop`/`pause`, no sound
- Reply text is cleaned in one place (`clean`): no start word at the head (also 二天神 and sound-alikes), no end word anywhere (also 草莓头), nothing from the command word on; a cancel word anywhere discards the reply; the same reply within 120 s is not sent twice

- Lost speech (2026-12-01, `lost_speech_report.md`), ported as rules: (1) a reply that ends ends only the words it used (`closed`): the words after an end word in the same utterance are a new utterance (a command, or a second reply); (3) a piece replaced by unrelated wording keeps the old wording (`stash`), dropped again if the later wording starts with it; (4) the start word in command mode with no command is a reply. (2), the anchor of a rolling recognizer window by a repeated phrase, is `stream.rs`; principle kept: when unsure, keep the text

- 🧑 standing rule (Dec 2): input (dictation) mode and command mode never switch into each other within a session. The mode is fixed when the session opens. POTATO in dictation, by keyword or in a transcript, is dropped (not a command, not text); the end word, silence or a finished command ends a command session; a start word with a reply inside a command session ends it and opens a new input session. Fuzz checks that no session ever changes mode

## Differences between web and nvim, resolved

Rule: take the web app's behavior unless a human quote contradicts it.
- Web has keyword-spotter command phrases and "skip count" waiting for the transcript; nvim has neither. Taken: core runs the final transcript only. The web's on-device skip wait (🧑 "I don't want the skip command to become slow") is not in the core yet; shells may still add it (see Open questions)
- Web ignores a transcript-only "potato" inside dictation; nvim switched to command mode mid-input (🧑 earlier complaint). Superseded by the standing rule above: the command word inside dictation is dropped
- Web needs the server keyword list (`r.kws`) to confirm a start word; nvim does not. Taken: the transcript must begin with the start word (or the on-device keyword already opened the session)
- "switch back": web matched the exact phrases; Whisper's variants failed. Taken: also fused (switchback, switchedback), `switched/which/twitch/swish back`, `go back`, `previous agent`
- Mode names, prompts: the shell renders `Prompt` in its language, so wording can still differ per shell, decisions cannot
- The first dictated piece used to wait for the keyword when the clip was a bare 'back': kept as navigation (see Open questions)

## Simulation

`tests/voice_sim.rs` wraps the core in a fake shell with timers, sounds that take time, reading and thread redirects, and checks on every action: never two sounds at once, never a sound over reading, `Play` never inside a command session, one send per session, no control word in a sent text. After the calm: no session open, reading not stuck held. Scenarios reproduce each bug of the week; `tests/traces/*.trace` replay excerpts of the real logs (`client.log`, web `vc` lines and nvim stream partials); seeded fuzzing (`SIM_RUNS`, `SIM_SEED`) throws random events and words (including the hearings) at it.

## Migration order

1. voice control (this step): `grammar.rs`, `voice.rs`, `ffi.rs`, shells wired
2. playback/reading: `play.rs` + `audio.rs` merged into the same event/action stream
3. thread list

## Open questions for the human

- (answered) A clipped "switch back" arrives as a bare `Back.`. 🧑 "Feed whatever comes right after." Done as: on the command word the core emits `CaptureFrom(end_ms)` (`end_ms` is in `Keyword`); a bare "back" stays navigation
- Chinese control words: the core replaces the exact characters of the configured word (spaces and punctuation between them tolerated); the web app also matched by pinyin (same syllables, other tones/characters). Not ported yet

## What each shell must provide for command capture

- Report each keyword with the time its word ended on the audio clock (`Keyword.end_ms`), not the time the hit arrived (the spotter reports up to ~0.5 s late)
- On `CaptureFrom(t)`: start the next command clip at `t`, from buffered audio, and keep feeding everything spoken after it until the utterance ends; the transcript goes to the core as one `Final`
- Web (`v2/recorder.mjs`): already keeps `REPLY_PREROLL_MS` = 2500 ms of audio in reply mode (`LISTEN_PREROLL_MS` 1200 ms otherwise; `EARLY_ONSET_MS` 60 ms only restarts the spotters). The shell must cut the clip at `t` from that ring buffer, not at the speech onset, and must have turned reply mode on before the hit, since the ring only fills then. 2500 ms covers a hit up to 2.5 s after the word
- nvim (`lua/zulip/voice.lua`): the pre-roll is `PREROLL_FRAMES = 12` frames, about 0.3 s: too short for a late hit. Needs a ring buffer of at least ~2.5 s kept while voice control is on, and the `kws:` events from wstt need the word's end time (today they carry arrival time only)

## Holds (`hold.rs`, 2026-12-05)

Who keeps the reading quiet and when it goes on is the core's: nvim's `player.lua` no longer keeps `held`, `holders`, `paused`, `moved` or the restart debounce.
Events (`hold_step` tags): `Hold(who)`, `Release(who)`, `Toggle` (the human's pause key), `Move` (speed or skip), `DebounceFired`, `Continue{playing}` ("resume"), `ReadStart`, `RunGone`, `Watch{actor_live, voice_live}`.
Actions, packed in one number: kill audio processes, save or clear the position, pause and silence, resume (go on, or play from the position moved to), start or cancel the 250 ms debounce, "nothing is playing" notice, holders released as stale.
The shell passes `!held` as `may_play` to `play.rs`, kills processes, and owns the debounce timer it is asked for; it decides nothing.
Rules: the last release resumes unless the human paused; a hold made with no reading waits for the next one, which inherits it; a stopped reading forgets its holds; a hold whose reason is gone for 2 s is released (🧑 2026-12-04 "switching agents makes playback pause").

## Boundary: what shells may do (2026-12-05)

A shell turns the world into events and carries out actions. It decides nothing about what happens next.
- Events in (`vs_step` tags): config 0, topics 1, voice on 2, dictating 3, keyword 4 (word, end time on the audio clock), onset 5, partial 6, final 7, failed 8, chunk started 9, chunk ended 10, message 11, thread 12, tap 13, timer 14, sound done 15, urgent 16, segment 17 (a committed recognizer segment with its start time on the audio clock), threads 18, log done 19, cue 20, waiting 21, announce 22. Hold events: see above. Play events: `play_step`.
- Actions out: play, pause, sound (earcon, prompt, announce, urgent, waiting), stop sound, capture from, log, flush, draft, send, switch thread/back/next, navigate, notify, upload log, start/cancel timer.
- A shell may: own the microphone, the keyword spotter and the recognizer (and number utterances), render prompts in its language, play audio, call Zulip, draw, run the timers the core asks for, and kill/start processes when told.
- A shell may not: keep its own copy of hold, pause, resume, autoplay, send-once or urgent-gating state; delay or reorder core actions; retry a send on its own.
- Known leftovers: see Status.

## Interruptions (matrix, 2026-12-05)

The human's speech wins at once, nothing is lost, nothing talks over them (`playtest/matrix`, `matrix_*` traces):
- every control word cuts every sound and prompt; a start or command word closes an open "Which agent?" and opens its session; the end word with nothing to end drops the question
- speech cuts spoken prompts and announces (not an urgent notice, which only a control word cuts, and which then plays again when the human is quiet); reading and the announce wait while the human speaks, except in a noisy room (two transcripts in a row without words), where only speech that began in the last 2 s counts
- a pause tap holds reading past any sound or session; the next tap lifts it
- the end word on an empty reply plays Cancel only
- a start or command word right after the end word sends the reply and opens its own session; speech that began after the end word does not join the reply (unless it carries the end word itself) and is heard as a new utterance
- the spotter's end word cuts the reply by audio time (`Segment` events) and drops a short foreign-script tail of an English reply
- a sentence heard in command mode becomes the start of a reply (input mode opens through Standby); a command with a side effect runs once per line
- after arriving on a thread the core logs why it reads or not (`autoplay: ...`)

## Utterances of a streaming recognizer (`stream.rs`, 2026-12-05)

nvim's `wstt record` reports the whole take so far again and again; the core says which words are new speech. The web has no such window (its recorder cuts clips), so only nvim uses it.
- Events (`st_step` tags): partial 0 (the whole take), commit 1 (segment `index`, text: it can no longer change), tick 2, done 3 (the reply of utterance `id` ended), seed 4 (a take already running, after a code reload: all of it counts as consumed). `st_busy`, `st_quiet_ms`, `st_id` read the state.
- Output: `u` records (`id`, `quiet`, text): the words said since the last quiet each time they change, then once with `quiet` when the speech stopped; `l` records are log lines.
- An utterance ends on a repeated partial or after `STALL_MS` (4 s) with no change; the shell owns the 250 ms tick.
- Without segments the new words are the take aligned to the last 80 words of the previous take by longest common subsequence (an anchor of one word far from the end, or one after which the take is mostly new, is not an anchor); with segments, by word position (committed segments are never searched).
- `tests/stream_traces/*.strace` are goldens recorded from the Lua tracker before the move, including 🧑 2026-12-04 "it ate my input and repeated my previous one" and 🧑 2026-12-04 "restart should not break the current session"; `tests/stream_golden.rs` replays them through the C ABI.

## The outgoing queue (`send.rs`, 2026-12-05)

Shells POST and report; they never retry, order, dedupe or time anything. Events and wire format: header of `send.rs` (`snd_step`). Per message the Verus-checked `outbox::step` decides; around it the core adds:
- dedupe by local id; with the guard flag (nvim's compose box) the same text to the same thread within 120 s is refused (🧑 2026-12-01 "the message got stuck in the input box ..."); a failed message is forgotten by the guard
- a later message of a thread never passes an earlier one that waits; other threads do not wait
- a post with no answer is checked before it is posted again (🧑 2026-12-04 "old messages are re-posted again and again"); the core matches the fetched newest messages (own, same text, written at most 60 s before sending)
- a refusal for good (HTTP 4xx but not 429) fails at once and only the human's retry moves it; a rate limit backs off 1.5 s doubling to 15 s; eight attempts without an answer fail, and the connection coming back retries them
- one timer: the action `timer` says when to send a tick; `persist` carries the records a shell keeps, `restore` takes them back (typed messages are checked first, voice replies are deduped by the relay)
Policy changes from unifying: the web's rejected messages (4xx) no longer retry eight times; the web's voice replies give up after eight attempts instead of twelve; nvim retries a message with no answer by backoff (1.5 to 15 s) instead of every 15 s.

## Switch order and warm-ups (2026-12-06)

- One order, the core's: the list the shell gives (`Topics`, the order the human sees: urgent unread, other unread, priority). "Switch next" goes to the first thread of it that is not the current one (🧑 "It should switch to the top of the list ... not the one after the agent on the list"); `SwitchNext(name)` says which (action `switch_next` carries the name as its first field; a shell that gets none, or the current thread's name because no thread change has been reported yet, takes the same rule itself). `Warm` prepares that thread first, then the one just left. Both shells send `Topics` before each thread change and follow the name.
- `Warm(names)` is for "Now on X" and for the first two chunks of each thread's first unread message, which the shell renders ahead from what it already knows (no fetch for it), one request at a time, only while nothing the human waits for is being rendered, and keeps in memory (web: 6 requests; nvim: 6 messages, through local wtts).
- Web: the player no longer waits for the service's pre-render before asking for a chunk's speech (it waited up to 2.5 s, polling every 250 ms, for a bundle nobody had asked for). Measured with `v2/test/switch-latency.mjs`, from the command's final to the first audio of the thread's message: 3404 ms before, 868-910 ms after (the spoken "Now on X" itself takes about 880 ms there and plays first; the gap between it and reading was 2520 ms, now 20 ms).

## Threads (2026-12-06)

- The shell sends every thread with unread count, priority, closed flag and urgent-channel flag (`Threads`, tag 18); the core orders them: unread urgent-channel threads, other unread, read; inside a group by priority (lower first, unset last), then newest first. A closed thread is listed only with unread messages or while shown. Tag 1 (`Topics`, shell-ordered) still works for released nvim
- `switch next` is the first thread of that list that is not the current one, so it reaches urgent threads; opening `urgent · X` goes to `X` when it exists (`vs_redirect`); the shell still marks the urgent thread read
- Reported: "after sending, reading skips forward and switches threads". The core never does (trace `send_then_reading_goes_on`); the web marked earlier messages read around an own reply, which was the cause of "sending marks everything read" (see the 2026-12-08 guarantee below)

## Mark-read policy (`reads.rs`, 2026-12-08)

The core decides what counts as read; shells send the Zulip `read` flag request for exactly the ids it returns (`rd_step`, tags at `ffi.rs`) and may batch or retry the request, never choose ids.
- reasons: `Heard` (played to its end, or nothing to play), `CursorPast` (nvim cursor below it; web: scrolled past), `Hand` (the mark button, "end of messages", urgent redirect), `Replacement`; each also reads every earlier unread message of its thread (forward only)
- 🧑 `Replacement` (the web's `inheritReadFromDeleted`): a new agent message with near-identical text (word-set Jaccard >= 0.8, words over 2 letters) within 10 s of a deleted read one in the same thread is read; also when it arrived before the deletion
- the shells register what they show (`Known`, `Arrived`, `Deleted`) and sync server changes (`ReadRemotely`, `Unmarked` after a failed request); the core keeps no timers
- left in the shells: batching and persistence of the flag queue (web `reads.mjs`, nvim `read_queue`), the web's own-message mark and its server-side watermark catch-up (`catchUpReadMark`, urgent-thread narrow call); nvim has no replacement rule

## Guarantees

Each invariant, and what fails when it breaks. Enforcement is Verus proof, sim check or trace; a guarantee not marked Verus is only sim/trace (Verus covers `mode.rs`, `sound.rs`, `outbox.rs`, `ratecap.rs`, `conn.rs`, `play.rs`; run in CI: `.github/workflows/voice-core-verus.yml`). The sim (`tests/voice_sim.rs`) checks the ones marked sim on every action of every scenario, trace and fuzz run (`SIM_RUNS=30000` passes, seed 6034 included: its old failure was the sim's own check flagging two random "this is a sentence" utterances as a replay; the check now requires that the words were not said again after the last send).
- Three modes, entered and left only via Standby, repeated moves idempotent: Verus (`mode.rs`, `step`, `idempotent`, `no_direct_switch`) + sim; sim "mode went X -> Y", "mode with session_open"
- One sound owner, never two audio streams: Verus for the slot (`sound.rs`: a start never replaces the playing sound, only its own `SoundDone` frees it; `voice.rs` changes `cur_sound` only through it) + sim for the queue and chunks: "two sounds at once"; `tests/audio_sim.rs` (a job plays or drops once); the queue drains at once when a control word cuts it (`interrupt`, traces `matrix_*`). Since 2026-12-06 the result of the log upload is a core event (`LogDone`, tag 19): a failure is a core `Say(LogFailed)` in that queue, not a shell prompt of its own; trace `guarantee_log_failure_is_said_in_the_one_queue`, fuzz throws `LogDone` at random. Still two queues (the core's `jobs` and the shells' audio actor `audio.rs`) and still shell-made sounds outside the core (web `player.earcon` calls in `app.mjs`, nvim `voice.earcon` in `notify.lua`, `conversation.lua`, `reload.lua`): they serialize in the actor, but the core does not know them. Since 2026-12-07 message chunks are core jobs too (`Job::Chunk`: the reading is the `Play` job of the same queue as sounds; a chunk the shell's player starts while a sound owns the line is paused in the same step and plays after it); sim: "a chunk plays over a sound" after every step, fuzz event "the player starts its next chunk by itself", test `chunk_started_over_a_sound_waits_in_the_queue`. The play machine (`play.rs`) still decides which clip loads and starts; the core decides only whether the line is free
- (2026-12-06, #531 #541) Every sound is a core job, in the one queue of `voice.rs`: earcons, prompts, notices, "Now on X", the log result (`Done` when sent, `LogFailed` when not), and what the shells used to play themselves: `Cue(earcon)` (tag 20: `updated`, `interrupted`, `disconnected`, `limited`, `nothing`, `error`, `notice`, `reload`, `tick`), `Announce(name)` (tag 22, a switch by hand) and `Waiting(on)` (tag 21, the loading ringback). Shells play what `sound` says, one at a time, answer `SoundDone`, and have no queue (web `player.mjs`, nvim `audio.lua`: the shells' audio actors, `audio.rs` and `au_*`, are no longer called; the symbols stay for released nvim). A cue is dropped while the human is in a session, speaks or dictates (it is logged). A cancel (a control word, speech) drains the queue at once. The waiting sound is the one sound that holds nothing: any other sound, speech or a session cuts it (`StopSound`), it comes back when the line is empty and the shell still waits. Message chunks stay the play machine's (`Play` and `Pause` come from the core after the sounds, and `ChunkStarted` while a sound is queued pauses reading again); they are not jobs of this queue, so "never two sounds at once" covers prompts, earcons and the waiting sound, and chunks are kept apart by the sim's "sound over reading" and "reading started over a sound". Sim: `fuzz_invariants` sends random cues and waiting; traces `cue_in_session_is_dropped`, `waiting_sound_is_a_core_job`, `announce_by_hand_is_core_sound`; web `unit.mjs`; nvim `tests/one_sound.lua`. A shell with a core from before this (no `vs_owns_sounds`) plays its sounds at once as it did.
- (2026-12-06, #579) Keep-alive: the session's beat (`PulseInput`, `PulseCommand`, every 5 s of an open session, also while the human speaks) and the waiting sound. The core did not change since 2026-12-02 (`763d9a4`: a beat suppressed during speech); the web scenario `keepAliveBeatsWhileSpeaking`, the matrix cell `pulse/tap` and a nvim run (command mode: `pulseCommand` 5.0 s after the command word) all still play it, so no code path was found that stops it. What could stop it was in the shells' own queue: the loading ringback sat in the same actor as the beats (nvim for up to 40 s), so a beat waited behind it. Now both are jobs of the core's queue and the sim checks "in an open session with nothing playing, a beat comes at least every 9 s" (`BEAT_GAP_MS`) on every step of every run; trace `keepalive_pulses_continue_after_a_cue`. If it still goes missing on a device, the log line `earcon pulse_input` (web: `earcon pulseInput`) says whether the core asked for it.
- (2026-12-06, #537) Live swap: `Core::save` and `Core::load` (`vs_save`, `vs_load`): configuration, thread list, the open session and question, what was heard and done, timers with what remained. Not kept: sounds queued or playing, the actions not yet taken, the last reason logged for reading. Sim: after every step the saved state loads back whole, and `fuzz_swap_changes_nothing` replaces the core by its restored copy at every quiet moment of 4000 runs: the actions are the same. Found by it: a stale `gate_since` let a later reading start over speech.
- The agent shown is the agent a reply goes to: a thread change with a reply open shows the draft again (`on_thread`), so the shell moves it into the box of the thread now shown; sim "reply drafted in X but sent while Y is shown"; trace `guarantee_reply_follows_the_thread_shown`; nvim `act.draft` and `act.send` follow the shown conversation (`follow_shown`), test in `tests/core_voice.lua`. The sim cannot make the old behavior fail alone: the core always redraws before it sends, so the bug was the shell's box bound when the reply opened
- Load never hangs: a load nobody answers for `LOAD_STALL_MS` (45 s) becomes an error that retries (`play.rs`), so a web clip whose URL fetch or render never returns (after 'clip expired') cannot leave the player `Loading` forever; `tests/play_sim.rs` `unanswered_load_recovers`
- Mishearings the human relied on keep working: `Poor.`/`Pour.` alone and `potatoes`, `potato`'s other hearings, and the start word `pause`'s `paws`, `pulse`, ... (`COMMAND_ALIASES`, `START_ALIASES` in `grammar.rs`); traces `mishear_*`
- No message audio while a prompt plays: sim "sound over reading", "reading started over a sound"; trace `switch_prompt_blocks_message_audio`
- One urgent notice per burst: sim "a second urgent notice inside the burst gap"; trace `urgent_burst_gives_one_notice`
- Idempotent commands: sim + trace (not Verus: the text-level `last_final` rule is in unverified `voice.rs`; only mode moves are proved idempotent): delivers about one final in six twice and fails on any repeated Send, switch, navigation or log upload; the same final straight after itself is ignored (`last_final`); traces `nvim_2026-12-05_1933_same_command_twice_in_one_line`, `final_with_start_and_chinese_end_word_ends_in_one_delivery`
- A switch never plays the command earcon (a command word that opens its own session right after the switch, in the same event, has that session's earcon: seed 10307, `CaptureFrom` ends the check): sim "a switch played the command earcon"; traces `switch_then_late_command_keyword_has_no_command_earcon`, `switch_has_no_command_earcon`, `end_word_then_switch_in_one_line_has_no_command_earcon`
- The end word never reaches a sent message: sim "control word in the sent text", "start word in the sent text"; traces `timeout_is_not_the_end_word`, `legacy_misheard_custom_end_word_is_stripped`, `legacy_command_word_inside_reply_is_dropped`
- The end word never reaches a sent message in another script: when the spotter heard it, a short trailing run of a script that appears nowhere else in the reply (`drop_foreign_tail`: Han up to 4 letters, Thai up to 12, one Latin word; after 2 Latin words or 4 Han/Thai letters) is not the reply, punctuation around it included; a reply wholly in one script (real Chinese dictation) is kept, `tomatoes`/`tomatos` count as the end word. Sim: "Thai script in the sent text", test `end_word_in_another_script_is_not_sent`; traces `web_2026-12-06_*`. Missed before: Thai was not looked at, and any punctuation after the Han tail (`西红柿。`) ended the tail
- The thread a redirect lands on is the one rendered ahead (`Warm` applies `redirect`): trace `warm_renders_the_redirect_target`
- No replay of already-played chunks: `tests/play_sim.rs` (items end once each, in order); sim "a reply starts with the tail of the one before it" for replies
- Thread order is one: traces `thread_order_urgent_unread_priority_newest`, `thread_closed_hidden_unless_unread_or_shown`, `thread_switch_next_reaches_urgent`; nvim `tests/threads_order.lua`, `tests/warm_order.lua`
- Sending never moves reading: trace `send_then_reading_goes_on`
- (2026-12-08) Sending never marks unread messages read; only reading or hearing them, cursor-past, or an explicit mark, does. Enforced in the core: Verus (`marks.rs`, `allowed`: sending, an arrival and a failed mark never pass the gate; `reads.rs` marks only through it) + sim (`tests/reads_sim.rs`: random hearing, cursor, hand, send, arrival, deletion, failure; any mark must come from a reason and reach only earlier unread messages of the same thread). Older text: "Sending a message now marks everything read": the web app marked every unread message before the human's own reply read, in that thread and in all others (`markReadBeforeOwnReplies`, the reply rule of 2026-11-28/29, and on each thread load); removed. The core has no read policy: shells mark read, each only what was played or marked by hand. nvim marks only what the cursor passed or reading reached (test `tests/send_marks_nothing.lua`); web scenario `replyMarksNothingRead`
- (2026-12-07) Reading never stays stuck: every `Play` (and `Navigate`) is answered by `ChunkStarted` within `PLAY_ACK_MS` (3 s, `Timer::PlayAck`, id 6, kept across sessions) or the core says reading is off (`playing` false, log `play: no chunk started`), and with something to read and nobody holding it asks again, up to `PLAY_TRIES` (3); "resume" always asks, also while the core believes a reading plays. Found by the nvim log of 2026-12-07 16:47: after a voice switch, "resume" said "playing" and asked `Play`, nvim had nothing loaded to continue and started nothing, so the core stayed on "already reading" (and `may_speak` stayed false). nvim `act.play` now reads the thread's unread messages when there is nothing to continue (`conversation.read_unread`); the web already answered an unstarted `Play` with `ChunkEnded` after 600 ms. Sim "the core believes a reading plays, the shell plays nothing" (a shell that ignores a `Play` is `deaf`); tests `play_the_shell_cannot_start_is_asked_again`, `resume_always_asks`; trace `nvim_2026-12-07_resume_after_voice_switch_play_not_carried_out`. Snapshot version 3 (7 timers, `play_tries`); version 2 still loads.
- Noise never holds reading longer than its own speech: the recorder tells the core when it cuts a clip (`ClipEnd`, tag 23; web `transcribe`), and from then on that utterance no longer counts as the human speaking, whatever its transcript takes (~1.5 s each; before, a run of short noise clips held reading 16.3 s in the 2026-12-06 web log, now 1.3 s: the first speech's length). New speech (`Onset`) holds again, so a human who really speaks is never talked over. Sim: "reading held for speech whose clip was already cut" on every step; trace `guarantee_noise_clips_hold_reading_no_longer_than_their_speech`. A shell that never sends `ClipEnd` keeps the old behavior. nvim sends it (2026-12-07) when the `wstt record` stderr parser reports a committed `seg:` line (`stream.lua` `on_clip_end`, `handsfree.clip_end`; test `tests/clip_end.lua`), for the stream's current utterance and only after its onset was sent. The save/restore snapshot is version 2 (it holds the cut clips).
- (2026-12-08) Voice control never turns off by itself: only `VoiceOn(false)` (the human's command) changes it; a recorder that ends or goes deaf is `MicLost { reason }` (tag 24, `vs_mic_events`): voice stays on, the human hears the reason once (`Prompt::MicLost`, a repeat of the same loss is silent), the shell restarts the recorder with a growing delay and says `MicBack` (tag 25, a Ready earcon) when it hears again. Cause in the nvim log: the 10 s deaf-stream guard ran `wstt quit` and started `wstt record` at once, the old serve was still closing, the new record failed, and a failed recorder meant "voice off". Sim: "voice control changed without VoiceOn" (the fuzz injects losses and recoveries), the state save keeps the loss (`play_tries` then `mic_lost` at the end of the snapshot); trace `nvim_2026-12-08_mic_lost_keeps_voice_on`; nvim `tests/mic_lost.lua`.
- (2026-12-08) A chunk is never cut short unless the human interrupted it or a guaranteed preemption applies (a sound's queue slot, a deleted message). The nvim log: an agent replaced its message by deleting it and posting the new text, and the delete stopped the speech for good. The shell now waits `REPLACE_WAIT_MS` (4 s) for a message of the same sender in the same thread and reads it from the chunk reached (as far as both texts agree), else goes on with the messages after the deleted one (nvim `conversation.lua` `await_replacement`; `tests/amh_replace.lua`). Moved into the core on 2026-12-08 (below): the shells do not decide it.
- (2026-12-08) A deleted message never leaves reading silent while unread messages remain. The human's rule: all behavior lives in the core. Identity the core got: `MessageArrived { here, id, sender }` (tag 11, `b` id, `c` sender; 0 = unknown, old shells) and `MessageDeleted { id, sender, chunk }` (tag 26; `chunk`: the chunk of it being read, none when it was not being read; the shell already stopped its speech). The core waits `REPLACE_WAIT_MS` (4 s, `Timer::Replace`, wire 7); no autoplay or resume starts meanwhile (`vs_state` bit 6, `replacing()`, tells a shell not to start its own). A message of the same sender, newer id, in the thread shown: action `read_from id chunk` (once; the shell clamps the chunk to the message's last), through the same queue and holds as any reading (a session, typing, a pause tap or a sound delays it; it is not lost). No such message in time: `Play`, as for any resume (the shell reads on with what comes after, or nothing). A thread change forgets the wait. `vs_replaces()` is 1 in libraries that do this; a shell with an older library sends none of it and keeps `player.stop()`. The snapshot is version 4 (version 3 still loads); a deletion finds a replacement that arrived up to 4 s before it (`last_arrival`). Sim: "a deleted message left reading silent" on every step (calm time only, 4.5 s), fuzz events delete the message being read with the replacement at 0 to 6 s or never; traces `guarantee_deleted_message_*`; `tests/voice_ffi.rs`. The playtest matrix (`playtest/matrix/gen.mjs`, 84 cells) is identical before and after. A message of another sender is no replacement: the human's own reply (or the local copy of it) arriving inside the 4 s never starts `read_from`; trace `guarantee_own_reply_after_a_deleted_message_is_not_its_replacement`, and the shell reports only deletions of others' messages.

Found by these checks and fixed: a voice off/on kept speech held after an end word, and the new take's send replayed it under restarted utterance ids, clearing a live "speaking" mark so an urgent notice played over the human (seed 13627; trace `voice_restart_drops_late_speech_held_from_the_old_take`; the nightly `.github/workflows/voice-core-fuzz.yml` runs `SIM_RUNS=30000`); a switch after an end word in the same line played the queued command earcon; a Chinese end word in an utterance that opened the reply was dropped, so the first delivery left the session open and the second sent (`zh_end_to_en`).
Verus 0.2026.03.17.a96bad0 re-run 2026-12-08: all proofs (53 with `sound.rs` and the `mode.rs` lemmas) pass; none had broken. `hold.rs` is not Verus-verified (plain Rust).
Not covered in the core yet: "the cursor follows playback, no message plays twice" (nvim `player.lua`: the core's `play.rs` guarantees items end once each, in order; the cursor and the resume position are shell state). Fixed in the shell: a resume restarted the chunk that had just ended (`M.last` held the chunk that began, not the next one); `player.position_after`, nvim `tests/position_after.lua`.

## nvim legacy tests (2026-12-06)

`handsfree_legacy.lua` (the fallback for a core without `vs_new`) and its tests are gone. Kept as traces: misheard custom end word, `over` is plain text, command word inside a reply, same keyword twice, cancel word in one breath. Ported back on 2026-12-06 (they were dead): the legacy-only mishearings `Poor.` for the command word, and start-word sound-alikes of a configured word `pause` (`paws`, `pulse`).


## nvim on-device keyword spotting (#538, 2026-12-06)

Finding: it exists. works-stt (`SichangHe/works-stt`, `Sources/WSTTCore/KWS/`) runs the web app's model in `wstt record`: sherpa-onnx streaming zipformer, English, 3.3M parameters, int8, 18 MB, cached in `~/.cache/wstt/kws`; the web's keyword lines (`ATTENTION`, `POTATO :2.0 #0.15`, `TOMATO`, `TORNADO`), threshold 0.25, the same automatic gain (up to 12x) and speech-onset detector. It prints `kws: WORD t=SECONDS` on stderr (audio clock); nvim's `stream.lua` parses it and `handsfree.kws` sends it to the core as a keyword event with the word's end time (`voice.kws = true` by default). Nothing has to be built for the macOS side: no sidecar, no second model, no second microphone reader (a second reader would fight `wstt record` for the device).
Why it may not feel instant or sensitive: (1) an older `wstt` prints no `kws:` lines (nvim then falls back to the partials, 1.5 s apart); (2) only the four built-in words are spotted, so a configured start or end word other than `attention`/`tomato` is heard by the transcript only; (3) no Chinese model (the web loads the wenetspeech one); (4) there was no test of the line format (`tests/kws.lua` now).
Plan, in order: (a) nvim logs at the start of a take which `wstt` it runs and, after the first take, whether any `kws:` line or `seg:` line arrived (a `wstt` that prints `seg:` but never `kws:` is too old); (b) custom words: `wstt record --keywords FILE` takes lines `PIECES [:boost] [#threshold] @TAG`; the pieces are the model's BPE tokens, which the web makes with `v2/bpe.mjs` and the model's `bpe.model`; add `wstt kws-encode WORD...` (prints the lines) and have nvim write the file from `config.voice.*_word`; (c) Chinese: `wstt` loads the wenetspeech model beside the English one and takes the tokens from `v2/text.mjs` (`zhKwsTokens`); (d) measure on the Mac: latency of the line against the transcript, and CPU of `wstt record` with and without `--no-kws`. Not done here: this machine is Linux with no `wstt`, and (b) to (d) change works-stt, a repository this task does not own.

## Behavior still in the shells (2026-12-07)

Read: web `player.mjs`, `app.mjs`, `dictation.mjs`, `service/relay.mjs`; nvim `player.lua`, `conversation.lua`, `voice.lua`. Not moved, with the reason:
- Which message plays next inside a thread, and the cursor (web `player.mjs`, nvim `player.lua`): the order is tied to each shell's buffers and DOM, and a move needs a new item model in `play.rs` (Verus now runs in CI to re-prove it)
- Resume position policy (web `HEARD_FRACTION` 0.8, `RESUME_BACKUP_MS` 2 s): pure, but it sits inside `play.rs`'s Verus-checked `Pause{done}`; changing it needs the proof re-run, and nvim has no such rule
- Batch sizes and prefetch depth for speech requests (`BATCH_CHUNKS`, `AHEAD`, `WARM_*`): tuned to each shell's request budget and cache, not voice behavior
- `dictation.mjs` and `app.mjs` policy (when dictation opens, draft box rules): tied to the web DOM and focus; the core only gets `Dictating`
- `service/relay.mjs` (the web voice relay): server side, outside the shells' event loop
- Whisper and Zulip calls, timers, retries of fetches: platform I/O by the rule above
