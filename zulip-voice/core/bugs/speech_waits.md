# Bugs: silence before or between pieces of speech; what the engine is given
(authored by agents unless marked 🧑)

above: [all bugs](../BUGS.md)

## 11 s to the first sound when several short messages are read at once (phone log, found by an agent)
- web only. At a cold start the page asks for the first piece and, at the same moment, for those behind it. Only pieces of the same message were marked as look-ahead (`ahead`); the first piece of each later message went out as if the human waited for it, too. The relay took a later one first: 6 s of queue before 3.4 s of work
- fix: `ensureBundle` in `v2/player.mjs`: only the item being loaded is waited for, all others are look-ahead. Neovim looks ahead only while it plays
- kept fixed by: web scenario `onlyTheFirstMessageIsWaitedFor`

## Over 14 s of silence between two pieces of a message (phone log, found by an agent)
- the second piece was made after 3 s; its result reached the page 9 s later
- probable cause, reproduced with the fake server, not proven for the phone: the event of the page's own request came, and the poll after it died. The check for a dead poll looked only at the poll open at the request, so the result was read back after 8 s, over a slow network
- also: the relay had one look-ahead queue, first come first served, so the piece waited 12 s behind speech for other threads
- fix: `posted` in `v2/zulip.mjs` looks for the event itself; `overdue` asks again when a result is not there after 4 s; missed results are read back after 6 s, not 8. Look-ahead for what may play later says `warm` and yields to look-ahead for what plays now
- kept fixed by: web scenario `pollThatDiesAfterOurPostIsNoticed`, `v2/test/guest-isolation.mjs` (both fail on the code before)
- log lines to look for: `the poll is dead`; `is late: the poll may be dead` also comes, harmlessly, when making the speech takes over 4 s

## Half a second of silence after every spoken name (measured on the engine's files)
- the speech engine ends every text with about 0.5 s of silence, and the message after a name waits for the end of the file
- fix, web: requests for names and prompts say `prompt`; the relay's `trimEnd` leaves 0.12 s (0.35 to 0.38 s less on 7 real clips, all still understood by speech-to-text). Pieces of a message keep their pauses
- Neovim makes its own speech and cuts it itself (`trim_end` in its `local_tts.lua`), to the same 0.12 s
- kept fixed by: `v2/test/guest-isolation.mjs`; Neovim `tests/speech_guard.lua`

## About 1 s of silence between the pieces of a message (phone log, found by an agent)
- web only; made more frequent by the short first chunk of the entry on the first sound below (more bundles per message)
- cause: the player loads the next bundle into a second audio element ahead of time, but passes over elements that are still loading. An element whose sound had ended, or whose load was no longer wanted (a switch meanwhile), kept that mark for good. When all were marked, nothing was loaded ahead until the page was reloaded, and every new bundle cost its load time (1 s on the phone)
- in older phone logs only a few waits found their bundle loaded. That this cause explains all of them is not proven: the log did not say why nothing was loaded ahead. It does now: `not-loaded-ahead(REASON)` in the `lat wait` line
- fix: `vacate` and `fill` in `v2/player.mjs` set an element's state in one place each
- kept fixed by: `v2/test/first-audio.mjs` (plays more messages than there are elements first)

## The first sound of a message took about 5 s (phone logs)
- belongs to the complaint that switching agents was too slow
- cause: the first chunk of a message went to the relay alone, but had up to 19 s of sound, which takes 5 s to make. Only local speech in Neovim split it short (`FIRST_SHORT`)
- fix, both apps and the relay: the first chunk is always split short (up to 80 characters, about 5 s of sound). The second chunk goes alone too (`pace::first_request`): a whole batch (3 chunks took 13 s) would come after the first is over. The relay's prepared tail begins with 1 chunk, and 3 chunks are warmed instead of 2
- the relay starts look-ahead requests of several chunks 0.4 s later than those of one chunk (they are posted together and can overtake each other)
- a chunk waited for is asked for alone also when its look-ahead request holds nothing else: that request may be queued at the relay behind other threads' speech
- cost: one more request per message played
- kept fixed by: `v2/test/first-audio.mjs` (no silence between chunks, made-up work times and network), core `the_first_chunk_is_split_short`, `cold_start_splits_the_first_chunk_off`, nvim `tests/batch_size.lua`

## The next part of a message came 15 s late (phone log, found by an agent)
- the wait had two causes: the relay's look-ahead queue (requests waited 17-35 s for 4-25 s of work), then about 10 s of dead network on the phone (not ours)
- found by reading: the page asks again for speech that took over 25 s, and the relay dropped the finished audio at the end of the first request, so the repeat was made again and the queue grew by itself. Two requests of nearly the same size in the log fit this; not proven that it was the whole queue
- proven by hashes of the texts in the relay channel: some texts were asked for three times, twice at once and once later
- the two in one second: reading that starts a little earlier asked again for the chunks behind it that another request already held (found by reading; not proven to be what happened there)
- fix: the relay keeps the chunks it made for 2 minutes (60 at most); the page's request ends before a chunk that is being made
- kept fixed by: `v2/test/guest-isolation.mjs` (a repeated look-ahead renders nothing), web scenario `chunksBeingMadeAreNotAskedForAgain`

## Playback waited 24 s though its speech was ready after 4 s (web log, found by an agent)
- cause: a wait ended only with the answer to the page's own request, which the network delayed; speech the relay had made by itself was stored and used for the next wait only. The event poll that died with the failed posts was noticed 9 s later, because only a post that worked checked it
- fix: `player.mjs` `orPrepared` (Neovim: `voice.on_prepared` in `player.lua`; only for the voice service, not local speech); `zulip.mjs` `postFailed` asks the poll again at once. Not changed: the relay keeps no copy of chunks over 80 characters it made ahead (`wavCache`), so it may make them twice
- kept fixed by: web scenarios `preparedSpeechEndsTheWait`, `failedPostAsksThePollAgain`; Neovim `tests/prepared_first.lua`

## Neovim read emoji and other symbols as "X", the web app did not
- symptom: Neovim still read emoji and symbols aloud as a letter; the web app did not
- cause: the shared cleanup gave words to some symbols and let thousands of others through; the web's engine is silent there, the Mac's engine sounds every one the same. Measured with wtts v0.4.11: any of 🎉 🔴 👍 ▶ │ made a sentence 0.25 s longer, and speech recognition heard "X"
- fix: the last rule of `speech-clean` (`unsayable`) lets only letters, digits and punctuation the engines know through; wtts v0.4.12
- kept fixed by: `speech-clean-vectors.json`; works-tts `scripts/e2e`
- to remember: Neovim keeps one `wtts --lines` process running, so an installed wtts speaks only after that process ended (SIGTERM; the plugin starts a new one at its next reading) or the plugin reloaded
