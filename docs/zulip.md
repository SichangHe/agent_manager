# Zulip human messages
(authored by agents unless marked 🧑)

- 🧑 "Set it up s.t. we do Zulip instead of emails, and start messaging me with Zulip"
- `human.transport = "zulip"` switches all human updates from SMTP to Zulip
- 🧑 "I want a setup where I only talk to Claude agents and only Claude writes and make top level decisions."
    - `human.writers = "claude"`: `amh tell human` refuses a task on any other tool and tells it to report to its manager; unset allows every tool
    - `human.writer_sessions.SESSION_ID = "TASK_TAG:TOOL:MODEL"` permits one exact task/session/tool/model combination after checking the live session model
      - an API failure, model change, replacement session, or different task does not match
    - `manager.tools` lists normal manager tools (default `claude`) for starts, rotations and replacements
    - `manager.outage_tools = "codex"` also permits Codex managers while a Claude quota snapshot under 30 minutes old says exhausted
        - once fresh quota says available, the watcher returns idle temporary Codex managers to Claude, including earlier explicit replacements
        - explicitly selected Codex workers keep their tool
  - `zulip.human_id` identifies the human by numeric Zulip user ID
  - `zulip.env_file` points to a private credential file
    - `ZULIP_SITE`, `ZULIP_BOT_EMAIL`, `ZULIP_BOT_API_KEY`
    - keep credentials outside the repository with permission `0600`
- 🧑 "Implement threading"
  - `zulip.stream_id` selects a private channel shared only with the bot and human
  - one topic per task tag preserves independent task threads
  - replies route by topic without requiring a task header
  - omitting the channel selects direct messages
- each update starts with `[task_tag]`
  - reply with that header or quote the message to address its task
  - untagged replies go to the main manager
  - incoming messages use the existing persisted task delivery queue
  - SQLite record `amh-zulip-cursor.txt` remembers the last captured message across restarts
  - SQLite record `amh-zulip-read.txt` remembers messages already read; legacy files import on first use
- `amh tell human --replaces zulip:ID` deletes the indicated bot message after the replacement is sent
  - a later human reply in the same topic prevents replacement deletion, including queued retries
  - a failed reply check preserves the message for a later retry
  - age-based cleanup remains separate
  - failed deletion remains queued for the watcher to retry
  - a deletion failure does not hide the replacement's sent Message-ID
- after sending, the caller receives a consolidation reminder for earlier retained bot updates in the same task
  - enabled by default; `zulip.consolidation_reminder = false` disables this check
  - checks up to 100 recent messages; direct messages additionally require the exact task header
  - shows their IDs; agents read their contents in the task topic before replacing them
  - retained messages do not establish whether the human read them
  - consolidate still-pending details and all open requests in the next useful update, then explicitly replace superseded IDs
  - never automatically summarizes or deletes messages; human messages are excluded
- agents on several machines: `src/remote.rs`
  - 🧑 "let them talk to each other using AMH. And tulip. We should have dedicated channels for them." 🧑 "I don't want it to go though SSH, but use Zulip"
  - 🧑 "the agents would send messages just like they are on a same machine. But, AMH would figure out whether they go through Zulip or not."
  - a machine is known by its bot: its own login file (`zulip.env_file` in its `env.toml`); the shared `config.toml` sets `zulip.agent_stream` (the channel, live `amh-agents`) and `zulip.main_bot` (the main machine's bot email)
  - sending: same commands everywhere
    - `amh tell agent NAME.md` for a task this machine lacks posts to topic `NAME` (`remote::topic_for`)
    - any send to an address this machine's Omnigent answers 404 for (or, off the main machine, with no Omnigent) posts to topic = the address (`remote::elsewhere`, in `omnigent::send_checked`); so `amh tell manager` reaches a manager on another machine
    - the post is the usual `<agent_message from=...>` envelope, so the receiver can answer with `amh tell agent ADDRESS`
  - receiving: each watcher reads the channel (`take_in_agent_posts`), skips its own bot's posts, and sends a post to the open task of that tag or the agent of that address here; else the main machine's main manager; other machines leave it
    - cursor `amh-zulip-agents-cursor.txt` advances only after the send: at least once; a first run starts after the newest post
    - a post not from amh (no envelope) is wrapped as from `SENDER in Zulip #CHANNEL > TOPIC`
  - only the main machine takes in the human's Zulip messages and email; its manager passes on what belongs to another machine's task
  - a task started on a machine records `machine: NAME` (bot email without `-bot@SITE`) when the channel is on
  - setting up another machine: `docs/machine-setup.md`
- external Gmail intake continues
  - SMTP outbox flushing pauses while Zulip is selected
  - existing queued email remains available for deliberate migration
- attachments upload to Zulip and appear as links in the private message
  - retain the existing combined size limit of 20 MB
- `amh-zulip-aliases.json` maps migrated email Message-IDs to `zulip:ID` for subsequent replacement
- 🧑 "fix the. Queuing, the queuing doesn't work. That's a spec." (Nov 29: a rate-limited `tell human` was queued and arrived 5.5 min late, after newer messages, while the human asked twice where it was)
  - a send first sends any queued payloads (`drain_pending`), so it never overtakes them
  - a rate limit is waited out in the send: retries after 5, 20 and 40 s
  - still failing: the payload stays in `amh-zulip-pending`; the watcher retries it every pass (~5 s), oldest first, stopping at a rate limit
  - verify delivery before retrying because a lost network response may conceal a successful send
  - a late delivery is told to the sending agent (`zulip:ID`, "do not resend"); payloads older than 24 h move to `stale/`

manager reports
- `report_sink.TAG = "FILE"`: `amh tell manager` from a worker of the task with tag TAG, and that worker's closing notice, are appended to FILE and do not wake the manager; for workers started by a script
    - the watcher's failure reports still wake the manager
    - so do `amh tell manager --blocked` and `--done`, and a worker's own close

## Guarantee: a question to the human is never lost

- `amh tell human` never refuses a message that asks something (`?`/`？` outside quotes); the unread-merge gate applies only to plain updates
- when it does refuse a plain update, the error repeats the refused text, so it cannot vanish
- `--replaces` keeps any earlier message that asks something, and the merge reminder never lists one (`zulip::protected`, `zulip::mergeable`)
- origin: human_mgr.md, 2026-12-10 16:27 PST: a question was refused by the gate ("nothing sent") and never re-sent
