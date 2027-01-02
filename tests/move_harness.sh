#!/bin/bash
# Move real agents from a private Omnigent to a private Meta Harness with their conversations: 1 minute and a little quota.
#   tests/move_harness.sh PATH_OF_AMH PATH_OF_MH OMNIGENT_VENV [CASE...]    a CASE is `move TOOL MODEL`
#   tests/move_harness.sh PATH_OF_AMH PATH_OF_MH OMNIGENT_VENV "unread HARNESS TOOL MODEL"    alone; 5 to 14 minutes: messages that an agent has not read when it closes its task or is stopped
amh=$(realpath "$1") mh=$(realpath "$2") venv=$3
t=$(mktemp -d /tmp/amh_move.XXXX); chmod 700 "$t"; mkdir -p "$t"/{records,work,bin,tmp,home/.claude,home/.codex,home/.local/state/amh,home/.config/amh}
# Omnigent does not pass our variables on to its agents, so everything lies where this home has it by default.
ln -s "$t/home/.local/state/amh" "$t/state"; ln -s "$t/home/.config/amh" "$t/config"
# A home with your logins, but none of your hooks, mailboxes or conversations.
python3 - "$HOME" "$t/home" "$t/work" <<'X'
import json, os, re, sys
real, home, work = sys.argv[1:]
os.umask(0o077)
old = json.load(open(f"{real}/.claude/settings.json"))
# The command that gives the key finds it from the real home.
helper = {"apiKeyHelper": f"HOME={real} {old['apiKeyHelper']}"} if "apiKeyHelper" in old else {}
json.dump({**helper, "env": old.get("env", {}), "skipDangerousModePermissionPrompt": True, "theme": "dark"}, open(f"{home}/.claude/settings.json", "w"))
json.dump({"hasCompletedOnboarding": True, "projects": {work: {"hasTrustDialogAccepted": True}}}, open(f"{home}/.claude.json", "w"))
toml = open(f"{real}/.codex/config.toml").read()
keep = re.findall(r'^model_provider = .*$', toml, re.M)[:1] + re.findall(r'^\[model_providers\..*?(?=^\[|\Z)', toml, re.M | re.S)
open(f"{home}/.codex/config.toml", "w").write("\n".join(keep) + f'\n[projects."{work}"]\ntrust_level = "trusted"\n')
for name in (".codex/auth.json", ".claude/.credentials.json"):
    if os.path.exists(f"{real}/{name}"): open(f"{home}/{name}", "w").write(open(f"{real}/{name}").read())
X
PATH=$t/bin:$(dirname "$(command -v getagentsmd)"):$PATH; ln -s "$amh" "$t/bin/amh"
port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])') url=http://127.0.0.1:$port
run() { env -i HOME="$t/home" PATH="$PATH" USER="$USER" LANG=C.UTF-8 TERM=xterm-256color TMPDIR="$t/tmp" AMH_STATE_DIR="$t/state" AMH_CFG_DIR="$t/config" MH_DIR="$t/mh" "$@"; }
settings() { cat > "$t/state/env.toml" <<X
work_logs = "$t/records"
instructions.worker = "getagentsmd"
instructions.manager = "getagentsmd manager"
instructions.main_manager = "getagentsmd main_manager"
omnigent.url = "$url"
launch.harness = "$1"
launch.starts_per_minute = 30
meta_harness.dir = "$t/mh"
mail.human_mailbox_config = "/dev/null"
human.writers = "nobody"
X
}
fail() { echo "FAILED: $*"; touch "$t/bad"; }
within() { for _ in $(seq $(($1 * 2))); do eval "$2" && return; sleep .5; done; fail "$3"; return 1; }
finish() {
    for signal in TERM KILL; do
        grep -lsaz "^HOME=$t/home$" /proc/[0-9]*/environ | cut -d/ -f3 | xargs -r kill -$signal 2> /dev/null; sleep 2
    done
    rm -rf "$t"/home/.claude/settings.json "$t"/home/.codex/{auth.json,config.toml}
}
trap finish EXIT; trap 'exit 1' TERM INT
settings omnigent
printf 'current:\nboss.md\n\nprevious:\n' > "$t/records/TODO.md"
cd "$t/work" || exit 1
run "$venv/bin/omnigent" server --host 127.0.0.1 --port $port --database-uri "sqlite:///$t/home/.omnigent/chat.db" --artifact-location "$t/home/.omnigent/artifacts" > "$t/server.log" 2>&1 &
within 60 "curl -fsS -o /dev/null $url/v1/agents 2> /dev/null" "no server"
run "$venv/bin/python" -m omnigent.host._daemon_entry --server $url > "$t/host.log" 2>&1 &
within 60 "curl -fsS $url/v1/hosts | grep -q '\"online\"'" "no host"
run "$mh" serve 5 > "$t/mh.log" 2>&1 &
sleep 1; boss=$(run "$mh" start claude "$t/work" boss claude-haiku-5-5 low)
run "$mh" send $boss "You only collect messages. To this and every later message answer only: ok. Never use a tool."
printf -- "---\nstatus: long_running\nrunat: omnigent://$boss\nis_manager: true\npending_task_items: []\n---\n" > "$t/records/boss.md"

