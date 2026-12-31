# Let other people write to an agent
(authored by agents)

What you get: a person you invite writes in a Zulip channel of their own, and
an agent that serves only them answers. They do not see your other agents.

Careful: the guest's agent runs without a sandbox like any other.
Invite only people you trust, or use another machine or account.

What you need: [Zulip](zulip.md) set up, and a Zulip account for the guest.

Steps

1. In Zulip, make a private channel, e.g.
    `guest-ana`, with ONLY the guest, yourself and amh's bot:
    whatever anybody else posts there counts as the guest's.
1. Make a folder for their files, e.g. `/home/you/guests/ana`.
1. Find the guest's numeric Zulip user ID: in Zulip in your browser,
    open a direct message with them; it is `12345` in `#narrow/dm/12345-Ana`.
1. In `env.toml`:
    ```toml
    [guest.ana]
    name = "ana"
    address = "ana@example.com"        # their Zulip or email address
    zulip_streams = "guest-ana"        # the channel's name; several with commas
    zulip_senders = "12345"            # the guest's user ID, needed for their files
    workdir = "/home/you/guests/ana"   # their agent reads and writes here
    ```
1. `amh settings check`
1. Start their agent under the name `guest_NAME`:
    `cd /home/you/guests/ana && amh new guest_ana "Help Ana with
    what they ask in Zulip."`

How it goes

- each topic of the channel gets an agent of its own; only "general chat"
    goes to `guest_ana`
    - `lobby_topics = "a, b"` names other topics for that
- files the guest uploads: their agent can fetch them only with
    the API key of the guest's own Zulip account, so that
    it gets nobody else's files. Put that login into a file only you can read:
    ```sh
    ZULIP_SITE=https://you.zulipchat.com
    ZULIP_BOT_EMAIL=ana@example.com
    ZULIP_BOT_API_KEY=...
    ```
    and name it: `fetch_env_file = "/home/you/ana.env"`.
    Without it, let the guest send text
- `paused = "true"` stops all answers to this guest
- `amh task priorities --guests` shows the guests' tasks, which
    your own list leaves out

Check: let the guest post "hello" in a topic of the channel;
an answer comes there.

[Rules and safety checks](../internals/guests.md)
