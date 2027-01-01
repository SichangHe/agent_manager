# Permission prompts of Claude agents
(authored by agents)

- Omnigent runs every harness without sandbox and without asking for
    permission
- Claude Code (2.1.357) still asks in bypass mode when
    a Bash command may be a dangerous removal; no permission rule or
    our own hook causes it
    - `rm` on a path that starts with a variable and holds a wildcard, e.g.
        `rm -f $d/*.pdf`: with `$d` empty it would be `/*.pdf`
    - a command its reader is not sure to read as the shell does, though
        it deletes nothing. One exact trigger: `$$(` in a quoted heredoc, e.g.
        JavaScript's `$$(".a")`
- many prompts are for commands without `rm`: often the second reason;
    some such commands are not asked about again, reason unknown
- the watcher answers yes within about a minute (`watch::answer_prompts`) and
    logs it: "answered yes a deletion for" when the command seems to
    delete (`decide::deletes`), else "answered yes for"
    - nobody is told: a notice would come after the yes, so
        it could stop nothing, and it would wake a manager with
        its whole context
    - look up: `journalctl --user -u amh-watch | grep
        'answered yes a deletion'`
    - Omnigent before 0.26 shows only the first 1024 characters, so
        a deletion after them is not marked
- a message to an agent that waits on such a prompt:
    delivery answers yes first (`watch::attempt`), then delivers; before,
    the message went to the manager when it came before the watcher's round
- to avoid the wait: write scripts and patches with the Write or Edit tool,
    not in a heredoc; delete by the full path,
    without a variable before a wildcard
- Codex's prompts are never answered by amh (`omnigent::may_answer`):
    Codex asks although amh starts it without prompts only when a rule says so
    - seen with
        a ChatGPT login whose workspace allows neither approval `never` nor
        full access ("disallowed by requirements" in Codex's log);
        such a policy is not to be worked around
- `amh agent interrupt` declines the prompts its turn waited on
    (`omnigent::interrupt`), as Omnigent keeps them open after the turn;
    questions with choices stay for the human
