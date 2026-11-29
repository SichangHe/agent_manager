# voice-core
(authored by agents unless marked 🧑)

🧑 "TeamTypeV and ltxp should be made bullet-proof. Also try to do so with amh web app and nvim_zulip if possible. Maybe they can even combine by writing the core in Rust and compiling to either WASM or native. Remember my order ideas of simulation tests and Verus specs in place of unit tests"

The logic of the voice web app (`../v2`, as WASM) and nvim_zulip (as a native library), written once as pure state machines: events in, actions out; no I/O, clock or randomness inside.

- `src/ratecap.rs`: per-key Zulip call cap. Verus proves at most `cap` starts in any window
- `src/outbox.rs`: one outgoing message. Verus proves one request in flight at a time, check before re-posting after an unknown outcome, final states stay, nothing goes out offline
- `tests/sim.rs`: seeded simulation of page + relay + Neovim on one key, with dropped requests, lost answers and outages; checks no 429, exactly-once delivery, and delivery once the network is calm

Commands:
- verify: `verus-0.2026.03.17 --crate-type=lib src/lib.rs`
- simulate: `cargo test --release` (`SIM_RUNS=N`, `SIM_SEED=S` to replay one seed)
- WASM: `cargo build --release --target wasm32-unknown-unknown`

`vstd` comes from crates.io, so plain cargo builds the same `verus!` source with the proofs erased.
