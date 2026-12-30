# Bugs: web page swaps and stale messages; amh
(authored by agents unless marked 🧑)

above: [all bugs](../BUGS.md)

## A tap on a thread in the sidebar did nothing (seen in the tests, then reproduced)
- cause: every change of the list replaced all its rows; a row replaced between press and release gets no click
- it probably is why WebKit lost a click on a thread now and then in `switchReadsWithoutWaitingForPrerender`; not proven. A lost click on the sidebar's "close" is not explained by it
- fix: `refreshSidebar` in `v2/app.mjs` waits for the end of the tap (3 s at most)
- kept fixed by: web scenario `tapOnAThreadSurvivesANewMessage`

## Agent answer shown at the human's sent message
- symptom: the human's sent message is gone from the web feed and the agent's answer sits in its place
- cause: web `appendMessage` put the server copy of a sent message in place of its local bubble with `local.node.replaceWith(node)`. When the feed was redrawn while the bubble waited (a switch away and back, a resync after a reconnect or a thread fetch, i.e. `renderFeed`), the redraw placed messages before locals, so `local.node` was still the detached bubble of the old feed: `replaceWith` did nothing, the local was dropped, and the human's message was never on screen. Also, a post whose answer was lost and then found by the check (`l.found`) appended the thread's raw messages without the channel key and bypassed the arrival path
- fix: the server copy is placed by id like any message and the bubble, if still shown, is removed; a found send passes only the human's own messages through the arrival path (`onTaskMessage(ing(m))`), agent messages come from the event queue
- kept fixed by: web scenario `sentMessageStaysWhenTheFeedIsRedrawnBeforeItsEcho` (fails before the fix: the feed lacks "me: my question")
- rule: a shell never relies on a DOM node it kept across a redraw; anything shown is placed from the model by id
- deployment: pending web deploy

## Web: an edit made while the page was not running never shown
- symptom: the web app showed a voice reply cut short while nvim showed the whole reply
- cause: likely, not confirmed. The relay posted at its deadline and added the late clips by an edit; the uploaded log shows the page received and applied that edit (its line "message ... edited"), and the live edit replays correctly. A real bug that gives this symptom: a fetched message already in the model (from the page's cache) kept its cached text, so an edit made while the page was not running (iOS reloads suspended tabs) was never shown. No log shows a reload here
- fix: `v2/app.mjs` `addFetched`: the server's text replaces a cached copy (as an edit)
- kept fixed by: scenarios `editWhileClosedIsShownAfterReload` (failed before), `ownMessageEditIsShown`
- deployment: pending web deploy (`v2/deploy.sh`)

## amh

### Question to the human silently not delivered

- symptom: a question from an agent never reached the human
- cause: an agent's `amh tell human` with a question exited 1, "nothing sent, no item changed: the human has not read your earlier update(s)", because of the unread-merge gate (`src/actions.rs`, in `amh-actions.log`). Nothing was posted or deleted; the agent did not re-send that text, and later guessed the question had gone out.
- fix: questions bypass the gate; a refusal echoes the refused text; `--replaces` and the merge reminder never touch a message that asks something
- test: `zulip::tests::questions_are_detected_outside_quotes` (full suite passes)
- kept fixed by: amh `actions::question_tests::a_question_skips_the_unread_gate` (the gate at `tell human` is `gate_applies`), `actions::question_tests::a_refusal_echoes_the_refused_text`, `zulip::tests::replaces_and_the_merge_reminder_never_take_a_question`

### Full stops inside dictated sentences, and replies that begin with words nobody said (Neovim)

- symptom: about 50-70 full stops followed by a small letter in 1000 dictated words; about half of the longer replies opened with a scrap of 1-3 wrong words. The web app had neither
- cause (found by the agent of wstt): the recognizer ends every partial with a full stop and words the take anew as it hears more; the tracker ended an utterance at a quiet moment and froze that hearing, then gave only the words after it. `piece_set` also kept a wrong first guess beside the unrelated wording that replaced it
- fix: `stream.rs` remembers the ended utterances and gives `Out::Revised` when a later partial or segment words them differently; `voice.rs` `revised` puts that into the open reply. Up to 3 words are no longer kept against other wording. When an utterance ends is unchanged, so the end word and commands are as fast as before
- kept fixed by: `tests/revised.rs` (real takes give exactly the recognizer's segments; 3000 random takes lose and repeat no word), nvim e2e `a_reply_takes_the_last_wording`

### "Switch to", then "Which agent?" though the name was said; commands cut at the command word

- symptom: a switch by voice often asked which agent too eagerly, without waiting for the name, and was slow
- cause (web log): a pause of 1.1 s after "switch to" ended the clip, the core asked at once, and the name in the next clip fitted no single thread and was dropped without a word. The web also cut the recording where the command word was spotted, inside a command said straight through it. The spotted end word closed command mode and dropped the command before it
- fix: `voice.rs` `name_due` waits 4 s for the name; an answer that fits several threads offers them; `cmd_end` runs the command said before the end word as soon as its transcript is there; `whole_name` acts on a partial. Web: `keepRecent` instead of `flush` at the command word, and a clip transcribed ahead after 0.45 s of silence
- kept fixed by: `tests/voice_sim.rs` `a_pause_after_switch_to_waits_for_the_name`, `the_end_word_in_command_mode_cuts_at_once_and_the_command_runs`, `words_before_the_command_word_are_no_command`, `a_whole_name_switches_from_a_partial`; shared scenarios `a_pause_before_the_agent_name`, `end_word_runs_the_command`; web scenarios `commandIsOneClip...`

## The recording display was lost when the page swapped while the microphone was starting (GitHub run)
- cause: the old version took its cancelled start for a failure and switched off the display the new version had taken over
- fix: `dictation.mjs` `handedOver`; kept fixed by web scenario `swapWhileTheMicrophoneStarts`

## Speech and keywords read up to 11 s late just after opening (phone log, found by an agent)
- cause: the page asked for no events until its history was loaded (over 12 s that time); answers of the relay waited for the 8 s look-back
- fix: `zulip.mjs` `init`: events are asked for at once after registering. Relay messages are handled as they come (`onEarly`); all others wait for the history, in order, because they change what it sets. `live` now says only that events come; `info().loading` and the log line `history loaded after` say the rest
- kept fixed by: web scenario `relayAnswersComeWhileTheHistoryLoads`; `openingTakesFewRounds` still measures the history. Neovim (`events.lua`) never had it: it asks at once
