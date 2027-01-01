# Bugs: spoken replies: cut, dropped, sent again
(authored by agents unless marked 🧑)

above: [all bugs](../BUGS.md)

## A part heard again as one doubled a word at its seam, or was refused for an apostrophe (M3 log, 2027-01-01: "to to" in 1 of 15 replies; 1 refusal proven, more likely)
- cause 1: the reply lags behind the recognizer's wording; words that differed a little were accepted at once, ended a word early or late, and the later wording brought that word again. Random reworded takes: 61 of 2997 went out wrong with adbcf9d, 30 with e515f5e. That it was the cause of this "to to" is likely, not proven
- cause 2: "didn't" counted as two words in the join and as one in the reply, so such a sentence was never found word for word; the looser search then saw several places where it could begin ("I")
- fix: `voice.rs` `try_join`: only the very words until the reply goes, a few different ones only then; both sides split words alike
- kept fixed by: `random_takes_reworded_with_joins` (`tests/revised.rs`), `words_heard_again_as_one` (`tests/voice_sim.rs`)

## A part heard again as one was refused while its last words were still open (M3 log, 2027-01-01: 6 of the first 20 joins)
- cause: a join can come while the utterance that holds its last words goes on; its words are only looked for in final parts, and a refused join was never tried again
- fix: `voice.rs` keeps such a join (`joins_waiting`) and tries it again when a part becomes final or is worded anew, and, in open parts too, when the reply goes. Log: "waits", then "taken" or, at the send, "not taken". Not kept over a live update
- found on the way: words twice, when a join's last word was still open and the same word stood a little earlier (words are also found when a few differ). While a part is open only the very words are taken; the rest waits
- limit: a join that comes after the reply went, or before one is open, still does nothing ("no reply is open")
- kept fixed by: `a_join_waits_for_an_open_utterance`, `random_takes_with_joins` (`tests/revised.rs`)

## Chinese parts heard again as one were refused (found by a reviewer reading the code)
- cause: `rejoin_text` compared words split at spaces; Chinese has none, so one full stop less made other words of a whole sentence
- fix: `words` in `src/voice.rs` counts each Chinese character as a word; `written_words` keeps what stood around them without adding spaces
- kept fixed by: `chinese_words_heard_again_as_one`

## A longer join would not replace a shorter one whose first word had changed (found by a test, before any recognizer did it)
- `wstt record --join` names the joined segments by their first hearing. After a join that worded the first or last word differently, that hearing stands nowhere in the reply, so every later, longer join from the same segment would be refused; the reply stayed whole, with full stops at the later pauses
- fix: `rejoin_text` in `src/voice.rs` remembers what it replaced in this reply (`rejoined`; not kept over a live update) and looks for the joined words too. A join not taken now says why in the log: no reply is open, a control word, too many other words, a single word, not in the reply (or in several places; or a part is not final)
- a recognizer should join from the first segment on (0-1, 0-2, 0-3): a stretch that begins in the middle of a joined sentence brings a capital there
- kept fixed by: `words_heard_again_as_one_that_grows`

## An empty reply stayed open for minutes after a send by hand (found by the daily fuzz, seed 22233)
- symptom: end word, more speech, then the draft sent by hand: the next reply did not time out for up to 5 minutes, and the speech after the end word was not acted on
- cause: speech after the end word is held (`held_late`) until the reply has gone; only `send` let it go, not `hand_sent`, so its transcripts counted as still to come
- fix: both call `hear_held`
- kept fixed by: core `speech_after_the_end_word_is_heard_after_a_send_by_hand`

## Neovim sent a reply after 6 s of silence, the web app after 20 s (found by an agent)
- cause: two defaults. The web's had been raised (a short silence had ended replies too early), the plugin's `voice.long_silence_s` was not, and it went into the saved settings with every save
- fix: 20 s in the plugin too; a saved 6 counts as the old default
- kept fixed by: Neovim `tests/run.lua` "saved old defaults are migrated"

