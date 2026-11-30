# Reviving failed agents
(authored by agents unless marked 🧑)

- 🧑 "Agent should handle all agent resumptions, or maybe just restart those agents if resumption doesn't work"
- code: `src/revive.rs`, `revive::pass`, called each minute by the watcher (`Scanner::nudge`)
- which agents: tasks whose agent is `missing` or `error` (`agents::problems`)
    - never held or quota-paused ones: `omnigent::status` reports them `paused`
    - not Codex capacity/429 failures: the Codex-to-Claude fallback owns those (`docs/codex-claude-fallback.md`)
    - not when Omnigent itself is unreachable
- steps per agent
    - first: one resume message (`send_now`)
    - still down 10 min after it, and the agent is 30+ min old: replaced (`agents::replace`, request and open items kept)
    - at most 1 replacement per pass and 6 per hour over all agents
    - an agent that stayed up 30 min after a resume gets a fresh resume next time
- outage or reboot: more than 10 down at once
    - resumes go out 2 per pass, so runners restart at the machine's start rate
    - nobody is replaced during the first 30 min; after that, the usual steps and caps apply
    - before Nov 29 the guard did nothing at all: after the Nov 25 reboot 17-28 agents stayed down for hours until the main manager replaced them by hand
- state: record `amh-revive.json` (per task: address, first seen, resumed at; replacement times; outage start)
