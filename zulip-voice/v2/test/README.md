# Tests

- `unit.mjs`: node unit tests (run by `deploy.sh`)
- `scenarios.mjs`: regression scenarios, the built page in headless Chromium, WebKit and Firefox against `fake-zulip.mjs` (run by `deploy.sh`; a failure stops the deploy)
    - `DIST=<build dir> node test/scenarios.mjs [name...]`; without `DIST` it builds into a temp dir; `BROWSER=webkit|firefox` for the others; `SCENARIO_TIMES=1` prints times
    - no real Zulip, relay or microphone; about 15 s per browser
    - `test/scenarios-at.sh REF [name...]` runs the current scenarios against the app as of `REF`
- `e2e.mjs`, `lib.mjs`: slow, real Zulip, real relay and GPU (uses the human's rate limit; not part of the deploy gate)
- `live-check.mjs`: the bundle loads without errors (also run on the live site)

## Adding a scenario for a bug

1. Add `scenarios.<bugName> = async ctx => {...}` to `scenarios.mjs`, with a comment saying the report in plain words (no quote, no date) and the fix commit.
2. `const {fake, app} = await world(ctx, {seed, topic})`: `seed(fake)` sets up the server before the page loads.
3. Recreate the report with the fake's script API, then assert on the page (`app.waitFor`, `app.waitLog`, DOM, `window.__voice`) and on what the server saw (`fake.isRead`, `fake.messages`, `fake.calls`):
    - `fake.post({sender, topic, content, unread})`, `fake.setRead(ids)`, `fake.edit`, `fake.remove`
    - `fake.setFault('down')` cuts connections (polls in flight too); `fake.setFault('limit', ms)` answers 429; `fake.clearFault()`
    - `fake.holdRelay(true)` makes the voice relay answer nothing until `holdRelay(false)`; `fake.setPriorities({topic: n})`
    - `fake.replay([{at: ms, do: 'post' | 'read' | 'fault' | 'clear' | 'edit' | 'delete', ...}])` replays a sequence copied from a debug log
    - `world(ctx, {live: true, fakeMic: 'tone'})`: its own copy of the build; `swap(edit?)` publishes a newer build (new hash in every module URL) and waits until the page runs it; `window.__gum` counts `getUserMedia` calls; `window.__boot.stats()` counts live timers and listeners
    - a TTS request gets a real silent WAV (`ttsMsPerChunk` long per chunk), so the page's `<audio>` elements play for real
4. A missing endpoint answers 404 `fake zulip: unhandled ...` in the page log: add it to `handle()` in `fake-zulip.mjs`.
5. Prove it fails before the fix: `test/scenarios-at.sh <fix commit>^ <bugName>` must print `FAIL <bugName>`; the same on `HEAD` must pass.
    - a guard for behavior without an earlier bug (e.g. the 429 gate): break the code in a copy of the build and check it fails there
6. Keep it fast: waits only on conditions (`waitFor`), no fixed sleeps longer than the thing being waited out.

## Scenarios shared with Neovim

`shared.mjs` runs `../../shared-tests/scenarios.json` (its README describes it) on the page. A bug that could be in both apps goes there, not in `scenarios.mjs`.

- speech there takes 1 s per chunk whatever its text (3 s with `slow`); in Neovim it takes 25 ms per character (200 with `slow`). A scenario that depends on how long speech takes needs `slow`, not a long text
- the first tap (`unlock`) lands in the feed: a long last message may lie under it and is then read from there (seen in Chromium; read from the result, not looked at in the page)
- they run in Chromium only (`web-tests.yml`)

## On a machine without ffmpeg or browser libraries

- `guest-isolation.mjs` (the relay, also run by `unit.mjs`) needs only a stand-in `ffmpeg` first in `PATH`: it copies input to output, and prints `Peak: -3.0 dBFS` to stderr when called with `ebur128`. The rest of `unit.mjs` was not tried with it
- `first-audio.mjs` and `player-once.mjs` need neither
- the core is published only by the workflow `voice-core`, which starts for changes under `zulip-voice/core/`. After a failure fixed by a change elsewhere (shared-tests, amh.nvim) start it by hand: `gh workflow run voice-core.yml --ref main`; running the failed job again takes the old commit
