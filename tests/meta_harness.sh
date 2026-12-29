#!/bin/bash
# Try amh with real agents on Meta Harness, apart from the live records: about 1 minute and a little quota.
#   tests/meta_harness.sh PATH_OF_AMH PATH_OF_MH [CASE...]    a CASE is a function below with its arguments
amh=$(realpath "$1") mh=$(realpath "$2")
t=$(mktemp -d /tmp/amh_mh.XXXX); mkdir -p "$t"/{state,config,records,work,bin}
ln -s "$amh" "$t/bin/amh"; export PATH=$t/bin:$PATH
export AMH_STATE_DIR=$t/state AMH_CFG_DIR=$t/config MH_DIR=$t/mh
unset OMNIGENT_RUNNER_PRIMARY_SESSION_ID OMO_AGENT_TASK_FILE MH_AGENT AMH_CLIENT
cat > "$t/state/env.toml" <<X
work_logs = "$t/records"
instructions.worker = "getagentsmd"
instructions.manager = "getagentsmd manager"
instructions.main_manager = "getagentsmd main_manager"
meta_harness.view = "mh-ui"
omnigent.url = "http://127.0.0.1:9"
launch.harness = "meta_harness"
launch.starts_per_minute = 30
meta_harness.dir = "$t/mh"
mail.human_mailbox_config = "/dev/null"
human.writers = "nobody"
[role.tester]
tasks = "role_*"
instructions = "echo ROLE TEXT"
X
printf 'current:\nboss.md\n\nprevious:\n' > "$t/records/TODO.md"
echo "Tell your manager the one word READY with \`$t/bin/amh tell manager\`. Do nothing else." > "$t/prompt"
setsid "$mh" serve 5 & service=$!; sleep .5
boss=$("$mh" start claude "$t/work" boss claude-haiku-5-5 low)
"$mh" send $boss "You only collect messages. To this and every later message answer only: ok. Never use a tool."
printf -- "---\nstatus: long_running\nrunat: omnigent://$boss\nis_manager: true\npending_task_items: []\n---\n" > "$t/records/boss.md"
# Forwards replies and wakes agents. Its own HOME: it would otherwise read the human's mailbox.
mkdir "$t/home"; HOME=$t/home "$amh" manager watch > "$t/watch.log" 2>&1 & watcher=$!
fail() { echo "FAILED: $*"; touch "$t/bad"; }
within() { for _ in $(seq $(($1 * 5))); do eval "$2" && return; sleep .2; done; fail "$3"; }

