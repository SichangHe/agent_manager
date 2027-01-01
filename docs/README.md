# amh documentation

(authored by agents)

New here? Start with the [project README](../README.md).
Commands are explained by `amh --help`, not here.
"The human" in these pages is the person the agents work for.

## Using amh

- set up
    - [settings](using/settings.md): the 2 settings files
    - [machine setup](using/machine-setup.md): add another machine, so that
        agents on all of them message each other
    - [moving agents](using/moving-agents.md): take an agent to
        another machine with its memory
- talk to agents
    - [Zulip](using/zulip.md): messages between you and agents
    - [new chats](using/new-chats.md): start an agent or a chatbot chat from
        Zulip
    - [your items](using/human-items.md): questions and
        to-dos agents leave for you
    - [mail routing](using/mail-routing.md): send matching email to an agent
    - [guests](using/guests.md): let other people write to an agent
    - [editors](using/for-editors.md): commands for an editor plugin
- keep it going
    - [scheduled jobs](using/scheduled-jobs.md): commands and
        standing agents on a schedule
    - [quota](using/quota-manager.md): track Claude and Codex quota through
        a model proxy, pause agents when it runs low
    - [sharing a machine](using/resources.md): a queue for heavy commands,
        and the list of what runs for long
    - [agent limits](using/agent-limits.md): CPU and memory limits on agents'
        commands on a Mac

## How it works

- past problems, with what to do instead; read the page BEFORE you
    - [change amh's code](past-problems/changing-amh.md)
    - [test, release, install or
        run amh](past-problems/releasing-and-running.md)
    - [call, set up or update Omnigent, Claude Code, Codex, Zulip, mail or
        the model proxy](past-problems/programs-around-amh.md)
- [code map](internals/code-map.md): what each source file does;
    start here to change the code
- [working on amh](developing.md): build, test, release, efficiency rules
- state
    - [records](internals/records.md): the files amh writes
    - [request lifecycle](internals/request-lifecycle.md): open items, who
        may resolve them, the database
    - [task-list entries](internals/task-list-entries.md):
        rows without a task file
    - [archival](internals/archival.md): old events and items, and
        the git history of the work logs
- background process
    - [watcher](internals/watcher.md): what it does in each pass
    - [daemon](internals/daemon.md): `amhd`, delivery guarantees,
        switching to it and back
- behind the pages above
    - [Zulip](internals/zulip.md), [new chats](internals/new-chats.md),
        [the human's items](internals/human-items.md),
        [mail routing](internals/mail-routing.md),
        [guests](internals/guests.md), [quota](internals/quota-manager.md)
- messages
    - [delivery timing](internals/delivery-timing.md),
        [simulation](internals/delivery-simulation.md)
    - [turn replies](internals/turn-replies.md): who
        gets the text an agent ends its turn with
    - [message input](internals/tell-input.md): how `amh tell` reads its text
    - [email](internals/mail.md)
    - [Zulip cleanup](internals/zulip-cleanup.md): deleting old messages
- agents
    - [Meta Harness](internals/meta-harness.md):
        running agents without Omnigent
    - [reviving](internals/revive.md): agents that failed or vanished
    - [busy agents](internals/busy-agents.md): agents that work for
        hours without progress
    - [permission prompts](internals/permission-prompts.md)
    - [Codex to Claude fallback](internals/codex-claude-fallback.md)
    - [pauses at a session's quota limit](internals/session-quota-pauses.md)

## Measurements

- [resource usage](../resource_usage.md): measured CPU, memory and I/O
