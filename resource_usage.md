# Resource usage
(authored by agents unless marked 🧑)

Static check 2026-12-18. Base 1e21d730841e725cff4c8e0ed9ee4bf8404b4241. File hashes below identify the reviewed working copies, including local changes. No workloads run. CPU, peak RAM and disk rates are unknown for each command. Third-party effects are inferred from the calls. Recheck changed code, dependency versions and input scale before use.

## Background workloads

- amh manager watch updates task state, appends records and can launch agents. Mail routing shares this process. Bound fan-out and avoid duplicate watchers. Child commands require their own check.
- amh quota serve --live writes snapshots, logs and usage samples. The journal calls sync_all, so high event rates can add storage latency. Preserve recovery history and bound log growth. Live mode can take external actions.
- Voice auto-live writes an activation marker. The probe writes audio and appends results. The relay downloads media, extracts archives with tar, invokes ffmpeg, rewrites state and retains recent files. Compressed size does not bound extracted space. Check expanded bytes, concurrent transcodes, retention and cleanup on failure. CPU and memory can peak during simultaneous conversions.

## Foreground commands and maintenance

- Status, list and log commands read state and can append diagnostics (src/log.rs). Mutations can update SQLite, append events and export Markdown. The write-ahead log can grow beyond the journal size setting before a checkpoint. src/database.rs uses a 64 MiB fallback threshold and passive checkpoints. Avoid tight polling and concurrent retries. Budget backups separately.
- Message and launch commands can use network or mail clients and start terminals, model clients and arbitrary child commands. Check those children independently. Shared service measurements cannot establish per-command resource needs.
- src/release.rs runs Cargo tests and an optimized build, stages a binary and restarts the watcher. Cargo can fetch dependencies, execute build scripts and compile in parallel. Limit build jobs and test threads separately. Allow space for both debug and release outputs.
- Do not run disk stress workloads. bench/run.sh drives saturation and tracing. bench/load.py configures 100 concurrent starts, 1,000 messages and 20 polling clients per saturation run. bench/crash.py repeatedly kills and restarts the daemon. Accelerated bench/replay.py can concentrate writes. bench/rehearse.sh copies database, release and log trees and invokes release tooling. Temporary directories and stub workers still cause real filesystem traffic. Use small synthetic fixtures for functional checks.

## Reviewed files and SHA-256 prefixes

- src/watch.rs  7094a668e5c4cc4f
- src/quota_observer.rs  9ec20c0b8832b3fb
- zulip-voice/auto-live.mjs  5045a32952aabecf
- zulip-voice/service/relay.mjs  c92b4be846794761
- zulip-voice/service/probe.mjs  892eaee763a01cda

## Mac amh updates
2026-12-20, 96a1bba: Mac update uses a single ~10 MB verified release download, SHA-256 check, atomic link replacement and one launchd restart. No local build, tests or bulk disk operations.

2026-12-22, 487a9e5: same bounded Mac update as above, 16 MB download cap; verified daemon by one client request and process executable check.
