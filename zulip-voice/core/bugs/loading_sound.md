# Bugs: loading and connection sounds
(authored by agents unless marked 🧑)

above: [all bugs](../BUGS.md)

## Lost connection sounds like loading
- symptom: loading and a lost connection gave the same sound, which confused
- cause: both shells played the same waiting (ringback) sound for "audio is loading" and for "the connection to Zulip is down"; nvim from its event-queue retry, the web from its waiting interval, which kept running while offline
- fix (migration step 2, ABI 3): the shells report the connection as a fact (tag 28 `Conn`); the core says "Connection lost." once, then is silent, and "Reconnected." when it is live again (the human's choice); no waiting sound while offline; a drop that ends before the sentence could be said says nothing
- kept fixed by: core `lost_connection_is_said_once_not_the_loading_sound`, `connection_back_before_lost_was_said_says_nothing`, `loading_and_connection_through_the_c_abi`; nvim `tests/connection_sentence.lua`; web scenario `offlineSaysConnectionLostOnce`, unit "core owns loading, connection and end sounds"
- deployment: pending voice-core release (ABI 3), plugin and web deploy

## No loading sound after a switch or voice input (again)
- symptom: no waiting sound while the next message loaded, mostly after a change of thread or a spoken reply (see the entry below)
- cause: after the earlier fix the waiting sound still had two owners per shell (nvim player timer and conversation wait sound; web two intervals with their own `wanted`), each with its own conditions; and the switch announcement ("Now on X"), when its speech was slow, held the line so the waiting sound never started
- fix: the core alone owns the waiting sound (tag 27 `Waiting`, timer 8 `Loading`, `LOADING_SOUND_AFTER_MS` 150); a slow announce gives way to the waiting sound and is said when loading ends (now as soon as its speech is made); it also plays while a due reading is held for speech or a voice switch
- kept fixed by: core `loading_sound_after_a_voice_switch_and_after_a_reply`, `slow_announce_does_not_hold_back_the_loading_sound`, `short_loading_is_silent`; nvim e2e `loading_sound_after_switch`, `tests/loading_sound.lua`; web scenarios `loadingSoundAfterVoiceSwitch`, `loadingSoundAfterVoiceReply`
- deployment: pending voice-core release (ABI 3), plugin and web deploy

## Neovim loading sound on a switch with voice control off
- symptom: Neovim played the waiting sound on a change of thread with voice control off
- cause: the conversation fetch on a switch (`conversation.start_waiting`, `WAIT_SOUND_MS`) played the waiting sound itself, whether or not anything would be read
- fix: a thread fetch is not a wait for audio: it shows "loading…" only and reports nothing to the core; only the player's audio loading (tag 27) can bring the sound
- kept fixed by: nvim `tests/switch_no_loading_sound.lua` (voice control off, autoplay off and on); core `a_switch_with_nothing_to_read_has_no_loading_sound_and_no_play`
- deployment: pending plugin and voice-core release (ABI 3)

## No loading sound after a switch or after voice input
- symptom: a regression: silence instead of the waiting sound after a change of thread or a spoken reply
- cause (code fact; not confirmed by a log of the incident): a short sound (180-250 ms: a cough, a clank, a breath after the reply) made the web recorder report an onset, then it dropped the clip (under `MIN_SPEECH_MS`), and nothing else followed. The core counted the human as speaking for `PENDING_MAX_MS` (30 s). That held its autoplay ("the human is speaking") and refused the waiting sound, which has required `!speaking()` since e10c92a. The shell rule from before that commit (7208e63) had no such check.
- fix: core `speaking()` lets standby speech with no clip end last at most `STANDBY_SPEECH_MAX_MS`. The waiting sound waits only `WAIT_SPEECH_HOLD_MS` after an onset, and it also plays while the core holds reading that is due for speech or a switch (`held_for_speech`). The web recorder reports a dropped clip (`onDropped` -> `Failed`).
- kept fixed by: core tests `waiting_sound_plays_after_speech_whose_clip_was_dropped`, `waiting_sound_plays_while_reading_is_held_for_speech`, `dropped_clip_does_not_hold_reading_for_long`; web scenarios `loadingSoundAfterStraySpeech` (fails on the old core), `loadingSoundAfterVoiceSwitch`, `loadingSoundAfterVoiceReply`
- deployment: pending web deploy and voice-core release

## Sounds about the connection and a reload though voice control was off
- symptom: Neovim made connection and reload sounds although voice control was off
- cause: `release_notes` and the `Reload` cue in `voice.rs` did not look at `on`, as `Announce` does
- fix: with voice control off all three are silent, in both apps, and a drop is not told late when it comes on. Not changed, as not reported: the cues `notice`, `updated`, `interrupted`, `limited` and the beep at the end of messages sound also with voice control off
- kept fixed by: `tests/voice_sim.rs` `voice_off_connection_and_reload_are_silent`; web `unit.mjs`
