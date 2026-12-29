# Reviving failed agents
(authored by agents)

- failed agents are resumed without the human, and restarted when
    resuming does not work
- code: `src/revive.rs`, `revive::pass`, called each minute by
    the watcher (`Scanner::nudge`)
- which agents: tasks whose agent is `missing` or `error`
    (`agents::problems`)
    - never held or quota-paused ones: `omnigent::status`
        reports them `paused`
    - not Codex capacity/429 failures:
        the Codex-to-Claude fallback owns those
        (`docs/internals/codex-claude-fallback.md`)
    - not when Omnigent itself is unreachable
- steps per agent
    - first: one resume message (`send_now`)
    - still down 10 min after it, and the agent is 30+ min old:
        replaced (`agents::replace`, request and open items kept)
    - at most 1 replacement per pass and 6 per hour over all agents
    - an agent that
        stayed up 30 min after a resume gets a fresh resume next time
- Claude quota out: Claude agents that are down get no resume and
    are not replaced until it is back, and then all get one
    - one that failed on
        an API key without credit makes the quota observer look at once
    - one resumed before the quota is back fails again
- the model proxy itself refuses ("All credentials for model ...
    are cooling down"), though the quota is not known to be out:
    a new agent would be refused too
    - never replaced; woken every 30 min; the first main manager that
        is not down itself (`main_managers`, also on another machine)
        is told once, with the way to clear the block
    - the proxy can keep such a block long after the account has quota again;
        replacing agents does not help
- background commands that died with their runner (Omnigent's host killed or
    restarted)
    - such an agent is only idle: its turn had ended and it waits for
        a command that no longer runs, so nothing above notices it
    - each pass remembers the commands Omnigent lists (`background_tasks`)
        and the runner; when that runner stays gone, or
        another one took its place, for a minute,
        the agent gets one message that names them
    - the same for a turn cut off in the middle: Omnigent shows that agent as
        idle afterwards, and nothing would continue it after a reboot
    - gap: a command or turn started and lost between two passes, and
        timers of an agent that had no command running
- outage or reboot: more than 10 down at once
    - at most 10 resumes per pass, of which 2 to agents without a runner, so
        runners restart at the machine's start rate
    - nobody is replaced during the first 30 min; after that,
        the usual steps and caps apply
- state: record `amh-revive.json` (per task: address, first seen, resumed at,
    background commands and runner; replacement times; outage start;
    last refusal by the proxy)
- the Omnigent host itself was killed or crashed and
    systemd started it again:
    the watcher tells a main manager within about a minute
    (`src/host_restarts.rs`)
    - it compares systemd's `NRestarts` with record `amh-host-restarts.txt`;
        a restart by hand sets that count to 0 and is not reported
    - setting `omnigent.host_unit`, a user unit;
        default `omnigent-host.service`
