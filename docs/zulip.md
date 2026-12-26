# Zulip human messages
(authored by agents unless marked 🧑)

- 🧑 “Maybe we should be able.
    To both spawn both agent and chat section sessions through messaging.”
    - start a message in the main AMH channel with `New chat.
        Why does TCP back off?` or `New agent. Check disk space on Oak.`
        - choose the chatbot, model and thinking effort right after
            `new chat`, ended by a colon, comma or full stop: `New chat, pro:
            why ...`, `New chat with Sol, extra high: ...`, `New chat,
            Gemini.`; in the open chat, `use pro` (alone, or `use pro:
            question`) changes it
            - chatbots: gemini, chatgpt (at Instant unless named),
                perplexity; efforts: instant, medium, high, extra high, pro;
                models: astra, sol, terra, luna; a model or
                effort without a chatbot means ChatGPT
            - default: the setting `PB_AI_DEFAULT_TOOL` of `pb-ai-search`
                (`pb-ai-search default-tool`), read when a chat opens;
                open chats keep theirs
    - voice and typed messages use the same commands, ignoring case
    - only the configured human can open a session
    - the main watcher creates a topic from the command and
        Zulip message ID and sends a switch directive in the original topic
    - chat replies use `pb-ai-search ask` with the chosen chatbot; when
        Gemini is paused (exit 5: Google blocks it or
        its queue is over 15 min), ChatGPT Instant answers and
        the reply says so
        - AMH saves turns in local SQLite and includes that
            topic’s history with each follow-up
        - exit 75 (ChatGPT) or 4 (Gemini, Perplexity)
            resumes the pending answer
    - agents start in the main machine’s home directory with
        the normal launch limits and receive follow-ups through task routing
    - the watcher queues commands before moving the cursor and
        runs at most one turn per topic at once
        - after a restart it reports interrupted turns without submitting
            them again

- 🧑 "Set it up s.t.
    we do Zulip instead of emails, and start messaging me with Zulip"
