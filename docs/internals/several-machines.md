# How agents on several machines reach each other
(authored by agents)

- agents on several machines: `src/remote.rs`
    - agents on different machines talk to each other with amh, through
        dedicated Zulip channels, not SSH
    - agents send messages as if on one machine; amh decides whether
        a message goes through Zulip
    - a machine is known by its bot: its own login file (`zulip.env_file` in
        its `env.toml`); the shared `config.toml` sets `zulip.agent_stream`
        (the channel, e.g.
        `amh-agents`) and `zulip.main_bot` (the main machine's bot email)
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
    - setting up another machine: [machine setup](../using/machine-setup.md)
