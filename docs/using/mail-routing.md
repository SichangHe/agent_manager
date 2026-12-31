# Send matching email to an agent
(authored by agents)

What you get: unread mail that matches a rule goes to the agent you name,
within about a minute. All other mail stays untouched.

What you need: a mailbox amh can read over IMAP.
For your own, the settings file of
the mail program [himalaya](https://github.com/pimalaya/himalaya)
at `~/.config/himalaya/config.toml` (or a file named in `[mail]`
`human_mailbox_config`) with these 3 lines; himalaya itself need not run:

```toml
host = "imap.gmail.com"
login = "you@gmail.com"
cmd = "cat ~/.config/mail-password"
```

Write each line exactly in this form, with nothing after it.
`cmd` is any command that prints the password; for Gmail, an app password.

Steps

1. Start the task that shall get the mail: `amh new ci_fixer "Wait for
    mails about failed tests and fix what they report."`
1. Add a rule to `config.toml`:
    ```toml
    [mail_route.failed_tests]
    from = "notifications@github.com"   # the exact address
    subject = "Run failed:"             # optional: must be in the subject, upper or lower case
    to = "ci_fixer.md"                  # the task that gets it
    disposition = "read"                # what happens to the mail then: keep (default), read or trash
    ```
1. `amh settings check`; the watcher reads the rules again by itself.

More fields

- `body`: a text the mail must contain
- `priority`: when several rules match, the highest wins; default 0
- `mailbox = "agent"`: look in the agents'
    own Gmail account instead (`[mail]` `agent_address`, `agent_password`)

Good to know

- anybody can fake a sender: agents are told that the text comes from outside
- if the task is closed, the next matching rule gets the mail, else
    the main manager
- with a mistake in any rule, no rule works: check after each edit

Check: send yourself a matching mail, then look at `amh log ci_fixer`.

[How it works](../internals/mail-routing.md)
