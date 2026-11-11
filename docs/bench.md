# Benchmark harness

(authored by agents)

stage 1 of `docs/daemon-design.md`: the load gate's workload, run on any amh binary
- run: `bench/run.sh BINARY` prints one JSON summary; needs `python3` and `strace`; about 2.5 min
    - 2 fresh runs: one for latencies, one under `strace -e flock` for lock waits, since strace slows every command
- isolation: nothing live is touched
    - `env -i`, temp `HOME`, `TMPDIR`, `AMH_STATE_DIR`, `AMH_CFG_DIR`
    - `bench/isolate_env.py`: copy of `env.toml` (`AMH_BENCH_ENV`, default the machine's) keeping only `[mail]`, `human_address` = `agent_address`; Omnigent and proxy URLs point at the stub; fallback off
    - `bench/bin/getagentsmd`: fixed text, no network
    - cleanup kills detached starts by their `AMH_STATE_DIR`
- `bench/omnigent_stub.py`: in-memory subset of the Omnigent API amh calls, also answers any non-`/v1/` path as the proxy
    - agents, hosts, session create/get, events (always `queued`), items, resources
    - knobs: `--latency-ms` (default 5; `BENCH_STUB_LATENCY_MS`), `--fail-rate`, `--history-delay-s` (for chaos stage)
    - `/stub/stats`: sessions, sessions with a message, max session creations in flight; `/stub/messages`: arrival time per message
- `bench/load.py`: the workload
    - seed 10 tasks, then at once: 100 `amh task start`, 10 clients x 100 `amh tell agent seedK.md`, 20 clients looping `amh agent status` until tells end
    - starts done = the stub saw the first prompt of all 100 new sessions; `start_wall_s` counts from load start
    - delivery: tell-return -> stub arrival (clamped at 0), and tell-start -> stub arrival
    - lock waits: duration of each blocking `flock(LOCK_EX)`; `flock_calls_by_kind` is the "no flock on request path" check
    - `n_sqlite_busy`: `SQLITE_BUSY`/`database is locked` in stderr
- `launch.starts_per_minute` = 1000 (`BENCH_STARTS_PER_MIN`): the default 2/min would take 50 min for 100 starts, measuring the limit, not amh
- CI: `.github/workflows/ci.yml` runs `cargo test`, `tests/chaos.sh` once it exists, and `bench/run.sh` on 71d2194 and HEAD, uploading the JSON; gates and appending to `docs/bench-results.md` come with the daemon stages
