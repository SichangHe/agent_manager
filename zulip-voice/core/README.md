# voice-core
(authored by agents unless marked 🧑)

🧑 "TeamTypeV and ltxp should be made bullet-proof. Also try to do so with amh web app and nvim_zulip if possible. Maybe they can even combine by writing the core in Rust and compiling to either WASM or native. Remember my order ideas of simulation tests and Verus specs in place of unit tests"

The logic of the voice web app (`../v2`, as WASM) and nvim_zulip (as a native library), written once as pure state machines: events in, actions out; no I/O, clock or randomness inside.

- `src/ratecap.rs`: per-key Zulip call cap. Verus proves at most `cap` starts in any window
- `src/outbox.rs`: one outgoing message. Verus proves one request in flight at a time, check before re-posting after an unknown outcome, final states stay, nothing goes out offline
- `src/reply.rs`: the ledger of dictated replies, through which `voice.rs` opens, ends, cancels, restores and closes every session. Verus proves: a reply (its words, across a false cancel undone) is sent at most once; only the end word or the silence timer sends, never an empty reply or one with the cancel word, and the timer never sends a reply restored after a false cancel; words said anew are never dropped (sent, or kept as a draft); a reply is discarded only by a cancel or when nothing in it can be sent; a false cancel brings back the very reply it discarded
- `src/sound.rs`: the one sound slot. Verus proves a start never replaces the playing sound and only its own `SoundDone` frees it
- `src/reads.rs`, `src/marks.rs`: the mark-read policy (which messages count as read: heard, cursor past, by hand, replacement of a read message). Verus proves only those reasons pass the gate (`marks.rs`); `tests/reads_sim.rs` simulates it
- `src/ffi.rs`: the one C ABI (handles, numbers as `f64`) for the web app (WASM: `../v2/zulip.mjs`, `../v2/app.mjs`, `../v2/player.mjs`) and nvim_zulip (native, LuaJIT FFI: its `lua/zulip/core.lua`); not verified, Verus skips it. Bump `ABI` on any signature change
- `src/conn.rs`: the event queue connection (mirrors `createEvents` in `../v2/zulip.mjs`). Verus proves one request in flight, polls only with a queue from its latest event id, event id never goes back, no request before backoff ends, a lost queue triggers re-register + resync
- `tests/conn_sim.rs`: seeded simulation of the connection with lost answers, outages, expired queues, kicks, stalls, 429s; checks in-order gapless events per queue and catching up + Live once calm
- `src/play.rs`: playback decisions of `../v2/player.mjs`. Verus proves: nothing plays during an input session, stale load/start results are ignored, one awaited request, a boundary into audio that does not follow pauses first, errors wait out their backoff, items end once each in order
- `tests/play_sim.rs`: seeded simulation of playback with failing loads, rejected/blocked starts, stalls, non-following chunks, input sessions and user skips/pauses; checks audio only outside sessions, audio always matches the current item, items end in order, everything heard once calm
- `src/audio.rs`: the audio actor for sounds around the message audio: one line of jobs (spoken prompts, chimes) played one at a time; a holding job pauses the message, which resumes only when the line is empty; cancel drops every queued job at once; the human's pause outranks a pending resume. Not Verus-verified (plain Rust behind `cfg(not(verus_keep_ghost))`); `tests/audio_sim.rs` simulates it. The web app (`../v2/player.mjs`) and nvim_zulip (`lua/zulip/audio.lua`) perform its actions
- `tests/sim.rs`: seeded simulation of page + relay + Neovim on one key, with dropped requests, lost answers and outages; checks no 429, exactly-once delivery, and delivery once the network is calm

Commands:
- verify: `verus-0.2026.03.17 --crate-type=lib src/lib.rs`
- simulate: `cargo test --release` (`SIM_RUNS=N`, `SIM_SEED=S` to replay one seed)
- WASM: `cargo build --release --target wasm32-unknown-unknown` (`../v2/build.mjs` runs it)
- native release: `.github/workflows/voice-core.yml` publishes Mac arm64/x86_64 and Linux x86_64 libraries as release `voice-core-abi<ABI>` on each push touching this directory; nvim_zulip downloads them

`vstd` comes from crates.io, so plain cargo builds the same `verus!` source with the proofs erased.
