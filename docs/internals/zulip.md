# Zulip human messages
(authored by agents)

- set up: [using Zulip](../using/zulip.md)
- related: [new chats](new-chats.md), [guests](guests.md),
    [several machines](../using/several-machines.md)
- `human.transport = "zulip"` switches all human updates from SMTP to Zulip
- the human can choose to hear from Claude agents only, and to
    have only Claude make top level decisions
    - `human.writers = "claude"`: `amh tell human` refuses a task on
        any other tool and tells it to report to its manager;
        unset allows every tool
    - `human.writer_sessions.SESSION_ID = "TASK_TAG:TOOL:MODEL"`
        permits one exact task/session/tool/model combination after checking
        the live session model
        - an API failure, model change, replacement session, or
            different task does not match
    - `manager.tools` lists normal manager tools (default `claude`) for
        starts, rotations and replacements
    - `manager.keep_codex`
        lists comma-separated manager task filenames allowed to start on
        Codex and stay there after Claude recovers
    - `launch.claude_only` lists comma-separated task filenames that
        never start on Codex: amh refuses a Codex start or replacement and
        skips them in the main manager's exhaustion switch
    - `launch.outage_codex` lists worker task filenames that move to
        Codex while Claude quota is exhausted and back to Claude when
        it returns (idle sessions only)
    - `manager.outage_tools = "codex"` also permits Codex managers while
        a Claude quota snapshot under 30 minutes old says exhausted
        - main managers are switched without the human when out of quota
        - each watcher checks every two minutes and
            switches its own `main_manager` to `launch.codex.manager_model`
            after any active turn ends
        - `zulip.main_bot` updates one post in `zulip.agent_stream`
            under `amh-claude-quota` with only the Claude pool state and
            observation time
        - other machines read that bot's post for automatic switches and
            manual starts, ignoring stale or unknown quota
        - once fresh quota says available,
            the watcher returns idle temporary Codex managers to Claude,
            including earlier explicit replacements
        - explicitly selected Codex workers keep their tool
    - `zulip.human_id` identifies the human by numeric Zulip user ID
    - `zulip.env_file` points to a private credential file
        - `ZULIP_SITE`, `ZULIP_BOT_EMAIL`, `ZULIP_BOT_API_KEY`
        - keep credentials outside the repository with permission `0600`
- threading
    - `zulip.stream_id` selects a private channel shared only with
        the bot and human
    - one topic per task tag preserves independent task threads
    - amh creates the topic even when the agent has sent the human nothing:
        each watcher opens the missing topics of
        its machine's open tasks within a minute (`src/topics.rs`; not guests'
        agents)
        - no unread message for the human: posted in `zulip.agent_stream`,
            topic `amh-topics`, then moved
    - replies route by topic without requiring a task header
    - omitting the channel selects direct messages
- each update starts with `[task_tag]`
    - reply with that header or quote the message to address its task
    - untagged replies go to the main manager
    - incoming messages use the existing persisted task delivery queue
        - a message whose stored text is unreadable: the human is told once,
            later messages go on
        - the oldest message of a task undelivered for 12 h:
            one main manager is told once (`src/stuck_queue.rs`)
    - SQLite record `amh-zulip-cursor.txt`
        remembers the last captured message across restarts
    - SQLite record `amh-zulip-read.txt` remembers messages already read;
        legacy files import on first use
- `amh tell human --replaces zulip:ID`
    deletes the indicated bot message after the replacement is sent
    - a later human reply in the same topic prevents replacement deletion,
        including queued retries
    - a failed reply check preserves the message for a later retry
    - age-based cleanup remains separate
    - failed deletion remains queued for the watcher to retry
    - a deletion failure does not hide the replacement's sent Message-ID
- after sending, the caller receives a consolidation reminder for
    earlier retained bot updates in the same task
    - enabled by default; `zulip.consolidation_reminder = false`
        disables this check
    - checks up to 100 recent messages;
        direct messages additionally require the exact task header
    - shows their IDs; agents read their contents in
        the task topic before replacing them
    - retained messages do not establish whether the human read them
    - consolidate still-pending details and all open requests in
        the next useful update, then explicitly replace superseded IDs
    - never automatically summarizes or deletes messages;
        human messages are excluded
- external Gmail intake continues
    - SMTP outbox flushing pauses while Zulip is selected
    - existing queued email remains available for deliberate migration
