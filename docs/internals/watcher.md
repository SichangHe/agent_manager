# Watcher
(authored by agents)

- one pass every 5 s
    - `src/decide.rs`, pure: `route`, `for_manager`; `plan`
        (who gets a task's blocks), the message texts, `settle`
        (what follows from a delivery `Outcome`), `without_marker`; `nudges`
        (reminders and problem reports); `chase` (unanswered email)
    - `src/watch.rs`, input and output: the kept mailbox connection (`Link`),
        files, agents, the clock, the log; remembers only retry and
        reminder times between polls
    - log: one line per event on stdout, `YYYY-MM-DD HH:MM:SS TEXT`;
        an error is shown as its message
    - records in the `records` table of the database: `amh-awaiting.txt`
        (`EPOCH TASK MAIL STAGE`), `amh-told-human.txt`, `amh-asked-human.txt`,
        `amh-problem-notices.txt`, `amh-compress.txt`;
        reads the file `amh-sent.txt`
    - failures
        - nothing is reminded or reported in a minute in which
            any agent's state could not be read
        - a failure to store guest mail keeps the mailbox connection;
            a failure to start the guest agent is logged,
            the process does not exit
        - a failure to write `amh-awaiting.txt` is logged and
            the delivered block's marker is still deleted, so
            the block is not delivered twice
        - stored human mail is created with mode 0600
    - mail intake: store, route, append the source line and
        insert a `messages` row (channel `human`) in one transaction, mark read
        - route: `[tag]` task;
            `for manager`/`for a manager`/`for the manager` starting or
            ending the body -> its manager; done task -> its manager; else
            main manager
        - stored file exists = already taken in
    - delivery: each pending `human` row and each `(pending)` block
        (text typed into a task file, guest mail) -> the task's agent; then
        the row is marked sent or the marker line is deleted,
        the source line stays
        - a block in a task with no agent (done or retired) goes to that
            task's manager, else the main manager
        - an idle Omnigent session whose runner is offline is reachable:
            the next message brings the runner back
        - stored email arrives bare: the human's text, no wrapper
            - subject kept only for an email starting a thread;
                not Zulip topics, `amh say` labels, `Re:`/`Fwd:`
            - task without open items -> one `(from the human;
                acknowledge ... --add ...)` note after it
            - else 1 in 8 deliveries end with the add-to-open-items reminder
        - idle reminder lists 3 ready items plus `and N more`
        - a message to an agent that cannot take it still gets a response
            - delivery to the agent fails -> the block goes to its manager,
                else the main manager, and the human is emailed once that
                it was rerouted
            - nobody reachable -> the human is emailed once;
                retried after 10 min
            - delivered human email is recorded in `amh-awaiting.txt`;
                every email an agent sends is recorded in `amh-sent.txt`
            - no email from that task within 15 min -> the agent is reminded;
                within 30 min -> its manager is told and the human is emailed
            - when the human wants no email about it:
                `amh mail handled MAIL --because WORDS`
                takes the caller's row out of `amh-awaiting.txt` and
                notes the human's words in the task file
            - human notices are sent once per message and outcome, keys in
                `amh-told-human.txt`
    - nudges: idle agent with open items is reminded at most every 30 min;
        the settings `remind.idle_s` and, per tool, `remind.TOOL_idle_s` (e.g.
        `[remind] codex_idle_s = 300`) change that
    - an agent whose start folder is on a network share that
        does not answer within 8 s starts in a small local folder instead, with
        its conversation and a note that
        names its work folder (`src/folders.rs`); `amh agent folder TASK`
        does it ahead of time for managers and standing agents.
        Omnigent has no request for this, so amh changes the folder in
        its database (`omnigent.database`, default `~/.omnigent/chat.db`)
    - an expensive agent that has read much in a turn is told once,
        right after the tool output, to hand a search to
        a cheap agent (`base/src/reading.rs`): the hooks `PostToolBatch` in
        `~/.claude/settings.json` and `PostToolUse` in `~/.codex/config.toml`
        run `amh hook`; `remind.reading_chars` (default 20000; 0 = off),
        `remind.reading_models` (default `opus, fable, astra`);
        subagents are not told, a search was already handed to them
    - finished tasks still open: a manager in a turn is told,
        at most once a week, which of its workers have no open item and
        were idle for `remind.finished_days` days (default 3; 0 = off);
        standing roles, guests' tasks and tasks that wait on
        the human are left out
    - agents without work: with `last_task.idle_min` (e.g.
        50), an agent idle so long without an open item gets a last one, to
        reflect; once it is resolved and no other is open,
        its task is closed (`src/last_task.rs`).
        A lasting duty is an item too (`amh todo add --long-running`):
        it keeps its agent and brings no reminders.
        Left out: the main manager, managers whose workers are open, guests'
        agents
    - idle agents: with `renew.idle_min` (e.g.
        50), a Claude agent named in `renew.agents` (tasks or `prefix*`, `*`
        for all) that was idle so long, with a context of
        at least `renew.tokens` (default 100000), is asked to
        write down its open tasks and knowledge while
        the provider still keeps its context (1 h); that
        turn keeps the context for another hour, so messages still go to it;
        after `renew.idle_min`
        more silent minutes the next message starts a fresh agent with
        those records; an agent that was never asked, e.g.
        one idle since before this existed,
        is replaced too once the provider has forgotten so large a context, and
        the fresh one is told where the old conversation is (states:
        `src/renew.rs`); guests' agents are left out.
        `amh agent replace --trust-notes` does the second half by hand
    - the agent with the role `human_manager` (`src/roles.rs`)
        - amh tracks which agent has this role without getting in the way of
            the rest
        - told at once which of the human's items are new or
            resolved (`watch::tell_human_items`), and every few hours to
            reorder the threads (`watch::notify_consolidation`)
        - `amh agent org` names it; its instructions are not amh's
    - agent problems (`missing`, `error`, `stuck`): each is reported once,
        naming the task file, tool, address, manager, and the harness error
        - to the task's manager; for `error` and `stuck` also by email to
            the human on the task's thread
        - mail for a `missing` or `stuck` agent goes to its manager instead
        - reported keys live in `amh-problem-notices.txt`; a problem that
            goes away is forgotten, so a recurrence is reported again
        - nothing is reported while Omnigent is unreachable
    - permission prompts: once a minute a `stuck`
        agent's permission prompts are answered yes and logged;
        nobody is told ([permission prompts](permission-prompts.md))
