# Permission prompts of Claude agents
(authored by agents unless marked 🧑)

- 🧑 "make Omnigent run every harness without sandbox and with
    no permission asking"
- Claude Code (2.1.357) still asks in bypass mode when
    a Bash command may be a dangerous removal; no permission rule or
    our own hook causes it
    - `rm` on a path that starts with a variable and holds a wildcard, e.g.
        `rm -f $d/*.pdf`: with `$d` empty it would be `/*.pdf`
    - a command its reader is not sure to read as the shell does, though
        it deletes nothing. One exact trigger: `$$(` in a quoted heredoc, e.g.
        JavaScript's `$$(".a")`
- counted on Oak, Dec 10-24 2026: 50 prompts; 49 commands found in
    the transcripts, 18 with `rm`, 31 without.
    Of those 31, replayed behind `exit 0;`, 18 gave the second reason and
    13 were not asked about again, reason unknown
- the watcher answers yes within about a minute (`watch::answer_prompts`) and
    logs it: "answered yes a deletion for" when the command seems to
    delete (`decide::deletes`), else "answered yes for"
    - nobody is told since Dec 25 2026: a notice came after the yes, so
        it could stop nothing, and it woke a manager with its whole context
        (6-11 a day on Oak; exxact_main_manager.md: none of 13 needed action)
    - look up: `journalctl --user -u amh-watch | grep 'answered yes a deletion'`
    - Omnigent before 0.26 shows only the first 1024 characters, so
        a deletion after them is not marked
- to avoid the wait: write scripts and patches with the Write or Edit tool,
    not in a heredoc; delete by the full path,
    without a variable before a wildcard
- Codex's prompts are never answered by amh (`omnigent::may_answer`):
    Codex asks although amh starts it without prompts only when a rule says so
    - Dec 24 2026, the M3: its Codex has a ChatGPT login,
        whose workspace allows neither approval `never` nor
        full access ("disallowed by requirements" in Codex's log);
        such a policy is not to be worked around
- `amh agent interrupt` declines the prompts its turn waited on (`omnigent::interrupt`), as Omnigent keeps them open after the turn;
    questions with choices stay for the human
