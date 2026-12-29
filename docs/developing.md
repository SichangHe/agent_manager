# Working on amh
(authored by agents)

- read first what already went wrong:
    [changing the code](past-problems/changing-amh.md), [testing, releasing,
    running](past-problems/releasing-and-running.md), [Omnigent, Claude Code,
    Codex, Zulip, mail](past-problems/programs-around-amh.md)
    - a new problem that could come back: note it there, at most 8 KB a page
- agents need [Omnigent](https://github.com/omnigent-ai/omnigent)
    running and, under `[instructions]` in `config.toml`, your commands that
    print what they read first
- amh must always stay efficient, at least in CPU and memory
    - after a change to the daemon or watcher, check its CPU and
        memory once it runs live
    - at full idle amh takes under 2% CPU and 20 MB RAM, so that
        it can run on every machine
        - measure full idle on an empty machine: a daemon with
            `AMH_STATE_DIR` and `AMH_CFG_DIR` pointing to a temporary copy,
            an empty `work_logs`, and `zulip.main_bot` set to another bot so
            it is not the main machine
        - memory: glibc gives each thread its own arena (up to 64 MB) and
            keeps freed memory; `daemon::limit_arenas` caps them at 2 and
            `daemon::trim` returns free memory every 10 s, in amhd and in
            `amh manager watch` (some machines run the watcher alone)
        - Zulip calls share one HTTP client (`zulip::http`), so
            TLS connections are reused
    - amhd logs each minute how many export passes ran and where
        their time went (`amhd: export:` in `amhd.log`)
    - a write to the database is a commit, and commits wake the exporter:
        an export pass must not write when nothing changed, or
        it wakes itself forever and keeps a core busy

- build: `cargo build --release`; install: `amh release`
    (it uses many cores for minutes: `nice` it on a shared machine) in
    a clean checkout on `origin/main` (the one branch for amh and zulip-voice)
    (`src/release.rs`): tests, read-only copy in
    `~/.local/lib/amh/VERSION-COMMIT/`, symlink `~/.cargo/bin/amh`,
    watcher restart; `amh release --rollback` goes back one
    (when amhd is live and that release has no daemon,
    it first switches back to the CLI-only setup: removes `amhd.client`,
    waits for the outbox to drain and lists what it could not deliver,
    stops and disables `amhd.service`, enables `amh-watch.service`;
    see `docs/internals/daemon.md`); never `cargo install`, which
    bypasses the newer-build check
- voice core release (`voice-core-abi<N>`, the library amh.nvim downloads):
    `scripts/release-local.sh [--dry-run]` builds the Mac dylibs and
    the Linux .so (cargo-zigbuild) from HEAD on an Apple-silicon Mac,
    runs `cargo test`, amh.nvim's `tests/all.sh` + `tests/e2e/all.sh`
    against the new dylib, and waits for HEAD's web-tests run, then
    uploads with the same asset names as `.github/workflows/voice-core.yml`;
    that workflow then skips its upload when
    the release already holds the same or a newer commit.
    amh binaries (`latest`) are still built only by `binaries.yml`
- each `amh-actions.log` exit line has
    `duration_ms lock_wait_ms lock_hold_ms build=COMMIT`
- watcher: `amh manager watch` in the foreground; `amh-watch.service`
    is the user systemd unit for it
- quota: `amh quota status` and the observer `amh quota serve`
    (user unit `amh-quota.service`); design in
    `docs/internals/quota-manager.md`
- `use-amh`: stub that old command names link to
- once per clone: `git config core.hooksPath .githooks`, so
    a commit formats the documents in `docs/` it touches with `fmtm`, and
    one that deletes over 10 files is refused
- test: `cargo test`
    - the pure decisions on small made-up inputs: what each action changes in
        a task record or prints, the refusals, the texts, the tree, closing,
        replacing a manager, mail threads and building and parsing,
        the watcher, the guest mailbox, starting agents
    - no fake Omnigent or mail server here: input and output is tested in
        production, but message delivery in
        a [simulation](internals/delivery-simulation.md): `sim/run.sh`
    - before deploying a change, try it on a copy that touches nothing live:
        `AMH_STATE_DIR` = a temporary folder holding a copy of `env.toml`
        whose `work_logs` is a temporary root, whose `mail.human_address`
        is the agent's own address, and without `[guest]`
        - there, compare the old and the new binary on throwaway tasks:
            same output, exit status, and resulting files
