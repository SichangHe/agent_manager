# amhd stage 2: daemon core and DB

Implements stage 2 of `daemon-design.md`. Off unless `AMH_DAEMON=1`; without it `amh daemon` exits 2 and nothing else changes.

src/daemon/mod.rs (`amh daemon`, hidden from help)
- single instance: flock on `amhd.pid`, held for life; clients never take it
- startup order
  - first start only: markdown import via the old locked path (`Store::lock`)
  - `migrate::migrate`, then `migrate::import_state_files`
  - commit thread; resume open `edit_import` rows; full edit scan; export
  - threads: exporter, edit importer, watcher (`watch::run`)
  - `READY=1` to systemd, `WATCHDOG=1` every 3 s, commit-queue wait p99 logged every 5 min
- exporter: `Store::refresh_exports` after each batch that committed, and every 1 s for writes still made outside the daemon
- importer: inotify (`IN_CLOSE_WRITE | IN_MOVED_TO`) on the root; full scan every 10 min and at start
- `amhd.service`: `Type=notify`, `RestartSec=200ms`, `WatchdogSec=10`, `Conflicts=amh-watch.service`

src/daemon/commit.rs: the only SQLite writer
- `Write` = preconditions (queries returning nonzero) + ≤ 64 statements
- batch: up to 256 writes or 2 ms after the first; one `BEGIN IMMEDIATE`, one commit (fsync)
  - each write in its own savepoint: a failed precondition (`Conflict`) or error rolls back only that write
  - failed commit fails every write in the batch
- reply sent only after commit, so an acknowledged write is durable
- waits (enqueue to batch start) kept for `wait_p99_us`; batches > 5 ms logged

src/daemon/migrate.rs: versioned, additive-only schema
- `schema_version` table, one row per applied step; steps in `MIGRATIONS`, all applied in one transaction
- additive only: new tables, defaulted columns, copies; never drop/rename/retype, so older binaries keep working (mixed-version rolling upgrade)
- unknown (newer) versions in the table are tolerated
- v1: `tasks.version`, `outbox`, `inbox`, `spawn_jobs`, `leases`, `edit_import`, `state_files`; pending `messages` copied to `outbox` as `legacy-<id>`
- state files (`amh-starts.queue.json`, `amh-notices.json`, `amh-holds.json`, `amh-quota-pauses.json`)
  - text upserted into `state_files`; queue entries into `spawn_jobs` with content-hash ids
  - committed, then renamed `.migrated`; crash between them re-imports harmlessly
  - a file changed after reading is left for the next start

src/daemon/edits.rs: typed edits
- detection reuses `Store::typed_edit` (shared with the old `take_in_edits`)
- statements from `database::record_statements` (shared with `Database::commit`), split into chunks of ≤ 62
- open: one `edit_import` row, precondition no open row and task text/version unchanged
- chunk i: precondition `next_chunk = i` and `version = base_version + i`; bumps both; last closes the row
- version moved by another writer: row closed unfinished; next scan re-diffs
- `Store::export` skips tasks with an open row (`Database::open_imports`)
- stored statements are JSON objects; unknown fields ignored

tests: src/daemon/tests.rs
- commit queue: concurrency, conflict, partial-failure rollback, size bound
- kill -9 of a child process submitting writes, 5 rounds: every acknowledged write present, none torn
- migration: failure rolls back whole, idempotent, newer version tolerated, old path works after
- state files: crash before rename does not duplicate
- exporter skip; edit import end to end and resume after crash, no double apply
