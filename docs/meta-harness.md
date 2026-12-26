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
- `amh view` and `amh agent view`, as there is no terminal
    - in a terminal: the `meta_harness.view` command with the ID added, e.g.
        `mh-ui`, Meta Harness's Neovim UI, where one can type;
        leaving it leaves the agent running
    - with `--read-only`, or without that setting or program:
        the last 50 entries, then new ones as they happen, until Ctrl-C
    - without a terminal (an agent calls it): the last 50 entries
- compaction: `amh agent compact` works for Claude and Codex
    - Codex reads a `/compact` message as words, so
        amh sends its program a compaction request instead
    - an agent compacts itself with `amh agent compact`, without WHO
    - during a turn: Claude does it once the turn ends; for
        Codex the request waits until the watcher sees the turn ended
        (`src/compact.rs`)
    - with instructions, Claude only: `mh send ID '/compact WHAT TO KEEP'`
- no partial compaction ([opc](session-quota-pauses.md),
    `omnigent_partial_compact`): it forks Omnigent sessions, and
    an agent here has none
    - use `amh agent compact` instead, and
        put what must last into files before
    - so give such an agent no `opc` lines in its task, and remove them from
        a task before `amh agent move`
    - used by 1 trial agent in Oct 2026; the rollout stopped there
    - what `opc` itself prints there is not tried
- there are no permission prompts to approve; questions are answered as on
    Omnigent
- `mh serve` started inside tmux: its agents keep their identity
- not yet: cursor and antigravity
- try it: `tests/meta_harness.sh AMH MH`, real agents, apart from
    the live records; `tests/move_harness.sh AMH MH OMNIGENT_VENV` for moving;
    `tests/fallback_harness.sh AMH MH 2` for Codex to Claude after 429s
