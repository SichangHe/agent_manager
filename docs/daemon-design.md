# amh daemon design

Status: proposal. No code yet.

Scope: (A) a daemon that owns state, (B) account pinning, (C) guaranteed stopping of burner sessions, (D) keeping the main manager's items from building up.

Human words this design answers:

- A: "a multi-threaded daemon who owns the DB etc. and not have a lock shared by every command."
- A: "Our infra also needs seemless upgrade. So maybe design it as a distributed system that can tolerate varying versions already."
- A: "Such slowness in amh can never happen again. Rework amh to be as efficient and reliable as agents can possible design"
- B: "We need some mechanism to pin agent session to. Specific account, so we ensure that. Quota would always be. Reserved for important. Sessions and burner sessions would be separate."
- C: "What we really need is a reliable way to guarantee the stopping of those burner sessions."
- D: "ask an agent to devise methods to prevent this buildup from happening in the future"

## Hard targets

The design is accepted only if CI measures all of these on every change:

1. `amh tell` p99 < 100 ms, from command start to exit, with 100 sessions starting concurrently.
2. Delivery, two numbers, both gated:
   - amh overhead p99 < 100 ms: from `tell` returning to the message leaving amh, plus amh's own time after Omnigent answers; measured with an Omnigent stub answering in ≤ 10 ms. This is the part amh controls.
   - Real end-to-end p99, from `tell` returning to real Omnigent acknowledging, measured on this host in a nightly run and recorded in `docs/bench-results.md`. Gate: no worse than the old amh's end-to-end p99 on the same workload, and amh overhead stays < 100 ms of it. amh cannot promise Omnigent's own latency, so we do not claim < 100 ms end-to-end.
3. 100 concurrent `amh start` all run in parallel: none waits on another start, and no delivery waits on any start.
4. No contention between classes of work: no lock, connection pool, or worker is shared between tell/delivery, starts, and reads. The one shared resource is the SQLite commit queue (SQLite allows one writer); its wait is gated directly (p99 < 10 ms under the full load test). Each choice is examined in "Contention audit".
5. No lost messages across kill -9, Omnigent down, proxy down, or disk full; no message shown twice to an agent (definition in "Delivery semantics").
6. Old amh vs new amh on the same workload, numbers recorded in `docs/bench-results.md`.
7. Seamless upgrade and downgrade between adjacent releases under load: no refused connection, no lost message, no duplicate beyond the stated leftover risk, measured planned-upgrade gap < 200 ms and crash-restart gap < 1 s, tell p99 still < 100 ms (section "Upgrades and mixed versions").

## A. Daemon

### Problem

Every amh command takes one flock (`~/.local/state/amh/amh.lock`, `Store::lock_timed` in `src/store.rs`), imports typed edits, and exports task files and `amh_views/events.md` while holding it. Some holds span Omnigent HTTP calls and start-slot waits (`omnigent::start_slot`, its own flock on `amh-starts.json`). `amh-lock-waits.log` still shows waits today, e.g. "2026-11-11 09:25:50 waited 6 s for the amh lock held by: pid 3728956 amh --task-file vl_sat_vr.md agent". The cause is structural: one lock serializes fast work (tell) behind slow work (HTTP, export, start pacing).

Principle of the redesign: a request does only durable local work on its own path (one small SQLite transaction, sub-millisecond). Everything slow runs asynchronously, on resources no other class of work shares.

### Shape

```
amh <cmd>  ──(Unix socket, JSON lines)──▶  amhd (systemd --user)
                                             ├─ request threads   (one per connection)
                                             ├─ commit thread     (group-commits SQLite writes)
                                             ├─ readers           (one WAL connection per request thread)
                                             ├─ delivery workers  (one per recipient, own HTTP client)
                                             ├─ start workers     (one task per start, own HTTP client)
                                             ├─ reaper            (session deadlines, section C)
                                             ├─ exporter          (task files + events.md, async)
                                             ├─ edit importer     (inotify on task files)
                                             └─ watcher loops     (today's watch.rs threads)
amh <cmd>  ──(daemon down)──▶  spool dir (durable files) ──▶ ingested at daemon start
```

- Service: `amhd.socket` (systemd owns the listening socket) plus `amhd.service` (`Type=notify`, `NotifyAccess=all`, `Restart=always`, `RestartSec=200ms`, `WatchdogSec=10`) runs `amh daemon`. Because systemd holds the socket, connections queue in the kernel backlog while no daemon is accepting; none is refused during restarts or upgrades. It replaces `amh manager watch` and `amh-watch.service`.
- `amh.lock` is gone. No command and no daemon thread takes a file lock on the request path. Exactly one daemon serves at a time: it holds a lifetime flock on `amhd.lock` (liveness), and every write checks its epoch (fence); see "Upgrades and mixed versions". Clients never take it.

