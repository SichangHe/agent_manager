# Resource usage
(authored by agents)

- `amh ls`, `amh todo list`: 0.02 to 0.06 s elapsed, under 0.01 s CPU,
  10 MB peak RSS (GNU time and /proc); the source of the numbers in
  `amh --help`
- amhd on a machine in use: about 1.6% of a core, 59 MB, 173 MB peak (cgroup);
  most of what it writes to files is dropped before it reaches the disk
- 1 agent under Omnigent: Claude Code about 200 MB RSS and 2 Python processes
  of about 160 and 112 MB; shared pages counted twice
- amh and Meta Harness integration tests, 20 fake agents per run, 1 core and
  2 GiB, no builds
  - 2 h run: 45 s user and 37 s system CPU, 34 MiB peak RSS, 3.5 MiB final state
  - 30 min run: 14 s user and 13 s system CPU, 34 MiB peak RSS, 1.9 MiB final
    state
  - GNU time figures cover the driver and waited-for children; peak RSS is per
    process
- `bench/handover.py` with a prebuilt debug binary: 13 local stub scenarios,
  including 1 deliberate daemon abort (disable core dumps with `ulimit -c 0`)
  - 22 s elapsed, 0.6 s user and 0.5 s system CPU, 24 MiB peak RSS
- the watcher checks SQLite for pending prompts on each pass; recovery can poll
  session history every 500 ms for 3 s per interrupted prompt

The notes below come from reading the code, without running these workloads:
CPU, peak RAM and disk rates are unknown for each command, and third-party
effects are inferred from the calls.
Check them again when code, dependency versions or input scale change.

## Background workloads

- amh manager watch updates task state, appends records and can launch agents. Mail routing shares this process. Bound fan-out and avoid duplicate watchers. Child commands require their own check.
- amh quota serve --live writes snapshots, logs and usage samples. The journal calls sync_all, so high event rates can add storage latency. Preserve recovery history and bound log growth. Live mode can take external actions.
- Voice auto-live writes an activation marker. The probe writes audio and appends results. The relay downloads media, extracts archives with tar, invokes ffmpeg, rewrites state and retains recent files. Compressed size does not bound extracted space. Check expanded bytes, concurrent transcodes, retention and cleanup on failure. CPU and memory can peak during simultaneous conversions.

## Foreground commands and maintenance

- Status, list and log commands read state and can append diagnostics (src/log.rs). Mutations can update SQLite, append events and export Markdown. The write-ahead log can grow beyond the journal size setting before a checkpoint. src/database.rs uses a 64 MiB fallback threshold and passive checkpoints. Avoid tight polling and concurrent retries. Budget backups separately.
- Message and launch commands can use network or mail clients and start terminals, model clients and arbitrary child commands. Check those children independently. Shared service measurements cannot establish per-command resource needs.
- src/release.rs runs Cargo tests and an optimized build, stages a binary and restarts the watcher. Cargo can fetch dependencies, execute build scripts and compile in parallel. Limit build jobs and test threads separately. Allow space for both debug and release outputs.
- Do not run disk stress workloads. bench/run.sh drives saturation and tracing. bench/load.py configures 100 concurrent starts, 1,000 messages and 20 polling clients per saturation run. bench/crash.py repeatedly kills and restarts the daemon. Accelerated bench/replay.py can concentrate writes. bench/rehearse.sh copies database, release and log trees and invokes release tooling. Temporary directories and stub workers still cause real filesystem traffic. Use small synthetic fixtures for functional checks.
