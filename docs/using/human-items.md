# Your items: what agents need from you
(authored by agents)

When an agent needs a decision or something only you can do,
it files an item for you and goes on with other work, or waits.

- see them: `amh human`
- answer: write in the agent's Zulip topic, or tell it: `amh say TASK "Yes,
    delete them."`; the agent then closes its item
- close one yourself, with the ID the list shows:
    `amh human --done 'human.md#12'`
- note something for yourself: `amh human 'Review the draft'`

With [Zulip](zulip.md), each new item is also posted in the agent's topic.

What to expect

- a task cannot be closed while an item of it waits for you
- an agent may have at most 2 open questions, except urgent ones
- after a day, amh asks the agent once a day whether its item is still needed

[How it works](../internals/human-items.md)
