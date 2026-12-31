# Bugs: start, end and problem tones
(authored by agents unless marked 🧑)

above: [all bugs](../BUGS.md)

## End tone lost to a cancel word right after the reply (found by the daily fuzz, seed 19493)
- symptom: start word, words and end word in one transcript, then the cancel word at once: the reply was sent without its end tone
- cause: the end tone waited behind the start tone; every control word clears the waiting sounds, also one with nothing to end or cancel, which gives no tone of its own
- fix: `interrupt_for` keeps the waiting tone then
- kept fixed by: core `end_tone_survives_a_cancel_word_after_the_reply`

## Tone of a timed-out session lost when speech begins (found by the daily fuzz, seed 2825)
- symptom: a session with nothing said closed without its tone
- cause: the tone waited behind a spoken prompt; speech that began then dropped it, because `is_cue` (tones that speech never drops) did not name `Earcon::Empty`
- fix: `is_cue` names it
- kept fixed by: core `timed_out_tone_survives_speech`

## End tone lost when the spotter confirms the end word after the transcript (found by an agent)
- symptom (nvim e2e `end_word_kws_and_final`, `end_word_final_twice` on a Mac, every run): after "... tomato" the reply was sent but no end tone played
- cause: the transcript carried the end word first, so the core sent the reply and queued the end tone behind the start tone still playing. A moment later the on-device spotter's TOMATO hit arrived with no session open, and every control word "cuts every sound" (`on_keyword` -> `interrupt`), so the queued end tone was dropped. On a faster machine the start tone had already ended and the end tone was playing (it was cut but still logged as started), so Linux CI passed
- fix: an end word acted on from the transcript stamps the spotter's TOMATO time (`kw_ms`), so its own hit within `SAME_KW_MS` is "the same word again" and stops only spoken prompts, never the end tone
- kept fixed by: core `end_word_spotted_after_the_transcript_keeps_the_end_tone` (fails before the fix); nvim e2e `end_word_kws_and_final`, `end_word_final_twice`
- deployment: pending voice-core release (no ABI change)

## Indicator sounds sometimes disappear
- symptom: indicator sounds sometimes go missing
- cause: since dfaa82b problem cues are 2-3 s sentences instead of 0.3 s tones, so the human's next onset, a keyword or a switch now cut most of them before they were heard, and a sentence whose speech failed or timed out played nothing at all
- fix: the core says a sentence cut by speech, a keyword or a switch once more when the human is quiet (dropped if cut twice); a cue arriving while the waiting sound ends is still played; nvim plays the notice tone when a `say` fails or takes over 4 s
- kept fixed by: core `notice_cut_by_speech_is_said_again`, `cue_while_the_waiting_sound_ends_is_played`; nvim `tests/say_fallback.lua`
- deployment: pending voice-core release (ABI 3) and plugin

## Useless "something went wrong" tone
- symptom: a tone for "something went wrong" told nothing; problems should be spoken as sentences
- cause: shells played a generic `error` earcon for problems that have names (no previous/other conversation and others)
- fix: `error` plays nothing; named problems are their own sentences (`no_previous`, `no_other`, upload/transcription failed, rate limited, ...)
- kept fixed by: core `problems_are_named_sentences_and_a_generic_error_is_silent`, `problem_cues_are_sentences_through_the_sound_queue` (amended); nvim `tests/problem_cues.lua`
- deployment: pending voice-core release (ABI 3) and plugin

## End of messages spoken instead of a beep
- symptom: the end of the messages should beep again rather than speak, though it must stay clear whether reading is stuck or done
- cause: dfaa82b turned the end-of-queue cue (`nothing`) into a sentence with the other problem cues
- fix: a reading that runs out by itself is reported as tag 29 `QueueEnd`; the core plays the `end` tone (the old notes 587, 440), no sentence; a stop or a switch plays nothing
- kept fixed by: core `end_of_messages_is_a_beep`; nvim `tests/queue_end.lua`; web scenario `endOfQueueIsABeep`
- deployment: pending voice-core release (ABI 3), plugin and web deploy

## Problem tones are quiet and ambiguous
- symptom: the tone for nothing to play was too quiet and its meaning unclear; it should be a sentence
- cause: status cues used distinct tone sequences rather than words
- fix: core `earcon` turns problem/status cues into `Notice` sentences; existing wire key `help` carries literal core text, already rendered by both released shells
- kept fixed by: `problem_cues_are_sentences_through_the_sound_queue` tests the C ABI used by both shells
- deployment: pending client and core release

## Start sound not played
- symptom: the start sound sometimes did not play (nvim)
- cause (nvim log, several start words; the log does not record sounds, so this is the mechanism the replay shows): the onset of the utterance holding "Attention" arrives within a second of the keyword, and any onset stopped the current sound, the start sound with it
- fix: `voice.rs` `on_onset`: the start, command, done and cancel sounds (`cur_cue`) are not stopped by speech; spoken sounds still are
- kept fixed by: trace `the_start_sound_is_not_cut_by_the_speech_that_follows`
- deployment: core pushed

## A tone or the waiting sound was cut in the middle, with a click
- symptom: at a switch the waiting sound began and was cut a moment later; a cut at full level is a jump in the wave, heard as a click or a bang in the speaker
- cause: the waiting sound could start between a spoken switch and the agent's name, whose start stops it (seen 10 ms after its start); and every stop was hard: `src.stop()` or `pause()` on the web, the end of `ffplay` in Neovim
- fix: no waiting sound while a switch is being carried out (`switch_wait`), it plays after the name; the web's tones and waiting sound fade out in 20 ms when stopped (`fadingSource`), as long as the microphone's audio context runs
- fix, Neovim, every sound at every speed: `wtts --play` (works-tts v0.4.14 or newer) fades out on a signal, silent after 33 ms; amh.nvim `fading_player.lua` uses it where it is there, else `ffplay`, which cannot fade
- not fixed, web: speech and spoken prompts on an `<audio>` element, tones with no microphone open
    - on the iPhone the page cannot fade speech: iOS ignores an element's volume, and the bytes are Zulip uploads the page may not read (no CORS)
    - idea, not tried: the service sends the quiet moments of a clip with it, and a stop waits for the next one; that delays every stop. Not known: whether the iPhone's own pause cuts hard at all (find out first)
- kept fixed by: core `no_waiting_sound_is_cut_by_the_name`, web scenario `stoppedToneFadesOut` (rendered samples); works-tts `scripts/play-test` (rendered samples); amh.nvim `tests/fading_player.lua`
