# Message input
(authored by agents)

message input
- `amh tell manager`, `human`, and `agent` accept `TEXT`, `--file FILE`, or
    standard input
    - an empty message is refused, unless the call carries files or
        item changes
    - what only the calling process can read (`/dev/stdin`, `/dev/fd/N` as
        from `<(...)`, a named pipe) is copied by
        the client before it hands the command to `amhd`; so are `--attach`,
        `--prompt`, and `--image`
- human messages need no subject: the thread is the task tag; `--subject`
    is otherwise accepted and ignored
    - except a report: a message whose `--subject` is a name in
        `[zulip.report_streams]` goes to that report channel, and
        replies there go to the task that `[zulip.report_owners]` names
- `--task-file TASK` works before or after subcommands
- manager messages retain the 600 character limit

email
- `--email` sends that one message by email under `human.transport=zulip`
    - body with Markdown links `[label](url)`
        gets an HTML part showing only labels

agent sender
- native Omnigent session identity wins
- without it, `--from NAME` identifies a script; otherwise `Store::own`
    resolves `--task-file TASK` or `OMO_AGENT_TASK_FILE` through
    the task database
    - the task's `runat` address labels the message
    - a missing task or empty address fails before sending

task launch parent
- `task start` uses explicit `--manager` first, then native caller, then
    the address of `--task-file` or `OMO_AGENT_TASK_FILE`
    - unresolved caller fails before launch;
        an empty caller address requires explicit `--manager`