- attachments upload to Zulip and appear as links in the private message
    - retain the existing combined size limit of 20 MB
- `amh-zulip-aliases.json` maps migrated email Message-IDs to `zulip:ID` for
    subsequent replacement
- queuing must work: a rate-limited `tell human` must not arrive late,
    after newer messages
    - a send first sends any queued payloads (`drain_pending`), so
        it never overtakes them
    - a rate limit is waited out in the send: retries after 5, 20 and 40 s
    - the payload is kept in `amh-zulip-pending` before it is posted,
        locked while its sender works on it, so
        a kill at any moment loses nothing
    - still failing: the payload stays there;
        the watcher retries it every pass (~5 s), oldest first,
        stopping at a rate limit
    - verify delivery before retrying because
        a lost network response may conceal a successful send
    - a late delivery is told to the sending agent (`zulip:ID`,
        "do not resend"); payloads older than 24 h move to `stale/`

manager reports
- `report_sink.TAG = "FILE"`: `amh tell manager` from a worker of
    the task with tag TAG, and that worker's closing notice, are appended to
    FILE and do not wake the manager; for workers started by a script
    - the watcher's failure reports still wake the manager
    - so do `amh tell manager --blocked` and `--done`, and
        a worker's own close

## Guarantee: a question to the human is never lost

- `amh tell human` never refuses a message that asks something (`?`/`？`
    outside quotes); the unread-merge gate applies only to plain updates
- a task may have 2 updates unread (`zulip::UNREAD_MAX`), e.g.
    two separate things the human answers one after the other;
    the third is refused until it replaces at least one
    - not counted: questions, reports, and
        updates before the human's last message in the topic
    - so the human can answer the first while reading or hearing the second,
        like a sliding window
- when it does refuse a plain update, the error repeats the refused text, so
    it cannot vanish
- `--replaces` keeps any earlier message that asks something, and
    the merge reminder never lists one (`zulip::protected`, `zulip::mergeable`)
    - Message-start keywords (`amh keywords`, `--json` for clients'
        buttons and help): answer immediately / 立即回答 (interrupt),
        report agent status / 汇报智能体状态 (amh answers in the thread with
        the agent's state and open items; the agent is not disturbed),
        replace this agent [with TOOL MODEL EFFORT] / 替换此智能体 [用 TOOL ...],
        terminate this agent / 终止此智能体, for manager / 转给经理.
        Chinese uses 智能体 for "agent"; 助手 forms are accepted too
    - Guest replacement (off unless `guest.KEY.replace = "true"`): a post by
        the guest's own account (`zulip_senders`) in its own channel and
        non-lobby topic whose first line starts with
        替换此智能体 / 替换智能体 / replace this agent, followed by whitespace or
        punctuation (not quoted, fenced, indented, or a longer word),
        replaces only that topic's agent on its current tool, model and effort.
        The target is rechecked just before (exact topic task, active, local,
        in the guest's subtree).
        A locked ledger (STATE/amh-guest-replace.json)
        drops replayed post IDs and allows 1 per topic per 30 min and
        3 per guest per day.
        The guest agent and guest_admin.md are told; logs carry names and
        reasons only. The post is then delivered to the new agent as usual
- thread list for the voice apps (`zulip::publish_state`):
    the newest message in topic `amh-state` of `zulip.state_stream`,
    `{"priorities", "closed"}`
    - `closed`: archived tasks, guests' tasks, and tasks that moved here from
        another machine
        - moved: taken up here as `ME_NAME` (`alpha_docs` on `alpha-amh`), or
            listed in `zulip.moved_threads = "a, b"` when
            the successor has another name
    - the message is kept to 9000 characters (Zulip takes 10,000, and
        the voice relay adds up to 500 of its own);
        the main manager is told at 8000
    - with `zulip.closed_more = "true"`,
        closed names past 7000 characters go into further messages of
        the topic, `{"closed_more": [names]}` (`src/state_pages.rs`);
        the main message lists them as `"more": [message IDs]`
        - turn it on only when the relay and the apps read `more`;
            without it, names that do not fit show as open
        - such a message is never edited, as the apps read each one once:
            when a name in it is open again, it is replaced and,
            once the main message no longer lists it, deleted
        - the main message is the newest with `priorities`: for
            a moment a `closed_more` message can be newer
