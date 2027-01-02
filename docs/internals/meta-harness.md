# Agents on Meta Harness
(authored by agents)

- Meta Harness, a program of ours that is not public yet (`mh serve`)
    runs Claude Code and Codex without a terminal, in place of Omnigent
    - our own replacement for Omnigent: amh manages the agents, with
        a separate library to run them
- turn on for new claude and codex agents: `launch.harness = "meta_harness"`;
    running agents stay where they are
    - `launch.harness_tools = "claude"` limits it to these tools, and
        `launch.harness_managers = "a.md, b.md"` to
        new agents whose manager runs one of these tasks (not to
        the agents those start in turn); a list that is not set limits nothing,
        an empty one allows nobody
        - each start decides anew, also a replacement or
            a fallback between Claude and Codex
        - with `launch.harness_managers`, a replacement stays where
            the task's last agent ran, whoever its manager is:
            it moves no task from Omnigent, and none back that `amh agent move`
            moved; `launch.harness` and `launch.harness_tools` still apply
        - limits also apply to `amh agent move`
    - `launch.harness_except = "a.md, mail_*"`: new agents of
        these tasks start on Omnigent, and while it is set, even empty, so
        do managers and guests' agents with all they start (`agents::kept_off`)
        - replacements stay where the last agent ran, as with
            `launch.harness_managers`; it also applies to `amh agent move`
        - for all managers: set this and remove `launch.harness_managers`
    - back: remove the setting; `amh agent replace TASK`
        gives a task a fresh agent on Omnigent
- `amh agent move TASK` moves an idle agent there with its conversation
    - Claude's conversation file is used as it is;
        Codex's gets a second name in the common Codex folder
    - its Omnigent session is archived: when Omnigent wakes one,
        it writes the file anew from its own records, so
        later turns would be lost
- `amh agent move --back TASK...` moves idle Claude agents to Omnigent with
    their conversations (`agents::move_to_omnigent`)
    - Omnigent imports a copy of the conversation under a new ID, as
        it refuses IDs it knows, and the alternative, a forced import,
        deletes the archived session; the original file stays as it was
    - Omnigent may rebuild the copy from its records when the session opens:
        all messages, commands and results stay, but the model's thinking and
        notices of Claude Code go, and the provider's prompt cache is lost once
    - model, effort and launch arguments are set on the new session, as
        an import has none
    - `launch.*` settings are not looked at: to keep new agents of
        such a task on Omnigent too, change those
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
- there are no permission prompts to approve; questions are answered as on
    Omnigent
- `mh serve` started inside tmux: its agents keep their identity
- not yet: cursor and antigravity
- try it: `tests/meta_harness.sh AMH MH`, real agents, apart from
    the live records; `tests/move_harness.sh AMH MH OMNIGENT_VENV` for
    moving and unread messages; `tests/fallback_harness.sh AMH MH 2` for
    Codex to Claude after 429s
