# Code map
(authored by agents)

code (before you change it: [past problems](../past-problems/changing-amh.md))
- `src/cli.rs`: the command tree with every help text (clap)
- `src/main.rs`: parses the command line into one JSON object (`group`,
    `action`, the values), logs it, runs it, exits with its status
- `base/`: a crate of its own for the modules that need no other part of amh,
    so that an edit in `src/` does not compile them again;
    a module moves there once it uses nothing from `src/`
- write `.gather()`, `.add_all(…)`, `.shared_sort…(…)` where
    Rust has `collect`, `extend`, `sort…` (`base/src/shared.rs`):
    the same results, but the heavy code is compiled once per item type, which
    makes builds after an edit about 5% faster; running speed is the same
- `src/actions.rs`: runs the action; a refusal is one line `amh: ...` on
    standard error and exit status 1
- rule for every part: pure functions over plain data in one module,
    input/output in a thin caller (`base/src/taskfile.rs` is the pattern)
    - pure: `taskfile` (but its atomic `write`), `tasks`, `work`, `decide`,
        `guest`, and the text functions of `mail` and `omnigent`
    - input/output: `actions`, `agents`, `store`, `settings`, `omnigent`,
        `mail`, `watch`, `view`, `log`

modules
- agents on several machines through the agents'
    Zulip channel (`src/remote.rs`): `docs/internals/several-machines.md`;
    another machine's setup: `docs/using/machine-setup.md`
- Zulip (`src/zulip.rs`): human updates, uploads, task-topic replies,
    replacement deletion, and retained email migration aliases
    - transport settings and flow: `docs/internals/zulip.md`
- turn replies (`src/replies.rs`): end-of-turn text goes to
    whoever started the turn: `docs/internals/turn-replies.md`
- task files and task list (`base/src/taskfile.rs`): parse and
    render task files without a YAML library, find `(pending)` blocks,
    mark items, place a task's row in `TODO.md`,
    atomic file replace keeping permissions
- actions (`src/actions.rs`): `run` does every action's input and output:
    settings, the lock, loading and saving, the caller's own task, files and
    standard input, the agents, the mail, what is printed
    - output goes out as it is made (`tell human`
        prints the sent Message-ID before it checks for unread mail);
        a reader that went away (`amh agent list | head`) is not an error
    - a text file (`--file`, `--prompt`) and standard input are read with
        `\r\n` and `\r` as `\n`
    - `manager watchers` restarts the unit and shows its status;
        `manager worktree` prints `git status --porcelain` of `~/.config` and
        of the work-log root
    - `tell guest` runs here too
- todo and task records
    - request stages, ownership, dependencies and events:
        `docs/internals/request-lifecycle.md`
    - entries without task files: `docs/internals/task-list-entries.md`
    - scheduled commands and standing agents: `docs/using/scheduled-jobs.md`
    - `src/meant.rs`: which agent a close, replacement, rotation or
        move means
    - `src/tasks.rs`: the `Task` record and every change to it as
        pure functions: add, remove, reword, move an item; note; status;
        `show`; `check` of task files against the task list;
        the notice text for the human
    - `src/store.rs`: the work-log root on disk: the lock, loading and
        saving task files, the task list row, the caller's own task; shared by
        the actions, the watcher, and starting agents
- `amh agent view WHO` (`src/view.rs`): the human's command-line view;
    attaches the caller's terminal to the agent's own tmux terminal that
    Omnigent runs (`--read-only` to only watch);
    a parked agent has none until a message wakes it; agents of
    Meta Harness have none either (`docs/internals/meta-harness.md`)
