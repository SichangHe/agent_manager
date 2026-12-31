# Starting agents and chats from Zulip
(authored by agents)

- a message can start an agent or a chatbot chat
    - start a message in the main AMH channel with `New chat.
        Why does TCP back off?` or `New agent. Check disk space on my server.`
        - choose the chatbot, model and thinking effort right after
            `new chat`, ended by a colon, comma or full stop: `New chat, pro:
            why ...`, `New chat with Sol, extra high: ...`, `New chat,
            Gemini.`; in the open chat, `use pro` (alone, or `use pro:
            question`) changes it
            - names of models and efforts: what the chat program's `models`
                lists (its last list, when it fails); the first message of
                a new chat shows them, its own chatbot's first
                - each chatbot is listed with its own models
            - a model or effort alone stays with the chat's chatbot
                (a new chat: the default one) when that offers it, else
                it means one that does; ChatGPT is at Instant unless named
            - default: the chat program's own (its `default-tool`), read when
                a chat opens; open chats keep theirs
    - voice and typed messages use the same commands, ignoring case
    - only the configured human can open a session
    - the main watcher creates a topic from the command and
        Zulip message ID and sends a switch directive in the original topic
    - chat replies use the chat program's `ask` with the chosen chatbot; when
        Gemini is paused (exit 5: Google blocks it or
        its queue is over 15 min), ChatGPT Instant answers and
        the reply says so
        - each question asks for plain sentences that can be listened to:
            the chat program's own instructions may ask for notes in
            the form that agents read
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
