---
name: voice-doctor
description: Diagnose and fix a user's zulip-voice problems (web app or nvim_zulip): find their logs and audio, replay the failure, add a test, fix it in the core, ship it.
---
# Voice doctor
(authored by agents unless marked 🧑)

🧑 2026-12-14: "Any user of this thing would want to have a setup that includes a dedicated agent. They would know to get the log that we've been using, and be able to diagnose these."

Read this when the human reports a voice bug. Paths are relative to `agent_manager/` unless absolute. Repos: `agent_manager` (relay `zulip-voice/service`, web app `zulip-voice/v2`, shared Rust core `zulip-voice/core`) and `nvim_zulip` (Neovim plugin).

## Where the logs land
All in the relay's state dir, `~/.local/state/zulip-voice/relay/` on the relay machine (`VOICE_RELAY_STATE`; protocol in `zulip-voice/service/protocol.md`):
- `client.log` (rotates at 1 MiB to `client.log.1`): what "send log" uploads. Web: the log button, a "problem: ..." auto-send, "reconnected after ..." auto-send, or the voice command; Neovim: `:ZulipVoiceLog`. Each request is appended as `=== <UTC ISO time> <label>` (`service/relay.mjs` `appendFile`).
  - Web labels: `manual`, `voice command`, `problem: ...`, `reconnected after ...`, `unsent from <time>: <label>` (a log kept after a failed send), split as `<label> part i/n` (`v2/voice.mjs` `sendLog`; only the newest ~18000 chars are sent). Lines: `HH:MM:SS.mmm <cat> <msg>` (UTC); first line of a page session `app session start ua=...`. After the lines comes `--- status ---` (`v2/app.mjs` `debugStatus`): build, keywords, `ua:`, events, stt p50/p90 + server work, voice/player state, api calls, `latency ...`, view.
  - `auto: slow playback` (web, automatic): a wait for audio over 8 s, counted from the player's `loading` to `playing` minus time held for the human (paused/blocked), at most one per 10 min per browser, never on cellular/data saver (`v2/playwait.mjs`, `reportSlowPlayback` in `v2/app.mjs`). Find them: `grep -n '^=== .* auto: slow playback' client.log`. First line `wait <msgId:idx> total= active= held= errors= <steps>`; steps are `+ms` from the wait start: `tts-sent`, `tts-joined` (a batch already in flight), `tts-back(rt= attempts= late-answer-used post= lag= queue= work= synth= back=)` = round trip, posting, Zulip to relay, relay queue, relay work (render+encode+upload; `synth` = GPU part), result's way back; `tts-failed`, `error` (the core's 45 s load stall or a failed load), `audio-url`/`in-slot`, `canplay` (element load), `play()`. Then `--- log from N s back ---` (the lines from 5 s before the wait) and the status block. Every start after a load also logs `lat wait ...` with the same breakdown. `lat playback total=` is NOT a wait: it counts from the message's server time, so it includes waiting behind earlier messages and the human's own sessions.
  - Neovim labels: `nvim_zulip i/n` (`lua/zulip/voice.lua` `send_log`, ring of 2000 lines, parts of 9000 chars), lines `HH:MM:SS <msg>` in LOCAL time, no `ua`. Parts are sent concurrently, so they can land out of order: collect every `=== ... nvim_zulip i/n` with the same n near the same time and concatenate by i (or sort by line time).
  - `recent voice (<label>)` / `nvim_zulip recent voice` entries name a `recent/<time>_<id>/` dir beside `client.log`: segments `HHMMSS.mmmZ.<ext>`, `timeline.txt` (log lines per segment), joined `all.m4a`. Newest 10 per user, none past 14 days. Missing? look for `recent voice not uploaded: <why>` (setting off / nothing recorded / metered network).
  - `service/mark-analyzed.mjs [ISO_TIME]` marks entries up to a time analyzed; the relay prunes them within the hour.
- `relay.log`: per request `<op> id=... lag=..ms queued=..ms work=..ms total_here=..ms <detail>` (`tts`, `stt`, `send`, `log`), and once a minute `stt last minute: n= p50= p90=`, with `WARNING: slow, GPU contended` when p50 > 1.5 s. The web status block repeats this as `stt: ... WARNING: speech-to-text is slow`.
- `requests.json`: request ids seen and the message ids to clean up.
- `keep/clips/` (the human's speech clips, 7 days, mu-law WAV), `keep/noise/` (clips the web noisy-room detector kept, not transcribed).
- On this Mac (launchd, `zulip-voice/launchd/`): `~/.local/state/zulip-voice/workers/{stt,tts}.log`, `~/.local/state/zulip-voice/wstt-relay.log`.
- Neovim local: nothing is written to a log file; the ring is in memory (`require("zulip.voice").log_lines()`). Recent voice in `stdpath("state")/zulip_recent` (`:ZulipVoiceRecent` shows segments with the lines heard in each); outbox `stdpath("state")/zulip_outbox2.txt`; settings `zulip_voice.json`. Neovim runs speech locally (`wstt` spotter/STT, `wtts`): `speech: local: wtts (via=none ...)`.

## Reading the lines (web categories; nvim prints the same core texts without a category)
- `vc`: voice control. `on-device keyword: <word>` / `on-device command: ...`; `clip <ms>ms (<ms>ms speech) for the start word | in reply | for the question`; `start-word clip with no local keyword ...: checking on the server` or `...: not uploaded` (dropped; `over the waiting sound` = its echo); `heard "<text>" (speech, no_speech, logprob)`; `stt failed: ... retry`; core texts via `act.log`: `cancel: reply discarded`, `empty session timed out` (a session with no speech closed). Nvim: `voice control: reply sent: "<text>"`.
- `kws`: spotter loading/`ready in`, `keywords (<lang>): ...`, `late audio frames: N ms` (main thread stalled).
- `mic`, `audio`: microphone open/lost, playback; `recent`: recent-voice upload.
- `lat`: `<label> total=Nms <stages>` (`v2/latency.mjs`). Nvim play latency: `play-start +N ms: <step>` then `play-start: total N ms (...)` or `abandoned before first audio` (`lua/zulip/trace.lua`; "first audio" is approximate).
- `PROBLEM <why>` (web) triggers an automatic log.

## How to work
1. Find the complaint time; read ~2 minutes before it. Web times are UTC, nvim local.
2. Check load first (`uptime`, the GPU warning above): a busy machine looks like every bug at once.
3. Classify: logic (wrong action, eaten input, overlapping sound) or hearing (missed/false keyword, bad transcript).
4. Turn it into a failing test before fixing (below). Add a `zulip-voice/core/BUGS.md` entry: symptom (human's words), date, cause, fix, what keeps it fixed, deployment.
5. Fix behavior in `zulip-voice/core` so both apps get it; the web app and nvim_zulip only render core actions.
6. Ship (below).

## Replay and test
- Core (`cd zulip-voice/core; cargo test`):
  - `tests/voice_sim.rs` replays `tests/traces/*.trace`: `cfg key=value`, `topics a|b`, `<ms> <event>` (`kw ATTENTION`, `onset N`, `partial N text`, `final N text`, `thread b`, `tap send`, `message`, `waiting`, ...; full list in `replay()`), then `expect send <text>` / `expect nosend` / `expect act <Debug text>` / `expect idle` / `expectcount`. Copy the log's event order and times into a new `.trace`; it is picked up automatically.
  - `tests/app_policy.rs`: playback/dictation decisions the web app moved into the core. Other `*_sim.rs`/`*_golden.rs` cover sends, reads, connection, play.
  - `playtest/`: text timelines of the core (`cargo run --release --example playtest -- playtest/scripts/X.pt`).
- Web (`cd zulip-voice/v2`, see `test/README.md`): `node test/unit.mjs`; `node test/scenarios.mjs [name]` (headless Chromium/WebKit/Firefox against `test/fake-zulip.mjs`; `fake.replay([...])` replays a sequence from a log; `test/scenarios-at.sh <fix>^ <name>` must print `FAIL`); `test/e2e.mjs` uses the real Zulip/relay/GPU (not the gate). Playwright: `PLAYWRIGHT_MODULE=/path/to/node_modules/playwright/index.js` (the default path in `test/lib.mjs` is the Linux box's).
- Neovim (`cd ~/dev/nvim_zulip`): `tests/all.sh` (unit) and `tests/e2e/all.sh` (real plugin + core vs fake Zulip/wstt/wtts, `tests/e2e/flows.lua`); both use the published core unless `ZULIP_VOICE_CORE_LIB=path/to/libvoice_core.{dylib,so}`.
- Hearing: `wstt record --input FILE --no-clipboard` prints `kws: WORD t=S` (pad ~0.3 s after a clip ending at the word). Batch: `zulip-voice/research-kws/trig/keptclips_eval.py` (kept clips through the app's spotter setup, `CLIPS=` dir), `realnoise_eval.py`, `research-kws/kws.py`; models via `research-kws/fetch-models.sh`. Only publish clips without private content.

## Ship
- Commit, `git pull --rebase`, push (`agent_manager` main; `nvim_zulip` main).
- Web: `zulip-voice/v2/deploy.sh` (`v2/DEPLOY.md`): needs the `web-tests` GitHub run of that exact commit to pass (`unit` + `scenarios` x3 browsers); `DEPLOY_REF=<sha>` deploys another commit; `--local-tests` runs them here; no run -> `gh workflow run web-tests --ref main`. It refuses uncommitted v2 changes and reverts Pages if the live check fails.
- Core for Neovim: a push touching `zulip-voice/core/**` runs `.github/workflows/voice-core.yml` (or `workflow_dispatch`): builds, runs nvim and web e2e against the new library, then publishes release `voice-core-abi<N>` (`ABI` in `core/src/ffi.rs`). The plugin downloads it; bump `ABI` on a breaking FFI change.
- Neovim plugin: push `nvim_zulip`; installed plugins self-update once the commit passed CI (`lua/zulip/update.lua`).
- Relay/workers (this Mac): `launchctl kickstart -k gui/$(id -u)/io.github.sichanghe.zulip-voice-{relay,tts,stt,wstt}` after changing `service/` or the speech workers; elsewhere the user's systemd units (`README.md`).

## Standing rules
- Shared behavior lives in the core so both apps get it: `core/README.md` (🧑 quote at top), `core/tests/voice_sim.rs` "both apps must behave identically" (🧑 Dec 2), `nvim_zulip/docs/voice.md` (🧑 "similar to the web").
- Quote the human in code comments and docs with 🧑 and the date (e.g. `// 🧑 2026-12-02 "send log does nothing"` in `v2/voice.mjs`); scenarios carry `// 🧑 "<the report>"` (`v2/test/README.md` step 1); docs carry `(authored by agents unless marked 🧑)`.
- A test must fail before the fix and pass after (`v2/test/README.md` step 5; `BUGS.md` "kept fixed by").
- Every test passes, every run; a flaky test is a bug to find and log, not to rerun: practiced in `core/BUGS.md` (e.g. the SIGPIPE and Chromium-on-macOS entries) and commit 54390bc "Fix flaky tests"; no earlier doc states it in words.
- Publish the web app only through `deploy.sh` (🧑 "Make sure this mechanically can never happen again", header of `v2/deploy.sh`); a core release must pass nvim and web e2e first (🧑 in `voice-core.yml`).
