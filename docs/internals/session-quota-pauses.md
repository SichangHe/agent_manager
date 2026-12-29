# Session quota pauses

(authored by agents)

- a session at its limit is handled quietly,
    without sending it messages again and again
- `quota::paused`
    persists provider session-limit evidence per Omnigent session
    - named reset timezone determines the next reset, including midnight and
        daylight saving changes
    - session `updated_at` anchors historical failures;
        absent timestamps use first observation
    - one send after reset consumes the retry; while
        the session still shows the same limit error,
        another send is allowed every 15 min (`RETRY_S`)
        - a session can keep its old error after the reset, so waiting for
            changed evidence alone would never end the pause
    - explicit HTTP rejection or
        a nonqueued response releases the reserved retry;
        uncertain transport outcomes retain it
    - a newer failure timestamp recalculates reset even when
        the error text repeats; stale releases cannot alter that new pause
    - unknown reset waits for changed evidence
- `omnigent::status` returns `paused` while blocked and `ready` when
    the reset retry is available
    - no failure notices or idle reminders while paused
    - send checks the pause before posting;
        Claude alone receives the paste submission followup
- `quota::clear` forgets all of it when the observer reports `quota_appeared`
    for Claude (`docs/internals/quota-manager.md`);
    a new limit error also asks the observer to poll now
- pending blocks and unanswered human mail retain their records during pauses
- agent start refuses same-tool replacement of a quota paused session,
    preserving its requests
    - explicit different-tool migration remains available

start rate
- amh enforces the safe rate itself, so
    the whole machine starts at most 2 agents per minute, whoever asks
- `omnigent::start_slot` holds `launch` and any `send` to
    a session whose runner is offline (that send restarts the runner)
    - start times of the last minute in `amh-starts.json` in
        the state folder, under `amh-starts.lock`;
        a caller over the limit sleeps until a slot frees,
        giving up after 30 min
    - the watcher never waits (`NO_WAIT`): its send over the limit fails and
        is retried on a later poll
    - except the delivery of the human's messages and
        typed blocks (`send_now`), which never waits

sessions an agent left
- `amh agent retire ADDRESS` stops and
    archives such a session (`omnigent::retire`), its history kept; refused for
    a task's current agent
    - an archived session with no active task gets no messages except
        the human's own; queues drop them (`omnigent::never_deliverable`)
