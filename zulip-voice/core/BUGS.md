# Bugs the human reported
(authored by agents unless marked 🧑)

Each entry: symptom (human's words), date, cause, fix, what keeps it fixed.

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

## amh

### Question to the human silently not delivered (2026-12-10)

- symptom, the human: "I don't think I received that question. Something is wrong."
- cause: at 16:27:41 PST human_mgr.md's `amh tell human` (asking whether to push the Nov 3 meeting follow-ups) exited 1, "nothing sent, no item changed: the human has not read your earlier update(s)", because of the unread-merge gate (`src/actions.rs`, in `amh-actions.log`). Nothing was posted or deleted; the agent did not re-send that text, and later guessed the question had gone out.
- fix: questions bypass the gate; a refusal echoes the refused text; `--replaces` and the merge reminder never touch a message that asks something
- test: `zulip::tests::questions_are_detected_outside_quotes` (full suite passes)
