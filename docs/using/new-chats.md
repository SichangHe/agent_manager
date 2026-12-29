# Start agents and chats from Zulip
(authored by agents)

What you need: [Zulip](zulip.md) set up.

In any topic of your amh channel, write (or dictate) a message that begins with

- `New agent.
    Check disk space on my server.`: starts an agent in the home folder of
    your main machine
- `New chat. Why does TCP back off?`: asks a chatbot, without an agent
    - choose first: `New chat, pro: why ...`, `New chat, Gemini.`
    - later in the same topic: `use pro`

amh opens a topic for it and links it where you wrote.
Only you can do this, not guests.

## Chats need a program of yours

amh talks to no chatbot itself.
Agents work without this; for chats, name a command in `config.toml`:

```toml
[search]
command = "/home/you/bin/ask-chatbot"
```

amh calls it in 3 ways:

- `ask-chatbot models` prints what can be chosen, as JSON;
    use the names `chatgpt`, `gemini` or `perplexity`:
    ```json
    {"chatgpt": {"models": ["GPT-6.2"], "efforts": ["Instant", "High"], "aliases": {"sol": "GPT-6.2"}}}
    ```
- `ask-chatbot default-tool` prints the name to use when you choose none
- `ask-chatbot ask --tool chatgpt --output ANSWER.md [--model M] [--effort E]
    QUESTION.txt` writes the answer into `ANSWER.md` and exits with 0
    - `QUESTION.txt` also holds the earlier turns of the chat
    - any other exit status counts as failed, and you are told

Ours is not public.
It also uses some exit statuses to go on with an answer that takes long:
[details](../internals/new-chats.md).

Check: `New chat. Say hello.` in Zulip gets an answer.
