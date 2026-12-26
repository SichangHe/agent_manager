# Setting up amh on another machine
(authored by agents unless marked 🧑)

- 🧑 "The AMH config should be in ~/.config, so they should have been shared."
- why and how messages cross machines: `docs/zulip.md` (agents on
    several machines)
- shared, in git: `~/.config/amh/config.toml` (the human's `.config`
    repository)
    - channel `zulip.agent_stream`, main machine `zulip.main_bot`, human ID,
        launch settings
    - with `zulip.agent_stream` set,
        each machine reads the human's messages in its own tasks'
        Zulip threads itself; the main machine takes the rest
        (no setting needed; `zulip.forwarded_machines` lists a machine still on
        an amh older than d1c45f5, whose threads the main machine forwards)
    - which commands amh runs for you is set here, none is built in: 🧑
        "AMH should allow users to specify which command to run.
        For everything, and this should be in our configuration instead of
        be in the core AMH"
        - each is a shell command line;
            amh adds its own arguments at the end where it has any
        - `[instructions]` `worker`, `manager`, `main_manager`:
            prints what a new agent of that kind reads first;
            without it no such agent starts
        - `[search]` `command`: asks a chatbot for
            the Zulip chats (`pb-ai-search`); without it these chats fail
        - `[meta_harness]` `view`: opens a conversation, given the ID and
            `MH_DIR`; without it `amh view` prints the conversation
        - `[launch]` `tool`, `manager_tool`: what a new agent runs when
            `--tool` names none; default `claude`
        - give a full path (`~/.config/bin/...`) for a program that is not on
            the PATH of the watcher, a service
        - the system's own programs (`git`, `sh`, `ps`, `tmux`, `systemctl`,
            ...) are not settings
    - scheduled jobs, standing agents, email, and
        the human's Zulip messages are handled only on the main machine, so
        the other entries do nothing elsewhere
- per machine, never committed: the state folder (`$XDG_STATE_HOME/amh`, else
    `~/.local/state/amh`)
    - optional `env.toml` settings under `[launch]`
        - Linux `min_available_mib` reserves RAM for the machine by
            deferring ordinary starts and offline resumes below that
            much `MemAvailable`
        - `priority_tasks` lists comma-separated task files in
            display order before urgent threads
            - these tasks can use the reserve and skip the FIFO,
                still subject to the machine start rate
            - direct human orders retain their existing bypass
    - for idle cleanup set `runner.idle_timeout_s` in
        Omnigent's global config before starting runners
        - background status scans avoid refreshing runner state so
            Omnigent can park inactive sessions and resume them on
            the next message
    - `zulip.env`: this machine's own Zulip bot (`ZULIP_SITE`,
        `ZULIP_BOT_EMAIL`, `ZULIP_BOT_API_KEY`), mode 600
        - a new bot: Zulip Settings > Personal > Bots > generic bot, then
            subscribe it to the agents' channel
    - `env.toml`:
        ```toml
        work_logs = "/ABSOLUTE/PATH/amh_work_logs"   # an empty folder is enough to only send
        [zulip]
        env_file = "/ABSOLUTE/PATH/.local/state/amh/zulip.env"
        # to run agents here too: [omnigent] url, token; and main_manager
        ```
- check both settings files after an edit: `amh settings check`
    names settings amh does not read, wrong values and missing files,
    never a value
- state sync (🧑 "I think I said yes now get those stage synchronized";
    🧑 "keep everyone on the same branch"; 🧑 "amh should be able to
    handle the possibility of having multiple machines sharing the work_logs"):
    every machine's work-log folder is a clone of
    the private `SichangHe/work_logs` on branch `main`;
    amh merges concurrent writers (`src/history.rs`)
    - setup, in the folder `work_logs` names in `env.toml`:
        `git clone git@github.com:SichangHe/work_logs.git`
        (it checks out `main`); the watcher's commit job then commits and
        pushes it every few minutes
    - restarting amh on a machine whose checkout is still on
        an old `machine-NAME` branch (ruby1, nslm1, sapphire1;
        sapphire1's history is already in main, so its merge is a no-op but
        the switch is still needed): first merge that branch into `main`
        (`git checkout main && git merge --allow-unrelated-histories
        machine-NAME`; on add/add conflicts union the bodies with
        `git merge-file --union` and keep main's frontmatter), push `main`, and
        leave the checkout on `main` tracking `origin/main`
    - needs push access to that repo: `ssh -T git@github.com`
        must greet the human's account; otherwise add the host's public key as
        a write deploy key
        (`gh repo deploy-key add KEY.pub -R SichangHe/work_logs -w -t NAME` on
        the main machine)
- install: `curl -fsSL
    https://github.com/SichangHe/agent_manager/releases/download/latest/install.sh
    |
    AMH_CONFIG_URL=https://raw.githubusercontent.com/SichangHe/.config/macos/amh/config.toml
    ZULIP_BOT_EMAIL=... ZULIP_BOT_API_KEY=... sh`
    - without `AMH_CONFIG_URL` (anyone else)
        it writes a commented example `config.toml`
    - downloads the binary built from `main`
        (`.github/workflows/binaries.yml`: Mac Apple chip and Intel,
        Linux x86-64) to `~/.local/bin`, then writes `zulip.env` and `env.toml`
        if missing; rerunning updates only the binary
    - other platforms: `cargo build --release`
- check: `echo hello | amh tell agent main_manager.md --from NAME`
    prints `sent through Zulip`;
    the main machine's main manager gets it within ~10 s
- sending from a script or an agent amh did not start: `--from NAME`
    names the sender; a reply to `NAME` is posted to topic `NAME` of
    the agents' channel
- receiving here needs Omnigent and the watcher (`amh manager watch`);
    a task started here records `machine: BOT` and takes posts to its tag
- start a task on another machine:
    `amh task start NEW.md --beside TASK.md --dir DIR --prompt FILE` (TASK.md:
    any task on that machine, e.g.
    its manager); that machine's watcher starts it and sends the new address to
    the manager
    - `install.sh` installs and starts the watcher as
        the user service `amh-watch.service` on Linux (a login shell runs it,
        so a per-host `XDG_STATE_HOME` from the shell profile applies);
        `loginctl enable-linger USER` keeps it running after logout; on a Mac,
        run `amh manager watch` under launchd; `amh manager watchers`
        restarts that job with `launchctl kickstart -k`,
        label `watch.launchd_label` in `env.toml`
        (default `com.sichanghe.amh-watch`)
- many hosts at once
    - 🧑 "Make setting up AMH seamless, basically a one-step process,
        one command ... we need a way to set them up in batches"
    - on the main machine: `scripts/new-machine-bots NAME...`
        makes one bot per host through
        the human's logged-in browser (`scripts/zulip-new-bot.mjs`;
        bots cannot create bots) and adds it to the agents' channel; logins in
        `~/.local/share/amh-machines/NAME.env`
    - wherever SSH reaches the hosts: `setup-machines KEYDIR HOST...`
        (also in the `latest` release) sends each host its login and
        runs `install.sh` there
    - it passes `AMH_CONFIG_URL` (default: the public `.config` repository),
        so a host without `config.toml` gets the shared one
