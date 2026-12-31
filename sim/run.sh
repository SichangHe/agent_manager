#!/usr/bin/env bash
# sim/run.sh [SECONDS [FIRST_SEED]]: test amh's message delivery in the simulation for SECONDS (default 60), on Linux; exit 1 when a run went wrong.
# sim/run.sh seed N [only=FAULT]: run 1 seed again and keep its folder with the trace.
# sim/run.sh twice [COUNT [FIRST_SEED]]: run these seeds (default 24) 2 times, side by side; exit 1 when a seed did not run the same way again.
# AMH=PATH tests that binary instead of the one built here.
set -euo pipefail
cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-$PWD/target}/release
build=(-p simrun)
[ -n "${AMH:-}" ] || build+=(-p amh)
cargo build --release --locked --quiet "${build[@]}"
amh=$(readlink -f "${AMH:-$target/amh}")
cc -O2 -g -Wall -Wno-maybe-uninitialized -shared -fPIC -o "$target/libsimshim.so.new" sim/shim.c -ldl -lpthread
mv "$target/libsimshim.so.new" "$target/libsimshim.so"
# In memory: a run writes and syncs much.
# Always a name of the same length: the texts and files of a run hold it, and with another length a seed runs differently.
dir=$(mktemp -d /dev/shm/amh-sim.XXXXXX)
if [ "${1:-}" = seed ]; then
    exec timeout 600 "$target/simrun" "$amh" "$2" 1 jobs=1 trace keep "base=$dir" "${@:3}"
fi
if [ "${1:-}" = twice ]; then
    again=$(mktemp -d /dev/shm/amh-sim.XXXXXX)
    trap 'rm -rf "$dir" "$again" "$dir.txt" "$again.txt"' EXIT
    for base in "$dir" "$again"; do
        timeout -k 10 600 nice -n 19 "$target/simrun" "$amh" "${3:-1}" "${2:-24}" keep ${JOBS:+"jobs=$JOBS"} "base=$base" > "$base.txt" &
    done
    wait
    grep -q digest "$dir.txt" || { cat "$dir.txt"; exit 1; }
    diff <(grep digest "$dir.txt") <(grep digest "$again.txt") && echo "$(grep -c digest "$dir.txt") seeds ran the same way 2 times"
    exit
fi
seconds=${1:-60} first=${2:-$(date +%s)}
trap 'rm -rf "$dir"' EXIT
# A run that hangs ends too.
timeout -k 10 $((seconds + 300)) nice -n 19 "$target/simrun" "$amh" "$first" 1000000000 "seconds=$seconds" ${JOBS:+"jobs=$JOBS"} "base=$dir"
