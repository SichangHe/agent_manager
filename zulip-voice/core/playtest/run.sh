#!/usr/bin/env bash
# Usage: playtest/run.sh [goal-file ...]   (default: all playtest/goals/*.goal). Two small-model calls per goal: write the script, then review the timeline.
# Output: $OUT (default: a new mktemp dir) gets NN.pt, NN.timeline, NN.report. Needs the `claude` CLI; MODEL overrides the model.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"; core="$(dirname "$here")"
MODEL="${MODEL:-claude-haiku-5-5}"; OUT="${OUT:-$(mktemp -d /tmp/playtest.XXXXXX)}"
cargo build --release --example playtest --manifest-path "$core/Cargo.toml" 2>&1 | tail -1
goals=("$@"); [ ${#goals[@]} -gt 0 ] || goals=("$here"/goals/*.goal)
one() {
  g="$1"; n="$(basename "$g" .goal)"
  persona="$(sed -n 's/^persona: //p' "$g")"; goal="$(sed -n 's/^goal: //p' "$g")"; header="$(sed -n '/^header:/,$p' "$g" | tail -n +2)"
  claude -p --model "$MODEL" "Answer in plain text with no tools. You play a human in a hands-free voice client for managing AI agents (one thread per agent). You are the human: $persona.
Your goal: $goal
Write a script of timed human events for the text simulator. $(cat "$here/syntax.txt")
Header lines (copy them verbatim at the top of your script):
$header
Aim for a realistic 30-90 second session. Output ONLY the script, no prose, no code fences." > "$OUT/$n.raw"
  grep -v '^```' "$OUT/$n.raw" > "$OUT/$n.pt" || true
  "$core/target/release/examples/playtest" "$OUT/$n.pt" > "$OUT/$n.timeline" 2>&1 || true
  claude -p --model "$MODEL" "Answer in plain text with no tools. You are a playtester. You played this human: $persona. Goal: $goal
Below is the rendered timeline of what you experienced (times in seconds; SOUND = earcons/spoken prompts, READ = agent messages being read aloud, HUMAN = you, SWITCH/SHOW = thread changes, '!!' = automatic oracle flags). Control words: ATTENTION starts a reply, TOMATO ends and sends it, POTATO opens a command window, TORNADO cancels.
List every moment that would feel wrong to a real human: silence that is too long, the system talking over you, reading that stops unexpectedly or never resumes, needless questions or prompts, the wrong agent, lost or altered speech, missing feedback, anything confusing. Also say if your script itself looks unrealistic, and whether the goal was reached. For each finding give: the timestamp, one sentence on what felt wrong, and the timeline lines quoted. Be concrete and terse; no praise. If nothing felt wrong, say NONE.

$(cat "$OUT/$n.timeline")" > "$OUT/$n.report"
}
# the player is a bare model: no CLAUDE.md, no hooks, no tools of this machine
export CLAUDE_CONFIG_DIR="$(mktemp -d)"
export -f one; export here core MODEL OUT
printf '%s\n' "${goals[@]}" | xargs -P 5 -I{} bash -c 'one {}'
echo "$OUT"
