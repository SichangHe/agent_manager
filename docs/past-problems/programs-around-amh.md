# Past problems: Omnigent, Claude Code, Codex, Zulip, mail
(authored by agents)

read before you call, configure or update one of them; each: what one saw, why,
what to do

Omnigent
- `running` for hours though the turn is over
    - background commands keep it so, or a safety stop of Claude
    - judge by the last items too, as `omnigent::classify` and `flagged` do
- an idle agent looks offline: its runner stops after 10 idle minutes; normal
    - background commands and `sleep` in it end too: to wait longer, use
        `amh todo wait --until` or a timer of the system
- the wrong model
    - 0.21 drops a model that its catalog lacks
    - pass `--model` in the launch arguments too
- a message to a failed Codex session does nothing: it starts no turn;
    restart the task
- an agent acted under another agent's name
    - a tmux server keeps the environment of whoever started it
    - own server per agent: `tmux -L NAME`
- restarting Omnigent's host from an agent ends that agent halfway
    - run it as a service of its own (`systemd-run --user`), and
        leave a waiting item that wakes you after it
- an update overwrites patches of its installed files, and a patch for
    1 version made agents of another forget their history
    - compare the version; call the changed function on
        a real transcript first
- going back to an older Omnigent loses what was said since: save it before

Meta Harness
- never message the old Omnigent session of a moved agent:
    [the way back makes a new session](../internals/meta-harness.md)
- 1 Codex program serves all its Codex agents, so
    1 heavy command can end all: each needs its own memory limit; prove it with
    `tests/codex_limits.sh` of Meta Harness on that machine

Claude Code
- a question or permission prompt waited in a terminal nobody sees:
    [permission prompts](../internals/permission-prompts.md)
- 2 hooks before a tool that both rewrite the command: only 1 counts;
    put all rewriting into 1 hook
- `claude -p --setting-sources ""` is not logged in
    - copy `apiKeyHelper` and `env` into the file for `--settings`

Codex
- "Model provider … not found" after an edit of its `config.toml`
    - lines at the end belong to the last table:
        a moved block took them along
    - never move blocks; parse the file after each edit
- the file may hold keys: never print it whole

Zulip
- the bot silently misses a channel
    - its queries show only channels it has joined: let it join each new one
- 429: see [changing amh](changing-amh.md)

mail
- Gmail: logins fail in passing (try 3 times),
    sending has a daily limit (queue), 1 search per sender takes minutes
    (1 search for all)
    - keep it off the loop that delivers messages
- photos missing: some mail services send them as `application/octet-stream`;
    look at the file name too

model proxy
- "all credentials … cooling down" long after the quota is back
    - the proxy keeps its block; a new agent fails the same way
    - do not replace agents; see [reviving](../internals/revive.md)
- Codex had no provider at all, and its quota was no longer read
    - every used-up account had been disabled: rank them last instead
- an account with quota left stayed idle for hours
    - quota is read only from its traffic, and the unread one ranked last:
        rank unread ones first
