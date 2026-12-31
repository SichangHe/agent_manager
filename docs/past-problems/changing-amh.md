# Past problems: changing amh's code
(authored by agents)

read before you change `src/` or `base/`; each: what one saw, why, what to do

messages
- the same post several times
    - an error such as 503 or a timeout may still have saved the post
    - repost only after the channel was read and lacks it; if unreadable,
        do not
- a retry sent twice through Meta Harness
    - the answer got lost, not the message
    - give each message one key, kept over retries; put a hash of the text in
        it, as a restored database hands out row numbers again
- a message was taken for delivered because an earlier one had the same words
    - found by a simulation; `outbox::reached` counts them, and
        takes off what else was sent with these words
- a message came up to 6 times: the check for an earlier arrival failed, and
    that counted as "not arrived"
    - "cannot tell" is a third answer: wait
- messages died after 8 tries (about 8 minutes) while Omnigent hung, and
    nobody was told: the list of errors to
    wait out did not have amh's own words "Omnigent is unreachable"
    - test `no_message_dies_of_an_outage`
- an agent's answer never reached the human: the post was marked as sent,
    then amh was killed before posting it
    - write down what you will do, do it, then
        remove the note (`amh-zulip-pending`); a mark "done"
        before the deed loses it
- the human's message came again, up to 7 times, and was answered as often
    - it went out without a key, and a lost answer or a kill meant "not sent"
    - `outbox::human_tried` before each try
- 1 refused or unreadable message stopped all later ones
    - a loop or cursor ended at the first failure
    - set that one aside with a log line, go on with the next
- a message fell between 2 machines, or both took it
    - each had its own rule for who takes a thread
    - 1 shared function decides on both sides; test both
- a question to the human was deleted or replaced as an old update
    - it was found by the text of its header, whose format had changed
    - find posts by ID; never delete or merge questions or answered posts
- queued messages went to a stopped agent and started it again
    - an address changes on every replacement, move and handover
    - each new way to change it must also move or
        end the queue (`renew::follow`, tests `queued_messages_follow_…`)

acting on agents
- a close, handover or compaction hit the agent that
    had just replaced the meant one (a recurring bug)
    - the decision came from an earlier look, or went by task name
    - closing, replacing, rotating and moving take a `Meant`
        (`src/meant.rs`), and refuse once the task has another agent
    - make the `Meant` from the task that was judged: made from
        one loaded later, it means the wrong agent; `stop`, `interrupt` and
        `send` take an address, for which the same holds
- after a replacement 2 agents worked on 1 task, or
    the fresh one never got its first prompt: Omnigent was away for 1 call, or
    amh was killed in between
    - what must still be done is noted with the task's new address, in
        1 transaction, and the watcher finishes it (`stop_owed`,
        `renew::deliver_first`)
- an agent's message was lost when the agent was replaced before reading it
    - Omnigent had taken it, so amh counted it as delivered; or
        it was still queued and was dropped, so that
        it does not start the old agent again
    - "taken" is not "read": only the agent's history shows that
- amhd took in no more Zulip messages until its next start, and said nothing
    - the disk was full for seconds; `println!` ends its thread when
        it cannot print, and the log is on that disk: `watch::log` ignores this
    - a thread that must always run is started by `every` or `keep`
        (`src/watch.rs`), which go on after a panic
- the human's message to a task that just got a fresh agent went unanswered
    - only the old agent had it;
        the fresh one's prompt had been written before
    - again, when the agent was replaced right between the check for this and
        the note "delivered": check and note under 1 lock
    - it comes with the prompt (`human_files`), or is sent again to
        the fresh agent; never named while still queued
- an agent answered a new message with the text of its last turn
    - Omnigent records a message up to 1 s after it was sent
    - do not take the end of the running turn for the answer
- tasks withdrew the human's items to be able to close; items were lost
    - amh's refusal told them to
    - agents do what a refusal suggests: name only the way you want
- another machine's task file was overwritten, many false reminders
    - the work logs hold the tasks of all machines
    - ask `remote::task_elsewhere` before writing or reminding

store
- `database is locked` at once, in spite of the busy timeout
    - a transaction that read first and writes later cannot wait
    - a test makes each name its behavior; that `Deferred`
        ones only read is yours to see
- all commands waited a minute and more; `amh tell human` hung
    - work that grows with history, or a network call, under the store lock
    - a network call under the lock panics in tests (`store::outside_lock`;
        call it before each new kind of call) and is named in
        `amh-lock-holds.log` live; no check sees a sleep or
        a loop over all tasks
- a database made anew was taken for the old one
    - it can get the inode of the deleted file
    - look whether the file exists BEFORE opening it
- the older build failed after a rollback
    - a new table or column that it did not know, or a state file that moved
    - only add; `amh release` lets the live build go on in a store of
        the new one and refuses if it cannot, except with `--hotfix`
    - that trial covers items of 1 small task, not the tables that
        only `amhd` makes, which a machine that never ran `amhd` lacks
- merging the work logs dropped open items or brought closed ones back
    - lists in the front matter were merged by line
    - merge a list by its item IDs (`history::merge_list`)

cost
- memory and disk reads grew each week
    - loops that load all tasks or all events
    - ask the store for the few you need (`Store::at`, `Store::named`)
- Zulip's rate limit (429) hit without pause
    - 1 query per channel and the same `users/me` again and again
    - 1 query for all, keep IDs; amhd logs who makes over 60 calls a minute
- a full core at idle: see [working on amh](../developing.md)