## A cancelled reply could not come back
- wish: a reply cancelled by mistake can be brought back by a command
- the command "restore" (or "undo") opens the last cancelled reply again (`Lost`, `restore` in voice.rs), with the words still being transcribed when the cancel came
- found on the way (nvim): a reply that opened out of command mode in one step had no box and was dropped, also a sentence said in command mode; e2e `sentence_in_command_mode_is_posted`
- kept working by: core `restore_*`, "restore" among the fuzz words, web scenario `restoreBringsACancelledReplyBack`, nvim e2e `restore_brings_a_cancelled_reply_back`

## The same words said again in a new reply were dropped (found by the reply specs)
- symptom (not reported): a reply dictated within 120 s of an earlier one with the same words ("Yes." to two questions, also in two threads) was not sent: the empty tone, the draft cleared
- cause: `send_reply` dropped any reply equal to the last one within `DUP_MS`, a guard meant for a repeated delivery of the utterance already sent (one utterance had been sent several times)
- fix: the guard holds back only a replay (no word from an utterance newer than the last send); the decision is the Verus-checked `reply::step` (R3 "never drop dictated words")
- kept fixed by: core `cancel_and_duplicates` (amended: both go), `same_final_replayed_into_a_new_session_is_not_sent_again`; Verus `reply.rs`
- deployment: pending voice-core release (no ABI change; snapshot version 7, older snapshots still load)

## A send nobody answered never showed as failed (found by an agent)
- symptom: web scenario `sendTheRelayNeverAnswersEndsFailedWithRetry` failed on a Mac every run ("a send nobody answered never ended as failed"); the page log shows "out of time, failed (tap to retry)" and, milliseconds later, the send posting again
- cause: the core's send event 7 ("the connection is back") retries failed sends. The web sent it on every connection report while live (each poll and every 3 s), nvim on every sidebar refresh the server answered, so a failed send went back to "Sending..." at once: the human never saw it fail and never got its Retry button (and it retried for ever). Timing decided whether a test caught the short failed state
- fix: the web sends 7 only when the connection comes back from being down (`wasDown`); nvim only on the first answer after a failed refresh (or the first at start)
- kept fixed by: web scenario `sendTheRelayNeverAnswersEndsFailedWithRetry` (fails before the fix), nvim `tests/outbox_online.lua` (fails before the fix)
- deployment: pending web deploy and plugin update (no core change)

## Words before the end word dropped when the stream numbers the utterance late
- symptom: same report; the reply was sent without the words just before the end word
- cause (nvim log): the on-device spotter heard the end word before the stream opened the utterance that held the last words and it; its onset came after the keyword, so it was held as speech after the end, and the reply went at the 1.5 s grace without it
- fix: `voice.rs`: with a stream, the end check waits (up to the verify limit) for the text that holds the end word; an utterance after the keyword whose text holds the end word joins the reply
- kept fixed by: trace `words_before_a_spotted_end_word_in_a_late_utterance_are_sent`
- deployment: core pushed

## Neovim sent an old spoken reply 6 more times after a live update, and ran an old command again
- cause: a reload onto a new core file starts a new tracker (`stream.rs` `seed`), which finds new words by aligning the take with the last 80 used ones. The anchor had to cover half of the words before it, so in a take of more than about 160 words it was always refused: the whole take was new speech, and again after each reply, until the first committed segment
- what it can do: post old replies to the thread shown (one that begins with an amh keyword such as "replace" would act on the agent again), run navigation commands. No voice command stops or replaces an agent
- fix: the tracker counts the used words and searches only near their end; `st_take` hands the whole take over, with segments no partial has shown; in Neovim `voice.replayed` posts the same text again only when the take grew by its words or a keyword was spotted since the last reply
- kept fixed by: `tests/stream_golden.rs` `a_take_taken_over_*`; Neovim e2e `reload_in_a_long_take`, `..._onto_a_new_core`, `reloads_in_a_row_in_a_long_take`. Seen on a Mac: later reloads, some during a take, sent nothing old
- to remember: going back to a core before 87118bb during a take brings the fault back: go back only with voice off
- `codegen-units = 1` came with it: with 16, this unrelated change made the plugin's `render_speed` test 30 % slower (LTO did the same); why is not known
