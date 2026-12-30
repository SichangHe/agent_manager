# Traps in the web app, relay, core and their deployment
(authored by agents unless marked 🧑)

problems that came up before and that no test or check catches; read the part you are about to touch. `scripts/check-rules.py` and the tests keep out others: their messages say why. Faults with a test: [bugs](core/BUGS.md); the plugin: [its traps](https://github.com/SichangHe/amh.nvim/blob/main/docs/pitfalls.md)

before you deploy the web app or restart a service
- users may be talking: a restart loses what the relay is transcribing, a new build swaps the open page
    - web app: as soon as its tests pass, no quiet period; relay and speech server: one short restart, only while no request runs. No script checks this
- a pushed relay or speech server fix runs nowhere yet
    - the services run from the checkout named in their launchd or systemd file, not from your worktree: `git pull --ff-only` there, then restart
    - the relay loads a core built on its machine and not in Git: when it is older than its sources, the relay's log starts with an `ERROR` that names the command; it runs on with the old one
- pages, relay and Neovim plugins of several versions run at the same time (`deploy.sh` keeps 10 old builds)
    - words or fields that change with an update: the side that sent them must read them, the other must accept both; saved state too
        - 405e20b: the relay turned control words into its own tokens, which an older page did not know
    - a client from before the ping answer's `closedMore` misses closed threads, so old ones are back in its list: update that client

before you change the relay or a speech service
- a timeout at the client does not stop the speech server: it finishes the first request, and the retry waits behind it. A new kind of request goes through `sttWithRetry`
- each Zulip key has a limit of calls per minute, shared by everything that uses the key: unbounded deletes left replies at "sending" and sounds missing
    - cleanup goes through `mayDelete` and `MAX_DELETES_PER_SWEEP`
- a language forced on Qwen3-ASR translates: mixed Chinese and English came out as English
    - `language=None` for replies; forced only for short keyword clips (`transcribe_qwen3`)
- `wstt serve` ends after 10 idle minutes, and the next clip waits for the model to load: keep `keep_warm` in `mac-speech.py`
- heavy work on the machine that serves speech slows live requests: speech made ahead yields to transcription, the worker runs at nice 10

before you change a setting or default
- the web app and the plugin each hold their own defaults, and the plugin saves them: change both, and treat the old saved value as unset
    - only those in `shared-tests/defaults.json` are compared by the tests of both: add a new shared one there

before you write a test or a workflow
- this repository is public, commit messages too; text and voice of the user are private
    - test texts, traces and clips are made up from nothing, never a real sentence with words swapped, never taken from logs or recordings; times and measurements are round
    - the check finds only account folders and dated quotes
    - comments and docs say what must work, without quotes, dates, devices or names from real use. A quote marked 🧑 stays only if it is a rule for this software
    - a test that looks for spoken words must look for words of its own made-up text: one still searched for the old ones after the text was replaced, and could never pass
- many browser scenarios fail at once with "timeout waiting for log line /command spotter/": first compare their times with those of a green run
    - once all were 1.2-4 times slower, the spotter was ready only after 14-36 s, and the same commit passed when run again (`gh run rerun ID --failed`). Likely a slow runner, not proven: GitHub gives a private repository fewer CPUs
- `v2/test/lib.mjs` (real Zulip) needs `PLAYWRIGHT_MODULE` when Playwright is installed elsewhere, and the IDs of the test channels and accounts in the environment
- never test the relay through a real user's account: it acts as that user. Use the fakes, or a guest made for the test

before you judge a log
- "announce" is when the clip was asked for, not when it was heard: use the lines "heard to its end after"
- after a deploy the log can start with the old build: the page opens its kept copy, then swaps. Find the swap first
- "start words got slow" can be a missed detection, not slow code: look whether the spotter fired before you search the commits

before you commit
- `git config core.hooksPath .githooks` once per clone: the hook refuses a commit that deletes many files. Without it nothing does
- push to `main`: 33 commits once stayed on 1 machine only
