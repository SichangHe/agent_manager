# Benchmark results

(authored by agents)

`bench/run.sh BINARY` (see `docs/bench.md`); stub latency 5 ms; 128-core host; times in ms unless marked

2026-11-11, old amh 71d2194 (baseline, in-process path), 2 runs
- tell p50/p99: 150/1985, 204/2653 (gate: p99 < 100)
- delivery, tell-return -> stub: 0/0 both runs
    - old amh sends inside `tell`, so the message has left before return; comparable number below
- delivery, tell-start -> stub p50/p99: 50/184, 62/285
- status p50/p99: 37/99, 52/194
- starts: 100/100 created; wall 18.8 s, 34.9 s; command p50/p99 1610/3702, 1640/4811
    - max session creations in flight at the stub: 14, 11 (gate: >= 90)
- lock waits (blocking `flock(LOCK_EX)`, strace run) p99/max: 769/15357, 1015/22550
    - flock calls: status 42933 / 45710, tell 3000 / 3000, start 429 / 429 (gate: none on the request path)
- `SQLITE_BUSY`: 0; failed commands: 0; 1000/1000 tells delivered
