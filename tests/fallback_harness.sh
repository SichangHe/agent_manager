#!/bin/bash
# The Codex to Claude fallback on Meta Harness, with a real Codex that only gets 429 answers and a real Claude; apart from the live records.
#   tests/fallback_harness.sh PATH_OF_AMH PATH_OF_MH [N_EARLIER]    N_EARLIER failures are written down before the start: 2 takes about 1 minute, 0 (default) about 4
amh=$(realpath "$1") mh=$(realpath "$2")
t=$(mktemp -d /tmp/amh_fb.XXXX); mkdir -p "$t"/{state,config,records,work,bin,home,codex}
ln -s "$amh" "$t/bin/amh"; export PATH=$t/bin:$PATH
export AMH_STATE_DIR=$t/state AMH_CFG_DIR=$t/config MH_DIR=$t/mh
unset OMNIGENT_RUNNER_PRIMARY_SESSION_ID OMO_AGENT_TASK_FILE MH_AGENT AMH_CLIENT
python3 -I -c '
import http.server, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers.get("content-length", 0)))
        self.send_response(429); self.send_header("content-length", "0"); self.end_headers()
    do_GET = do_POST
    def log_message(self, *a): pass
s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
open(sys.argv[1], "w").write(str(s.server_port)); s.serve_forever()' "$t/port" & fake=$!
until [ -s "$t/port" ]; do sleep .1; done; url=http://127.0.0.1:$(cat "$t/port")
cat > "$t/codex/config.toml" <<X
model_provider = "full"
[model_providers.full]
name = "full"
base_url = "$url/v1"
wire_api = "responses"
request_max_retries = 1
X
echo none > "$t/key"
cat > "$t/state/env.toml" <<X
work_logs = "$t/records"
instructions.worker = "getagentsmd"
instructions.manager = "getagentsmd manager"
instructions.main_manager = "getagentsmd main_manager"
omnigent.url = "http://127.0.0.1:9"
launch.harness = "meta_harness"
launch.starts_per_minute = 30
launch.codex.model = "gpt-6.3-astra"
launch.codex.effort = "low"
launch.claude.model = "claude-haiku-5-5"
launch.claude.effort = "low"
fallback.codex_to_claude = "true"
fallback.proxy_url = "$url"
fallback.proxy_key_file = "$t/key"
meta_harness.dir = "$t/mh"
mail.human_mailbox_config = "/dev/null"
human.writers = "nobody"
X
now=$(date +%s); earlier=
for n in $(seq "${3:-0}"); do earlier+="${earlier:+,}[\"full.md\",$((now - 60 * n)),false]"; done
[ -n "$earlier" ] && echo "{\"failures\":[$earlier]}" > "$t/state/amh-codex-health.json"
printf 'current:\nboss.md\n\nprevious:\n' > "$t/records/TODO.md"
echo "Tell your manager the one word READY with \`$t/bin/amh tell manager\`. Do nothing else." > "$t/prompt"
CODEX_HOME=$t/codex setsid "$mh" serve 5 & service=$!; sleep .5
boss=$("$mh" start claude "$t/work" boss claude-haiku-5-5 low)
"$mh" send $boss "You only collect messages. To this and every later message answer only: ok. Never use a tool."
printf -- "---\nstatus: long_running\nrunat: omnigent://$boss\nis_manager: true\npending_task_items: []\n---\n" > "$t/records/boss.md"
at=$("$amh" task start full.md --task-file boss.md --tool codex --dir "$t/work" --prompt "$t/prompt") || echo "FAILED: start: $at"
HOME=$t/home "$amh" manager watch > "$t/watch.log" 2>&1 & watcher=$!
ok=; for _ in $(seq 300); do
    new=$(sed -n 's/^runat: *//p' "$t/records/full.md")
    [ "$new" != "$at" ] && "$mh" status "${new#omnigent://}" 2> /dev/null | grep -Eq '"tool": ?"claude"' \
        && "$mh" read $boss 200 | grep -A3 "from=\"$new" | grep -q READY && { ok=1; break; }
    sleep 1
done
grep -i 'full.md\|codex' "$t/watch.log"
kill $watcher $fake
grep -ho '"pid":[0-9]*' "$t"/mh/agents/*/agent.json "$t/mh/codex/server.json" | cut -d: -f2 | sort -u | xargs -r kill 2> /dev/null
kill $service; sleep 1
[ -n "$ok" ] && { echo "passed: the agent went on as Claude and did its task"; rm -rf "$t"; exit; }
echo "FAILED: see $t"; exit 1
