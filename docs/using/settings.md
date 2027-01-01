# Settings
(authored by agents)

2 files, both written by the installer; `env.toml` wins where
both set the same:

- `~/.config/amh/config.toml`: what all your machines share;
    you can keep it in git
- `~/.local/state/amh/env.toml`: this machine only, with its logins;
    never commit it

After each edit: `amh settings check` names misspelled settings,
wrong values and missing files.

`[instructions]` in `config.toml` is the only thing you must have:
without it no agent starts. The installer writes an example.
All else is optional.

## What to set first

```toml
[instructions]             # commands; what they print is the first thing a new agent reads
worker = "cat ~/agents/worker.md"
manager = "cat ~/agents/manager.md"            # agents that manage others (amh new -m)
main_manager = "cat ~/agents/main-manager.md"  # the one you talk to for everything else

[launch]
tool = "claude"            # what new agents run; Codex: see below

[launch.claude]            # the same for [launch.codex] and so on
model = "claude-opus-5-6"
effort = "high"
manager_model = "claude-opus-5-6"   # for managers, if it should differ
manager_effort = "high"

[role.reviewer]            # these agents also read what this command prints
tasks = "review_*"          # names of tasks, or main_manager
instructions = "cat ~/agents/reviewer.md"
```

Agents on Codex: start them with `amh task start ... --tool codex`.
`tool = "codex"` is not enough: by default amh uses Codex by itself only while
Claude's quota is known to be used up.
Managers run on Claude only, unless `[manager]` `tools = "claude, codex"`
allows more.

Give full paths to programs of your own:
the background process has a short `PATH`.

## In env.toml

| Setting                        | Meaning                                                                                                 |
| ------------------------------ | ------------------------------------------------------------------------------------------------------- |
| `work_logs`                    | folder with a Markdown file for each task; the installer makes `~/amh_work_logs`                        |
| `main_manager`                 | task file of your main manager, e.g. `boss.md`; amh writes it when that agent makes itself main manager |
| `[omnigent]` `url`             | where Omnigent answers; default `http://127.0.0.1:6767`                                                 |
| `[omnigent]` `token`           | its access token, if it asks for one                                                                    |
| `[zulip]` `env_file`           | file with the login of the Zulip bot                                                                    |
| `[launch]` `min_available_mib` | start no agents while less memory than this is free (Linux)                                             |

## For one feature

- [Zulip](zulip.md): `[human]`, `[zulip]`
- email in place of Zulip: `[mail]` `agent_address`, `agent_password`
    (the agents' own Gmail account and its app password), `human_address`
    (yours)
- [mail to agents](mail-routing.md): `[mail_route.NAME]`
- [other people](guests.md): `[guest.NAME]`
- [chatbots](new-chats.md): `[search]`
- [quota](quota-manager.md): `[quota]`
- [scheduled jobs](scheduled-jobs.md): `[job.NAME]`, `[keep.NAME]`
- [agent limits](agent-limits.md): `[limits]`
- [sharing a machine](resources.md): `[resources]`
- [several machines](machine-setup.md): `[zulip]` `agent_stream`, `main_bot`

## Passwords outside the files

Name a command that prints a secret, then write `secret:NAME` in place of
a password or key file:

```toml
[secrets]
command = "pass show {name}"

[mail]
agent_password = "secret:agent-mail"
```

amh reads it when a login needs it and keeps it in memory for 10 minutes.
It works for `agent_password`, `proxy_key_file`, and `ZULIP_BOT_API_KEY` in
`zulip.env`.

## Other folders

`AMH_CFG_DIR` or `XDG_CONFIG_HOME`, and `AMH_STATE_DIR` or `XDG_STATE_HOME`,
move the 2 files. The state folder also holds amh's database and log.
