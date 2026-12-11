# Bugs the human reported
(authored by agents unless marked 🧑)

Each entry: symptom (human's words), date, cause, fix, what keeps it fixed.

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
- kept fixed by: DESIGN.md guarantee "A message the human heard is never played again unless they ask", test `human_send_then_repost_of_a_heard_message_stays_read`

## amh

### Question to the human silently not delivered (2026-12-10)

- symptom, the human: "I don't think I received that question. Something is wrong."
- cause: at 16:27:41 PST human_mgr.md's `amh tell human` (asking whether to push the Nov 3 meeting follow-ups) exited 1, "nothing sent, no item changed: the human has not read your earlier update(s)", because of the unread-merge gate (`src/actions.rs`, in `amh-actions.log`). Nothing was posted or deleted; the agent did not re-send that text, and later guessed the question had gone out.
- fix: questions bypass the gate; a refusal echoes the refused text; `--replaces` and the merge reminder never touch a message that asks something
- test: `zulip::tests::questions_are_detected_outside_quotes` (full suite passes)
