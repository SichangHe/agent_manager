# Voice client v2
(authored by agents unless marked 🧑)

why a rewrite
- 🧑 "Replace this agent. This app is all garbage. Redesign and rebuild from scratch and only reuse code as suitable"
- 🧑 "Stop suggesting using a tunnel. We are using the Zulip servers as the tunnel. The real problem is not Zulip. It is garbage front end."
- 🧑 "Having some delay between sending and receiving or playing things is normal, but the UI should not be glitched"
- old client (`../index.html` etc.) stays in place and keeps working; v2 shares only the account key `zulip-voice-account` and the relay protocol

shape
- static files, no framework, no server; browser talks to Zulip directly as the human
- speech goes through the voice service (`../service/protocol.md`), a consumer-agnostic API shared with nvim
- files (each one concern)
  - `text.mjs`: pure; message parsing, markdown blocks, speech chunks; same file used by the service (`speechPieces`)
  - `model.mjs`: pure state; messages per topic, unread, play items
  - `zulip.mjs`: REST client returning `{ok,...}` unions; event loop with watchdog
  - `voice.mjs`: STT/TTS/ping over the relay channel; pre-rendered clip cache
  - `player.mjs`: clip queue on two `<audio>` elements
  - `recorder.mjs`: mic to 16 kHz WAV clips cut at pauses
  - `kws.mjs`: on-device keyword spotter (sherpa-onnx WebAssembly)
  - `grammar.mjs`: pure; voice-command grammar (start/end/command/cancel words, navigation phrases, agent-name ranking)
  - `voicecontrol.mjs`: hands-free sessions (standby, input, command modes), switch question; owns the recorder and spotter
  - `dictation.mjs`: manual dictation from the microphone button
  - `reads.mjs`: read flags, queued and flushed to Zulip
  - `account.mjs`: login, id discovery, relay muting; `store.mjs`: localStorage JSON; `chrome.mjs`: toast, banner, tap flash, level meter
  - `view.mjs`: DOM builders; `app.mjs`: wiring, feed, playback order, switching, sending
  - `log.mjs`: debug timeline; `build.mjs`: hashed static bundle
- tests: `test/unit.mjs`, `test/e2e.mjs` (real WebKit iPhone viewport, real Zulip, relay and GPU); see `test/lib.mjs`

screen
- messages fill the screen; top bar hides while scrolling down
- agent chip (top left) opens the agent list; dot shows connection; tap dot for debug
- agent text is plain, the human's is a bubble; unread agent messages have a dot
- dock: previous, play/pause, next, speed (0.1 steps, 0.5 to 3.0), Auto; composer with mic and send
  - dock transport row hides when scrolled away and idle
- account setup, autoplay and speed live in Settings; debug is one tap from the connection dot

reading
- reading unit = chunk: a few sentences of one markdown block, at most 240 chars; titles and code blocks are not spoken
- tap a message or sentence: read from there and continue through all later agent messages
- previous/next move by message; previous restarts the current message first
- autoplay on (default, only the user turns it off): reads only unread agent messages of the open agent, oldest first
  - new messages append to the running queue; playback never turns autoplay off
  - a message is read after its last chunk ends (flag sent to Zulip in batches, retried until accepted, persisted)
  - interrupted or paused messages stay unread
  - needs one tap after page load (iOS); the banner says so instead of failing silently
- `[switch: TASK]` line in a new agent message: hidden; after that message is spoken the app switches to TASK (toast with Back)

audio engine (`player.mjs`)
- iOS plays an element without a gesture only after it played once from a gesture
  - `unlock()` primes both elements on the first `touchend`/`click`; no element is ever created later
- clips are requested up to 3 ahead; the next element loads only when the current one ends
  - why: loading a second element during playback stalled WebKit playback 1.2 s (measured); gap now about 150-220 ms
- `NotAllowedError` gives status `blocked` and a tap banner; load/network errors give `error` and retry 3 times with backoff
- stall watchdog: no `currentTime` progress for 7 s reloads the clip

connection (`zulip.mjs`)
- one event queue for task messages, read flags, and relay results
- long poll with 65 s client timeout, quick (non-blocking) first poll after every restart
- restart triggers (`kick`): `online`, `pageshow`, page visible, frozen timer (>10 s gap), stalled poll
- queue lost: re-register, reload the open agent, treat missing messages as new
- failures back off 0.5 s doubling to 8 s; state `live`, `retrying`, `offline` shown by the dot
- all HTTP calls log method, path, status and ms into the timeline

dictation
- tap mic: audio is cut into clips at 0.7 s pauses or 10 s; each clip uploads and transcribes independently, text appears in order
- check button stops and keeps text; send button stops, waits for pending clips, and sends once
- cancel discards; failed clip shows a retry banner; playback pauses while dictating and resumes after

sending
- optimistic bubble; POST carries `local_id` and the queue id; the echo event removes the bubble
- uncertain failures (timeout, 5xx) check the topic for the same text before a retry is allowed to resend

