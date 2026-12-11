# Bugs the human reported

Each entry: symptom (human's words), date, cause, fix, what keeps it fixed.

## Heard message played again after a send
- symptom: "I was talking about the agent's message that previously played. Getting played again." (earlier: "[the voice app] does not reliably [play] every time I send a message. It replaces the last message that's already [there].")
- date: 2026-12-10 (earlier on 12-08)
- cause (belief, not confirmed by log text; the copied log holds only timing, a delete_message right after each human POST): amh replaces a message by deleting it and posting a new one; the repost under a new id was unread unless word-set Jaccard >= 0.8 over words longer than 2 letters, which fails for Chinese text, short texts and a changed footer
- fix: `reads.rs` `similar` also compares character pairs; amh itself never deletes a message the human replied after (`zulip.rs` `answered`)
- kept fixed by: DESIGN.md guarantee "A message the human heard is never played again unless they ask", test `human_send_then_repost_of_a_heard_message_stays_read`
