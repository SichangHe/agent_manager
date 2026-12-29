# Traps in the web app, relay, core and their deployment
(authored by agents unless marked 🧑)

problems that came up before and that no test catches; read the part you are about to touch. Faults with a test: [bugs](core/BUGS.md); the plugin: [its traps](https://github.com/SichangHe/amh.nvim/blob/main/docs/pitfalls.md)

before you deploy the web app or restart a service
- users may be talking: a restart loses what the relay is transcribing, a new build swaps the open page
    - web app: only after 10 minutes without voice use; relay: only while no request runs. No script checks this
- a pushed relay or speech server fix runs nowhere yet
    - the services run from the checkout named in their launchd or systemd file, not from your worktree: `git pull --ff-only` there, then restart
    - the relay loads a core built on its machine and not in Git: before the restart run `cargo build --release --target wasm32-unknown-unknown` in `core/`, else it runs with the old one or does not start
- Playwright's WebKit hung a deploy for hours on macOS 14
    - `LIVE_CHECK_BROWSERS=chromium,firefox v2/deploy.sh`; CI still runs WebKit
- pages, relay and Neovim plugins of several versions run at the same time (`deploy.sh` keeps 10 old builds)
    - words or fields that change with an update: the side that sent them must read them, the other must accept both; saved state too
        - 405e20b: the relay turned control words into its own tokens, which an older page did not know
    - a client from before the ping answer's `closedMore` misses closed threads, so old ones are back in its list: update that client

before you add or change a file of the web build
- add it to `version` in `v2/build.mjs`, else open pages never learn of the new build (a change of the spotter alone did that)

before you change the relay or a speech service
- a timeout at the client does not stop the speech server: it finishes the first request, and the retry waits behind it
    - retry only after a dropped connection, inside 1 total limit (`sttWithRetry`)
- each Zulip key has a limit of calls per minute, shared by everything that uses the key: unbounded deletes left replies at "sending" and sounds missing
    - cleanup goes through `mayDelete` and `MAX_DELETES_PER_SWEEP`
- a language forced on Qwen3-ASR translates: mixed Chinese and English came out as English
    - `language=None` for replies; forced only for short keyword clips (`transcribe_qwen3`)
- `wstt serve` ends after 10 idle minutes, and the next clip waits for the model to load: keep `keep_warm` in `mac-speech.py`
- heavy work on the machine that serves speech slows live requests: speech made ahead yields to transcription, the worker runs at nice 10

before you change a setting or default
- the web app and the plugin each hold their own defaults, and the plugin saves them: change both, and treat the old saved value as unset
    - the silence that ends a reply was 20 s here and 6 s there for 7 weeks

before you write a test or a workflow
- this repository is public, commit messages too; text and voice of the user are private
    - test texts, traces and clips are made up from nothing, never a real sentence with words swapped, never taken from logs or recordings; times and measurements are round
    - comments and docs say what must work, without quotes, dates, devices or names from real use. A quote marked 🧑 stays only if it is a rule for this software
    - a test that looks for spoken words must look for words of its own made-up text: one still searched for the old ones after the text was replaced, and could never pass
- many browser scenarios fail at once with "timeout waiting for log line /command spotter/": first compare their times with those of a green run
    - once all were 1.2-4 times slower, the spotter was ready only after 14-36 s, and the same commit passed when run again (`gh run rerun ID --failed`). Likely a slow runner, not proven: GitHub gives a private repository fewer CPUs
- after a rerun, `download-artifact` without a `pattern` also brings the logs of the failed attempt: they landed in the release of the core
- a push trigger with `paths` but no `branches` also runs for tags: each release repeated all tests
- a workflow step `test | tee log` passes when the test fails: GitHub's default shell has no `pipefail`
    - `defaults: run: shell: bash`, as in `web-tests.yml`; it hid every failure for 19 days
- `fakeMic: true` plays a tone, which can count as speech that never ends: `fakeMic: 'silent'` unless the test needs sound
- `v2/test/lib.mjs` (real Zulip) needs `PLAYWRIGHT_MODULE` when Playwright is installed elsewhere, and the IDs of the test channels and accounts in the environment
- never test the relay through a real user's account: it acts as that user. Use the fakes, or a guest made for the test

before you judge a log
- "announce" is when the clip was asked for, not when it was heard: use the lines "heard to its end after"
- after a deploy the log can start with the old build: the page opens its kept copy, then swaps. Find the swap first
- "start words got slow" can be a missed detection, not slow code: look whether the spotter fired before you search the commits

before you commit
- look at the deleted files: a commit from an incomplete tree removed 156 (undone in 8c50acf)
- push to `main`: 33 commits once stayed on 1 machine only
