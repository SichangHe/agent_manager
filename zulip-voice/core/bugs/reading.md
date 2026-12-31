# Bugs: what is read aloud, twice, or cut off
(authored by agents unless marked 🧑)

above: [all bugs](../BUGS.md)

## A skip with nothing to go to was silent (both apps)
- symptom: "next message" at the last message gave a tick and nothing more, so the app seemed to hang
- cause: the answer (end, no earlier message, no message of others) was only shown on the screen
- fix: both apps ask for the cue `nothing` or `no_earlier`, which the core says in words. It is not said again after it was cut (`only_now`): after a switch it would be about the wrong thread
- first try: every empty skip queued the sentence, and the next reading waited behind 3 of them (amh.nvim `tests/fixes_reading.lua` failed in 5 of 15 runs); now it is said once while it plays or waits
- kept fixed by: shared scenarios `skip_past_the_last_message_says_so`, `skip_before_the_first_message_says_so`; core `a_skip_that_finds_nothing_says_so`, `empty_skips_in_a_row_are_answered_once`

## "Previous message" went only to the beginning of the current one
- symptom: a skip back from the first chunk of a message must reach the message before it, not restart the current one
- cause: more than 2 s into the first chunk, "previous message" went to that message's own beginning
- fix, both apps (core `plan::jump`): in the first chunk it always goes to the message before, playing, paused or stopped. From a later chunk it still goes to the beginning (asked for earlier). After a message was heard to its end, that message plays again
- kept fixed by: core `previous_message_in_the_first_chunk_leaves_the_message`, shared scenario `previous_message_from_the_first_chunk`

## Reading starts when an input ends, although autoplay is off
- symptom: with autoplay off and voice control on, leaving input mode started reading by itself (web; nothing was being read when the input opened)
- cause 1: a touch on a message during the input queued it silently (only the play button was refused then); it fits the log, though touches were not logged
- cause 2: `open_as` took "this thread has something to read" for a reading the input interrupted and set `resume_pending`, which overrides autoplay off in `settle`
- fix: a feed tap during an input is refused as the play button is (`tap.rs`), and taps and skips are logged; with autoplay off only a reading that had started comes back: one playing, or between two chunks (`midway`)
- kept fixed by: core `a_feed_tap_during_input_starts_nothing`, web scenario `inputStartsNoReadingWithAutoplayOff`, core `an_input_starts_no_reading_with_autoplay_off`, `an_interrupted_reading_goes_on_with_autoplay_off`

## web: a message is read twice (found while recording the app)
- symptom: the first agent message to arrive was read twice in full, 4 of 4 recordings
- cause: voice control on, thread idle, microphone quiet: the core starts the reading while it is told of the message; the page then saw a reading and appended the same message to it
- fix: the page appends only a message that is not queued yet (nvim already did)
- kept fixed by: web scenario `firstMessageIsReadOnce`

## nvim: a chunk the core paused and resumed between two polls played on unknown to the core (found by the simulation)
- symptom (not reported; the class of nvim_zulip 54390bc): reading that "pause" or a prompt cannot stop
- cause: `handsfree.watch` remembered what the poll saw before the core's answer; when the core paused the reading (a sound took the line) and played it again before the next poll, the poll saw "playing" both times and reported nothing, so the core's `Play` was never answered: after `PLAY_ACK_MS` it believed nothing played while the reading went on
- also: a `Play` while the player already played (the human's second pause tap) was never answered for the same reason
- fix: nvim `act.pause`, `act.play`, `act.read_from`, `act.navigate` and a reported deletion make the reading unknown to the core (`was_playing = false`): the next poll that sees it play reports a start
- also in the core (seed 8754): a start the shell reports late, of a reading that began before a session opened, was put in the line and played inside the command session; now it is paused and goes on after the session
- kept fixed by: core `fuzz_polling_shell` (the fixed rule, 30000 seeds), `old_polls_miss_a_reading_and_are_caught` (the rule as it was fails); nvim tests/all.sh, tests/e2e/all.sh
- deployment: pending plugin update and voice-core release (no ABI change)

## Reading past an unread message threw (found by an agent)
- symptom (not reported; found while moving the read state): on the web, starting a reading at a message with an earlier unread message (a tap on a later message, a skip, autoplay after a resume) left the highlight on the old message and the earlier messages unread; the log shows `unhandled: markRead is not defined`
- cause: 667d15e removed the web's `markRead` but `onItemStart` still called it; the ReferenceError stopped `onItemStart` before `nowMsgId` and the highlight were set. No test started a reading past an unread message
- fix (migration step 3, ABI 4): the rule lives in the core (`read.rs` `Started`); the web calls `reads.started(id)`; nvim calls it on every chunk start too
- kept fixed by: web scenario `tapOnALaterMessageReadsTheEarlierUnread` (fails before the fix), core `a_start_reads_the_earlier_unread_of_its_thread_only`, web unit "read state"
- deployment: pending voice-core release (ABI 4), plugin and web deploy

## Cut off randomly
- symptom: cut off at random, several times
- cause (belief, no log covers it): two candidates, both already reverted or fixed before this entry. (1) Input: echo of playback set the noisy-room backoff, and the stricter detection missed the reply (354a448). (2) Neovim playback: with decf169, chunks after "next message" were cut to about 0.3 s , reverted in nvim_zulip 6ca8c6f.
- fix: those two commits; then the position and next target moved to the core (`nav.rs`), so neither shell keeps a position of its own: the "previous message" target is the chunk heard last, never a marker without an id, and a seek goes only with the chunk it was paused in (DESIGN.md "Step 1 done")
- kept fixed by: nvim e2e `prev_next_message` (written first; fails with decf169 reapplied on the old shell: "previous message" plays nothing), core `tests/nav.rs` `previous_message_after_the_reading_ran_out_reads_the_message_heard_last`, `a_seek_goes_only_with_the_chunk_it_was_paused_in`, `c_abi_round_trip`; nvim `tests/position_after.lua`, `tests/voice_latest_previous.lua`. The e2e uses local speech: the 0.3 s cut itself (service bundles) is not replayed, only the mechanism that allowed it
- deployment: pending voice-core release (ABI 2) and plugin

## Heard message played again after a send
- symptom: a message already heard was played again after a send
- cause (belief, not confirmed by log text; the copied log holds only timing, a delete_message right after each human POST): amh replaces a message by deleting it and posting a new one; the repost under a new id was unread unless word-set Jaccard >= 0.8 over words longer than 2 letters, which fails for Chinese text, short texts and a changed footer
- fix: `reads.rs` `similar` also compares character pairs; amh itself never deletes a message the human replied after (`zulip.rs` `answered`)
- kept fixed by: DESIGN.md guarantee "A message the human heard is never played again unless they ask", test `human_send_then_repost_of_a_heard_message_stays_read`; also `tests/nav.rs` `a_heard_chunk_is_not_resumed_again` (a resume after a chunk heard to its end starts at the next chunk; after the last, nothing resumes) and nvim e2e `reply_after_heard_reads_nothing`, `heard_repost_after_send` against the core positions
