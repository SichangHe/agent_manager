# Playtest harness

A text-level driver around the voice core (`voice::Core::step`, the same API the FFI and `tests/voice_sim.rs` use) plus a prompt that lets a small model play the human.

## Run one script

    cargo run --release --example playtest -- playtest/scripts/switch_while_reading.pt

A script is header lines (`topics a|b|c`, `unread a=2 b=0`, `current a`, `cold b` for a thread not loaded yet, `cfg autoplay=0 switch_confirm=1 shell_autoplay=0 redirect=1 voice=0`; write `urgent~·~x` for the name `urgent · x`) and timed events `<ms> <event>`:
`kw ATTENTION|POTATO|TOMATO|TORNADO`, `say <ms> <text>`, `onset`, `partial`, `final`, `silence <ms>`, `message [thread]`, `urgent <thread>`, `tap pause|send`, `click <thread>`, `voice 0|1`, `typing 0|1`. See `syntax.txt`.

The output is a timeline in seconds: HUMAN, SOUND (earcons, spoken prompts), READ (start, pause, resume, finish), SWITCH and SHOW (thread changes), DRAFT, SEND, AGENT, and `!!` lines the driver raises itself (a sound over reading, two sounds at once, reading inside a session or over the human's speech, 6 s of silence with unread messages, nothing held and the core idle).

The fake shell is deliberately simple: chunks take 4 s, earcons 0.3 s, prompts 1.5 s, a switch shows the thread 50 ms later, a cold thread loads 0.9 s later, the shell starts reading by itself on a thread with unread messages like the web `maybeAutoplay`. A timeline shows what the core decides; it does not prove what a shell does.

## Small model as the human

    playtest/run.sh                      # all goals in playtest/goals/ (2 calls each, 5 in parallel)
    playtest/run.sh playtest/goals/03_next_three.goal
    OUT=/tmp/pt MODEL=claude-haiku-5-5 playtest/run.sh

For each goal the model writes a script (call 1), the driver renders the timeline, and the model reports what would feel wrong (call 2). Results land in `$OUT/NN.pt`, `.timeline`, `.report`. Goal files hold `persona:`, `goal:` and a `header:` block. The model runs with an empty `CLAUDE_CONFIG_DIR` so no local instructions leak into it.

Reading the reports: the model often flags driver artifacts (a keyword hit 300 ms before the words, the 50 ms Tick then Command click after a switch, which is by design). Verify every finding against `src/voice.rs` before acting; the ones that held up became traces in `tests/traces/`.
