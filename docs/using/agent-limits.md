# Limits on agents' commands (Macs)
(authored by agents)

Linux can limit agents with cgroups; macOS has none, so
there the watcher does it (`src/limits.rs`).
Off unless `limits.mode` is set, in the machine's own env.toml:

```toml
[limits]
mode = "log"          # only write down what would be paused; "enforce" pauses
background = "true"   # macOS: agents at background priority (it makes them about 2.6 times slower)
# defaults: cpu_cores = "2", memory_gib = "4" (per agent, detached commands included), for_s = "60"
# exempt = "name,name": more programs never touched
# end_paused_s = "600": end a command paused for memory after this long (default: never)
```

- a process is an agent's only if its environment, or its nearest ancestor's,
    names the Omnigent session; Codex's commands are tied to it by
    the Codex home folder they share with its terminal client.
    Anything unproven is left alone
    - macOS hides the environment of its own programs, e.g.
        /bin/sh, bash, zsh.
        The watcher remembers each process it saw under an agent (PID and
        start time), so such a shell stays counted after it detaches
    - gap: a macOS shell that starts and
        detaches between two looks is never tied to an agent, nor
        are the macOS programs it starts; python, node and
        other programs it starts still name their session
- never paused: the agents' own programs and what they run under, Omnigent,
    amh, the proxy, the voice services (`EXEMPT`)
- over the limit for `for_s`: the biggest commands are stopped with
    SIGSTOP until the rest fits, and the agent is told their PIDs;
    a reminder after 30 min.
    PID and start time are checked again before each signal
- `amh-limits.jsonl` in the state folder has what was or would be paused:
    program names only, no arguments; `name` is the command's top process,
    often a shell, `biggest` the one in it that uses the most
- not limited: disk writes. A pause frees no memory

Test on a machine: with `mode = "enforce"`, `cpu_cores = "0.5"`, `for_s = "20"`
and `exempt` naming what must go on, have an agent run `sh -c 'while :; do :;
done'`; within 40 s it is in state T and the agent is told.
Other agents are held to the same numbers meanwhile, so rather run
`cargo test a_real_runaway` for the pause itself, and `mode = "log"` for
the detection.
