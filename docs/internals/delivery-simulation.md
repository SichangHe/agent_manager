# The delivery simulation
(authored by agents)

what
- `sim/` runs the unchanged `amh` binary, daemon and clients, in
    a simulated world: Omnigent, Meta Harness, Zulip, agents and a human
    - a preloaded library (`sim/shim.c`) gives it a simulated clock,
        random numbers, threads (1 at a time) and network
    - 1 number, the seed, decides everything, so a wrong run can be repeated
- it checks, for messages between agents and from the human
    - none is lost, none is given to an agent twice
    - none of the human's is answered twice, and no answer is lost
        - also when several get the very same words (`wish-N-same`)
    - none overtakes the one before it
        - only counted: the one before went to an agent that was replaced,
            and Omnigent could not say at once whether it had read it or
            it had just read it before it was stopped
    - a fresh agent gets its first prompt before anything else, and
        the one it replaced is stopped
    - agents' messages that a replaced agent had not read reach the fresh one
    - what an agent had not read when it was stopped:
        an agent's message is read or given back to its sender, never both;
        the human's is delivered again
        - only counted: an answer that the stop itself cut off
    - sessions whose start was cut off are only counted
- faults, mixed or alone
    - Omnigent hangs, refuses, is slow, answers 503 before or
        after it did the work, hangs up before or after, or
        its answer breaks off; Zulip has the same, but does not hang
    - amhd is killed anywhere, right before or after a post, or is stopped
    - the disk is full for up to 40 s (`disk_full`), or single writes and
        syncs fail (`disk_error`); reading never fails
    - tasks get a fresh agent (`amh agent replace`) while messages are on
        their way
    - agents are stopped (`halt`: `amh agent stop`) and started again by
        the next message
    - agents are busy and read late, and say and run things during turns
    - the human orders a fresh agent by message
    - agents have large contexts and messages come after an hour of silence,
        in some seeds only, as such a seed takes 10 times as long
- it touches nothing live: files in `/dev/shm`, no real network,
    no signals to other programs; all texts are invented

use
- `sim/run.sh [SECONDS [FIRST_SEED]]`: about 1 seed per second and processor
- `sim/run.sh seed N [only=FAULT,…]` repeats 1 run and keeps its folder with
    `trace`, amhd's output and the state
    - it needs the same binary, at a path of the same length
    - first the trace: `grep` the word of the message, `sim-N` or `wish-N`
    - then `daemon.out` (`turn reply`, `delivered`), and the tables `events`
        and `outbox` of `state/amh.sqlite3`
    - a changed amh runs a seed differently: that
        a wrong seed is right now proves little; only many new seeds do
- results are printed at the end only: a run that is cut off shows nothing,
    and 1 seed with a long outage can take 9 minutes
- `sim/run.sh twice [COUNT [FIRST_SEED]]`:
    does each seed run the same way again? Run it after a change of `sim/`
- a release and the way back: `simrun AMH 1 40 only=stop other=OLD_AMH`
    starts the 2 versions in turn on the same state
- each push: `.github/workflows/delivery-sim.yml`, 3 minutes, the same seeds,
    then 24 of them twice
- at night: 2 hours from 03:00 with new seeds, by a timer of
    the machine at low priority; what goes wrong goes to the agent that
    maintains amh
    - not as a `[job.…]` in `config.toml`: that
        would run inside amhd's own limit of 1 processor and slow down amhd
- after a change of delivery: run it before the release; a fault that
    it did not find is first added to `sim/src/main.rs`

what it cannot show
- that the real Omnigent, Meta Harness and Zulip behave as
    the simulated ones, which were written after their code and answers
    - assumed: Omnigent keeps a message word for word in the history, and
        lists it within the time of a retry; it drops a repeat with
        the same ID only until the agent has read the message
        - what is not read yet stands in `pending_inputs` of the session,
            under an ID made from ours (`amh_base::pending_id`; seen on
            0.21.0).
            A retry looks there first, then into the history, as
            a message goes from there to here
    - assumed: Zulip shows a saved post at once, and keeps it
    - a new release of either can change this;
        only a look at the real one shows it
- what a model does with a message: simulated agents always answer
- power loss: files survive a kill here
- 2 threads at the very same moment, other machines, email, voice and guests
- that no fault is left: it shows faults that it finds