debug (`conn` dot)
- status block: page visibility, event loop state, queue id, last ok age, voice ping, player slots
- timeline: connection, HTTP, events, relay requests with relay-side `queueMs`/`workMs`, audio element events, mic clips
- persisted (last 1500 lines), so a reload keeps the previous session
- buttons: Copy all, Test voice (ping), Reconnect, Clear

deploy
- `node build.mjs DIR` writes `index.html` plus hashed modules (`DIST=DIR node test/e2e.mjs` tests the bundle)
- publish (needs the human's approval): clone the Pages repo, `git rm` its old files, copy DIR in, commit, push
- publish only with `./deploy.sh "what changed"`: it refuses uncommitted or untracked sources, builds a clean worktree of HEAD, runs unit tests, loads the bundle locally in Chromium and WebKit (stops on any page error), publishes, checks the live page and rolls back on failure (`DEPLOY_DRY=1` stops before publishing)

self-test and log shipping
- `test.html` + `selftest.mjs`: tap-to-run phone checks (ping, audio unlock, TTS, two-clip stall, mic+STT, airplane reconnect, lock resume)
  - results are sent to the service after every step; Copy also works
- debug "Send to server" and an automatic send after each outage (at most every 2 min) use the relay `log` op
- server file: `~/.local/state/zulip-voice/relay/client.log` (rotates at 1 MiB); client log in localStorage capped at 800 lines
- recent voice (setting "Keep recent voice", `recent.mjs`): MediaRecorder segments of 20 s Opus while the microphone is open, in memory; the core (`recent.rs`) drops the oldest past 4 MiB (keeping at least 5 min up to 8 MiB) and says whether a log uploads them (not on cellular or data saver); a sent log is followed by one tar upload (segments + `timeline.txt`) that the relay unpacks into `relay/recent/<time>_<id>/` with `all.m4a`; Debug > Recent voice plays each segment with the log lines heard in it

cleanup (storage)
- clients delete their own request messages right after the result; relay deletes results after ack or 120 s, pre-rendered speech after 15 min
- relay sweep (every 15 s) deletes anything left in the relay channel past those ages, plus `dictation-*` (human) and `voice-*` (bot) uploads
  - needs the human key (`VOICE_HUMAN_ZULIPRC`, default `~/.config/zulip-voice/zuliprc`, server side only); env `VOICE_ORPHAN_TTL_S`, `VOICE_PROACTIVE_TTL_S`
- test: `test/e2e.mjs relayCleanup` (channel and uploads drain to empty)
- self-test is one Start tap; the mic step runs first because iOS audio contexts only start inside that tap

audio delivery and API budget (Zulip allows about 200 calls/min per user)
- constraint: browsers cannot `fetch` Zulip upload bytes cross-origin (no CORS); only `<audio>` elements load them
  - so the unit of delivery is a media file the element downloads itself; bytes cannot be pre-held as Blobs
- the service renders each agent message into bundles: a head bundle (chunk 0) then one tail bundle (all other chunks), AAC-LC mono 32 kbps `.m4a`
  - about 4.7 kB/s against 48 kB/s for the old 16-bit WAV (10x smaller); `offsetsMs` give each chunk's start inside the file
  - playback seeks inside one element: skip and chunk hand-over need no new request; the next bundle is loaded into the idle element once the current one is fully buffered
- the service renders all unread agent messages (also the backlog after a restart, listing via the human key every 10 min)
  - clips have no TTL; total cap 100 MB on Zulip; over the cap, read messages' clips go first, then oldest
- the client discovers bundles from the event stream and one backfill call per (re)connect; if none exists it asks for up to 6 chunks in ONE `tts` request (`texts[]`)
- calls per message on the phone: 0 for playback (events carry the bundle links), 1 for the read flag (batched every 15 s)
- calls per message on the service (bot key): upload 1, link 1, result post 1; deletes only at eviction
- service sweeps: expire every 60 s (no calls when nothing is due), orphan sweep every 5 min (3 list calls, at most 40 deletes)
- client no longer deletes its own request messages or sends acks; the sweep removes them after 2 min
- idle: only the event long poll; `e2e apiBudget` asserts under 60 calls/min over a 10 message session and at most 2 idle calls in 20 s
- 429: the client stops calling until Retry-After, shows "rate limiting" in the status strip; the relay waits and retries

reading state
- read flags are a forward-only watermark per topic: reading or scrolling past message N reads every earlier unread one
- last listening position (topic, message, chunk) is kept in localStorage on every chunk; reload resumes there
- scrolled-past messages (user-driven scroll only) become read

dictation clips are 16 kHz 8-bit mu-law WAV (16 kB/s, half of 16-bit); send never goes out with a failed clip

latency
- spans: `latency.mjs` logs one `lat <event> total=.. stage=..` line per start word, send, playback and switch; the debug sheet shows median/p90
- relay spans: results carry `timings {queueMs, workMs, eventLagMs}`; `service/probe.mjs` (timer every 5 min, test channels only) appends to `~/.local/state/zulip-voice/latency.jsonl`
- start word on the device: `kws.mjs` runs sherpa-onnx (WebAssembly, zipformer int8, about 21 MB once) on the microphone only while voice control is on
  - "attention" opens a reply session and pauses playback at once, no upload; "kangaroo" inside a reply ends it after 0.9 s of quiet and any pending transcripts
  - the server keyword gate stays as the fallback when the model cannot load (the energy detector plus Whisper path)
  - the npm wasm build targets Node: `build.mjs` patches two lines (no raw-fs guard) and `kws-shim.js` supplies `require("path")`; assets go to `kws-<hash>/`
  - build inputs: `npm install` in `v2/`, and the model files in `research-kws/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01/`

input mode pieces (voice control reply, 2026-11-26)
- 🧑 "you cut. The input into too many pieces. That is just unnecessary ... much longer pieces ... Basically, we need the end to end latency to be small"
- a spoken reply is one growing piece, not a clip per pause: pauses do not end it; the wait after the end word is the time to transcribe the open piece, so its length follows processing time: the longest piece that transcribes in about 1 s (the relay's measured stt work per second of audio, 0.1 s/s -> 10 s; clamped to 6-20 s), or at a pause after 80% of it; then the next piece starts
- while speaking, the whole piece so far is re-uploaded only to keep the shown text live: once per half piece (at least 5 s), and when a pause begins after such a gap; its transcript replaces the piece's text (older results never overwrite newer ones). Continuous speech at 0.1 s/s: 2 sends per 10 s, about 36 Zulip calls a minute; the wait after the end word is about 1-2 s
- refreshes wait for the previous one, and stop when Zulip calls this minute pass 60, X-RateLimit-Remaining (when readable) is under 40, or the account is rate limited
- the final piece, the upload and the send request wait out a 429 (Retry-After / X-RateLimit-Reset, up to 150 s) and retry; a toast says sending is delayed; nothing is dropped
- measured (Qwen3-ASR-0.6B, GPU 1, port 8771): about 0.1 s per second of speech at 15 s (1.5 s for 15.1 s of audio), 4.1 s for 27.7 s, 5.6 s for 42.8 s, 6.9 s for 70 s
- end word: the open piece goes as audio if its newest text is not back yet (the relay transcribes it), otherwise as text; text after the end word is dropped
- command mode keeps one clip per phrase; `recorder.setPieceMode`

live update (no reload: a reload loses the microphone and audio permissions on iOS until a tap)
- `index.html` loads `boot.mjs` (stable shell), which imports the app module named by `data-app`; build hashes every module URL, so a new build is a distinct set of modules
- `boot.mjs` owns `kept` (mic stream and context, `<audio>` elements and their unlocked flag, keyword scripts, `kwsBase`) and records every timer, frame and listener a version registers (patched globals); `dispose` removes them
- an app module exports `start({kept, handoff, host})` -> `{stop, idle}`; `stop()` saves cache and draft, `events.stop()`, `vctl.detach()` (recorder lets go of nodes, mic stays in `kept`), `player.detach()`, wake lock, log flush; returns the handoff
- handoff: `pausedItem`, `userHold`, `follow`, `nowMsgId`, `nowIdx`, scroll; everything else comes from localStorage (topic, cache, drafts, outbox, settings, voice mode); the event queue is registered afresh
- app polls `version.txt`; when newer and `idle()` (no playback or loading, no input session, empty draft, no unsent message, no open dialog, events live, no relay request pending) it calls `host.swap()`; a busy answer retries in 5 s
- `swap`: fetch new `index.html`, import the new app, load its stylesheet (any failure: nothing changed) -> recheck idle -> `stop` old, dispose scope, replace app DOM (not `<audio>`/scripts), `start` new
  - new `start` throws: new scope disposed, old DOM and stylesheet put back, old module started again with the same handoff (`handoff.restored` makes it log `swap not done`); that build is not retried; if that also fails, reload
  - refused: keyword asset dir changed (`kws-<hash>` scripts cannot load twice in a page): the banner stays, a tap reloads
- recorder `build` takes `kept.mic` when its stream is live: no `getUserMedia`; keyword spotter is freed and reloaded by the new version (start word is off for a few seconds)
- a human pause survives: new player is idle, `pausedAcrossSwap()` blocks autoplay, play resumes the paused chunk (chunk granularity, not the millisecond)
- known: late callbacks of the old version (a fetch in flight) may register a timer in the new scope; they only touch dead closures. A change to `boot.mjs` itself reaches a page only on reload

## Web app and Neovim plugin parity

🧑 "Keep the web app and the Neovim plugin in sync on features": a voice or reading feature added to one client is added to the other in the same change, or the gap is written down here.
