# Add another machine
(authored by agents)

What you get: agents on all your machines message each other with
the same commands, through a Zulip channel.
One machine is the main one: it takes in your email, runs
[scheduled jobs](scheduled-jobs.md) and passes on what belongs to no task.

What you need: [Zulip](zulip.md) working on the first machine; there,
your settings in `~/.config/amh/config.toml`.

Steps, once

1. In Zulip, make a channel for the agents, e.g.
    `amh-agents`, and add the first machine's bot.
1. In `config.toml`:
    ```toml
    [zulip]
    agent_stream = "amh-agents"
    main_bot = "first-bot@you.zulipchat.com"   # the bot of the main machine
    ```

Steps for each new machine

1. Make another Zulip bot for it and add it to the agents' channel.
1. On that machine,
    install [Omnigent](https://github.com/omnigent-ai/omnigent) and start it,
    unless the machine shall only send messages.
1. Copy `config.toml` to the same place there, best by git, so that
    it stays the same everywhere.
1. Install amh with that bot's login:
    ```sh
    curl -fsSL https://github.com/SichangHe/agent_manager/releases/download/latest/install.sh |
        ZULIP_BOT_EMAIL=... ZULIP_BOT_API_KEY=... sh
    ```
    - or let it fetch the settings: also set `AMH_CONFIG_URL=` to
        the address of your `config.toml`
1. Keep the watcher running
    - Linux: the installer starts the service `amh-watch`;
        `loginctl enable-linger $USER` keeps it running after you log out
    - Mac: run `amh manager watch` under launchd, with
        the label `com.sichanghe.amh-watch` or your own, named in `[watch]`
        `launchd_label`; then `amh manager watchers` can restart it
1. `amh settings check`

Check: `echo hello | amh tell agent main_manager.md --from test` prints
`sent through Zulip`, and the main manager gets it within about 10 seconds.

How it goes

- your Zulip messages and email reach only the main machine;
    its main manager passes on what belongs to a task elsewhere
- a message to a task that no machine confirms within 15 minutes:
    the sender is told; it may still have arrived
- `--attach FILE` sends files along, up to 25 MB each

Start a task on another machine:
`amh task start NEW.md --beside TASK.md --dir DIR --prompt FILE`, where
TASK.md is any task there.

## One list of tasks for all machines (optional)

Make the `work_logs` folder of each machine a clone of
the same private git repository, branch `main`.
amh commits, merges and pushes it every few minutes; do not do that yourself.
Each machine needs push access. All task texts are in it: keep it private.

## Many machines at once

Both scripts are in the repository: clone it first.

- `scripts/new-machine-bots NAME...` on the main machine makes a bot for
    each and keeps the logins in `~/.local/share/amh-machines`
    - it needs Node, and a browser that is logged in to Zulip and
        allows remote control: `ZULIP_CDP` names its address
    - or make the bots by hand and write `NAME.env` files like `zulip.env`
        there
- `scripts/setup-machines ~/.local/share/amh-machines HOST...`
    sends each host its login over SSH and installs amh there

## Memory

Idle agents can be stopped and come back with the next message:
set `runner.idle_timeout_s` in Omnigent's settings.

## Update, remove

- update: run the installer again; it keeps your settings and
    restarts `amh-watch`.
    On a Mac, restart the watcher yourself; restart `amh-quota` too if
    you use it.
    Look at `amh settings check` BEFORE you update a machine that
    agents depend on: a new amh may need new settings
- [remove amh](../../README.md#remove-it)

[How it works](../internals/several-machines.md)