### Contention audit

Each candidate bottleneck, and the decision:

1. Single daemon process — kept, justified.
   - Why: one owner removes all cross-process locking, which caused the slowness.
   - Risk: the daemon is down. Mitigation: restart in ~200 ms by systemd; while it is down, writes go to the spool (below), reads go straight to SQLite read-only. No command blocks on a dead daemon for more than 1 s.
   - Inside the daemon nothing is serialized except the commit thread.
2. Single SQLite writer — kept, with group commit, justified by numbers.
   - SQLite allows one writer at a time whatever we do; a dedicated commit thread just turns that into a queue without lock retries (no `SQLITE_BUSY`).
   - Group commit: the thread takes all pending writes (up to 256 or 2 ms), runs them in one transaction with one fsync, then answers each caller. Cost is about one fsync (~1–5 ms on this SSD) per batch, not per write, so throughput is thousands of writes per second, far above amh's load (assumption: < 50 writes/s at peak; to be measured by the benchmark).
   - The commit thread runs only short SQL. Handler logic (parsing, decisions, formatting, any HTTP or file I/O) runs on the request thread, which reads through its own WAL connection and then submits a write: a small list of SQL statements plus preconditions (e.g. `task.version = 7`, `message id not present`). The commit thread checks preconditions and applies the statements, nothing else. A failed precondition returns `conflict`, and the handler re-reads and retries (at most 3 times).
   - Bound: one write may hold at most 64 statements; the commit thread logs any batch over 5 ms, and the gate checks the queue wait (below).
   - Rejected alternatives: per-agent DB files (cross-agent queries and the events log get harder, with no measured need); Postgres (a second service to run).
