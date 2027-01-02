# AMH delivery timing
(authored by agents)

scope
- the time from sending a message to its arrival is measured and kept low
- watcher deliveries from stored Zulip messages carry a decimal message ID
- routing, holds, quota checks, fallback and retry behavior stay intact

events
- `human mail received`: recorded after durable queueing
- `zulip pickup`: original provider `source_timestamp_s`,
    local `poll_started_at` and `zulip_message_id`
    - recorded only for a newly queued message ID
- `delivery started`: before session checks and message preparation
    - `zulip_message_id`, `to`, `block`
- `dispatch started`: before HTTP send
    - `zulip_message_id`, `path`, `started_at`
    - path identifies the actual session, including a moved or
        fallback session
- `dispatch finished`: after HTTP response body or transport failure
    - same fields plus `elapsed_ms`, `request_id`, `http_status`,
        `transport_ok`
    - transport success does not imply successful queueing
- existing `message delivered`, `message rerouted`, `message failed`
    events finish delivery
    - add `zulip_message_id` and `elapsed_ms`
- `delivery paused`: session checks prevent dispatch
- unreadable stored messages retain their existing diagnostic log
- events use existing SQLite event timestamps;
    elapsed durations use a monotonic clock

correlation
- request header `X-Amh-Zulip-Message-Id`: decimal ID, at most 20 digits
- response header `X-Omnigent-Timing-Id`: stored as `request_id`
- retries share the Zulip ID; each dispatch has its own start time and
    server request ID
- message contents and authorization headers are excluded from
    new dispatch events
- event write failure does not prevent delivery
- watcher diagnostic log reports phases taking at least one second
    - archival, Git, IMAP, Zulip intake, request notifications,
        message delivery, compression, outbox, scheduled jobs and cleanup
    - durations expose serial work that
        delays the next nominal five-second poll
- request-state phases log actual Rust subphase timings when slow or
    every 30 seconds
    - `acquire_ms`: lock-file setup and lock acquisition, including waiting
    - `import_ms`: lock-owner metadata, database setup/migration and
        Markdown edit import
    - `export_ms`: repair/regeneration of task and event Markdown exports
    - `dependencies_ms`: request synchronization and dependency release,
        while retaining the lock
    - failed lock preparation retains existing errors without a timing
        breakdown
- event export uses SQLite JSON rendering instead of
    reconstructing every event as a Rust JSON value
    - retains all rows and ordering, full export comparison/repair, and
        external-edit import under the existing lock
- task export compares each task text with its `export:`
    record inside SQLite (`export_states`)
    - incremental passes load and settle only changed tasks or
        files touched since the last export;
        full passes every 10 min still check all
    - SQLite reads via mmap, which makes a lock's preparation much faster
- IMAP intake owns its connections on one separate thread, and asks for
    the unread mail of all routed senders in one search (`mail::unseen_query`;
    a search per sender takes far longer)
    - intake in series would delay Zulip pickup
    - existing receipt locks, deduplication, retries and
        database wakeups are retained
    - only the main watcher delivers queued messages
- queued messages are delivered after request-state updates and
    before request notifications
    - so a slow notification phase does not delay a pickup
    - notification retries retain the same durable queue and delivery checks

verification
- loopback HTTP test checks request header, response correlation and
    content exclusion
- existing lifecycle tests cover task bookkeeping

a message once
- each message carries an ID made from
    its outbox row (`omnigent::message_event`, `meta_harness::send`)
    - Meta Harness gives its agent a message with a known ID only once
    - Omnigent drops a repeat only until the agent has read the first copy
        (a repeat sent after that is delivered again)
- so before every further try, amh counts in
    the agent's history the messages with
    exactly these words (`outbox::reached`, `omnigent::times_got`), and
    takes off the other messages with these words that it sent there
    - more found than others sent: an earlier try had arrived
    - Omnigent cannot say: the message waits; sending it now may repeat it
    - `item_id` is `sent?` in the outbox row of a try whose answer was lost;
        a try that was refused, e.g. for quota, counts as not sent
    - an agent replaced between 2 tries: the old agent's history is asked,
        except for the human's: the fresh agent gets those in any case
- an agent replaced by hand before it read an agent's message
    - the row gets the fresh agent as `recipient` and is sent anew,
        after its first prompt: at once if it was still queued, else when
        the old agent is stopped and its history lacks it (`pass_on_unread`)
    - amh's own words, such as reminders, do not go on (`renew::heir`)
- an agent stopped, held or retired, or whose task is closed,
    before it read a message: the harness took the message, so
    the outbox says `delivered`, but the harness forgets what waited when
    the agent stops
    - `amh task close` of an agent's own task is refused while
        a message waits that it has not read
    - the rest, such as a message that comes in during the stop:
        `stop_owed::look_back` notes each stop, and
        2 min later `outbox::give_back_unread` compares what was sent with
        the history
        - an agent's message: its sender is told "NOT DELIVERED" with
            the text, or a manager when the sender has no open task
        - the human's: delivered again, for a closed task to its manager; to
            a held agent only after its release, as it would end the hold
        - its first prompt: its manager is told to
            replace the agent (`prompted:ADDRESS` keeps a hash of the prompt)
        - one still waits: looked at again later, for a day
            - Omnigent goes on listing a message that
                a stopped agent never read, for 10 min, so
                the report comes then
            - started again earlier, it puts such a message into the history,
                with an error `..._prompt_not_recorded` beside it: not read
    - not covered: agents that end in other ways, such as a killed harness;
        and what does not go through the outbox
- the human's own messages are sent by the watcher, not from the outbox, but
    keep a row there too (`outbox::human_try`, ID `message:ROW:MAIL:AGENT`)
    - the row is `dead` until the agent has the message, so
        the outbox worker, also of an older amh, leaves it alone
    - every try sends the words of the first, else the count misses them
    - no answer: tried again after 5-60 s;
        only after 2 min is the human told, and the manager gets it instead,
        unless the agent may have it already
    - the reply is owed from when the agent got the message: an answer from
        before that is to another message
- text from standard input is read by the caller and queued like any other,
    so it cannot overtake an earlier message
