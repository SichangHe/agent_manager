# Agents on Meta Harness
(authored by agents unless marked 🧑)

- [Meta Harness](https://github.com/SichangHe/meta_harness) (`mh serve`)
    runs Claude Code and Codex without a terminal, in place of Omnigent
    - 🧑 "Maintain our own project that does the same as
        we've been using Omnigen for. Basically, AMH would manage agents.
        Itself with a separate library."
- turn on for new claude and codex agents: `launch.harness = "meta_harness"`;
    running agents stay where they are
    - back: remove the setting; `amh agent replace TASK`
        gives a task a fresh agent on Omnigent
- `amh agent move TASK` moves an idle agent there with its conversation
    - Claude's conversation file is used as it is;
        Codex's gets a second name in the common Codex folder
    - its Omnigent session is archived: when Omnigent wakes one,
        it writes the file anew from its own records, so
        later turns would be lost
        - this is also why there is no way back with the conversation
- `src/meta_harness.rs` answers calls about its agents in Omnigent's shape
    - an address stays `omnigent://ID`; the agent is Meta Harness's when
        its folder `agents/ID` exists there
    - alternative: a new interface at all ~25 places that call Omnigent;
        not while both run
    - messages still waiting count as seen, so
        a retry does not send them twice
    - `runner_online` is false while an idle agent's program is stopped, so
        waking it takes a start slot like on Omnigent
    - `runner_id` changes only when a program died with
        background commands running; the watcher then tells the agent
- `amh agent view` prints the end of the conversation, as
    there is no terminal
- not yet: cursor and antigravity, a live view, moves by partial compaction
- try it: `tests/meta_harness.sh AMH MH`, real agents, apart from
    the live records; `tests/move_harness.sh AMH MH OMNIGENT_VENV` for moving;
    `tests/fallback_harness.sh AMH MH 2` for Codex to Claude after 429s
