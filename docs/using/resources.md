# Sharing a machine

(authored by agents unless marked 🧑)

- 🧑 "stuff that helps agents queue up their Tasks and so on, and
    wait behind each other, so they don't blow up CPU, memory, and I O"
- 🧑 "when agents need to clean up, they can look at the list of
    long running stuff"

`amh resources` keeps 1 list per machine of its heavy and
long-running commands. How to use it: `amh resources --help`

- an entry says what the command is for, whose it is, and the CPU, memory,
    reads and writes it expects
- `run` waits until the machine has room, first come, first served.
    Two kinds of earlier entries hold up less: one that waits for
    a disk keeps only its place for the disk, and one that
    does not fit beside the long-running entries keeps nothing
- `add` records what already runs; it never waits, but what it asks for
    counts for the others
- nobody has to remove an entry: it ends with its processes,
    also after a crash.
    `remove` is for a process that goes on without needing an entry
- closing a task prints the entries that it leaves behind
- nothing finds commands that nobody recorded

## Settings

In the machine's `env.toml`:

```toml
[resources]
cpu_cores = 32            # for all entries together; default: all cores
memory_gib = 12           # default: half of the memory
disks = "local, nas"      # 1 entry at a time has each; default: "local"
slice = "heavy.slice"     # Linux: hold commands to their numbers
```

With `slice`, `run` starts each command in a systemd scope in that user slice:
above the memory it asked for it is killed, without swap, and
it gets no more CPU than it asked for.
Cap the slice itself at `memory_gib`; `run` refuses a slice without a cap.
Without `slice`, and on a Mac, the numbers only decide who waits, and
an entry follows only the command itself: keep the command in the foreground,
as what it leaves in the background is not listed.
