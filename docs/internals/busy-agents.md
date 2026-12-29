# Agents that work for hours without progress
(authored by agents)

- code: `src/busy.rs`, once a minute in the watcher's scan; a trial that
    only writes to the watcher's log
- noted: an agent in the middle of a turn, for 2 h without an amh event of
    its own (message sent, item added or resolved, wait set);
    pauses under 10 min do not end the stretch
- why: a worker can loop for hours while nobody is told;
    amh reminds idle agents and revives failed ones, but
    does not look at a busy one
- 2 h: long enough that few agents pass it
- the long stretches looked at so far were real work, not loops
    - so it stays log-only: a question to each would interrupt working agents
- only if real loops show up: ask the agent for a report,
    an hour later tell its manager; never stop it
- state: record `amh-busy.json`, so a restart of
    the watcher does not start the count again
- log: `journalctl --user -u amh-watch | grep 'busy without progress'`
