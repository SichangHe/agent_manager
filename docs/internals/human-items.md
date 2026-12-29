# The human's items
(authored by agents)

- items live on `human.md`; agents add them with `amh todo ask-human` and
    wait for their IDs
- posted to
    the urgent channel under the asker's topic (`actions::post_human_item`)
- at most 2 open questions of one task (`actions::QUESTIONS`): `ask-human`
    refuses a third unless `--urgent`, and says what to do instead
- one question is shown once
    - `ask-human` posts nothing in the thread if a message there,
        after the human's last one, already asks it (`zulip::already_asked`:
        a question holding >= 60% of its telling words), or with `--posted`
    - `tell human` refuses to repeat the asker's own open item that
        the thread shows unanswered; not with --urgent, --email, --replaces
    - not caught: a final text forwarded to the human, another thread
    - why: a hint of amh that tells agents to
        file a question they just asked makes them send it again
- the agent with the role `human_manager` (`src/roles.rs`) is told of
    each new or resolved item (`watch::tell_human_items`)
- kept current
    - outdated items are useless to the human
    - the human writes in a task's thread: amh appends that
        task's open human items to the message, and
        the task resolves the ones it answers (`watch::open_items_note`);
        resolving all of them on any reply made agents re-file the rest
    - an item a day old or more: once a day its asker is asked to
        withdraw it (`amh todo approve ID`) when outdated, or re-ask with
        current wording (`watch::check_human_items`, minute scan);
        record `amh-human-item-checks.json`
    - an item whose asker is closed stays open
        (items must not be lost because a thread was closed)
    - a task with open human items cannot be closed: `amh task close` and
        `amh task status TASK done` refuse (`requests::can_close`)
- the human manager's periodic reminder (`decide::CONSOLIDATE_TEXT`):
    reorder the threads with `amh task priority`, no what-next list
    - the human wants the threads ordered by which to resolve first,
        not a brief