- `human.transport = "zulip"` switches all human updates from SMTP to Zulip
- 🧑 "I want a setup where I only talk to Claude agents and
    only Claude writes and make top level decisions."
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
    - `[guest.KEY]` sections (`name`, `address`, `zulip_streams`, `workdir`,
        ...) give each guest their own agent `guest_NAME.md`, mail folder,
        topic agents and work directory, overriding `[guest]`; only that
        guest's agents answer that guest.
        Without them, `[guest]` is the one guest profile
    - `amh tell guest --mail STORED --file ANSWER --attach FILE.docx`:
        uploads each .docx and posts its link under the answer in
        the guest's Zulip topic.
        Checked before any upload: Zulip origin (not email), guest not paused,
        caller is the guest agent or that topic's own agent with a live agent,
        and each file is a regular .docx (no symlink) inside that
        guest's workdir, 20 MB in all
    - `amh mail guest-files --mail STORED --dir DIR [--from N] [--count N]
        [--verify]`: fails closed unless the post's sender is in
        `guest.KEY.zulip_senders` and every link is listed by
        `GET /attachments` of
        the guest's own account (`guest.KEY.fetch_env_file`, which
        also does the download); `--verify` counts saved files that pass,
        opening nothing.
        the guest agent or that
        topic's own agent downloads the /user_uploads files a guest linked in
        a stored Zulip post, in post order, up to 100 per run (default 50),
        50 MB per file, 500 MB per run, into DIR inside the guest workdir
        (no `..`, no symlinks).
        The post is re-read from Zulip and must still be in
        the guest's channel and topic.
        Same names get ` (2)`, ` (3)`; nothing is overwritten;
        a manifest makes reruns skip done links.
        Credentials go only to this site's /user_uploads with redirects off;
        a redirect is followed without credentials (https only)
    - Ownership without the guest's key here: set `guest.KEY.attest_bots`
        (Zulip user IDs of machine bots).
        On the machine holding the guest account's key,
        `amh mail guest-attest --guest KEY --message ID --account-env FILE
        [--dry-run]` posts, as that machine's bot in the agents' channel
        (topic `guest-attest`, not delivered to agents), the guest key,
        account, post ID, sender, channel, topic and each exact upload path in
        order with owned yes/no,
        split into parts under Zulip's 10000-character limit; no key,
        content or other upload leaves that machine.
        guest-files then uses the newest attestation for that post, only from
        a configured bot, only if its account is in `zulip_senders` and
        its sender, channel, topic and
        exact ordered links match the post now (an edit or
        reorder needs a new attestation); Oak's bot downloads.
        Saved manifest entries must reconcile with the post:
        new entries record their exact path;
        an old bare-name entry passes only if exactly that
        link could make its name.
        A resumed run stops on any entry that does not reconcile, and
        `--verify` counts verified, unverifiable and not-reconciled entries.
    - `amh mail guest-history --topics T1,T2 --from TIME --until TIME --out
        PATH [--tz ZONE] [--stream CHANNEL]`: a read-only record (time, topic,
        speaker, text) of the guest's exact topics in [from, until), read with
        this machine's bot page by page, posts by
        the guest (`guest.KEY.zulip_senders`) and the guest agent only,
        deduplicated by ID, oldest first; each local day marked complete or
        INCOMPLETE.
        Only the guest agent may name several topics;
        a topic agent only its own.
        Written as a new mode-600 file inside the guest workdir; output and
        logs carry counts only.
    - `manager.outage_tools = "codex"` also permits Codex managers while
        a Claude quota snapshot under 30 minutes old says exhausted
        - 🧑 "amh should switch main managers automatically when out of quota"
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
- 🧑 "Implement threading"
    - `zulip.stream_id` selects a private channel shared only with
        the bot and human
    - one topic per task tag preserves independent task threads
    - 🧑 "AMH should create the Zulip channel, even if.
        The agent is not sending the human any messages":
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
- agents on several machines: `src/remote.rs`
    - 🧑 "let them talk to each other using AMH. And tulip.
        We should have dedicated channels for them." 🧑 "I don't want it to
        go though SSH, but use Zulip"
    - 🧑 "the agents would send messages just like they are on a same machine.
        But, AMH would figure out whether they go through Zulip or not."
    - a machine is known by its bot: its own login file (`zulip.env_file` in
        its `env.toml`); the shared `config.toml` sets `zulip.agent_stream`
        (the channel, live `amh-agents`) and `zulip.main_bot`
        (the main machine's bot email)
    - sending: same commands everywhere
        - `amh forward WHO` hands on the human's last message delivered to
            the caller (`Database::human_mail_to`, from the delivery events),
            word for word; `-n N` the last N; `--fact TEXT` and `--attach PATH`
            add the caller's own, set apart from the human's words.
            Words typed straight into a session are not known to amh
        - `amh tell agent NAME.md` for a task this machine lacks posts to
            topic `NAME` (`remote::topic_for`)
        - any send to an address this machine's Omnigent answers 404 for (or,
            off the main machine, with no Omnigent) posts to
            topic = the address (`remote::elsewhere`, in
            `omnigent::send_checked`); so `amh tell manager`
            reaches a manager on another machine
        - the post is the usual `<agent_message from=...>` envelope, so
            the receiver can answer with `amh tell agent ADDRESS`
        - `--attach PATH` (repeatable; 25 MB each, 100 MB a message;
            regular files only) uploads each file to Zulip and adds a line
            `amh file: [NAME](/user_uploads/...) SIZE bytes`;
            the receiving machine, for posts from a machine bot only,
            saves each upload as
            a new private file `STATE/received/ZULIP_ID/NAME` (folder 700,
            file 600) and the agent sees `amh file: saved at PATH
            (SIZE bytes)`; a failed fetch is named in that line.
            On one machine the file is copied to
            `STATE/received/local-TIME/NAME` the same way.
            Verified live on Oak only (Dec 18); the cross-machine path (e.g.
            Mac to Oak) is covered by offline tests but not yet verified live
    - receiving: each watcher reads the channel (`take_in_agent_posts`),
        skips its own bot's posts, and sends a post to the open task of that
        tag or the agent of that address here; else
        the main machine's main manager; other machines leave it
        - a post to a task that neither this machine nor
            the work logs know (`src/unclaimed.rs`):
            often its task is only about to start
            - every machine remembers it for 24 h, its own posts too, and
                delivers it when that task starts there; the machine that
                has the task reacts with :check:
            - after 15 min without :check:
                the main machine tells the sender (for a sender that
                is no agent: the main manager) that no machine confirmed it,
                and that it may still have arrived
                (an older amh cannot confirm; for a new name that
                cannot be told apart).
                Not when earlier posts of that topic exist and
                none has a :check: (its machine runs an older amh, which
                does not react): only logged
            - topic `main_manager` still goes to
                the main machine's main manager at once
        - cursor `amh-zulip-agents-cursor.txt` advances only after the send:
            at least once; a first run starts after the newest post
        - a post not from amh (no envelope) is wrapped as from `SENDER in
            Zulip #CHANNEL > TOPIC`
    - only the main machine takes in the human's Zulip messages and email;
        its manager passes on what belongs to another machine's task
    - a task started on a machine records `machine: NAME`
        (bot email without `-bot@SITE`) when the channel is on
    - setting up another machine: `docs/machine-setup.md`
- external Gmail intake continues
    - SMTP outbox flushing pauses while Zulip is selected
    - existing queued email remains available for deliberate migration
- attachments upload to Zulip and appear as links in the private message
    - retain the existing combined size limit of 20 MB
- `amh-zulip-aliases.json` maps migrated email Message-IDs to `zulip:ID` for
    subsequent replacement
- 🧑 "fix the. Queuing, the queuing doesn't work.
    That's a spec." (Nov 29: a rate-limited `tell human` was queued and
    arrived 5.5 min late, after newer messages, while
    the human asked twice where it was)
    - a send first sends any queued payloads (`drain_pending`), so
        it never overtakes them
    - a rate limit is waited out in the send: retries after 5, 20 and 40 s
    - still failing: the payload stays in `amh-zulip-pending`;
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
    - 🧑 Dec 25 2026: "agent send me two things.
        I either listen or read the first thing.
        Then I immediately make a response, so agent see my response for
        the first thing, while I handle the second thing and respond [...]
        just like a sliding window."
- when it does refuse a plain update, the error repeats the refused text, so
    it cannot vanish
- `--replaces` keeps any earlier message that asks something, and
    the merge reminder never lists one (`zulip::protected`, `zulip::mergeable`)
- origin: human_mgr.md, 2026-12-10 16:27 PST: a question was refused by
    the gate ("nothing sent") and never re-sent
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
        - moved: taken up here as `ME_NAME` (`oak_tt_steer` on `oak-amh`), or
            listed in `zulip.moved_threads = "a, b"` when
            the successor has another name
    - one message holds 9900 characters; the main manager is told at 8000
    - agreed with voice_shared_core.md for then, not built: the names that
        do not fit go first into further messages of the topic,
        `{"closed_more": [names]}`; the main message, always the newest,
        lists them as `"more": [message IDs]`.
        The relay must read `more` before amh writes it
