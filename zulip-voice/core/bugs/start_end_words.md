# Bugs: start, command and end words; clips dropped or misread
(authored by agents unless marked 🧑)

above: [all bugs](../BUGS.md)

## The rest of a command after an early "next" could be missed in standby (found by the nightly fuzz run, seeds 2980, 3925, 20152, 22973, 27575)
- cause: "next" or "back" runs from a partial transcript and closes command mode; what follows in the same speech ("next, restore") still counts, but `wants_text` in `src/voice.rs` already said that no words are needed, so a shell could stop the large model before it heard them
- fix: words are wanted until that speech has its final transcript, or is given up
- kept fixed by: `complete_command_runs_from_its_partial`

## Start and command words not instant
- symptom: the start and command words stopped feeling instant; Neovim entered command mode a second after recognizing the word
- cause: the on-device spotter misses some words (nvim logs: a third to more than half of the command words); standby then acted on the utterance's final only, seconds later. No code change was found that made it worse
- fix: a partial whose first word is the start or command word acts as a spotter hit, once per utterance (`on_missed_word`). Was in nvim's `handsfree.lua` `on_text` (nvim_zulip 044a468, 5474364) for a while, now in the core for every shell
- limits: the web sends no partials in standby, so there a missed word still waits for its clip's transcript; how soon a partial comes is the recognizer's
- kept fixed by: core `missed_word_opens_its_mode_at_the_first_partial`, `a_word_that_acted_does_not_act_again`; nvim `tests/kws_partial.lua` (at most 50 ms)
- deployment: core and web released (no ABI change; an older snapshot still loads)

## Start-word clips dropped after the echo of the waiting sound
- symptom: input thrown away at random (web, Firefox)
- cause (from the log): during a slow load the waiting sound's echo made several short start-word clips, transcribed as stray words, each checked on the server; that spent the minute's checks, so the human's next clips (no on-device keyword heard) were dropped without a transcript
- fix: the core's `start_clip` (`app.rs`): a clip recorded while the waiting sound plays is never checked on the server (the spotter still hears a start word said over it)
- kept fixed by: core `echo_of_the_waiting_sound_does_not_spend_the_start_word_checks`
- deployment: pending web deploy

## Reply cut at "timely"
- symptom: a dictated reply was cut off mid-sentence and sent (nvim)
- cause (nvim log): a partial ending "timely." was taken as the end word: "timely" sounds as `tamala`, one edit from tomato's `tamata`, so the reply was sent mid-sentence
- fix: `grammar.rs` `sounds_like` tomato: the consonant after the m must be t or d
- kept fixed by: trace `timely_is_not_the_end_word`
- deployment: core pushed; web and nvim take it with the next core build

## Replies discarded by "turned"
- symptom: two web replies discarded ("cancel: reply discarded") with no cancel word said (web, phone)
- cause: "turned" (`tarnad`) was within one edit of the cancel word tornado (`tarnada`)
- fix: `grammar.rs` `is_cancel_word`: a hearing must also have the cancel word's syllable count
- kept fixed by: core `cancel_word.rs`
- deployment: core pushed

## Start word's first hearing sent with the reply
- symptom: a reply began with words in another script that nobody said (nvim)
- cause (nvim log): after the on-device start word the stream first heard the utterance as unrelated words, then revised it to the start word and the sentence; the core keeps a piece's earlier wording when the new one is unrelated ("when unsure, keep the text"), so the first hearing went out with the reply. It was the start word's first hearing
- fix: `voice.rs` `add_text`/`piece_set`: when the revised wording starts with the start word, the earlier wording of that utterance is not kept (words before the start word are never part of a reply)
- kept fixed by: trace `a_start_word_heard_first_as_other_words_is_not_sent`
- deployment: core pushed; web and nvim take it with the next core build

## A lag after leaving input or command mode; words said just before the next command lost
- symptom: a long lag after leaving input or command mode
- cause: reading waited for the last transcript (web median about 3 s, far longer with a slow upload). In Neovim the utterance stayed open for the silence after the end word (1.9-2.0 s more), and a misheard end word held the reply about 9 s. Found on the way: a start or command word right after the end word sent the reply without its last piece (web log)
- fix: `voice.rs` `reply_tail` (reading goes on at the end word, web only: a stream still listens for the last words), the end word closes the utterance for a stream, `end_misheard`, and `late` (the reply waits for its last piece while the next session is open)
- kept fixed by: `tests/voice_sim.rs` `reading_goes_on_at_the_end_word`, `a_command_word_right_after_the_end_word_loses_no_words`, `a_stream_exit_does_not_wait_for_the_silence`; web scenario `readingGoesOnAtTheEndWord`