- agents (`src/omnigent.rs`): every agent is an Omnigent session, reached as
    JSON over HTTP on the local server
    - only Omnigent, not tmux: no tmux launch, paste, or status;
        an address that is not `omnigent://ID` is reported as not reachable
    - `send`: one message event; a multi-line message is followed by
        one typed line, because Claude Code treats multi-line input as
        pasted text and does not act on it alone
    - `classify`: pure; `running`, `ready` (idle, also when
        Omnigent has parked the runner), `stuck` (the tool waits on
        an unanswered prompt, so the session reads no messages), `error`
        (failed, with the harness error), `missing`
    - `launch`: needs exactly one `TOOL-native-ui` agent and one online host;
        every tool runs with no sandbox and no permission prompts; waits up to
        90 s for the runner
    - `approve_prompts`: answers yes to
        permission prompts a session waits on;
        the watcher calls it once a minute for `stuck` agents and
        tells the manager of
        deletions (`docs/internals/permission-prompts.md`); other kinds of
        prompt stay `stuck` and are reported
    - `stop`: when Omnigent refuses because
        the session's terminal has already vanished (no running terminal in
        its resources), that counts as stopped
    - `stop`, `saw_message` (did the session's history take the message),
        `own_address` (the caller's session variable), `launch_default`
        (model and effort per tool, `[launch.TOOL]` in `config.toml`)
- `src/resources.rs`: the list and the queue of `amh resources`
    (`docs/using/resources.md`); runs in the caller, never in amhd
- action log (`src/log.rs`): every `amh` run appends one line to
    `amh-actions.log` in the state folder: time, caller (Omnigent session, else
    tmux pane, else user), exit status, and the parsed command line;
    `agent view`, `manager watch` and `resources run` also get a line when
    they start; of the command given to `resources`, only the first word
- the agents of tasks
    - `src/work.rs`, pure: `envelope`; `problem_of` (an agent that
        is `missing`, `error`, `stuck`, or idle with open items; a blocked or
        retired task has none; a `long_running` task with `blocked_on`
        is not idle); the request, the first prompt, and the task record of
        a started agent; `manager_message` (`tell manager`:
        at most 600 characters, labelled with the task and `blocked`/`done`);
        `close`; `tree`; `handover`, `relaunch`, `repointed`
        (replacing a manager); the rows of `agent list`, `agent problems`,
        `manager worktree`
    - the human's items (`human.md`), kept current:
        `docs/internals/human-items.md`
    - `src/revive.rs`: resume, then replace, agents that failed or
        went missing, also after outages and
        reboots (`docs/internals/revive.md`)
    - `src/busy.rs`: log agents that work for hours without progress;
        a trial (`docs/internals/busy-agents.md`)
    - `src/agents.rs`, input and output: `problems`; `start_task` and
        `start_agent` (run the `[instructions]` command of its kind with
        a 30 s limit, launch, record under the lock, send the first prompt,
        wait up to 90 s for it to show in the history); `close_task`; `rotate`
    - `close_task`, in this order: under the lock mark the task done and
        move its row to `previous`; email the human `Closed ADDRESS` on
        the task's thread, only when
        the human gave the task a request themselves (`requests::from_human`;
        the same rule decides whether a failed or stuck agent is reported to
        the human besides its manager); for an agent closing itself, print that
        its session stops and tell its manager; stop the agent
        - a failed email ends the action with the task done and
            the agent still running;
            a failed stop fails the action unless `--agent-gone`
    - `rotate`, in this order: read the old Omnigent session;
        start a fresh agent on the same task file with the same tool, model,
        effort, and folder unless options say otherwise;
        under the lock point the active tasks that reported to
        the old address at the new one, and for
        the main manager rewrite its address in `env.toml`;
        stop the old session; print the new address
        - a session field that is missing and not given as
            an option is refused before anything starts
    - a stopped session reads `ready` with `runner_online=False`, as
        a parked one does
- short commands for the human, top level (`src/cli.rs`, `short` in
    `src/actions.rs`)
    - for common tasks such as starting agents, without many flags
    - `new NAME [GOAL] [-m] [-t TOOL]` (current directory, Claude, reports to
        the main manager; editor when GOAL is missing), `ls` (= `agent tree`),
        `view NAME [-r]`, `say NAME [TEXT]` (queued like an email from
        the human; editor when TEXT is missing), `edit NAME`, `stop NAME`
        (asks once when open items or undelivered messages remain, then
        clears them and closes), `log NAME [-n N]` (the task's lines from
        both logs and its events, merged by time)
    - a task may be named with or without `.md`, or by a full path:
        every value that names a task (`task`, `who`, `source`, `to`,
        `task_file`) goes through `work::task_name`: `NAME`, `NAME.md`, or
        a path; an `omnigent://` address stays
- blocked tasks: agents learn to use `--on` from
    the help pages they would read anyway
    - the rule (WHAT is the thing waited for, never just who) and
        examples are in the help of the `task` group, of `task status`, and of
        `--on`; no instruction file says it
- `amh task edit TASK.md` (the human): opens `$VISUAL`/`$EDITOR`/`vi` on
    a copy of the task file, like `crontab -e`
    - append-only: if the edit changed other things, it offers to
        reopen the file for a fix
