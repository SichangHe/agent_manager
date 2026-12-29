#!/usr/bin/env bash
# Runs the CURRENT scenarios against the app as of git ref $1 (e.g. `<fix commit>^`): proves a scenario fails before its fix.
# Usage: test/scenarios-at.sh REF [scenario...]   (exit 1 when any scenario fails, which is what you want for the old code)
set -euo pipefail
here=$(cd "$(dirname "$0")/.." && pwd); R=$(git -C "$here" rev-parse --show-toplevel)/zulip-voice
ref=$1; shift
W=$(mktemp -d /tmp/zv-at.XXXX); trap 'git -C "$R" worktree remove --force "$W/wt" 2>/dev/null; rm -rf "$W"' EXIT
git -C "$R" worktree add -q "$W/wt" "$ref"
ln -s "$here/node_modules" "$W/wt/zulip-voice/v2/node_modules"
mkdir -p "$W/wt/zulip-voice/research-kws"
for m in "$R"/research-kws/sherpa-onnx-kws-*; do ln -sf "$m" "$W/wt/zulip-voice/research-kws/"; done
(cd "$W/wt/zulip-voice/v2" && node build.mjs "$W/dist" >/dev/null)
DIST="$W/dist" node "$here/test/scenarios.mjs" "$@"
