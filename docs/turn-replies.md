# Turn replies
(authored by agents unless marked 🧑)

- 🧑 "Agents really love using the terminal printout for reply, so
    let's automatically send whatever the agent said at the end of the turn.
    This also needs to be worked on s.t.
    pending item notifications and messages replacements work"
- 🧑 redesign: "get rid of the. Rule that does not send. The final.
    Agent output after.
    They call AMH message"; "Have their end-of-turn message sent.
    If they haven't responded. Or had a end of turn, since.
    Last time the human. Ask them something.
    Counting the interruption from other messages, as not a end of turn.";
    "Messages that agents received from the system or other agents,
    should not be sent back"
- code: `src/replies.rs`; agent-facing text: `work::TURN_REPLY`
    (first prompt), `cli.rs` agent summary

what
- a human message delivered by the watcher makes a reply owed to the human
- each owed human message is answered by the agent's first natural end of
    turn after it
    - natural end = an assistant text the agent stopped on by itself
        - next conversation item is a user message: the agent was idle when
            it arrived
        - or it is the newest item and the session is `ready`, or `running`
            with it newest for 180 s
    - a message interrupting a turn arrives after a tool result, so
        the text before it is no end
    - distinct answers go out oldest first, joined; system- or
        agent-started turns after the answer are not sent
- a turn that ran `amh tell human` owes no echo (`told_human`);
    `amh tell human` prints `NO_REPEAT`
    - 🧑 "我们要杜绝这种问题" (zh_input_check.md restated its Chinese message in
        English as final text): the final text is not forwarded but
        still shows in the session view, so `NO_REPEAT` and `TURN_REPLY` say to
        end with at most one short line, never a restatement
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
- items only carry second timestamps;
    a natural end must be strictly later than the human message

interrupting
- 🧑 "We need a way to interrupt agents.
    Maybe messages starting with \"answer immediately\" ...
    It's ctrl c in some harnesses and I'm sure Omnigent has something"
- Omnigent's session event `{"type": "interrupt"}` stops the running turn, as
    Ctrl+C/Esc does (Claude and Codex harnesses);
    the session stays (`omnigent::interrupt`)
- a human message starting with "answer immediately" (or 立即回答/马上回答) to
    a `running` agent interrupts it first, then
    is delivered (`omnigent::wants_interrupt`, in `watch::attempt`)
- `amh agent interrupt WHO [MESSAGE]`: the same for managers
