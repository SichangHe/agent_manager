# amh daemon design

Status: proposal. No code yet.

Scope: (A) a daemon that owns state, (B) account pinning, (C) guaranteed stopping of burner sessions, (D) keeping the main manager's items from building up.

Human words this design answers:

- A: "a multi-threaded daemon who owns the DB etc. and not have a lock shared by every command."
- B: "We need some mechanism to pin agent session to. Specific account, so we ensure that. Quota would always be. Reserved for important. Sessions and burner sessions would be separate."
- C: "What we really need is a reliable way to guarantee the stopping of those burner sessions."
- D: "ask an agent to devise methods to prevent this buildup from happening in the future"

## A. Daemon

### Problem

Every amh command takes one flock (`~/.local/state/amh/amh.lock`, `Store::lock_timed` in `src/store.rs`). On each lock it imports typed edits (`take_in_edits`) and exports task files and `amh_views/events.md`. Commit fafd421 made the export incremental (waits fell from ~57 s to ~28 s), but the lock still serializes everything: `actions.rs` and `agents.rs` take `store.lock()` about 15 times, and some holds span Omnigent HTTP calls and start-slot waits (`omnigent::start_slot`, its own flock on `amh-starts.json`). `amh-lock-waits.log` still shows waits today, e.g. "2026-11-11 09:25:50 waited 6 s for the amh lock held by: pid 3728956 amh --task-file vl_sat_vr.md agent".

### Shape

```
amh <cmd>  ──(Unix socket, JSON lines)──▶  amhd (systemd --user)
                                             ├─ writer thread    (sole SQLite writer + event log)
                                             ├─ reader pool      (WAL read connections, N≈4)
                                             ├─ delivery workers (human mail/Zulip → agents; top priority)
                                             ├─ spawn queue      (Omnigent session creation, rate-limited)
                                             ├─ reaper           (session deadlines, section C)
                                             ├─ exporter         (task files + events.md, debounced)
                                             ├─ edit importer    (inotify on task files → typed edits)
                                             └─ watcher loops    (today's watch.rs threads)
```

- Service: `amhd.service` (`Type=notify`, `Restart=always`, `RestartSec=1`) runs `amh daemon`. It replaces `amh manager watch`; the watcher becomes threads inside the daemon.
- DB ownership: only the daemon opens `amh.sqlite3` for writing. Writes go through one writer thread over a channel. Each write is one SQLite transaction that updates state and appends to `events` together. Reads use separate WAL connections and never wait on writes.
- No global flock: mutations are serialized only inside the writer thread and last milliseconds. Slow work (Omnigent HTTP, git, IMAP, Zulip) runs outside transactions as read → I/O → commit, with a per-row version check where a race matters.
- Read-your-writes: any command that mutates runs its whole handler on the writer side (reads and writes); only pure reads use the pool.

### Client protocol

- Socket `$XDG_RUNTIME_DIR/amh/amhd.sock`, mode 0600, peer uid checked with `SO_PEERCRED`.
- Request: one JSON line `{"v":1,"id":..,"argv":[...],"cwd":..,"env":{AMH_*, OMNIGENT_*},"tty":bool}`. The client parses with clap as today, so errors and help stay identical and are produced locally.
- Response: `{"stdout":".."}` / `{"stderr":".."}` frames, then `{"exit":N}`. Handlers write to a `Sink` instead of `println!`/`eprintln!` (the largest mechanical refactor). Handlers read env from the request, not `std::env` (needs an audit of `std::env` in `src/`).
- Version handshake: the client sends its binary hash; on mismatch the daemon answers `restart_required` and the client falls back (below) and logs it. `amh install` restarts the unit after replacing the binary.

### Spawn queue and backpressure

