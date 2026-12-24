#!/bin/bash
# Try amh with real agents on Meta Harness, apart from the live records: about 1 minute and a little quota.
#   tests/meta_harness.sh PATH_OF_AMH PATH_OF_MH
amh=$(realpath "$1") mh=$(realpath "$2")
t=$(mktemp -d /tmp/amh_mh.XXXX); mkdir -p "$t"/{state,config,records,work,bin}
ln -s "$amh" "$t/bin/amh"; export PATH=$t/bin:$PATH
export AMH_STATE_DIR=$t/state AMH_CFG_DIR=$t/config MH_DIR=$t/mh
unset OMNIGENT_RUNNER_PRIMARY_SESSION_ID OMO_AGENT_TASK_FILE MH_AGENT AMH_CLIENT
cat > "$t/state/env.toml" <<X
work_logs = "$t/records"
omnigent.url = "http://127.0.0.1:9"
launch.harness = "meta_harness"
launch.starts_per_minute = 9
meta_harness.dir = "$t/mh"
X
printf 'current:\nboss.md\n\nprevious:\n' > "$t/records/TODO.md"
echo "Tell your manager the one word READY with \`$t/bin/amh tell manager\`. Do nothing else." > "$t/prompt"
setsid "$mh" serve 5 & service=$!; sleep .5
boss=$("$mh" start claude "$t/work" boss claude-haiku-5-5 low)
printf -- "---\nstatus: long_running\nrunat: omnigent://$boss\nis_manager: true\npending_task_items: []\n---\n" > "$t/records/boss.md"
fail() { echo "FAILED: $*"; touch "$t/bad"; }
within() { for _ in $(seq $(($1 * 5))); do eval "$2" && return; sleep .2; done; fail "$3"; }

one() { # TOOL MODEL
    task=$1_worker.md
    at=$("$amh" task start $task --task-file boss.md --tool $1 --model $2 --effort low --dir "$t/work" --prompt "$t/prompt") || fail "$1 start: $at"
    echo "$1: $at"
    within 45 "\"$mh\" read $boss 50 | grep -A3 'from=\"$at' | grep -q READY" "$1 did not tell its manager"
    within 9 "\"$amh\" agent status $task | grep -q ^ready" "$1 is not ready: $("$amh" agent status $task)"
    printf "With $t/bin/amh, tell your manager only this sum: 20+22\nNothing else." | "$amh" tell agent $task --task-file boss.md > "$t/told_$1" 2>&1 || fail "$1 tell: $(cat "$t/told_$1")"
    within 45 "\"$mh\" read $boss 50 | grep -A3 'from=\"$at' | grep -q 42" "$1 did not answer a message"
    "$amh" agent stop $task > /dev/null || fail "$1 stop"
}
one claude claude-haiku-5-5 & a=$!; one codex gpt-6.3-astra & wait $a $!
for id in $(ls "$t/mh/agents"); do "$mh" stop $id; done
grep -ho '"pid":[0-9]*' "$t"/mh/agents/*/agent.json "$t/mh/codex/server.json" | cut -d: -f2 | xargs -r kill 2> /dev/null
kill $service; [ -e "$t/bad" ] && { echo "kept $t"; exit 1; }
rm -rf "$t"; echo "all passed"