3. `amh.lock` held by the daemon for the fallback — removed.
   - It made every fallback client wait for the daemon to die, which is a global lock again.
   - Replaced by the spool: when the daemon is unreachable for 1 s, mutating commands write a request file to `~/.local/state/amh/spool/` (write temp, fsync, rename, fsync dir), print "amh: queued <id> in spool; amhd down; it will be delivered, do not retry" to stderr, and exit 73 (a new code meaning "accepted durably, not yet applied"), never plain 0, so callers can tell.
   - Spooled id is content-derived, not a fresh ULID: `id = hash(caller, recipient, body, argv)`, deduplicated over a sliding 10-minute window: ingest drops a request whose id matches any outbox row created in the 10 minutes before its spool time (fixed buckets would split resends that straddle a bucket edge). So a script that treats 73 as failure and resends the same tell within the window produces the same id, and the outbox unique constraint drops the duplicate. The file name is `<ULID>-<id>` so ingest order stays ULID order. Tradeoff: two intentionally identical tells from the same caller within 10 minutes while the daemon is down become one; the online path (daemon up) keeps client ULIDs and is unaffected. The daemon ingests the spool continuously (inotify on the spool dir, plus at start before serving), in ULID order; each file is removed only after its request commits. Spooled requests carry their id, and the outbox has a unique constraint on it, so ingesting twice is harmless.
   - Commands that must return a result from the daemon (e.g. `start` waiting for the session) exit 75 with "amhd is down" after 1 s.
   - So no client ever blocks unboundedly: connect retry is 1 s; the spool write is local fsync + rename, taking no lock (each file has a unique ULID-prefixed name); the only other waits are a start waiting for its own session, bounded by the old 30-minute timeout and interruptible.
   - Read-only commands open SQLite read-only (WAL) and need no daemon.
   - `AMH_NO_DAEMON=1` (today's in-process path) stays for one release, for debugging only; it takes the same `amhd.lock` flock, so it refuses to run while a daemon is up.
4. Omnigent connection pool — split, no shared pool.
   - Delivery and starts each have their own HTTP client and connections. Neither can starve the other.
   - Delivery: one worker per recipient session, so messages to one agent stay ordered and a slow agent delays no one else.
   - Starts: concurrent, with a bounded number in flight (`launch.max_in_flight`). Its default is set from a measurement in stage 1: ramp concurrent first LLM requests through the real proxy until p99 latency doubles or errors appear, and take 80% of that burst. If that is below 100, the 100-start target is still met for amh (every start is accepted and in flight on Omnigent), and the measured limit is recorded as the real capacity. Each start is its own task; over the bound, starts wait in `spawn_jobs` (persisted), never in memory and never holding anything delivery uses. If Omnigent answers 429/503, that one start retries with backoff, without affecting others.
5. Start rate limit (`launch.starts_per_minute`) — removed from the default path.
   - It contradicts "fully parallel". It existed to avoid bursts to the proxy accounts, which pools (B) and the proxy's own account rotation now handle.
   - Kept as an optional per-pool setting, default unset; when set, it delays only starts in that pool, never delivery.
6. Exporter — off the request path.
   - Task-file and `events.md` export run asynchronously after commit. No command waits for it except ones that print a task-file path, which wait only for that one file (a few ms).
7. The proxy (CLIProxyAPI) — kept, justified.
   - It is not on the tell or delivery path: amh talks to Omnigent; only agent LLM calls go through the proxy.
   - It is a stateless Go HTTP server handling concurrent requests; a single process is enough for our load (assumption, measured in the start benchmark, where every new session makes its first LLM call).
   - Risk: it is down. Then agents stall, not amh. The daemon health-checks it every 10 s, reports to the human once when it goes down, and systemd restarts it.
8. Omnigent itself — outside amh's control; amh only makes sure an outage cannot block amh (all calls are async with timeouts, and delivery is durable).

### Client protocol

- Socket `$XDG_RUNTIME_DIR/amh/amhd.sock`, mode 0600, peer uid checked with `SO_PEERCRED`. Persistent per-connection thread; no shared accept queue beyond the kernel backlog (set to 1024).
- Request: one JSON line `{"v":1,"id":..,"argv":[...],"cwd":..,"env":{AMH_*, OMNIGENT_*},"tty":bool}`. The client parses with clap as today, so errors and help stay identical and are produced locally.
- Response: `{"stdout":".."}` / `{"stderr":".."}` frames, then `{"exit":N}`. Handlers write to a `Sink` instead of `println!`/`eprintln!`. Handlers read env from the request, not `std::env` (needs an audit of `std::env` in `src/`).
- The client binary's start cost must stay < 5 ms (no DB open, no settings parse beyond what clap needs).
- Versioned wire protocol: see "Upgrades and mixed versions". Clients never restart or re-exec anything.

### Upgrades and mixed versions

Goal: upgrade (or roll back) amh while agents keep sending, with old and new clients, daemon binaries, spool files, and DB rows coexisting. Compatibility is promised between adjacent releases N-1 and N in both directions; larger skew is refused with a clear message, never misread.

Wire protocol:
- Every request and response carries `proto` (an integer). The client sends `proto_min`/`proto_max`; the daemon answers with the highest version both support. Each release supports at least the previous `proto`.
- Both sides ignore unknown fields. A new field is always optional with a default that keeps old behaviour. Changing a field's meaning needs a new name, never a reuse.
- A command an older daemon does not know gets `unsupported_command`; the client prints "amh: this daemon (vX) does not support <cmd>; upgrade in progress?" and exits 69 (EX_UNAVAILABLE). It never falls back to the in-process path.
- Spool files carry `proto`; the daemon ingests N-1 and N files.

State schema (expand/contract):
- Within a release, migrations only add: new tables, new nullable or defaulted columns, new indexes. No rename, drop, type change, or meaning change. Each must finish in < 50 ms on today's DB size (checked in CI on a copy of a production-sized DB), because it runs before the daemon accepts. Slow work (an index on a large table, a backfill) is split: the migration only records the job, and the serving daemon builds it in the background in small transactions; code must not depend on it until it is marked done.
- Removing or renaming takes two more releases: N+1 stops reading and writing it; N+2 drops it, and only once the `versions` table shows no daemon binary older than N+1 has run in the last 24 h. Clients are not counted: they never touch the schema directly except read-only, which ignores columns it does not name.
- A `versions` table records each daemon binary version with first and last seen time (written at start and every minute), for the contract check and `amh status`.
- Migrations are numbered rows in a `migrations` table (replacing `PRAGMA user_version`), each idempotent, and run only by the daemon holding the flock (below), before it serves.
- Every query names its columns and every insert relies on defaults for columns it does not know, so an N-1 daemon runs correctly on an N schema (needed for rollback).

Forward tolerance, from the first release: a daemon leaves anything it does not understand untouched. Outbox rows with an unknown `kind` stay `pending` (not failed, not sent); migration rows with a higher number are left alone (the daemon runs on, by the additive rule); unknown `proto` values in spool files leave the file in place. A newer daemon later handles them. Tested in stage 3b (case 13).

One daemon at a time: the flock is liveness, the epoch is the fence.
- Liveness: the serving daemon holds a flock on `amhd.lock` for its lifetime. The kernel drops it the instant the process dies, so a successor learns "old process gone" without timeouts or heartbeats.
- Fence: a `leader` row holds `epoch`. A daemon that takes the flock does `epoch += 1` in one transaction and remembers its value. Every write transaction starts with `BEGIN IMMEDIATE` (takes SQLite's write lock at once) and checks `epoch = mine` inside it; a mismatch aborts and the daemon exits. A delivery worker re-reads the epoch immediately before each Omnigent POST and drops the send if it changed.
- `AMH_NO_DAEMON=1` (in-process debug path, one release only) takes the same flock, so it refuses to run while a daemon is up.

Upgrade (planned), no follower mode and no write forwarding:
1. `amh install` checks the installed and new versions and refuses a jump of more than one release (N→N+2) with "install N+1 first". It replaces the binary and runs `systemctl --user restart amhd.service`.
2. The old daemon on SIGTERM: stops accepting (connections queue in the kernel backlog held by `amhd.socket`), finishes in-flight commits, does not wait for in-flight Omnigent calls (their rows stay `sending`), and exits, which releases the flock.
3. The new daemon takes the flock, bumps the epoch, runs migrations, sends `READY=1`, and accepts from the queued socket at once. Recovery is off the accept path: a background task recovers previous-epoch `sending` rows by the normal trailer recovery (safe: the old process is gone, and the epoch check stops any late write). Only the delivery workers of recipients that have such rows wait for it; tells are accepted and all other recipients deliver normally meanwhile.
   - Watchdog: systemd arms `WatchdogSec` only from `READY=1`, but migrations run before it, so the daemon sends `EXTEND_TIMEOUT_USEC` keep-alives every 2 s while migrating, and `WATCHDOG=1` from the commit thread once serving.
4. Rollback is the same with the old binary.

Target 7, measured, not assumed: planned upgrade gap (old stops accepting → new accepts) < 200 ms; after a crash (kill -9) < 1 s, including the systemd restart. Both are recorded in `docs/bench-results.md`.

Systemd units:
```
# ~/.config/systemd/user/amhd.socket
[Socket]
ListenStream=%t/amh/amhd.sock
SocketMode=0600
Backlog=1024
[Install]
WantedBy=sockets.target

# ~/.config/systemd/user/amhd.service
[Unit]
Requires=amhd.socket
After=amhd.socket
[Service]
Type=notify
ExecStart=%h/.local/bin/amh daemon
Restart=always
RestartSec=200ms
WatchdogSec=10
KillSignal=SIGTERM
TimeoutStopSec=5
[Install]
WantedBy=default.target
```

Leftover risk: an Omnigent POST that the old daemon sent before exiting may land after the new daemon's recovery read. Recovery's second read (1 s later) usually sees it; if Omnigent shows it later still, the agent sees the message twice. Case 11 measures this.

Rejected, and why:
- Follower mode with write forwarding (previous draft): a second request path and forwarding protocol to save ~100 ms of queued connections, which the socket backlog already makes invisible to clients.
- Multiple active daemons sharing SQLite with per-job election: brings back write contention (`SQLITE_BUSY`, forbidden by target 4) for no gain at this load.
- Heartbeat-based leader lease: needs timeouts and clock assumptions; the flock gives instant, exact liveness on one host.
- Passing the socket by `SCM_RIGHTS`: `amhd.socket` does it with no code.
- Blue/green with two DBs, or multi-host distribution: amh runs on one host; replication is far beyond the need.
- Self re-exec on binary change: replaced by the systemd restart above, which is simpler and the same for upgrade, rollback, and crash.

### Delivery semantics

Message kinds: the outbox has a `kind` column (added in stage 4) so other delivery features are rows, not new paths. Known kinds: `tell` (agent to agent), `human` (human mail/Zulip to an agent), `human_bare` (the human's message delivered with no amh wrapping; being added by a separate child), and `final_turn` (an agent's final turn text sent on automatically to its manager or the human; also a separate child). Each kind has its own priority (human kinds first) and its own dedup rule; all share the outbox, workers, and recovery.

Definition: at-least-once transport plus dedup at the recipient boundary, which gives effectively exactly-once: every accepted message reaches the agent, and the agent never sees it twice.

- Outbox: `tell` inserts the message (`id` = a ULID made by the client, recipient, body, state `pending`) in one group commit and returns. When `tell` exits 0, the message is durable on disk (fsynced) or in the spool. That is the "no lost messages" boundary.
- Delivery worker: marks the row `sending` with an attempt number, posts to Omnigent with the message id embedded in the message metadata (and as an idempotency key if Omnigent supports one; open question 1), then marks it `delivered` with Omnigent's item id.
- Recovery after a crash, for rows left `sending`:
  - Page the recipient session's items (`/v1/sessions/{id}/items`, newest first) back until an item older than the row's first send time, not a fixed window. Today's `limit=100` read (src/omnigent.rs:904) can miss the message on a busy session, so it is not reused.
  - Match only user-role items whose text ends with the exact trailer `[amh:<id>]`. An agent quoting the trailer in its own output (assistant role) does not count.
  - Found: mark `delivered`. Not found: wait 1 s, page again (Omnigent may show history late), and only then resend.
  - Residual risk: if Omnigent shows the item later than that second read, the agent sees it twice. The chaos suite measures how often.
- Omnigent down: rows stay `pending`; the worker retries with backoff capped at 10 s; `tell` is unaffected. Delivery never depends on a spawn: a message to a recipient with no live session stays `pending` in the outbox, and its worker parks (holding no thread, connection, or permit) until the session exists. Whether to start that session is the watcher's decision, made separately; other recipients are unaffected.
- Dedup marker: Omnigent 0.16.0 has no idempotency key or client metadata on a sent message (fact: no `idempotency`/`client_message_id` field in its routes or schemas). So the message id is appended to the delivered text as a short trailer (`[amh:<id>]`), and recovery searches the session history for it.
- Dedup for `human_bare`: no visible trailer is allowed in a bare message. Rule: when in doubt, resend; never risk losing the human's words.
  - Mark delivered only if (a) Omnigent's item id was recorded for this row, or (b) after whitespace normalization (trim, collapse runs of whitespace, normalize line endings), the n `sending` rows for a recipient with equal text match exactly n user-role items after the first send time T, and no other sender (another amh row of any kind, or a non-amh source such as the Omnigent UI) posted a user-role item to that session after T.
  - Any other case (fewer, more, or other senders' items) resends all n rows.
  - Leftover risk: duplicates only, never loss: the agent sees a bare message twice when the match is ambiguous or Omnigent altered the text. Chaos case 12 counts both.
- `final_turn`: the source is Omnigent's turn-end item. The inbox stores it keyed by `(session_id, item_id)` with a unique constraint, so a watcher restart or an upgrade cannot forward it twice; forwarding is then an ordinary outbox row with a content-derived id.
- Inbox (mail, Zulip): each incoming item is stored with its source id (IMAP UID, Zulip message id) under a unique constraint before it is acknowledged at the source, so a crash between fetch and store re-fetches and the duplicate is ignored.
- Disk full: the commit fails, `tell` exits 74 with "amh: disk full, message not sent" and nothing half-written (SQLite rolls back). The spool is not used for disk full (it would fail too). The daemon keeps serving reads and alerts the human once (via whatever channel still works; mail is sent from memory).

### Starts

- `spawn_jobs` table: id, agent, request JSON, state (queued/running/done/failed), attempts, error, created_at, caller. It replaces `amh-starts.json`, `amh-starts.lock`, `amh-starts.queue.json`, `start_slot`, and `detach()`.
- Every job runs at once in its own task, up to `launch.max_in_flight`. A second start for the same agent joins the existing job.
- `start` blocks by default until the session exists (today's semantics); `--no-wait` returns the job id. A blocked client holds nothing shared.
- Crash recovery: `running` jobs are reconciled against Omnigent at startup (adopt the session if it exists, else run again), so no duplicate session.

### Task-file export and typed edits

- Exporter: after each commit, rewrites only changed task files and appends to `events.md` from its cursor, by temp file + rename.
- Edit importer: inotify on the task-file tree. A change whose content hash differs from the daemon's own last write runs today's `take_in_edits` for that file on the request side: it parses and diffs against the DB, then submits writes. A diff over 64 statements (e.g. a large rewrite of one file) is split into chunks of ≤ 64, each with the task's version as precondition and the next chunk's precondition being the version the previous one set; the chunk set is recorded in one `edit_import` row first, so a crash mid-way resumes from the last chunk. The human's typed edit still wins over the export. While a task has an open `edit_import` row, the exporter skips that task (its file is the human's newer copy; exporting it would overwrite the edit with a half-imported state); it exports the task once the row closes. A 10-minute full mtime scan catches missed events; startup always runs it before serving.
- Git commits of work_logs stay a watcher job inside the daemon.

### Migration from today's files

- DB: same `amh.sqlite3`; new tables only (`outbox`, `inbox`, `spawn_jobs`, `leases`, item columns for D). Migrations follow the expand/contract rules in "Upgrades and mixed versions".
- `amh-starts.queue.json`, `amh-notices.json`, `amh-holds.json`, `amh-quota-pauses.json`: imported once, then renamed `.migrated`.
- Pending messages in today's table become `outbox` rows with state `pending`.
- `amh install` stops `amh-watch.service`, enables `amhd.service`. `amh manager watch` prints a pointer to the unit and exits 0.

### CLI compatibility

- Same binary; arguments, help, output, and exit codes are unchanged, except new exits 69 (daemon too old for this command), 73 (queued in spool), 75 (daemon down for a command needing a result) and 74 (disk full).
- Agents' scripts need no change to stay correct: a script that ignores the exit code loses nothing (73 means accepted); a script that retries on any non-zero code creates no duplicate (content-derived spool id). Scripts that want to tell "applied" from "accepted" can check for 73. The new codes appear only while the daemon is down or the disk is full.

### `amh helpers close-all`

- Closes every helper session (a session made with `sys_session_create` rather than `amh start`) of one owner, or all with `--all`; `--dry-run` lists them; `--older-than DUR` limits by age.
- The daemon learns helpers by polling Omnigent's session list: any non-archived session not in amh's own records.
- Owner: Omnigent exposes it. Fact: `sys_session_create` "forces `parent_session_id` to the caller" (omnigent/tools/builtins/spawn.py, `SysSessionCreateTool` docstring), and session info returns `parent_session_id`; e.g. helper 3539c80697844b9c8a731a89b20e6a78 shows `"parent_session_id": "51b4cdd0a1f348dda9fc41dfb53a602e"`, the session of `vl_collector_steer.md`. amh maps that id to a task. A session with no parent is never a helper and is never closed by `close-all`.
- Close path: the one in C (stop event, then archive), so it works for top-level helpers.

## B. Account pinning

### Today

- `amh start --account NAME` stores `account` on the task and `pinned_model` (src/agents.rs) sends model `NAME/<model>`. The proxy (CLIProxyAPI 8.0.22, `~/.local/share/cliproxyapi-trial`) serves `NAME/<model>` only from accounts whose `auths/*.json` have `"prefix": "NAME"`.
- Fact (auths today): one Claude account is enabled and tagged `burner`; the other three Claude accounts and all five Codex accounts are disabled and untagged.
- Pitfall, from the proxy config comment: "Do NOT set force-model-prefix: true while every untagged Claude account is disabled ... unprefixed models then have no provider and every Opus/Fable session gets "400 unknown provider for model ..." (09:12-09:13, amh_redesign)."

### Design

- Three pools, each a proxy tag: `reserved` (important agents), `burner` (burner sessions), and untagged (default). Every session is in exactly one pool; the pool is stored on the task (`account`) and on the lease (C).
- Invariant 1, isolation: a tagged model only uses its tag's accounts; an untagged model only uses untagged accounts. The proxy enforces it, so Omnigent-direct sessions obey it too. `force-model-prefix: true` gives this but must be paired with invariant 3.
- Invariant 2, burner sessions only burn burner accounts: amh refuses `start --ttl` (C) without `--account burner`, `--account burner` without `--ttl`, and the reaper stops any `burner` session without a live lease (C).
- Invariant 3, fail clearly: when a pool has no enabled account, the proxy answers 503 `pool_empty` with "no enabled account tagged <tag> for <model>" instead of "unknown provider". This is a small change in our fork (`cli-proxy-api.fork-8.0.22`).
- amh checks before acting:
  - `amh start` reads the proxy's pool status (cached by the daemon, refreshed every 10 s, so no start waits on it) and fails with "account pool <tag> has no enabled account" before creating a session.
  - `amh quota` refuses to disable the last enabled account of a pool that has live sessions, unless `--empty-pool`; it then tells each affected manager.
- `amh quota status` shows per pool: enabled accounts, remaining quota, live sessions.

## C. Guaranteed stopping of burner sessions

### Why `sys_session_close` refuses helpers

- Fact, Omnigent 0.16.0 `omnigent/runner/tool_dispatch.py:6256`: `if target_snap.get("parent_session_id") is None: return ... "session_not_a_sub_agent"`. `omnigent/tools/builtins/spawn.py:1354` has the same check with the message "target conversation is a top-level conversation, not a sub-agent session; peek/close only operate on sub-agents."
- Correction to the first draft: the helper is not top-level. Its info shows `"parent_session_id": "51b4cdd0a1f348dda9fc41dfb53a602e"` (its creator, `vl_collector_steer.md`, which itself has no parent, so both share the same root). By the server's data, the REST check should pass.
- So the refusal must come from the in-process check (spawn.py:1354), which reads `target.parent_conversation_id` from the runner's local conversation store, not the server. Hypothesis, unverified: for sessions made by `sys_session_create`, the runner's local row lacks the parent link. Confirming it needs a reproduction against a test Omnigent; it is an Omnigent bug to report, not something amh can fix.
- Right close path, which works for any session regardless of parent: what `omnigent::retire` (src/omnigent.rs) already does: post event `stop_session`, then `PATCH /v1/sessions/{id}` with `{"archived": true}`, then verify it is no longer running.

### Leases

- A lease is a row: session id, pool, deadline, owner, proxy key, state (live/expired/closed).
- `amh start --ttl DUR` (required with `--account burner`; default `burner.ttl` = 2h, max `burner.max_ttl`) creates the lease before the session.
- The daemon reaper is the sole guaranteed enforcer. Every 30 s it closes sessions past their deadline by the path above, retrying until Omnigent shows them stopped, then marks the lease closed and tells the owner. Leases are in SQLite, so a restart loses none. If a session still runs 5 min after its deadline, the reaper tells the human once.
- Why the proxy cannot enforce per session: Omnigent 0.16.0 takes provider keys only as `api_key_ref` (`env:VAR`, `$VAR`, `keychain:name`) or `auth_command` (omnigent/inference_config.py:43-58), set per provider, not per session. So all sessions send the same key, and the proxy cannot tell them apart by key.
- Optional proxy backstop, not counted in the guarantee: the session model string is per session and passes through to the proxy verbatim (amh's `pinned_model` relies on this). A lease could use model `burner.<lease_id>/<model>`; our proxy fork would serve it from `burner` accounts only while the daemon's lease file says the lease is live. This needs a proxy fork change and a check that Omnigent accepts such model names; stage 6b, after the reaper works.
- Sessions created directly through Omnigent: the reaper adopts any session not in amh's records whose model starts with `burner`, with deadline = first seen + `burner.ttl`.
- `amh lease extend NAME DUR` moves a deadline, within `burner.max_ttl`.

## D. Keeping the main manager's items from building up

Observed: 80+ standing items, repeated reminders, duplicate notices, and the watcher re-answering stale prompts ten times.

- Dedup key: every item and notice gets a key (source, subject agent, kind, e.g. `stall:vl_bt_3720`). Adding an item with an existing open key updates it (count, last seen) instead of adding another. Notices to the human reuse `--replaces` with the previous notice of the same key.
- Supersession: a new item may name the keys it supersedes; those close with "superseded by". Latest-only kinds (status, stall, quota) always supersede their own older items.
- Human-originated items (from the human's mail, Zulip, or typed edits) are exempt from expiry, supersession by agents, reminder budget, and the cap. Only the human or an explicit done closes them.
- Expiry: each item kind has a TTL (e.g. stall 1 day, approval 2 h, info 3 days). Expired items close with an event; nothing is deleted. An item whose subject agent is retired closes at once.
- Reminder budget: one reminder per item per `remind.repeat_report_s`, at most `remind.max_per_item` (default 3), then the item is marked stale and reported once in a digest.
- Standing cap: past `items.max_open` (default 30) open items for a manager, new low-priority items go into a daily digest.
- Stale prompts: the watcher answers each (session, prompt id) once. If still pending, it retries once after 2 min, then marks the session `stuck` and tells its manager once. Prompts older than `prompts.max_age` (default 30 min) on a session whose turn has ended are cleared, not answered.
- `amh items audit` lists duplicates, expired, and orphan items; the daemon runs it hourly and applies the rules above.

## Tests, chaos, and benchmarks (CI)

- CI: the repo has no CI today. Add a GitHub Actions workflow (the remote is github.com/SichangHe/agent_manager) that runs `cargo test` plus `tests/chaos.sh` and `bench/run.sh` on every push. All tests use an isolated state dir, an Omnigent stub (configurable latency, failure, and history), and a proxy stub.
- Load (gates targets 1–4): 100 concurrent `amh start`, while 10 clients each send 100 `amh tell` and 20 clients run `amh status`. Measured directly, not from logs: the client records each tell's wall time; the daemon records per write the commit-queue wait (enqueue to batch start) and per message tell-return to Omnigent-ack time, exported as histograms. Pass if: tell p99 < 100 ms; delivery p99 < 100 ms; commit-queue wait p99 < 10 ms; all 100 sessions created, with the stub showing ≥ 90 creation requests in flight at once; zero tells or deliveries waiting on a start (checked by timestamps); no `SQLITE_BUSY`; no flock syscall on the request path (strace count in CI).
- Chaos (gates target 5); each case ends by checking every tell that exited 0 was delivered exactly once to the stub:
  1. kill -9 the daemon mid-delivery (sending rows present), 20 times at random points.
  2. kill -9 mid-start; no duplicate session.
  3. Omnigent stub down for 60 s during load; tell p99 still < 100 ms; all delivered after recovery.
  4. Proxy stub down; amh unaffected; one alert to the human.
  5. Disk full: state dir on an 8 MB tmpfs (`sudo mount -t tmpfs` in CI); tells fail with exit 74 and no partial rows; after freeing space, no loss of earlier messages.
  6. Daemon down: mutating commands spool and exit 73 within 1 s; spool ingested once, in ULID order, after restart.
  7. Late history: the Omnigent stub accepts a send but shows it in history only after 0.5–3 s; kill -9 right after the send. Count duplicates; pass if 0 at 0.5 s and the rate at 3 s is recorded.
  8. Old client, new daemon and new client, old daemon: every command of the older release gives the same output and exit code as on a same-version pair; a newer-only command on an old daemon exits 69 with its message; unknown fields in either direction are ignored.
  10. Mixed versions (gate for target 7): CI builds the previous release tag and HEAD. Under full load, with clients of both versions sending concurrently, it upgrades N-1→N and rolls back N→N-1 10 times each, plus kill -9 during 5 upgrades. Pass: zero refused connections, zero lost messages, duplicates only within case 11's leftover risk, planned gap < 200 ms, crash gap < 1 s, tell p99 < 100 ms, N-1 daemon runs on the N schema.
  11. Fencing and late sends: SIGSTOP the old daemon right after it reads the epoch for a POST, upgrade, then SIGCONT. Pass: no write from the old process after the new epoch, and no message delivered twice; the leftover risk (POST already on the wire) is counted and recorded, not hidden.
  12. Message kinds: `human_bare` and `final_turn` rows under kill -9 and hand-off: each delivered exactly once.
  13. Forward tolerance: an N-1 daemon given an outbox row of unknown `kind`, a higher migration row, and an unknown-`proto` spool file leaves all three untouched; N later handles them.
  14. `amh install` refuses an N→N+2 jump.
  9. Spool resend: with the daemon stopped, a script sends a tell, gets 73, resends it 3 times; after restart the agent receives it once.
- Real end-to-end delivery (target 2) runs nightly on this host against real Omnigent, not in GitHub Actions.
- Feature tests: pinning (empty pool fails before session creation; running session gets `pool_empty`, not "unknown provider"), TTL (reaper stops a 1-min lease; kill -9 the daemon past a deadline and the restarted reaper still stops it; an Omnigent-direct `burner/` session is adopted and stopped), hygiene (10 identical stall reports give 1 item; a stale prompt is answered once).
- Benchmark old vs new: `bench/run.sh BINARY` runs the load workload against a given binary. CI runs it on the old amh (commit 71d2194, in-process path) and the new one, and appends both runs to `docs/bench-results.md`: date, commit, tell p50/p99, delivery p50/p99, start wall time for 100, lock waits. The old amh's numbers are recorded in stage 1 as the baseline, before any change.

## Staged plan

Each stage ships behind `AMH_DAEMON=1` until all CI gates pass.

1. Benchmark harness first (2 days): Omnigent and proxy stubs, `bench/run.sh`, CI job; record the old amh baseline.
2. Daemon core + DB (3 days): `amh daemon`, systemd unit, commit thread with group commit, readers, migrations, exporter (skips tasks with an open `edit_import` row), edit importer, watcher loops moved in; `amh.lock` removed.
3. Client protocol (3–4 days): `Sink` refactor, socket server via `amhd.socket`, client, `proto` negotiation with unknown-field tolerance, env pass-through, versioned spool with content-derived ids.
3b. Upgrades (2 days): `migrations` and `versions` tables, `amhd.lock` flock and epoch fence with `BEGIN IMMEDIATE`, pre-POST epoch check, forward tolerance, systemd units above, `amh install` with the adjacent-release check; mixed-version and forward-tolerance CI tests. Must land before the daemon is enabled by default, since every later stage ships as an upgrade.
4. Delivery (2 days): outbox/inbox tables with `kind` (ready for `human_bare` and `final_turn`), per-recipient workers, recovery by message id, separate HTTP clients.
5. Starts (1–2 days): `spawn_jobs`, parallel tasks, coalescing, reconciliation; delete `amh-starts.*`, `start_slot`, `detach()`.
6. Pinning and TTL (3 days): pools, cached pool check, quota guard, leases, reaper, `amh lease`, `amh helpers close-all`; proxy `pool_empty` error. 6b (optional): model-alias backstop in the proxy fork.
7. Item hygiene (2 days): keys, supersession, expiry, reminder budget, cap and digest, prompt-once rule, `amh items audit`.
8. Chaos suite and cutover (2 days): all chaos and mixed-version cases in CI; enable the daemon by default once load, chaos, and benchmark gates pass for a week.

## Open questions

1. Answered: Omnigent 0.16.0 has no idempotency key, so delivery uses the `[amh:<id>]` trailer. Is a visible trailer acceptable to agents and the human?
2. Answered: CI is GitHub Actions; the real-Omnigent nightly run is a timer on this host.
3. Answered: Omnigent cannot give per-session proxy keys; the reaper is the sole enforcer. Is the optional model-alias backstop worth a proxy fork change?
7. Why does `sys_session_close` refuse a helper that has a parent? Needs a reproduction and an Omnigent bug report.
4. Is changing our CLIProxyAPI fork acceptable? Without it, the `pool_empty` error and the proxy TTL check are lost.
5. Should important agents be pinned to `reserved` explicitly, or stay untagged with only burners tagged?
8. Answered: only adjacent releases; `amh install` refuses N→N+2.
6. Defaults: burner TTL (2 h), item TTLs per kind, open-item cap (30), exit codes 69, 73, 74 and 75.