- Persistent `spawn_jobs` table: id, agent, request JSON, priority, state (queued/running/done/failed), attempts, error, created_at, caller. It replaces `amh-starts.json`, `amh-starts.lock`, `amh-starts.queue.json`, `start_slot`, and the `detach()` path in `main.rs`.
- A token bucket paces creation at `launch.starts_per_minute`; it is rebuilt from `spawn_jobs` timestamps at startup.
- Queue depth is capped by `launch.max_queued` (default 200). Past it, start fails fast with exit 75 (EX_TEMPFAIL) and "start queue full (N queued)". `amh starts` shows the queue and ETA.
- A second start for the same agent joins the existing job instead of adding one.
- `start` blocks by default until the session exists (today's semantics); `--no-wait` returns the job id at once. A blocked client holds no lock, so it costs nothing.

### Delivery before spawns

- Separate pools: delivery (≥2 threads) never takes a start token; spawn (1 thread) is paced by the bucket.
- A delivery that needs a missing session enqueues its start at priority 0 (ordinary starts are 1). Priority-0 jobs may run one token ahead of the rate, at most once per minute, so a burst of mail cannot defeat the limit.
- One shared Omnigent HTTP client with a semaphore of 8 permits; 4 are reserved for delivery.

### Crash safety

- Each state change, with its event row, is one transaction; WAL and `synchronous=FULL` stay.
- At startup, `running` spawn jobs are reconciled against Omnigent: adopt an existing session, else requeue. Messages keep today's pending/sent state, with sent recorded only after Omnigent acknowledges.
- Exports are derived from the DB and written by temp file + rename.
- If the daemon dies, systemd restarts it in ~1 s; clients retry the connect for 5 s, then fall back.
- Startup always runs the full task-file mtime scan before serving, to take in edits made while the daemon was down.

### Task-file export and typed edits

- Exporter: subscribes to commit notifications, debounces ~500 ms, rewrites only changed task files, and appends to `events.md` from its cursor. Commands that print a task file path first wait for the export cursor to pass their commit (a few ms).
- Edit importer: inotify on the task-file tree. A change whose content hash differs from the daemon's own last write runs today's `take_in_edits` for that one file, as a write. The human's typed edit still wins over the export. A 10-minute full mtime scan catches missed events.
- Git commits of work_logs stay a watcher job inside the daemon.

### Fallback to the in-process path

- `AMH_NO_DAEMON=1`, or no socket after the retry, runs today's code path with the flock.
- The daemon holds `amh.lock` for its whole lifetime, so a fallback client blocks while a daemon runs (it cannot share the writer) and behaves exactly like today when none runs.
- Keep the fallback for two releases; remove it after the benchmark gate passes and a week of logs shows no fallback use.

### Migration from today's files

- DB: same `amh.sqlite3`; new tables only (`spawn_jobs`, `leases`, `items` columns in D). Migrations run in the writer at startup inside one transaction, guarded by `PRAGMA user_version`.
- `amh-starts.queue.json` entries become `spawn_jobs` rows on first start; the file is renamed `.migrated`.
- `amh-notices.json`, `amh-holds.json`, `amh-quota-pauses.json`: imported into tables on first start, then renamed `.migrated`. The daemon stops reading them.
- `amh-watch.lock`/`amh manager watch`: `amh install` stops the old watcher and enables `amhd.service`. `amh manager watch` prints a pointer to the unit and exits 0.

### CLI compatibility

- Same binary; arguments, help, output, and exit codes are unchanged, except the new exit 75. Agents' scripts need no change.

### `amh helpers close-all`

- Closes every helper session (a session made with `sys_session_create` rather than `amh start`) of one owner, or all with `--all`; `--dry-run` lists them; `--older-than DUR` limits by age.
- The daemon learns helpers by polling Omnigent's session list: any non-archived session not in amh's own records, with its creator session recorded as owner.
- Close path: the one in C (stop event, then archive), so it works for top-level helpers.

## B. Account pinning

### Today

- `amh start --account NAME` stores `account` on the task and `pinned_model` (src/agents.rs) sends model `NAME/<model>`. The proxy (CLIProxyAPI 8.0.22, `~/.local/share/cliproxyapi-trial`) serves `NAME/<model>` only from accounts whose `auths/*.json` have `"prefix": "NAME"`.
- Fact (auths today): one Claude account is enabled and tagged `burner`; the other three Claude accounts and all five Codex accounts are disabled and untagged.
- Pitfall, from the proxy config comment: "Do NOT set force-model-prefix: true while every untagged Claude account is disabled ... unprefixed models then have no provider and every Opus/Fable session gets "400 unknown provider for model ..." (09:12-09:13, amh_redesign)."

### Design

- Three pools, each a proxy tag: `reserved` (important agents), `burner` (burner sessions), and untagged (default). Every session is in exactly one pool; the pool is stored on the task (`account`) and on the lease (C).
- Invariant 1, isolation: a tagged model only uses its tag's accounts; an untagged model only uses untagged accounts. The proxy enforces it, so Omnigent-direct sessions obey it too. `force-model-prefix: true` gives this but must be paired with invariant 3.
- Invariant 2, burner sessions only burn burner accounts: amh refuses `start --ttl` (C) without `--account burner`, and the proxy refuses `burner/` requests without a live lease (C). So burner work cannot spill into other pools, and other work cannot spill into burner accounts.
- Invariant 3, fail clearly, never confusingly: when a pool has no enabled account, the proxy answers 503 `pool_empty` with "no enabled account tagged <tag> for <model>" instead of "unknown provider". This is a small change in our fork (`cli-proxy-api.fork-8.0.22`).
- amh checks before acting:
  - `amh start` reads the proxy's pool status (`/v0/management` account list) and fails with "account pool <tag> has no enabled account" before creating a session.
  - `amh quota` (which disabled accounts at 08:34) refuses to disable the last enabled account of a pool that has live sessions, unless `--empty-pool`; it then tells each affected manager.
- `amh quota status` shows per pool: enabled accounts, remaining quota, live sessions.

## C. Guaranteed stopping of burner sessions

### Why `sys_session_close` refuses helpers

- Fact, Omnigent 0.16.0 `omnigent/runner/tool_dispatch.py:6256`: `if target_snap.get("parent_session_id") is None: return ... "session_not_a_sub_agent"`. `omnigent/tools/builtins/spawn.py:1354` has the same check with the message "target conversation is a top-level conversation, not a sub-agent session; peek/close only operate on sub-agents."
- Inference: `sys_session_create` makes a top-level session (no parent), so session 3539c80697844b9c8a731a89b20e6a78 can never be closed with `sys_session_close`. Only sub-agents spawned through `sys_session_send` have a parent and can be.
- Right close path for a top-level session: what `omnigent::retire` (src/omnigent.rs) already does: post event `stop_session`, then `PATCH /v1/sessions/{id}` with `{"archived": true}`, then verify it is no longer running. `amh helpers close-all` and the reaper use exactly this.

### Leases

- A lease is a row: session id, pool, deadline, owner, proxy key, state (live/expired/closed).
- `amh start --ttl DUR` (required with `--account burner`; default `burner.ttl` = 2h, max `burner.max_ttl`) creates the lease before the session.
- Two independent enforcers, so either alone stops the session:
  1. Daemon reaper: every 30 s, closes sessions past their deadline by the path above, retrying until Omnigent shows them stopped; it marks the lease closed and tells the owner.
  2. Proxy: each lease gets its own proxy API key with an expiry. The session's Omnigent config uses that key. Our proxy fork rejects an expired key with 403 `lease_expired`, and rejects any `burner/` request that is not made with a live lease key. So a session the reaper failed to stop can no longer spend quota.
- Sessions created directly through Omnigent: they have no lease key, so the proxy refuses their `burner/` requests ("burner requires a lease; use amh start --account burner --ttl"). The reaper also adopts any unknown session whose model starts with `burner/`, giving it a lease with deadline = first seen + `burner.ttl`, so it gets stopped even if the proxy check is off.
- `amh lease extend NAME DUR` moves a deadline, within `burner.max_ttl`.

## D. Keeping the main manager's items from building up

Observed: 80+ standing items, repeated reminders, duplicate notices, and the watcher re-answering stale prompts ten times.

- Dedup key: every item and notice gets a key (source, subject agent, kind, e.g. `stall:vl_bt_3720`). Adding an item with an existing open key updates it (count, last seen) instead of adding another. Notices to the human reuse `--replaces` with the previous notice of the same key.
- Supersession: a new item may name the keys it supersedes; those close automatically with "superseded by". Kinds that are inherently latest-only (status, stall, quota) supersede their own older items always.
- Expiry: each item kind has a TTL (e.g. stall 1 day, approval 2 h, info 3 days). Expired items close with an event; nothing is deleted. An item whose subject agent is retired closes at once.
- Reminder budget: one reminder per item per `remind.repeat_report_s`, at most `remind.max_per_item` (default 3), then the item is marked stale and reported once in a digest, not again.
- Standing cap: when a manager has more than `items.max_open` (default 30) open items, new low-priority items go into a daily digest instead of the list.
- Stale prompts: before answering a prompt, the watcher records (session, prompt id). It answers each prompt id once. If the same prompt is still pending after the answer, it does not answer again; it retries once after 2 min, then marks the session `stuck` and tells its manager once. Prompts older than `prompts.max_age` (default 30 min) on a session whose turn has ended are cleared, not answered.
- Hygiene check: `amh items audit` lists duplicates, expired, and orphan items; the daemon runs it hourly and applies the closing rules above.

## Staged plan

Each stage ships behind `AMH_DAEMON=1` until stage 7 passes.

1. Daemon core + DB (2–3 days): `amh daemon`, systemd unit, writer thread, reader pool, lifetime `amh.lock`, migrations, exporter, edit importer, watcher loops moved in.
2. Client protocol (3–4 days): `Sink` refactor, socket server, client, version handshake, env pass-through, fallback.
3. Spawn queue (2 days): `spawn_jobs`, token bucket, coalescing, cap and exit 75, `amh starts`; delete `amh-starts.*`, `start_slot`, `detach()`.
4. Delivery (1–2 days): delivery pool, priority lane, reserved HTTP permits.
5. Pinning and TTL (3 days): pools, pre-start pool check, quota guard, leases, reaper, `amh lease`, `amh helpers close-all`; proxy fork changes (`pool_empty`, per-lease keys, `lease_expired`).
6. Item hygiene (2 days): keys, supersession, expiry, reminder budget, cap and digest, prompt-once rule, `amh items audit`.
7. Tests + benchmarks (2 days):
   - Integration tests on an isolated state dir with an Omnigent stub and a proxy stub.
   - Gate: 50 concurrent `amh start` plus 20 concurrent `amh status`, a human mail injected mid-run. Pass only if: zero lines in `amh-lock-waits.log`; status p99 < 200 ms; starts paced at exactly `launch.starts_per_minute`; mail delivered < 10 s after injection; output and exit codes match golden files from the old path.
   - Crash: kill -9 mid-spawn and mid-export; no duplicate session, no lost message.
   - Pinning: disable every untagged account; an untagged start fails before session creation with the pool message; a running untagged session gets 503 `pool_empty`, not "unknown provider".
   - TTL: a burner session with TTL 1 min is stopped by the reaper; with the reaper killed, the proxy refuses its next request; an Omnigent-direct `burner/` session is refused.
   - Hygiene: 10 identical stall reports give 1 item; a stale prompt is answered once.

## Open questions

1. Can Omnigent give each session its own proxy API key (per-session provider config)? If not, the proxy cannot tell sessions apart, and the proxy enforcer degrades to "burner needs a key only amh hands out", with stopping left to the reaper.
2. Is changing our CLIProxyAPI fork acceptable, or must the proxy stay stock? Without the fork, invariant 3 and the proxy TTL check are lost.
3. Should important agents be pinned to `reserved` explicitly, or should untagged be the important pool and only burners be tagged?
4. Default burner TTL (2 h proposed) and maximum.
5. Item TTLs per kind and the open-item cap (30 proposed).
6. Exit 75 for "queue full", or reuse an existing amh code?
7. Install the systemd unit from `amh install` automatically (proposed) or by hand?
