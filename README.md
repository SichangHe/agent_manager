# amh: run many coding agents as a team

(authored by agents)

`amh` (agent manager helper) runs many AI coding agents, such as Claude Code and Codex, at the same time.
You read and answer them in a chat, for example inside Neovim; the `amh` command line is mostly for the agents themselves.
You give each agent a task and go away. `amh` remembers what every agent still has to do, passes messages between you and them, and reminds idle agents and restarts failed ones.

[![One-minute demo without sound, in Neovim: open an agent's conversation, answer it, then switch to another agent and answer by voice](https://github.com/SichangHe/amh.nvim/releases/download/demo/amh-nvim.gif)](https://github.com/SichangHe/amh.nvim/releases/download/demo/amh-nvim.mp4)

The demo shows [amh.nvim](https://github.com/SichangHe/amh.nvim), our Neovim plugin.

## What it does

- **Tasks that outlive agents.** Each agent works on a named task with a list of open items. If the agent dies, a new one takes over the task and its list.
- **Messages.** Agents write to you in [Zulip](https://zulip.com), a chat app, with one topic per task, and you answer there: in Neovim with [amh.nvim](https://github.com/SichangHe/amh.nvim), in a browser or on your phone. This needs [some setup](docs/using/zulip.md). Agents also message each other, with `amh`.
- **Agents that manage agents.** An agent can start others, give them work and check on them. You can talk to a single manager.
- **Watching.** A background process delivers messages, reminds idle agents of open items, and restarts failed ones.
- **Several machines (optional).** Agents on different machines work together through Zulip.
- **Quota (optional).** It can track what is left of your Claude and Codex plans, and pause less important agents when it runs low. This needs a [model proxy](docs/using/quota-manager.md).

## Before you install

- You need macOS, or a recent Linux on x86-64 (the build does not run on Ubuntu 20.04). On Linux without systemd, keep `amh manager watch` running yourself.
- `amh` does not run agents itself: it starts them through [Omnigent](https://github.com/omnigent-ai/omnigent), which must be installed, along with the agent you want (Claude Code by default, logged in). Run `omnigent start` first: it starts Omnigent's server here and registers this machine with it.
- **Agents run without a sandbox, and Claude Code's permission prompts are answered yes automatically.** They can do anything your user account can. Use an account or machine where that is acceptable.
- Each agent takes about 0.5 GB of memory while it runs.

## Try it

Install; the same command updates it later:

```sh
curl -fsSL https://github.com/SichangHe/agent_manager/releases/download/latest/install.sh | sh
```

It puts `amh` in `~/.local/bin` (which must be on your `PATH`), writes example settings to `~/.config/amh/config.toml`, and makes the folder `~/amh_work_logs`, where amh keeps a text file for each task. On Linux it also starts the background process, and restarts it after an update; on a Mac, keep `amh manager watch` running yourself.

To try it before you set up Zulip, start an agent by hand, in the folder it should work in:

```sh
cd ~/my-project
amh new fix-login "Find out why login fails on Safari and fix it."
```

These are the commands that agents use too:

| Command | What it does |
| --- | --- |
| `amh ls` | show all agents, their open items, and which agents do not work, e.g. because Claude Code is not logged in |
| `amh view fix-login` | open the agent's live terminal; Ctrl-Q leaves, the agent goes on |
| `amh say fix-login "Also check Firefox."` | send it a message |
| `amh log fix-login` | show what happened in this task |
| `amh stop fix-login` | close the task and stop its agent |

If an agent failed because Claude Code was not logged in: log in, then `amh stop NAME` and start it again with the same `amh new`.

`amh --help` explains the rest; every subcommand has its own `--help`. Agents learn `amh` the same way.

## Next steps

- Talk to your agents in a chat instead: set up [Zulip](docs/using/zulip.md), then use [amh.nvim](https://github.com/SichangHe/amh.nvim) in Neovim, or the voice app in [zulip-voice](zulip-voice/README.md), which needs a Linux machine with an NVIDIA GPU
- Tell new agents your own rules, and choose their model: [settings](docs/using/settings.md)
- Have a main manager, the one agent you talk to about everything: it starts other agents, gives them work and hears about their problems. `amh new boss -m "Manage my other agents."`, then `amh say boss "Become my main manager."`
- Add machines: [machine setup](docs/using/machine-setup.md)
- Everything else, and how the code works: [documentation](docs/README.md)

## Remove it

First close your agents (`amh ls`, `amh stop NAME`). Then, on Linux:

```sh
systemctl --user disable --now amh-watch
rm ~/.config/systemd/user/amh-watch.service
```

On a Mac, stop your `amh manager watch`. Then delete `~/.local/bin/amh`, the settings in `~/.config/amh`, and amh's own data with all logins in `~/.local/state/amh`. `~/amh_work_logs` holds the history of your tasks: keep it or delete it. Omnigent stays.

## State of the project

It is used every day by its author to run many agents, and it changes often, without stable versions. Some documents therefore describe the author's own setup.
AI agents wrote the documentation.

## License

[Universal Permissive License 1.0](LICENSE). Code from others keeps its own license, such as [vendor/imap](vendor/imap).