runat() { sed -n 's/^runat: //p' "$t/records/$1"; }
said() { run "$mh" read $boss 300 | grep -A3 "from=\"$1" | grep -q "$2"; }
state() { run "$amh" agent status $1 | grep -q "^$2"; }
tell() { run "$amh" tell agent $1 --task-file boss.md "$2" > /dev/null || fail "$1 tell: $2"; }
move() { # TOOL MODEL
    task=$1_moves.md
    echo "The secret word is plum. Tell your manager only READY with \`$t/bin/amh --task-file $1_moves.md tell manager\`; if that fails, do nothing else." > "$t/prompt_$1"
    run "$amh" task start $task --task-file boss.md --tool $1 --model $2 --effort low --dir "$t/work" --prompt "$t/prompt_$1" > /dev/null || fail "$1 start"
    first=$(runat $task); within 45 "said $first READY" "$1 did not start" || return
    within 30 "state $task ready" "$1 is not ready"
    run "$amh" agent move $task --task-file boss.md > "$t/refused_$1" 2>&1 && fail "$1 moved although the setting is off"
    within 90 "[ -e $t/on ]" "the setting was not turned on"
    run "$amh" agent move $task --task-file boss.md || { fail "$1 move"; return; }
    second=$(runat $task); [ "$second" != "$first" ] || fail "$1 kept its address"
    tell $task "With the same command tell your manager only the secret word in capitals. A second secret word is pear."
    within 60 "said $second PLUM" "$1 forgot the conversation" || return
    tell $task "With the same command tell your manager only the second secret word in capitals."
    within 45 "said $second PEAR" "$1 does not go on"
    curl -fsS "$url/v1/sessions/${first#omnigent://}?include_items=false" | grep -q '"archived": *true' || fail "$1: the old session is not archived"
}
unread() { # HARNESS TOOL MODEL
    settings $1
    run env AMH_DAEMON=1 AMH_CLIENT=0 "$amh" daemon > "$t/amhd.log" 2>&1 &
    within 20 "[ -S $t/state/amhd.sock ]" "no amhd" || return
    touch "$t/state/amhd.client" # commands go through amhd, whose outbox keeps what was sent
    start() { run "$amh" task start $1 --task-file boss.md --tool $2 --model $3 --effort low --dir "$t/work" --prompt "$t/prompt_$1" > /dev/null || fail "$1 start"; }
    close="$t/bin/amh --task-file closes.md task close --no-email"
    echo "Run this as 1 shell command in the foreground, with a time limit of 100 s: \`touch $t/began; timeout 20 tail -f /dev/null; $close\`. If it is refused, do what the messages say that you get, with \`$t/bin/amh --task-file closes.md tell manager\`, then run \`$close\`." > "$t/prompt_closes.md"
    echo "Run this in the foreground, with a time limit of 300 s, and do nothing else: \`touch $t/works; timeout 280 tail -f /dev/null\`" > "$t/prompt_stops.md"
    sed "s/works/awake/" "$t/prompt_stops.md" > "$t/prompt_wakes.md"
    start wakes.md $2 $3 & start closes.md $2 $3 & start stops.md $2 $3 & until [ "$(grep -l '^runat: omni' "$t"/records/{closes,stops,wakes}.md 2> /dev/null | wc -l)" = 3 ] || [ -e "$t/bad" ]; do sleep .5; done
    first=$(runat closes.md)
    within 60 "[ -e $t/began ]" "closes.md did not begin"; tell closes.md "Tell your manager only the word BLUE."
    within 60 "[ -e $t/works ]" "stops.md did not begin"; tell stops.md "Remember the number 5150."
    within 60 "[ -e $t/awake ]" "wakes.md did not begin"; tell wakes.md "Remember the number 6160."
    sleep 5; for task in stops.md wakes.md; do run "$amh" agent stop $task > /dev/null || fail "$task stop"; done
    tell wakes.md "Do not run that command again. Tell your manager only the word GREEN with \`$t/bin/amh --task-file wakes.md tell manager\`."
    within 90 "said $first BLUE" "closes.md did not read the message before it closed its task"
    within 30 "state closes.md ready || grep -q '^status: done' $t/records/*/closes.md" "closes.md is not ready"
    grep -q '^status: done' "$t"/records/*/closes.md 2> /dev/null || tell closes.md "Now run \`$close\`."
    within 60 "grep -q '^status: done' $t/records/*/closes.md $t/records/closes.md 2> /dev/null" "closes.md is not closed"
    within 60 "said $(runat wakes.md) GREEN" "wakes.md did not start again"
    within 200 "run $mh read $boss 300 | grep -A4 'NOT DELIVERED: the agent of wakes.md' | grep -q 6160" "nobody was told that wakes.md did not read its message"
    # Omnigent lists it as waiting for 10 minutes.
    within 560 "run $mh read $boss 300 | grep -A4 'NOT DELIVERED: the agent of stops.md' | grep -q 5150" "nobody was told that stops.md did not read its message"
    sleep 65 # the look back at closes.md
    [ "$(run "$mh" read $boss 300 | grep -c 'NOT DELIVERED')" = 2 ] || fail "told of something that was read: $(run "$mh" read $boss 300 | grep -A3 'NOT DELIVERED')"
}
cases=("move claude claude-haiku-5-5" "move codex gpt-6.3-astra"); [ $# -gt 3 ] && cases=("${@:4}")
jobs=(); for case in "${cases[@]}"; do $case & jobs+=($!); done
# Both have to be refused first.
[[ ${cases[0]} = unread* ]] || within 90 "[ \$(ls $t/refused_* 2> /dev/null | wc -l) = ${#cases[@]} ] || [ -e $t/bad ]" "not all were tried with the setting off"
[[ ${cases[0]} = unread* ]] || { sleep 2; settings meta_harness; touch "$t/on"; }
wait "${jobs[@]}"
finish; trap - EXIT
[ -e "$t/bad" ] && { echo "kept $t"; exit 1; }
rm -rf "$t"; echo "all passed"
