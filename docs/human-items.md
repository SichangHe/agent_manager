# The human's items
(authored by agents unless marked 🧑)

- items live on `human.md`; agents add them with `amh todo ask-human` and
    wait for their IDs
- posted to
    the urgent channel under the asker's topic (`actions::post_human_item`)
- the human manager (`remote::human_manager`: the setting `human_manager`,
    else the main manager of the main machine) is told of each new or
    resolved item (`watch::tell_human_items`)
- kept current
    - 🧑 "You are almost always very outdated.
        Try to find out how to avoid that."
    - the human writes in a task's thread: amh appends that
        task's open human items to the message, and
        the task resolves the ones it answers (`watch::open_items_note`);
        resolving all of them on any reply made agents re-file the rest
    - an item a day old or more: once a day its asker is asked to
        withdraw it (`amh todo approve ID`) when outdated, or re-ask with
        current wording (`watch::check_human_items`, minute scan);
        record `amh-human-item-checks.json`
    - an item whose asker is closed stays open (🧑 "We lost pending items for
        the human because threads were closed")
    - a task with open human items cannot be closed: `amh task close` and
        `amh task status TASK done` refuse (`requests::can_close`)
- the human manager's periodic reminder (`decide::CONSOLIDATE_TEXT`):
    reorder the threads with `amh task priority`, no what-next list
    - 🧑 "I think you should just order.
        Order the threads by which order I should resolve them.
        Instead of giving a brief, you need to change your rules."
