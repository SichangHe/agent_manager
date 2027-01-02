# Turn replies
(authored by agents)

- agents tend to reply in their final text, so amh sends on by
    itself what an agent says at the end of its turn; this must work with
    item notices and message replacement
- the final text is sent even after the agent called `amh`, when
    the human's question is not yet answered; an interruption by
    another message is no end of turn; messages from the system or
    agents get nothing back
- code: `src/replies.rs`; agent-facing text: `work::TURN_REPLY`
    (first prompt), `cli.rs` agent summary

what
- a human message delivered by the watcher makes a reply owed to the human
- each owed human message is answered by the agent's first natural end of
    turn after it
    - natural end = an assistant text the agent stopped on by itself
        - next conversation item is a user message: the agent was idle when
            it arrived
            - not when that message still waits for the agent, as
                Meta Harness lists it: the turn goes on
        - or it is the newest item and the session is `ready`, or `running`
            with it newest for 180 s
    - a message interrupting a turn arrives after a tool result, so
        the text before it is no end
    - distinct answers go out oldest first, joined; system- or
        agent-started turns after the answer are not sent
- a turn that ran `amh tell human` owes no echo (`told_human`);
    `amh tell human` prints `NO_REPEAT`
    - an agent must not restate a sent answer, also not in another language:
        the final text is not forwarded but still shows in the session view, so
        `NO_REPEAT` and `TURN_REPLY` say to end with at most one short line,
        never a restatement
    - other `amh tell` sends print `Never repeat this in your final text.`
- nothing is ever sent back to agents or the system;
    agents answer agents with `amh tell`
- not allowed to write to the human (`human.writers`) → its manager gets it,
    clipped, labeled `TASK (end of turn):`
- its task is closed → the manager of the task gets it the same way;
    no task has the agent → dropped, with a log line
- a message from another agent that passes on the human's words counts as
    the human's (`decide::relays_human`), except a notice that says
    "No answer needed"

how
- record `amh-replies/SESSION_ID` in the state dir: `human T1 T2 ...`,
    unanswered human message times
    - then `T=MARK` where the words that
        the agent got are known (`expect_words`); an older amh skips it
    - the message is looked up by its mark in the history;
        the first natural end after it is its answer, whatever the times say
    - why: times are whole seconds, and
        a slow send reaches the agent after what others sent later; by
        time alone, another message passed for the human's, and its answer with
        it
    - not in the history, but in `pending_inputs`: not read yet, no answer.
        In neither, e.g. beyond the newest 500 items: the time alone decides
    - the words are those in the outbox, not those of the last try:
        a reminder line is added at random per try
    - no mark, e.g. for a first prompt: the time alone decides
    - time taken before sending; appended after it succeeds;
        times over 12 h old dropped
- watcher poll `turn replies`: reads newest 500 items; sends the answers that
    exist
    - answered times removed after sending; unanswered and
        newly recorded ones stay
    - failed send retried until 10 min after the latest human message;
        no answer within 12 h → dropped
- human path = `actions::tell_human`: recorded, replaceable with
    `--replaces`; consolidation reminder, when any, goes to the agent

why the 180 s rule stays
- Claude sessions stay `running` after a turn ends while
    background commands or subagents run
- no item marks a turn's end; mid-turn the text is followed by
    its tool call within seconds
- risk: a text followed by over 180 s of
    generating the next tool call is taken as the end

limits
- the human's same words twice,
    the second recorded only after the first was answered, as
    its send got no reply: it takes the answer of the first, and
    its own goes to nobody; never seen
- items only carry second timestamps; when the words are not known,
    a natural end must be strictly later than the human message

interrupting
- the human must be able to interrupt a running agent with a message
- Omnigent's session event `{"type": "interrupt"}` stops the running turn, as
    Ctrl+C/Esc does (Claude and Codex harnesses);
    the session stays (`omnigent::interrupt`)
- a human message starting with "answer immediately" (or 立即回答/马上回答) to
    a `running` agent interrupts it first, then
    is delivered (`omnigent::wants_interrupt`, in `watch::attempt`)
- `amh agent interrupt WHO [MESSAGE]`: the same for managers
