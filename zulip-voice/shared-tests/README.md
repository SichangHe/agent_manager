# Tests both apps must pass
(authored by agents unless marked 🧑)

One list of made-up conversations (`scenarios.json`), run on the real web page and on the real Neovim plugin, each against its fake Zulip, fake speech and fake microphone.
The web app and the Neovim plugin must behave the same, speech included.

- web: `DIST=<build dir> node ../v2/test/shared.mjs [NAME...]`
- Neovim: in amh.nvim, `SHARED_TESTS=<this directory> tests/e2e/shared.sh [NAME...]`
- `SHOW=1` prints the outcomes, `STEPS=1` each step
- only outcomes are compared, never timing: the web hears final texts, Neovim also partial ones

A scenario
- `seed`: messages there before the app opens (`days_ago`: sent that long ago); every world also has one read message in `alpha`, the thread shown at first
- `retired`: names of threads the voice service calls closed
- `priorities`: thread name to the task's number (lower first; negative ones are usual)
- `autoplay` (default on), `voice` (default on), `spotter_misses` (no on-device keyword), `one_partial` (Neovim: the recognizer first prints an utterance whole), `only` (`web` or `nvim`)
- `slow`: a chunk of speech takes about 3 s instead of 1 s or less
- `steps`, in order
    - `post`, `edit` (`{as, topic, text}`; `as` names the message), `delete`
    - `say`: one utterance; control words by role: `{start}` `{command}` `{end}` `{cancel}`
    - `segment` (Neovim): the recognizer commits what it heard, as it does at the first pause after 8 s
    - `wait` for `reading` (steady, no sound of the app on), `started` (at once), `posted`, `mode`, `thread`, `paused`, `quiet`; `pause` ms
    - `tap` a message (Neovim: the read key on it), `key` `play`, `open` a thread, `type` a reply and send it
    - `net` false or true, `update` (live update of the app), `reload` and `second_tab` (web)
- `expect`, checked after 2.5 s of silence: `heard` (a jump or repeat starts a new line), `said` (among the prompts), `posted`, `unread`, `thread`, `mode`, `draft`
    - Neovim may start a reading while a tone plays or just before a jump and stop it within 0.4 s: such a start is left out of `heard`
- `known_failing`: `{web, nvim}` with the cause; the run fails when such a scenario passes, so remove the entry with the fix

Not covered here: how speech sounds. The fakes check the text asked for, not the audio (pauses, "=", dollar amounts are tested in `../speech-clean/`).
