# Bugs the human reported
(authored by agents unless marked 🧑)

Each entry: symptom (human's words), date, cause, fix, what keeps it fixed.

## A cancelled reply could not come back (🧑 2026-12-23)
- wish: 🧑 "if I say the cancel word. By mistake, I want to save what I just said earlier. So we need a command to restore previous input."
- the command "restore" (or "undo") opens the last cancelled reply again (`Lost`, `restore` in voice.rs), with the words still being transcribed when the cancel came
- found on the way (nvim): a reply that opened out of command mode in one step had no box and was dropped, also a sentence said in command mode; e2e `sentence_in_command_mode_is_posted`
- kept working by: core `restore_*`, "restore" among the fuzz words, web scenario `restoreBringsACancelledReplyBack`, nvim e2e `restore_brings_a_cancelled_reply_back`

## Reading starts when an input ends, although autoplay is off (🧑 2026-12-23)
- symptom: 🧑 "if I have auto play off and voice control on, it still plays. Okay. When I exit input mode, automatically." (web log 05:10:04-05:11:14: nothing was being read when the input opened)
- cause 1: a touch on a message during the input queued it silently (only the play button was refused then); it is what the log's 05:10:25 fits, though touches were not logged
- cause 2: `open_as` took "this thread has something to read" for a reading the input interrupted and set `resume_pending`, which overrides autoplay off in `settle`
- fix: a feed tap during an input is refused as the play button is (`tap.rs`), and taps and skips are logged; with autoplay off only a reading that had started comes back: one playing, or between two chunks (`midway`)
- kept fixed by: core `a_feed_tap_during_input_starts_nothing`, web scenario `inputStartsNoReadingWithAutoplayOff`, core `an_input_starts_no_reading_with_autoplay_off`, `an_interrupted_reading_goes_on_with_autoplay_off`

## web: a message is read twice (found while recording the app, 2026-12-23)
- symptom: the first agent message to arrive was read twice in full, 4 of 4 recordings
- cause: voice control on, thread idle, microphone quiet: the core starts the reading while it is told of the message; the page then saw a reading and appended the same message to it
- fix: the page appends only a message that is not queued yet (nvim already did)
- kept fixed by: web scenario `firstMessageIsReadOnce`

## Start and command words not instant (🧑 2026-12-22)
- symptom: 🧑 "Also, the command and input start word no longer feel. Instantaneous, like they did a few days back. I can see now. That the NeoVim plugin recognizes the command start word and doesn't enter the. Command mode for another second."
- cause: the on-device spotter misses some words (nvim logs: 6 of 10 command words on Dec 14, 7 of 20 on Dec 22); standby then acted on the utterance's final only, seconds later. No code change was found that made it worse
- fix: a partial whose first word is the start or command word acts as a spotter hit, once per utterance (`on_missed_word`). Was in nvim's `handsfree.lua` `on_text` (nvim_zulip 044a468, 5474364) since 2026-12-22, now in the core for every shell
- limits: the web sends no partials in standby, so there a missed word still waits for its clip's transcript; how soon a partial comes is the recognizer's
- kept fixed by: core `missed_word_opens_its_mode_at_the_first_partial`, `a_word_that_acted_does_not_act_again`; nvim `tests/kws_partial.lua` (at most 50 ms)
- deployment: core released 2026-12-23 00:46 UTC, web v2.0-7da9c0116b (no ABI change; an older snapshot still loads)

## web: a switch by hand said no "Now on X" (🧑 2026-12-18)
- symptom: 🧑 "Currently, on the web app. Switching agent does not play any notification sound that says. Now, at something something agent anymore. This is a regression" (log 2026-12-19 00:41:44: the switch to m1_terminal_viz, no `sound N: announce`)
- cause: 32317e0 (2026-12-01) moved "Now on X" into the core: `on_thread` announces only a voice switch, and a switch by hand only when the shell sends `Announce` (tag 22, added for nvim in e10c92a). The web's `announceSwitch` sent only the thread change, so every tap, key, search, next/previous button or urgent pop-up switch was silent (before 32317e0 the web said "Now on X" for any switch with voice control on). Voice switches still announced (not changed today; web scenario `voiceSwitchSaysNowOn`)
- fix: web `announceSwitch` sends `Announce` after the change for every switch; the core says an announce once (`Ev::Announce` of a thread whose announce is playing or queued is the same one, so a voice switch is not said twice) and not with voice control off; a stopped announce no longer counts as playing
- kept fixed by: web scenario `handSwitchSaysNowOn` (fails before the fix), core `announce_told_for_every_switch_is_said_once`
- deployment: pending web deploy (core and shell in one build; no ABI change)

## The same words said again in a new reply were dropped (found by the reply specs, 2026-12-18)
- symptom (not reported): a reply dictated within 120 s of an earlier one with the same words ("Yes." to two questions, also in two threads) was not sent: the empty tone, the draft cleared
- cause: `send_reply` dropped any reply equal to the last one within `DUP_MS`, a guard meant for a repeated delivery of the utterance already sent (🧑 "reply sent 3-4 times per utterance")
- fix: the guard holds back only a replay (no word from an utterance newer than the last send); the decision is the Verus-checked `reply::step` (R3 "never drop dictated words")
- kept fixed by: core `cancel_and_duplicates` (amended: both go), `same_final_replayed_into_a_new_session_is_not_sent_again`; Verus `reply.rs`
- deployment: pending voice-core release (no ABI change; snapshot version 7, older snapshots still load)

## "Now on X" lost when the change to X reached the core after it (found by the simulation, 2026-12-18)
- symptom: as the 2026-12-15 entry below, for any shell that sends the announce of a switch by hand before the thread change (nvim fixed its order; the core still dropped it)
- cause: `on_thread` cut every sound, also the announce of the thread being changed to
- fix: the change to X keeps an announce of X that is playing or waiting; it is said after the change
- kept fixed by: core `fuzz_hand_switch_announce_in_either_order` (fails before the fix, seed 1)
- deployment: pending voice-core release (no ABI change)

## nvim: a chunk the core paused and resumed between two polls played on unknown to the core (found by the simulation, 2026-12-18)
- symptom (not reported; the class of nvim_zulip 54390bc): reading that "pause" or a prompt cannot stop
- cause: `handsfree.watch` remembered what the poll saw before the core's answer; when the core paused the reading (a sound took the line) and played it again before the next poll, the poll saw "playing" both times and reported nothing, so the core's `Play` was never answered: after `PLAY_ACK_MS` it believed nothing played while the reading went on
- also: a `Play` while the player already played (the human's second pause tap) was never answered for the same reason
- fix: nvim `act.pause`, `act.play`, `act.read_from`, `act.navigate` and a reported deletion make the reading unknown to the core (`was_playing = false`): the next poll that sees it play reports a start
- also in the core (seed 8754): a start the shell reports late, of a reading that began before a session opened, was put in the line and played inside the command session; now it is paused and goes on after the session
- kept fixed by: core `fuzz_polling_shell` (the fixed rule, 30000 seeds), `old_polls_miss_a_reading_and_are_caught` (the rule as it was fails); nvim tests/all.sh, tests/e2e/all.sh
- deployment: pending plugin update and voice-core release (no ABI change)

## nvim: opening a thread while a sound played could lose "Now on X" (found by an agent, 2026-12-15)
- symptom: nvim e2e `urgent_thread_opens_the_agent_thread` (unmasked once the e2e lid was open): "Now on beta" never said, "There is nothing new to play here." instead; 3 of 4 runs on the M1
- cause: nvim told the core of one switch in two messages from two places: the announce from the load (`decide_playback` -> `handsfree.announce`) and the thread change from a 100 ms poll (`watch`). When the poll came second, the core's thread change interrupted every sound and dropped the queued announce (and the voice-on start tone)
- fix: `handsfree.announce` tells the core the thread change first (`sync_thread`), so the order is always thread change, then announce
- kept fixed by: nvim e2e `urgent_thread_opens_the_agent_thread` (8/8 after; 1 of 4 before)
- deployment: pending plugin update (no core change)

## Web scenarios never started reading in Chromium on macOS (found by an agent, 2026-12-15)
- symptom: web scenarios `pauseSuspendsEverythingUntilCommandResume`, `dailyUrgentWhileReading` timed out waiting for playing on the M1, every run (Linux CI green)
- cause: headless Chromium on macOS has no microphone permission, so `getUserMedia` never settles (on Linux it rejects at once). With the recorder's AudioContext open while it is pending, Chromium keeps every `<audio>` at HAVE_METADATA (no `canplay`); a bare page with an AudioContext and a pending getUserMedia does the same. Test environment, not app logic
- fix: the harness gives Chromium without `fakeMic` a host without a microphone (getUserMedia rejects with NotFoundError), as CI has
- kept fixed by: the two scenarios (5/5 each on the M1); the full Chromium suite passes
- open: in real Chrome on a Mac, reading may wait while the microphone permission prompt is unanswered (the recorder opens its AudioContext before asking); not changed (the order serves iOS's gesture rule)

## A send nobody answered never showed as failed (found by an agent, 2026-12-15)
- symptom: web scenario `sendTheRelayNeverAnswersEndsFailedWithRetry` failed on the M1 every run ("a send nobody answered never ended as failed"); the page log shows "out of time, failed (tap to retry)" and, milliseconds later, the send posting again
- cause: the core's send event 7 ("the connection is back") retries failed sends. The web sent it on every connection report while live (each poll and every 3 s), nvim on every sidebar refresh the server answered, so a failed send went back to "Sending..." at once: the human never saw it fail and never got its Retry button (and it retried for ever). Timing decided whether a test caught the short failed state
- fix: the web sends 7 only when the connection comes back from being down (`wasDown`); nvim only on the first answer after a failed refresh (or the first at start)
- kept fixed by: web scenario `sendTheRelayNeverAnswersEndsFailedWithRetry` (fails before the fix), nvim `tests/outbox_online.lua` (fails before the fix)
- deployment: pending web deploy and plugin update (no core change)

## nvim tests/pause_after_start.lua died of SIGPIPE at exit (found by an agent, 2026-12-15)
- symptom: `tests/all.sh` on the M1: "FAILED: tests/pause_after_start.lua (exit 141)" with no output, 11 of 12 runs; every check had passed
- cause: `os.exit` right after `player.stop()` killed the fake player; exiting before its exit was handled died of SIGPIPE. Test bug
- fix: the test waits a moment after the stop before exiting
- kept fixed by: nvim `tests/exit_after_stop.lua` (in `tests/all.sh`): 10 child nvims read, stop and exit at once, each must exit 0 (death by signal counted). It found that the same exit with the plugin's real exit hook is safe: the hook is now `require("zulip").leave`, which ends the speech engine first; without it, 10 of 10 died of SIGPIPE (2026-12-18)

## nvim e2e urgent scenarios depended on the host's laptop lid (found by an agent, 2026-12-15)
- symptom: nvim e2e `urgent_while_reading`, `urgent_while_dictating` failed on every run on the M1 (no notice beep, the thread never named); Linux CI green
- cause: the plugin skips urgent notices when the lid is closed (`notify.lid_closed`, `ioreg AppleClamshellState`); the M1 runs with its lid closed, so the test world inherited the host's lid. Test bug, not a plugin bug
- fix: the lid probe is the option `notify.lid_cmd`; the e2e world sets it to `tests/e2e/fake/lid` (open unless `E2E_LID_CLOSED`)
- kept fixed by: the two scenarios now run against the fake lid on every host

## nvim e2e relay_*_local_voice read the timeline before the prompt played (found by an agent, 2026-12-15)
- symptom: `relay_hung_local_voice`, `relay_refused_local_voice`: "the prompt plays within 2 s of the command: never", most runs on the M1
- cause: the check looked for the prompt's `play_start` the moment "Now on beta" was made by wtts; the play starts ~40 ms later. The next step ("pause") then cut the prompt. Test race
- fix: the scenario waits (within the same 2 s budget) for the prompt's `play_start`
- kept fixed by: the scenarios themselves (5/5 each on the M1)

## End tone lost when the spotter confirms the end word after the transcript (found by an agent, 2026-12-15)
- symptom (nvim e2e `end_word_kws_and_final`, `end_word_final_twice` on the M1, every run): after "... tomato" the reply was sent but no end tone played
- cause: the transcript carried the end word first, so the core sent the reply and queued the end tone behind the start tone still playing. A moment later the on-device spotter's TOMATO hit arrived with no session open, and every control word "cuts every sound" (`on_keyword` -> `interrupt`), so the queued end tone was dropped. On a faster machine the start tone had already ended and the end tone was playing (it was cut but still logged as started), so Linux CI passed
- fix: an end word acted on from the transcript stamps the spotter's TOMATO time (`kw_ms`), so its own hit within `SAME_KW_MS` is "the same word again" and stops only spoken prompts, never the end tone
- kept fixed by: core `end_word_spotted_after_the_transcript_keeps_the_end_tone` (fails before the fix); nvim e2e `end_word_kws_and_final`, `end_word_final_twice`
- deployment: pending voice-core release (no ABI change)

## A footer-only message keeps its thread first for "switch next"
- symptom: "I just have this problem on the web app. Where it switches to a thread. But since the final message just has a pending item change, it doesn't actually. Play it, and it also doesn't play any indicator sound of a finish. And if I switch to another agent and I do switch next, it always comes back to here."
- date: 2026-12-14
- cause: an amh message that is only a footer ("pending item created:" / "open items:" with bullets) has no speech chunks. On a voice switch the web told the core the thread had nothing to read (`ThreadChanged.playable` was "some unread message has chunks", nvim sends "any unread"), so after "Now on X" the core never asked for autoplay. The web's own autoplay try ran while the human was still speaking the command (`autoplay_gate`: speaking -> No, no retry) and nothing asked again. So `plan::autoplay`'s `mark_heard` for the chunkless message never ran: it stayed unread, the thread stayed first in `rank_threads`, and no end sound came
- fix: the web sends `playable` = any unread message from others (as nvim); the core then asks for reading after the announce; autoplay marks the chunkless message read (`Heard`) and, nothing to play, the web gives the end-of-messages beep (`QueueEnd`) instead of "nothing new"
- kept fixed by: web scenario `footerOnlyMessageIsReadOnSwitch` (fails before the fix: no end beep, message unread, "switch next" returns to the thread); core `switch_to_unread_with_nothing_to_say_still_asks_for_autoplay`, `autoplay_marks_an_unread_message_with_nothing_to_say_read`
- deployment: pending web deploy (no core ABI change)

## Reading past an unread message threw (found by an agent, 2026-12-12)
- symptom (not reported; found while moving the read state): on the web, starting a reading at a message with an earlier unread message (a tap on a later message, a skip, autoplay after a resume) left the highlight on the old message and the earlier messages unread; the log shows `unhandled: markRead is not defined`
- cause: 667d15e removed the web's `markRead` but `onItemStart` still called it; the ReferenceError stopped `onItemStart` before `nowMsgId` and the highlight were set. No test started a reading past an unread message
- fix (migration step 3, ABI 4): the rule lives in the core (`read.rs` `Started`); the web calls `reads.started(id)`; nvim calls it on every chunk start too
- kept fixed by: web scenario `tapOnALaterMessageReadsTheEarlierUnread` (fails before the fix), core `a_start_reads_the_earlier_unread_of_its_thread_only`, web unit "read state"
- deployment: pending voice-core release (ABI 4), plugin and web deploy

## Agent answer shown at the human's sent message
- symptom: "the web app currently doesn't have much many bugs, other than the showing agent response at my. Sent message." (the human's sent message is gone from the feed; the agent's answer sits where it was; earlier, 2026-12-08: "It replaces the last message that's already [there]")
- date: 2026-12-12
- cause: web `appendMessage` put the server copy of a sent message in place of its local bubble with `local.node.replaceWith(node)`. When the feed was redrawn while the bubble waited (a switch away and back, a resync after a reconnect or a thread fetch, i.e. `renderFeed`), the redraw placed messages before locals, so `local.node` was still the detached bubble of the old feed: `replaceWith` did nothing, the local was dropped, and the human's message was never on screen. Also, a post whose answer was lost and then found by the check (`l.found`) appended the thread's raw messages without the channel key and bypassed the arrival path
- fix: the server copy is placed by id like any message and the bubble, if still shown, is removed; a found send passes only the human's own messages through the arrival path (`onTaskMessage(ing(m))`), agent messages come from the event queue
- kept fixed by: web scenario `sentMessageStaysWhenTheFeedIsRedrawnBeforeItsEcho` (fails before the fix: the feed lacks "me: my question")
- rule: a shell never relies on a DOM node it kept across a redraw; anything shown is placed from the model by id
- deployment: pending web deploy

## Lost connection sounds like loading
- symptom: "playing a message gives the loading sound, but. Also, lost connection when no message. Is playing gives the same sound. That's confusing."
- date: 2026-12-12
- cause: both shells played the same waiting (ringback) sound for "audio is loading" and for "the connection to Zulip is down"; nvim from its event-queue retry, the web from its waiting interval, which kept running while offline
- fix (migration step 2, ABI 3): the shells report the connection as a fact (tag 28 `Conn`); the core says "Connection lost." once, then is silent, and "Reconnected." when it is live again (the human's choice); no waiting sound while offline; a drop that ends before the sentence could be said says nothing
- kept fixed by: core `lost_connection_is_said_once_not_the_loading_sound`, `connection_back_before_lost_was_said_says_nothing`, `loading_and_connection_through_the_c_abi`; nvim `tests/connection_sentence.lua`; web scenario `offlineSaysConnectionLostOnce`, unit "core owns loading, connection and end sounds"
- deployment: pending voice-core release (ABI 3), plugin and web deploy

## No loading sound after a switch or voice input (again, 2026-12-12)
- symptom: "It doesn't do the loading sound, especially after switching. Threads or after I finished voice input, and it's loading the next message." (see the 2026-12-10 entry below)
- date: 2026-12-12
- cause: after the 2026-12-10 fix the waiting sound still had two owners per shell (nvim player timer and conversation wait sound; web two intervals with their own `wanted`), each with its own conditions; and the switch announcement ("Now on X"), when its speech was slow, held the line so the waiting sound never started
- fix: the core alone owns the waiting sound (tag 27 `Waiting`, timer 8 `Loading`, `LOADING_SOUND_AFTER_MS` 150); a slow announce gives way to the waiting sound and is said when loading ends; it also plays while a due reading is held for speech or a voice switch
- kept fixed by: core `loading_sound_after_a_voice_switch_and_after_a_reply`, `slow_announce_does_not_hold_back_the_loading_sound`, `short_loading_is_silent`; nvim e2e `loading_sound_after_switch`, `tests/loading_sound.lua`; web scenarios `loadingSoundAfterVoiceSwitch`, `loadingSoundAfterVoiceReply`
- deployment: pending voice-core release (ABI 3), plugin and web deploy

## Neovim loading sound on a switch with voice control off
- symptom: "[Neovim] would. Play the loading sound when switching threads. Even when voice control is off."
- date: 2026-12-12
- cause: the conversation fetch on a switch (`conversation.start_waiting`, `WAIT_SOUND_MS`) played the waiting sound itself, whether or not anything would be read
- fix: a thread fetch is not a wait for audio: it shows "loading…" only and reports nothing to the core; only the player's audio loading (tag 27) can bring the sound
- kept fixed by: nvim `tests/switch_no_loading_sound.lua` (voice control off, autoplay off and on); core `a_switch_with_nothing_to_read_has_no_loading_sound_and_no_play`
- deployment: pending plugin and voice-core release (ABI 3)

## Indicator sounds sometimes disappear
- symptom: "The indicator. Sounds now sometimes disappear. I don't know why."
- date: 2026-12-12
- cause: since dfaa82b (Dec 11) problem cues are 2-3 s sentences instead of 0.3 s tones, so the human's next onset, a keyword or a switch now cut most of them before they were heard, and a sentence whose speech failed or timed out played nothing at all
- fix: the core says a sentence cut by speech, a keyword or a switch once more when the human is quiet (dropped if cut twice); a cue arriving while the waiting sound ends is still played; nvim plays the notice tone when a `say` fails or takes over 4 s
- kept fixed by: core `notice_cut_by_speech_is_said_again`, `cue_while_the_waiting_sound_ends_is_played`; nvim `tests/say_fallback.lua`
- deployment: pending voice-core release (ABI 3) and plugin

## Web switching plays a reading with autoplay off
- symptom: "In the web app, it seems like switching threads would play. some of the message. Even when auto play is off, although I'm not sure, that's because of the voice control notification."
- date: 2026-12-12
- cause: the web pushed `autoplay=1` to the core whatever the setting, so with voice control on and autoplay off the core's settle after a switch asked `Play` and the page resumed the reading cut off there
- fix: the web pushes its real autoplay setting to the core
- kept fixed by: web scenario `switchAutoplayOffPlaysNothing`, unit "core owns loading, connection and end sounds" (autoplay=0 switch plays nothing); core `a_switch_with_nothing_to_read_has_no_loading_sound_and_no_play`
- deployment: pending web deploy

## Useless "something went wrong" tone
- symptom: "There's this notification sound that is something went wrong. That's useless." and "all the problems should be sentences instead of. Beeping"
- date: 2026-12-12
- cause: shells played a generic `error` earcon for problems that have names (no previous/other conversation and others)
- fix: `error` plays nothing; named problems are their own sentences (`no_previous`, `no_other`, upload/transcription failed, rate limited, ...)
- kept fixed by: core `problems_are_named_sentences_and_a_generic_error_is_silent`, `problem_cues_are_sentences_through_the_sound_queue` (amended); nvim `tests/problem_cues.lua`
- deployment: pending voice-core release (ABI 3) and plugin

## End of messages spoken instead of a beep
- symptom: "instead of using words for end of. Message. We should revert back to the beeping." (after "no idea whether it just got stuck or it's finished")
- date: 2026-12-12
- cause: dfaa82b turned the end-of-queue cue (`nothing`) into a sentence with the other problem cues
- fix: a reading that runs out by itself is reported as tag 29 `QueueEnd`; the core plays the `end` tone (the old notes 587, 440), no sentence; a stop or a switch plays nothing
- kept fixed by: core `end_of_messages_is_a_beep`; nvim `tests/queue_end.lua`; web scenario `endOfQueueIsABeep`
- deployment: pending voice-core release (ABI 3), plugin and web deploy

## No loading sound after a switch or after voice input
- symptom: "It doesn't do the loading sound, especially after switching. Threads or after I finished voice input, and it's loading the next message. This is another regression."
- date: 2026-12-10
- cause (code fact; not confirmed by a log of the incident, none was uploaded after Dec 7): a short sound (180-250 ms: a cough, a clank, a breath after the reply) made the web recorder report an onset, then it dropped the clip (under `MIN_SPEECH_MS`), and nothing else followed. The core counted the human as speaking for `PENDING_MAX_MS` (30 s). That held its autoplay ("the human is speaking") and refused the waiting sound, which has required `!speaking()` since e10c92a (Dec 6). The shell rule from before that commit (7208e63) had no such check.
- fix: core `speaking()` lets standby speech with no clip end last at most `STANDBY_SPEECH_MAX_MS`. The waiting sound waits only `WAIT_SPEECH_HOLD_MS` after an onset, and it also plays while the core holds reading that is due for speech or a switch (`held_for_speech`). The web recorder reports a dropped clip (`onDropped` -> `Failed`).
- kept fixed by: core tests `waiting_sound_plays_after_speech_whose_clip_was_dropped`, `waiting_sound_plays_while_reading_is_held_for_speech`, `dropped_clip_does_not_hold_reading_for_long`; web scenarios `loadingSoundAfterStraySpeech` (fails on the old core), `loadingSoundAfterVoiceSwitch`, `loadingSoundAfterVoiceReply`
- deployment: pending web deploy and voice-core release

## Cut off randomly
- symptom: "I've been cut off randomly several times."
- date: 2026-12-10
- cause (belief, no log covers it): two candidates, both already reverted or fixed before this entry. (1) Input: echo of playback set the noisy-room backoff, and the stricter detection missed the reply (354a448, deployed Dec 10 16:44 PST as web 2038190810). (2) Neovim playback: with decf169, chunks after "next message" were cut to about 0.3 s (human log Dec 10 16:14), reverted in nvim_zulip 6ca8c6f.
- fix: those two commits; then (2026-12-12) the position and next target moved to the core (`nav.rs`), so neither shell keeps a position of its own: the "previous message" target is the chunk heard last, never a marker without an id, and a seek goes only with the chunk it was paused in (DESIGN.md "Step 1 done")
- kept fixed by: nvim e2e `prev_next_message` (written first; fails with decf169 reapplied on the old shell: "previous message" plays nothing), core `tests/nav.rs` `previous_message_after_the_reading_ran_out_reads_the_message_heard_last`, `a_seek_goes_only_with_the_chunk_it_was_paused_in`, `c_abi_round_trip`; nvim `tests/position_after.lua`, `tests/voice_latest_previous.lua`. The e2e uses local speech: the 0.3 s cut itself (service bundles) is not replayed, only the mechanism that allowed it
- deployment: pending voice-core release (ABI 2) and plugin

## Problem tones are quiet and ambiguous
- symptom: "The notification sound for nothing to play is very low volume and hard to hear. And it's unclear what it means. It should be a sentence."
- date: 2026-12-11
- cause: status cues used distinct tone sequences rather than words
- fix: core `earcon` turns problem/status cues into `Notice` sentences; existing wire key `help` carries literal core text, already rendered by both released shells
- kept fixed by: `problem_cues_are_sentences_through_the_sound_queue` tests the C ABI used by both shells
- deployment: pending client and core release

## Heard message played again after a send
- symptom: "I was talking about the agent's message that previously played. Getting played again." (earlier: "[the voice app] does not reliably [play] every time I send a message. It replaces the last message that's already [there].")
- date: 2026-12-10 (earlier on 12-08)
- cause (belief, not confirmed by log text; the copied log holds only timing, a delete_message right after each human POST): amh replaces a message by deleting it and posting a new one; the repost under a new id was unread unless word-set Jaccard >= 0.8 over words longer than 2 letters, which fails for Chinese text, short texts and a changed footer
- fix: `reads.rs` `similar` also compares character pairs; amh itself never deletes a message the human replied after (`zulip.rs` `answered`)
- kept fixed by: DESIGN.md guarantee "A message the human heard is never played again unless they ask", test `human_send_then_repost_of_a_heard_message_stays_read`; since 2026-12-12 also `tests/nav.rs` `a_heard_chunk_is_not_resumed_again` (a resume after a chunk heard to its end starts at the next chunk; after the last, nothing resumes) and nvim e2e `reply_after_heard_reads_nothing`, `heard_repost_after_send` against the core positions

## Urgent thread announced twice in nvim
- symptom: (found by the step 5 e2e, no human report) opening an urgent-channel thread in nvim said "Now on urgent · beta", "There is nothing new to play here", then "Now on beta" and "nothing new" again
- date: 2026-12-13
- cause: the core's `redirect_of` matched only the web's thread names (`beta`); nvim lists `AMH > beta`, so the core never knew where an urgent thread leads, while nvim redirected with its own lookup
- fix: `redirect_of` matches `AMH > topic` case aside; nvim asks the core (`handsfree.redirect`) (DESIGN "Step 5 done")
- kept fixed by: nvim e2e `urgent_thread_opens_the_agent_thread`, core `an_urgent_thread_redirects_to_its_thread_in_either_naming`
- deployment: pending voice-core release (ABI 6) and plugin

## Start-word clips dropped after the echo of the waiting sound
- symptom: "It randomly got rid of my input. This is unacceptable." (2026-12-10 16:24 PST, web, Firefox)
- date: 2026-12-10
- cause (log uploaded 00:23Z Dec 11): during a slow load the waiting sound's echo made five start-word clips (351 ms each, "Ring.", "Okay.", "Oh."), each checked on the server; that spent the six checks a minute, so the human's next five clips (no on-device keyword heard) were dropped without a transcript
- fix: the core's `start_clip` (`app.rs`): a clip recorded while the waiting sound plays is never checked on the server (the spotter still hears a start word said over it)
- kept fixed by: core `echo_of_the_waiting_sound_does_not_spend_the_start_word_checks`
- deployment: pending web deploy

## Reply cut at "timely"
- symptom: "The voice input cutting off my. Input is unacceptable" (2026-12-13 16:38 PST, nvim); message 649803416 ends "And we need to do it somewhat"
- date: 2026-12-13
- cause (nvim log 16:38:41 PST): the partial "...somewhat timely." was taken as the end word: "timely" sounds as `tamala`, one edit from tomato's `tamata`, so the reply was sent mid-sentence
- fix: `grammar.rs` `sounds_like` tomato: the consonant after the m must be t or d
- kept fixed by: trace `log_2026_12_13_timely_is_not_the_end_word`
- deployment: core pushed; web and nvim take it with the next core build

## Words before the end word dropped when the stream numbers the utterance late
- symptom: same report; the reply of 16:41 PST was sent without "...What do you reckon,"
- date: 2026-12-13
- cause (nvim log 16:41:00-16:41:02 PST): the on-device spotter heard TOMATO before the stream opened utterance 46 ("What do you reckon, Tomato?"); its onset came after the keyword, so it was held as speech after the end, and the reply went at the 1.5 s grace without it
- fix: `voice.rs`: with a stream, the end check waits (up to the verify limit) for the text that holds the end word; an utterance after the keyword whose text holds the end word joins the reply
- kept fixed by: trace `log_2026_12_13_words_before_a_spotted_end_word_in_a_late_utterance_are_sent`
- deployment: core pushed

## Start sound not played
- symptom: "it doesn't play. starting indicator sound some of the times" (2026-12-13, nvim)
- date: 2026-12-13
- cause (nvim log 16:39:16-16:39:22 PST, three ATTENTIONs; the log does not record sounds, so this is the mechanism the replay shows): the onset of the utterance holding "Attention" arrives within a second of the keyword, and any onset stopped the current sound, the start sound with it
- fix: `voice.rs` `on_onset`: the start, command, done and cancel sounds (`cur_cue`) are not stopped by speech; spoken sounds still are
- kept fixed by: trace `log_2026_12_13_the_start_sound_is_not_cut_by_the_speech_that_follows`
- deployment: core pushed

## Replies discarded by "turned"
- symptom: two web replies discarded ("cancel: reply discarded") with no cancel word said (web log uploaded 00:25Z Dec 14, iPhone)
- date: 2026-12-13
- cause: "turned" (`tarnad`) was within one edit of the cancel word tornado (`tarnada`), at 00:18:28Z and 00:20:52Z
- fix: `grammar.rs` `is_cancel_word`: a hearing must also have the cancel word's syllable count
- kept fixed by: core `cancel_word.rs`
- deployment: core pushed

## Web: an edit made while the page was not running never shown
- symptom: the web app showed a voice reply cut at "but" (message 649800555) while nvim showed the whole reply (2026-12-13, iPhone)
- date: 2026-12-13
- cause: likely, not confirmed. The relay posted at its deadline (00:25:33Z) and added the late clips by an edit (00:25:42Z); the uploaded log shows the page received and applied that edit (`message 649800555 edited`), and the live edit replays correctly. A real bug that gives this symptom: a fetched message already in the model (from the page's cache) kept its cached text, so an edit made while the page was not running (iOS reloads suspended tabs) was never shown. No log shows a reload here
- fix: `v2/app.mjs` `addFetched`: the server's text replaces a cached copy (as an edit)
- kept fixed by: scenarios `editWhileClosedIsShownAfterReload` (failed before), `ownMessageEditIsShown`
- deployment: pending web deploy (`v2/deploy.sh`)

## Start word's first hearing sent with the reply
- symptom: reply "要电视。 What paper?" (2026-12-13 16:36 PST, nvim, message 649802991)
- date: 2026-12-13
- cause (nvim log 16:36:36-16:36:40 PST): after the on-device ATTENTION the stream heard utterance 28 first as "要电视。", then revised it to "Attention. What paper?"; the core keeps a piece's earlier wording when the new one is unrelated ("when unsure, keep the text"), so "要电视。" went out with the reply. It was the start word's first hearing
- fix: `voice.rs` `add_text`/`piece_set`: when the revised wording starts with the start word, the earlier wording of that utterance is not kept (words before the start word are never part of a reply)
- kept fixed by: trace `log_2026_12_13_a_start_word_heard_first_as_other_words_is_not_sent`
- deployment: core pushed; web and nvim take it with the next core build

## amh

### Question to the human silently not delivered (2026-12-10)

- symptom, the human: "I don't think I received that question. Something is wrong."
- cause: at 16:27:41 PST human_mgr.md's `amh tell human` (asking whether to push the Nov 3 meeting follow-ups) exited 1, "nothing sent, no item changed: the human has not read your earlier update(s)", because of the unread-merge gate (`src/actions.rs`, in `amh-actions.log`). Nothing was posted or deleted; the agent did not re-send that text, and later guessed the question had gone out.
- fix: questions bypass the gate; a refusal echoes the refused text; `--replaces` and the merge reminder never touch a message that asks something
- test: `zulip::tests::questions_are_detected_outside_quotes` (full suite passes)
- kept fixed by: amh `actions::question_tests::a_question_skips_the_unread_gate` (the gate at `tell human` is `gate_applies`), `actions::question_tests::a_refusal_echoes_the_refused_text`, `zulip::tests::replaces_and_the_merge_reminder_never_take_a_question`

### Full stops inside dictated sentences, and replies that begin with words nobody said (Neovim, 2026-12-24)

- symptom: about 50-70 full stops followed by a small letter in 1000 dictated words; about half of the longer replies opened with a scrap of 1-3 wrong words. The web app had neither
- cause (found by oak_max_stt.md): the recognizer ends every partial with a full stop and words the take anew as it hears more; the tracker ended an utterance at a quiet moment and froze that hearing, then gave only the words after it. `piece_set` also kept a wrong first guess beside the unrelated wording that replaced it
- fix: `stream.rs` remembers the ended utterances and gives `Out::Revised` when a later partial or segment words them differently; `voice.rs` `revised` puts that into the open reply. Up to 3 words are no longer kept against other wording. When an utterance ends is unchanged, so the end word and commands are as fast as before
- kept fixed by: `tests/revised.rs` (real takes give exactly the recognizer's segments; 3000 random takes lose and repeat no word), nvim e2e `a_reply_takes_the_last_wording`

### "Switch to", then "Which agent?" though the name was said; commands cut at the command word (2026-12-25)

- symptom, the human: "when you say switch to something something, sometimes it fails to listen for the agent to switch to, and just very eagerly ask which agent"; "Latency for switching agents is too high"
- cause (web log 19:57): a pause of 1.1 s after "switch to" ended the clip, the core asked at once, and the name in the next clip fitted no single thread and was dropped without a word. The web also cut the recording where the command word was spotted, inside a command said straight through it. The spotted end word closed command mode and dropped the command before it
- fix: `voice.rs` `name_due` waits 4 s for the name; an answer that fits several threads offers them; `cmd_end` runs the command said before the end word as soon as its transcript is there; `whole_name` acts on a partial. Web: `keepRecent` instead of `flush` at the command word, and a clip transcribed ahead after 0.45 s of silence
- kept fixed by: `tests/voice_sim.rs` `a_pause_after_switch_to_waits_for_the_name`, `the_end_word_in_command_mode_cuts_at_once_and_the_command_runs`, `words_before_the_command_word_are_no_command`, `a_whole_name_switches_from_a_partial`; shared scenarios `a_pause_before_the_agent_name`, `end_word_runs_the_command`; web scenarios `commandIsOneClip...`

## A lag after leaving input or command mode; words said just before the next command lost (2026-12-25)
- symptom, the human: "After I exit, either input or command mode, there is a large lag"
- cause: reading waited for the last transcript (web median 3.1 s, up to 18.5 s with a slow upload). In Neovim the utterance stayed open for the silence after the end word (1.9-2.0 s more), and a misheard end word held the reply 9.1 s. Found on the way: a start or command word right after the end word sent the reply without its last piece (web log 19:58:50, 17 words)
- fix: `voice.rs` `reply_tail` (reading goes on at the end word, web only: a stream still listens for the last words), the end word closes the utterance for a stream, `end_misheard`, and `late` (the reply waits for its last piece while the next session is open)
- kept fixed by: `tests/voice_sim.rs` `reading_goes_on_at_the_end_word`, `a_command_word_right_after_the_end_word_loses_no_words`, `a_stream_exit_does_not_wait_for_the_silence`; web scenario `readingGoesOnAtTheEndWord`
