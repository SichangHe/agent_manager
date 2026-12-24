# Agents that work for hours without progress
(authored by agents unless marked 🧑)

- code: `src/busy.rs`, once a minute in the watcher's scan; a trial since
    Dec 23 2026 that only writes to the watcher's log
- noted: an agent in the middle of a turn, for 2 h without an amh event of
    its own (message sent, item added or resolved, wait set);
    pauses under 10 min do not end the stretch
- why: in Orca a worker looped for 6.5 h and nobody was told;
    amh reminds idle agents and revives failed ones, but
    a busy one was never looked at
- 2 h: in the 29 h before Dec 23 21:00 UTC two agents on Oak passed it,
    one of them at 3.4 h
- result of the first 18 h (Dec 24 2026): 16 notes about 12 agents,
    stretches of 2.3-11.1 h that all ended by themselves; the output of
    the 5 agents looked at more closely shows real long work, no loop was found
    - so it stays log-only: a question to
        each would have interrupted working agents
- only if real loops show up: ask the agent for a report,
    an hour later tell its manager; never stop it
- state: record `amh-busy.json`, so a restart of
    the watcher does not start the count again
- log: `journalctl --user -u amh-watch | grep 'busy without progress'`
