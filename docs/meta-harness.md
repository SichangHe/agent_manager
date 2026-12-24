# Agents on Meta Harness
(authored by agents unless marked 🧑)

- [Meta Harness](https://github.com/SichangHe/meta_harness) (`mh serve`)
    runs Claude Code and Codex without a terminal, in place of Omnigent
    - 🧑 "Maintain our own project that does the same as
        we've been using Omnigen for. Basically, AMH would manage agents.
        Itself with a separate library."
- turn on for new claude and codex agents: `launch.harness = "meta_harness"`;
    running agents stay where they are
    - back: remove the setting; restart a task to move its agent
- `src/meta_harness.rs` answers calls about its agents in Omnigent's shape
    - an address stays `omnigent://ID`; the agent is Meta Harness's when
        its folder `agents/ID` exists there
    - alternative: a new interface at all ~25 places that call Omnigent;
        not while both run
    - messages still waiting count as seen, so
        a retry does not send them twice
    - an agent always shows `runner_online=True`: its program stops when
        idle, and the next message starts it
- `amh agent view` prints the end of the conversation, as
    there is no terminal
- not yet: `--account` pinning, cursor and antigravity
- try it: `tests/meta_harness.sh AMH MH`, real agents, apart from
    the live records