one() { # TOOL MODEL
    task=$1_worker.md
    at=$("$amh" task start $task --task-file boss.md --tool $1 --model $2 --effort low --dir "$t/work" --prompt "$t/prompt") || fail "$1 start: $at"
    echo "$1: $at"
    within 45 "\"$mh\" read $boss 50 | grep -A3 'from=\"$at' | grep -q READY" "$1 did not tell its manager"
    within 9 "\"$amh\" agent status $task | grep -q ^ready" "$1 is not ready: $("$amh" agent status $task)"
    printf "With $t/bin/amh, tell your manager the result of 20+22, only the number." | "$amh" tell agent $task --task-file boss.md > "$t/told_$1" 2>&1 || fail "$1 tell: $(cat "$t/told_$1")"
    within 45 "\"$mh\" read $boss 50 | grep -A3 'from=\"$at' | sed 's|omnigent://[0-9a-f]*||g' | grep -q 42" "$1 did not answer a message"
    "$amh" agent stop $task > /dev/null || fail "$1 stop"
}
seconds=$((300 + $$ % 250)) # tells the `sleep`s of this run apart
# Without the addresses, whose digits could pass for an answer.
said() { "$mh" read $boss 200 | grep -A3 "from=\"$1" | sed 's|omnigent://[0-9a-f]*||g' | grep -q "$2"; }
state() { "$amh" agent status $1 | grep -q "^$2"; }
begin() { # TASK TOOL MODEL
    "$amh" task start $1 --task-file boss.md --tool $2 --model $3 --effort low --dir "$t/work" --prompt "$t/prompt" || fail "$1 start"
}
# The end of a turn that the human began goes on, here to the manager, as no human is set up; an interrupt ends the turn at once.
turns() { # TOOL MODEL
    secs=$((seconds + ${#1})); task=$1_turns.md; at=$(begin $task $1 $2); within 45 "said $at READY" "$task did not start"
    echo "What is 30+3? Do not run any command, amh neither: end your turn with only the number." | "$amh" tell agent $task --task-file boss.md --human > /dev/null || fail "$task tell"
    reply='end of turn.*33'; [ $1 = codex ] && reply=33 # Codex sometimes tells it with amh nevertheless
    within 45 "said $at '$reply'" "$task: the reply did not go on"
    echo "Run \`timeout $secs tail -f /dev/null\` in the foreground, then say nothing." | "$amh" tell agent $task --task-file boss.md > /dev/null
    within 30 "pgrep -f '^timeout $secs tail' > /dev/null && state $task running" "$task does not run the command"
    sleep 1; "$amh" agent interrupt $task --task-file boss.md "Stop that. Tell your manager the result of 50+5, only the number." > /dev/null || fail "$task interrupt"
    within 45 "said $at 55" "$task did not read the message after the interrupt"
    within 30 "state $task ready" "$task is not ready after the interrupt" # the state is of the watcher's last scan
    pkill -f "^timeout $secs tail" # Codex lets the command of an interrupted turn go on
}
# A question makes the agent `stuck` until it is answered, in the form in which amh passes on the human's answer.
question() { # TOOL MODEL; Codex asks in passing, so its turn may be over
    task=question_$1.md; at=$(begin $task $1 $2); within 45 "said $at READY" "$task did not start"
    echo "With your tool for asking the user (not amh, no other command) ask the one question 'Tea or coffee?' with the choices Tea and Coffee. Then tell your manager with $t/bin/amh only: CHOSEN and the choice, in capitals." | "$amh" tell agent $task --task-file boss.md > /dev/null
    within 45 "state $task 'stuck.*Tea or coffee'" "$task: the question is not seen: $("$amh" agent status $task)"
    "$mh" answer ${at#omnigent://} '{"Tea or coffee?": "Coffee"}' || fail "$task answer"
    within 45 "said $at 'CHOSEN.*COFFEE'" "$task did not get the answer"
}
# A replacement gets the request again; the old agent is put away.
replace() {
    task=replaced.md; old=$(begin $task claude claude-haiku-5-5); within 45 "said $old READY" "$task did not start"
    "$amh" agent replace $task --task-file boss.md "a test of replacing" > "$t/replaced" 2>&1 || fail "$task replace: $(cat "$t/replaced")"
    new=$(sed -n 's/^runat: //p' "$t/records/$task"); [ "$new" != "$old" ] || fail "$task has the old agent"
    within 45 "said $new READY" "$task: the new agent did not work"
    within 9 "\"$mh\" status ${old#omnigent://} | grep -Eq '\"archived\": ?true|archived'" "$task: the old agent is not put away"
}
# An agent whose program is killed fails, and works again with the next message; killed before it began on a message, it gets that one again.
crash() { # N TOOL MODEL; one Codex program serves all Codex agents, so killing it hits the other cases too: run Codex alone
    secs=$((seconds + 10 + $1)); task=crash$1.md; at=$(begin $task $2 $3); within 45 "said $at READY" "$task did not start"
    echo "Run \`timeout $secs tail -f /dev/null\` in the foreground, then say nothing." | "$amh" tell agent $task --task-file boss.md > /dev/null
    within 30 "pgrep -f '^timeout $secs tail' > /dev/null" "$task does not run the command"
    state="$t/mh/agents/${at#omnigent://}/agent.json"; [ $2 = codex ] && state="$t/mh/codex/server.json"
    kill -9 $(grep -o '"pid":[0-9]*' "$state" | cut -d: -f2); sleep 1
    pkill -f "^timeout $secs tail"; echo "after the kill: $("$amh" agent status $task)"
    echo "Do not repeat the command. Tell your manager the result of 60+6, only the number." | "$amh" tell agent $task --task-file boss.md > /dev/null || fail "$task tell after the kill"
    within 45 "said $at 66" "$task did not work after its program was killed"
}
# What a manager does with an agent: look, pause, compact, rotate, retire, close.
manage() { # TOOL MODEL
    task=$1_managed.md; at=$(begin $task $1 $2); id=${at#omnigent://}; within 45 "said $at READY" "$task did not start"
    within 9 "state $task ready" "$task is not ready"
    "$amh" agent list | grep -q "$task.*ready\|ready.*$task" || fail "$task list: $("$amh" agent list | grep $task)"
    "$amh" agent tree --all | grep -q $task || fail "$task tree"
    "$amh" agent org | grep -q ${task%.md} || fail "$task org"
    "$amh" agent view $task | grep -q '^== tool' || fail "$task view without a terminal"
    : > "$t/view_$1"
    timeout 40 script -qfec "$t/bin/amh agent view $task --read-only" "$t/view_$1" > /dev/null 2>&1 & viewer=$!
    within 9 "grep -q following '$t/view_$1'" "$task: view does not follow"
    "$amh" agent hold $task --reason "a test" > /dev/null || fail "$task hold"
    state $task paused || fail "$task is not held"
    "$amh" agent release $task "Tell your manager the result of 70+7, only the number." > /dev/null || fail "$task release"
    within 45 "said $at 77" "$task did not work after release"
    within 9 "grep -q '70+7' '$t/view_$1'" "$task: view does not show new entries"
    kill $viewer; within 9 "state $task ready" "$task is not ready"
    "$amh" agent compact $task > "$t/compact_$1" 2>&1 || fail "$task compact: $(cat "$t/compact_$1")"
    within 90 "\"$mh\" read $id 100 | grep -q 'shortened to a summary'" "$task was not compacted"
    within 30 "state $task ready" "$task is not ready after compaction"
    echo "Tell your manager the result of 80+8, only the number." | "$amh" tell agent $task --task-file boss.md > /dev/null
    within 45 "said $at 88" "$task did not work after compaction"
    "$amh" task close $task > "$t/closed_$1" 2>&1 || fail "$task close: $(cat "$t/closed_$1")"
    "$amh" agent retire $at > "$t/retired_$1" 2>&1 || fail "$task retire: $(cat "$t/retired_$1")"
    "$mh" status $id | grep -Eq '"archived": ?true' || fail "$task is not archived"
}
# With a terminal and no --read-only, the `meta_harness.view` command gets the conversation; a stand-in here says what it was given.
ui() {
    task=ui.md; at=$(begin $task claude claude-haiku-5-5); within 45 "said $at READY" "$task did not start"
    mkdir "$t/ui"; printf '#!/bin/sh\necho "mh-ui $* MH_DIR=$MH_DIR"\n' > "$t/ui/mh-ui"; chmod +x "$t"/ui/*
    PATH=$t/ui:$PATH script -qec "$t/bin/amh view $task" "$t/opened" > /dev/null
    grep -q "mh-ui ${at#omnigent://} MH_DIR=$t/mh" "$t/opened" || fail "$task view: $(cat "$t/opened")"
}
# The human's last message to the manager goes on word for word, with the manager's fact and file set apart from it.
forward() {
    task=forward.md; at=$(begin $task claude claude-haiku-5-5); within 45 "said $at READY" "$task did not start"
    mkdir -p "$t/records/manager_mail"; printf 'Subject: [boss] Zulip message\n\nIs it blue?\n' > "$t/records/manager_mail/zulip-1.txt"; echo x > "$t/seen.txt"
    python3 - "$t/state/amh.sqlite3" "$boss" <<'X'
import json, sqlite3, sys
db = sqlite3.connect(sys.argv[1], timeout=20)
data = json.dumps({"to": "omnigent://" + sys.argv[2].removeprefix("omnigent://"), "block": "(record and delegate manager_mail/zulip-1.txt)"})
db.execute("INSERT INTO events (time, actor, kind, subject, data) VALUES ('2026-01-01T00:00:00Z', 'test', 'message delivered', 'boss.md', ?)", [data]); db.commit()
X
    "$amh" forward $task --task-file boss.md --fact "the sky is meant" --attach "$t/seen.txt" > "$t/forwarded" 2>&1 || fail "$task forward: $(cat "$t/forwarded")"
    within 20 "\"$mh\" read ${at#omnigent://} 50 > \"$t/got\"; grep -q seen.txt \"$t/got\"" "$task did not get the message"
    for text in "Is it blue?" "boss.md forwarded this from the human" "agent_words from=.boss.md" "the sky is meant" "seen.txt"; do grep -q "$text" "$t/got" || fail "$task did not get: $text"; done
}
# A main manager whose session is gone cannot be rotated; started again by hand it is the main manager and keeps its reports.
recover() {
    task=lost.md; old=$("$amh" task start $task --task-file boss.md --tool claude --model claude-haiku-5-5 --effort low --dir "$t/work" --prompt "$t/prompt" --as-manager) || fail "$task start"
    within 45 "said $old READY" "$task did not start"
    "$amh" task start report.md --task-file $task --tool claude --model claude-haiku-5-5 --effort low --dir "$t/work" --prompt "$t/prompt" > /dev/null || fail "report.md start"
    sed -i '1i main_manager = "lost.md"' "$t/state/env.toml"
    "$mh" stop ${old#omnigent://} > /dev/null; mv "$t/mh/agents/${old#omnigent://}" "$t/lost_agent"
    "$amh" manager rotate $task > "$t/norotate" 2>&1 && fail "$task was rotated without its session"
    echo "Do nothing. Answer only: ok." > "$t/again"
    new=$("$amh" task start $task --as-manager --manager human --model claude-haiku-5-5 --dir "$t/work" --prompt "$t/again" 2> "$t/recover_err") || fail "$task again: $(cat "$t/recover_err")"
    within 20 "\"$mh\" read ${new#omnigent://} 50 | grep -q 'getagentsmd main_manager'" "$task did not get the main manager's instructions"
    grep -q "^managerat: $new" "$t/records/report.md" || fail "$task lost its report"
    "$amh" agent org | grep -q "^  lost.md \[manager" || fail "$task is not the main manager"
}
# An agent with a role from the settings starts with that role's instructions, others without.
role() {
    task=role_a.md; at=$(begin $task claude claude-haiku-5-5); within 45 "said $at READY" "$task did not start"
    "$mh" read ${at#omnigent://} 50 | grep -A9 'the role `tester`' | grep -q "^ *ROLE TEXT" || fail "$task lacks its role"
    task=norole.md; at=$(begin $task claude claude-haiku-5-5); within 45 "said $at READY" "$task did not start"
    "$mh" read ${at#omnigent://} 50 | grep -q "ROLE TEXT" && fail "$task has a role that is not its own"
}
# Finished tasks close together, one whose agent is in a turn does not; a closed one goes on with its conversation.
many() {
    a=$(begin many_a.md claude claude-haiku-5-5); b=$(begin many_b.md claude claude-haiku-5-5); within 45 "said $a READY && said $b READY" "many: did not start"
    secs=$((seconds + 40)); echo "Run \`timeout $secs tail -f /dev/null\` in the foreground, then say nothing. Remember the word KIWI." | "$amh" tell agent many_b.md --task-file boss.md > /dev/null
    within 30 "pgrep -f '^timeout $secs tail' > /dev/null && state many_b.md running" "many_b.md does not run the command"
    within 30 "state many_a.md ready" "many_a.md is not ready"
    "$amh" task close many_a.md many_b.md --no-email --task-file boss.md > "$t/many" 2>&1 && fail "many: closed one in a turn"
    grep -q "closed 1: many_a.md" "$t/many" && grep -q "many_b.md is in a turn" "$t/many" || fail "many: $(cat "$t/many")"
    pkill -f "^timeout $secs tail"
    "$amh" task status many_a.md running > /dev/null || fail "many_a.md cannot be opened again"
    echo "Tell your manager the first word you were told to tell it, then the result of 90+3." | "$amh" tell agent many_a.md --task-file boss.md > /dev/null || fail "many_a.md takes no message after it was opened again"
    within 45 "said $a 'READY.*93'" "many_a.md lost its conversation"
}
# A manager rotated on Meta Harness.
rotate() {
    task=rotated.md; old=$("$amh" task start $task --task-file boss.md --tool claude --model claude-haiku-5-5 --effort low --dir "$t/work" --prompt "$t/prompt" --as-manager) || fail "$task start"
    within 45 "said $old READY" "$task did not start"
    "$amh" manager rotate $task --model claude-haiku-5-5 --effort low > "$t/rotated" 2>&1 || fail "$task rotate: $(cat "$t/rotated")"
    new=$(sed -n 's/^runat: //p' "$t/records/$task"); [ "$new" != "$old" ] || fail "$task has the old agent"
}
# An agent that waits for quota gets no agent's message, except one that quotes the human.
pause() {
    task=paused.md; at=$(begin $task claude claude-haiku-5-5); within 45 "said $at READY" "$task did not start"
    echo "{\"at\": $(date +%s), \"waiting\": {\"$at\": \"a test\"}}" > "$t/state/quota-pause.json"
    echo "Tell your manager the result of 70+1, only the number." | "$amh" tell agent $task --task-file boss.md > "$t/paused" 2>&1
    grep -q "waits for quota" "$t/paused" || fail "$task: the sender is not told that it waits: $(cat "$t/paused")"
    echo "Human (verbatim): \"Tell your manager the result of 80+2, only the number.\"" | "$amh" tell agent $task --task-file boss.md > "$t/quoted" 2>&1 || fail "$task: the human's words are held back: $(cat "$t/quoted")"
    within 45 "said $at 82" "$task did not get the human's words"
    said $at 71 && fail "$task got a message while it waited"
}
# Limited to Claude agents of boss.md, all else goes to Omnigent, which cannot be reached here: also a task that had its agent there.
limited() {
    mkdir "$t/limited"
    limit() { sed "s/^launch.harness = .*/&\nlaunch.harness_tools = \"claude\"\nlaunch.harness_managers = \"$1\"/" "$t/state/env.toml" > "$t/limited/env.toml"; }
    try() { AMH_STATE_DIR=$t/limited "$amh" "$@" --dir "$t/work" --prompt "$t/prompt" > "$t/limited/out" 2>&1; }
    omnigent() { try "${@:2}" && fail "$1: started on Meta Harness"; grep -q "Omnigent is unreachable" "$t/limited/out" || fail "$1: $(cat "$t/limited/out")"; }
    claude=(--task-file boss.md --tool claude --model claude-haiku-5-5 --effort low)
    limit other.md; omnigent "another manager" task start limit_other.md "${claude[@]}"
    limit ""; omnigent "an empty list" task start limit_empty.md "${claude[@]}"
    limit "other.md, boss.md"; omnigent "another tool" task start limit_tool.md --task-file boss.md --tool codex --model gpt-6.3-astra --effort low
    printf -- "---\nstatus: done\nrunat: omnigent://conv_before\npending_task_items: []\n---\n" > "$t/records/limit_before.md"
    omnigent "a task from Omnigent" task start limit_before.md "${claude[@]}"
    try task start limited.md "${claude[@]}" || fail "limited start: $(cat "$t/limited/out")"
    old=$(sed -n 's/^runat: //p' "$t/records/limited.md"); [ -d "$t/mh/agents/${old#omnigent://}" ] || fail "limited.md is not on Meta Harness"
    AMH_STATE_DIR=$t/limited "$amh" agent status limited.md | grep -q "harness=meta_harness:claude " || fail "limited.md: the status names another harness"
    AMH_STATE_DIR=$t/limited "$amh" agent replace limited.md --task-file boss.md "a test" > "$t/limited/out" 2>&1 || fail "limited replace: $(cat "$t/limited/out")"
    new=$(sed -n 's/^runat: //p' "$t/records/limited.md"); [ "$new" != "$old" ] && [ -d "$t/mh/agents/${new#omnigent://}" ] || fail "the new agent of limited.md is not on Meta Harness"
    old=$new; limit other.md
    AMH_STATE_DIR=$t/limited "$amh" agent replace limited.md --task-file boss.md "a test" > "$t/limited/out" 2>&1 || fail "limited replace, manager not named: $(cat "$t/limited/out")"
    new=$(sed -n 's/^runat: //p' "$t/records/limited.md"); [ "$new" != "$old" ] && [ -d "$t/mh/agents/${new#omnigent://}" ] || fail "limited.md left Meta Harness when its manager was not named"
    AMH_STATE_DIR=$t/limited "$amh" agent stop limited.md > /dev/null || fail "limited stop"
}
cases=("one claude claude-haiku-5-5" "one codex gpt-6.3-astra" "turns claude claude-haiku-5-5" "turns codex gpt-6.3-astra" "question claude claude-haiku-5-5" "question codex gpt-6.3-astra" replace "manage claude claude-haiku-5-5" "manage codex gpt-6.3-astra" ui forward role pause many rotate recover limited "crash 1 claude claude-haiku-5-5")
[ $# -gt 2 ] && cases=("${@:3}")
jobs=(); for case in "${cases[@]}"; do $case & jobs+=($!); done
wait "${jobs[@]}"; kill $watcher
[ -e "$t/bad" ] && cp -r "$t/mh" "$t/mh_before_stop"
for id in $(ls "$t/mh/agents"); do "$mh" stop $id; done
grep -ho '"pid":[0-9]*' "$t"/mh/agents/*/agent.json "$t/mh/codex/server.json" | cut -d: -f2 | xargs -r kill 2> /dev/null
kill $service; [ -e "$t/bad" ] && { echo "kept $t"; exit 1; }
rm -rf "$t" "$HOME/.claude/projects/$(echo "$t/work" | tr /_. -)"; echo "all passed"
