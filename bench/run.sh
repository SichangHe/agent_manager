#!/usr/bin/env bash
# Run the load workload (bench/load.py) against amh BINARY in an isolated state dir and the Omnigent stub; print a JSON summary.
# Two fresh runs: one for latencies, one under strace for lock waits (strace slows each command).
# Usage: bench/run.sh BINARY
# Env: AMH_BENCH_ENV (env.toml to copy; default the machine's), BENCH_STUB_LATENCY_MS (default 5),
#      BENCH_STARTS_PER_MIN (launch.starts_per_minute; default 1000), BENCH_KEEP=1 keeps the temp dir.
set -euo pipefail
amh=$(realpath "$1")
here=$(dirname "$(realpath "$0")")
stub_pid=
cleanup() {
    [ -n "$stub_pid" ] && kill "$stub_pid" 2>/dev/null || true
    # Detached starts (setsid) outlive load.py; kill every process whose environment names this state dir.
    for pid in $(pgrep -f "$amh" || true); do
        grep -qzx "AMH_STATE_DIR=$tmp/state" "/proc/$pid/environ" 2>/dev/null && kill "$pid" 2>/dev/null || true
    done
    [ "${BENCH_KEEP:-}" = 1 ] && echo "kept $tmp" >&2 || rm -rf "$tmp"
}
one_run() {
    tmp=$(mktemp -d /tmp/amh-bench.XXXXXX)
    trap cleanup EXIT
    mkdir -p "$tmp"/{root,state,cfg,tmp,home,work}
    printf 'current:\n\nprevious:\n' >"$tmp/root/TODO.md"
    python3 "$here/omnigent_stub.py" "$tmp/port" --latency-ms "${BENCH_STUB_LATENCY_MS:-5}" &
    stub_pid=$!
    for _ in $(seq 100); do [ -s "$tmp/port" ] && break; sleep 0.05; done
    url="http://127.0.0.1:$(cat "$tmp/port")"
    python3 "$here/isolate_env.py" "${AMH_BENCH_ENV:-$HOME/.local/state/amh/env.toml}" "$tmp/root" "$url" >"$tmp/state/env.toml"
    printf '[launch]\nstarts_per_minute = %s\n' "${BENCH_STARTS_PER_MIN:-1000}" >"$tmp/cfg/config.toml"
    env -i HOME="$tmp/home" PATH="$here/bin:/usr/bin:/bin" TMPDIR="$tmp/tmp" \
        AMH_STATE_DIR="$tmp/state" AMH_CFG_DIR="$tmp/cfg" \
        python3 "$here/load.py" "$amh" "$url" "$tmp/work" "$@"
    cleanup
    stub_pid=
    trap - EXIT
}
clean=$(one_run)
traced=$(one_run --strace)
python3 -c 'import json,sys; a,b=(json.loads(x) for x in sys.argv[1:]); a["lock_wait_ms"],a["flock_calls_by_kind"]=b["lock_wait_ms"],b["flock_calls_by_kind"]; print(json.dumps(a,indent=1))' "$clean" "$traced"
