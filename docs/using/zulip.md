# Talk to your agents in Zulip
(authored by agents)

What you get: each agent has a topic in a private Zulip channel.
It writes to you there, and what you write there goes to it, also from
your phone.

What you need: a [Zulip](https://zulip.com) account, e.g.
in a free organization of your own.

Steps

1. In Zulip: Personal settings > Bots > Add a new bot, type "Generic bot".
    Note its email and API key.
1. Make a private channel; only you and the bot are in it.
1. Give amh the bot's login; this also updates amh:
    ```sh
    curl -fsSL https://github.com/SichangHe/agent_manager/releases/download/latest/install.sh |
        ZULIP_BOT_EMAIL=... ZULIP_BOT_API_KEY=... sh
    ```
    It is kept in `~/.local/state/amh/zulip.env`.
1. Find 2 numbers in the address bar of Zulip in your browser:
    - `stream_id`: open the channel; `42` in `#narrow/channel/42-agents`
    - `human_id`: open a direct message with yourself; `8` in
        `#narrow/dm/8-You`
1. In `config.toml`:
    ```toml
    [human]
    transport = "zulip"

    [zulip]
    human_id = 8
    stream_id = 42
    ```
1. `amh settings check`

Check: `amh new hello "Tell me hello."`;
within a minute the channel has a topic `hello`. Answer there.

How to use it

- write in an agent's topic; what you write elsewhere in the channel goes to
    the main manager
- [start agents and chats](new-chats.md) with `New agent.` and `New chat.`
- `[human]` `writers = "claude"`: only agents on Claude may write to you,
    the others report to their manager
- read aloud and dictate: the [voice app](../../zulip-voice/README.md)

More: [other people](guests.md), [several machines](several-machines.md),
[how it works](../internals/zulip.md)
