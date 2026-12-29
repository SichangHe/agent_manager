# Past problems: testing, releasing, installing, running
(authored by agents)

read before you do one of these; each: what one saw, why, what to do

testing
- tests failed at random when run side by side
    - they shared a folder, a process-wide setting, or the real home
    - own temporary folder per test; `.cargo/config.toml`
        keeps the real state and settings out of all that cargo starts, but
        not `HOME`
- a script said "passed" after a failure
    - its output went through a pipe, which hides the exit status
    - `set -o pipefail`, or check the program's own status
- trying a new install changed the running one
    - `HOME` alone does not shield the user's services
    - also set `XDG_CONFIG_HOME` and `XDG_STATE_HOME`, and put a `systemctl`
        that only fails first on `PATH`

privacy
- never use real chat, dictation, mail or voice clips as test data:
    make it up, or keep it outside the repository; a later delete leaves it in
    the history

releasing
- a release deleted many files of others
    - the commit was made from a folder that lacked them
    - `.githooks/pre-commit` refuses over 10 deletions, in clones where
        [the hooks are on](../developing.md)
- a release from a dirty folder: files missing from
    the commit broke the web app (blank page)
    - build from a clean checkout of what is pushed
- links to `node_modules` got committed
    - `dir/` in `.gitignore` does not match a link; write `dir`
- the build did not run on another machine
    - `~/.cargo/config.toml` had `target-cpu=native`: clear the flags
    - Ubuntu 20.04 lacks `libssl.so.3`: run the new binary before switching
- `amh release` refuses when the live build's commit left the history:
    release first, rewrite history after

updating a machine
- the new amh started no agents
    - it needs settings the machine did not have yet
    - `amh release` refuses a build whose `settings check` fails, except with
        `--hotfix`; after another way of installing, run it yourself
- the old amh kept running
    - another copy on `PATH` of the service, e.g. in `~/.local/bin`
    - compare `amh release`'s last line with what the service runs
- a changed setting did nothing
    - amhd's sender reads the settings only when it starts: restart amhd
- "git fetch failed (signal: 15)" in the log: amhd was restarted meanwhile;
    the next one commits
- going back to an older amh: [daemon](../internals/daemon.md) first;
    never send its waiting messages again by hand

macOS
- "git: No such file or directory" though git is there
    - the helper `timeout` was missing: launchd's `PATH` is short, and
        macOS has no `timeout`
- rename of a folder refused: macOS does not rename a read-only one;
    first rename, then make it read-only
- 2 paths of the same file differ: upper and lower case, links;
    compare device and inode
- a socket does not open: its path may have 104 characters at most
- no `/proc`, inotify or `systemctl`: put each behind `cfg(target_os)`
- `ps` does not show the environment of Apple's own shells
- all network traffic of a new binary hangs: a firewall such as LuLu asks on
    the screen; `amh release --rollback` helps until someone allows it
- a log grew to many GB: launchd never rotates; keep `log.max_mb` set

running
- a script of a service does not find its programs
    - a service has a short `PATH`: write full paths, and check all of
        them before stopping anything
- a script really stopped agents when called with `--check`
    - it ignored arguments that it did not know: refuse those
- agents hang on a network folder that is down: amh starts them in
    a local one; keep it so ("start folder" in `src/folders.rs`)
