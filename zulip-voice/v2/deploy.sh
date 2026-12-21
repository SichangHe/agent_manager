#!/usr/bin/env bash
# The only way to publish the web app (🧑 "Make sure this mechanically can never happen again", after a blank page on 2026-11-28).
# 1. refuses if any tracked file the bundle reads has uncommitted changes (v2/ and service/text.mjs, which v2/text.mjs links to)
# 2. by default, checks that the GitHub workflow `web-tests` passed for the exact commit (unit + scenarios in Chromium, WebKit, Firefox; waits if it runs),
#    then builds from a clean worktree of that commit. --local-tests runs unit.mjs and the scenarios here instead (the old behavior; heavy)
# 3. loads the bundle locally in Chromium, WebKit and Firefox: any page error or a missing sign-in screen stops here
# 4. publishes to the Pages repo, waits until version.txt serves the new hash, checks the live page the same way
# DEPLOY_DRY=1 stops after step 3
# 5. if the live check fails, reverts the Pages repo to the previous commit and exits 1
set -euo pipefail
LOCAL=; if [ "${1:-}" = --local-tests ]; then LOCAL=1; shift; fi
R=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)/zulip-voice
cd "$R"
dirty=$(git status --porcelain -- v2 service/text.mjs | grep -v '^??' || true)
if [ -n "$dirty" ]; then echo "deploy: uncommitted changes, commit them first:"; echo "$dirty"; exit 1; fi
untracked=$(git status --porcelain -- v2 service/text.mjs | grep '^??' | grep -E '\.(mjs|js|css|html)$' || true)
if [ -n "$untracked" ]; then echo "deploy: untracked source files, commit or delete them first:"; echo "$untracked"; exit 1; fi
SHA=$(git rev-parse "${DEPLOY_REF:-HEAD}")
if [ -z "$LOCAL" ]; then
  echo "deploy: waiting for the web-tests run of $SHA on GitHub (--local-tests skips this)"
  for _ in $(seq 120); do
    runs=$(gh run list -R SichangHe/agent_manager -w web-tests --commit "$SHA" --json status,conclusion,databaseId --jq '.[] | "\(.status) \(.conclusion) \(.databaseId)"') || { echo "deploy: gh run list failed"; exit 1; }
    [ -z "$runs" ] && { echo "deploy: no web-tests run for $SHA: push the commit (a commit touching nothing under zulip-voice/ has no run: 'gh workflow run web-tests --ref main'), or use --local-tests"; exit 1; }
    grep -q '^completed success' <<<"$runs" && break
    grep -qv '^completed' <<<"$runs" || break   # all finished, none passed
    sleep 15
  done
  id=$(grep '^completed success' <<<"$runs" | head -1 | awk '{print $3}')
  [ -n "$id" ] || { echo "deploy: web-tests did not pass for $SHA (still running or failed):"; echo "$runs"; exit 1; }
  # the workflow's jobs: unit plus one scenarios job per browser, all must have succeeded
  jobs=$(gh run view "$id" -R SichangHe/agent_manager --json jobs --jq '.jobs[] | "\(.name) \(.conclusion)"')
  for j in unit "scenarios (chromium)" "scenarios (webkit)" "scenarios (firefox)"; do
    grep -qxF "$j success" <<<"$jobs" || { echo "deploy: web-tests job '$j' did not succeed for $SHA"; echo "$jobs"; exit 1; }
  done
  echo "deploy: web-tests passed in all three browsers for $SHA (run $id)"
fi
W=$(mktemp -d /tmp/zv-deploy.XXXX); trap 'git -C "$R" worktree remove --force "$W/wt" 2>/dev/null; rm -rf "$W"; kill ${SRV:-} 2>/dev/null || true' EXIT
git worktree add -q "$W/wt" "${DEPLOY_REF:-HEAD}"   # DEPLOY_REF: build another commit (tests)
ln -s "$R/v2/node_modules" "$W/wt/zulip-voice/v2/node_modules"
for m in "$R"/research-kws/sherpa-onnx-kws-*; do [ -e "$W/wt/zulip-voice/research-kws/$(basename "$m")" ] || ln -s "$m" "$W/wt/zulip-voice/research-kws/"; done
cd "$W/wt/zulip-voice/v2"
node build.mjs "$W/build" >/dev/null   # first: it builds the Rust core that the unit tests load
if [ -n "$LOCAL" ]; then
  node test/unit.mjs
  for B in chromium webkit firefox; do BROWSER=$B DIST="$W/build" node "$W/wt/zulip-voice/v2/test/scenarios.mjs" || { echo "deploy: a regression scenario fails in $B; nothing published"; exit 1; }; done
fi
V=$(cat "$W/build/version.txt")
PORT=$((20000 + RANDOM % 20000))
python3 -m http.server "$PORT" --bind 127.0.0.1 --directory "$W/build" >/dev/null 2>&1 & SRV=$!
sleep 1
node "$R/v2/test/live-check.mjs" "http://127.0.0.1:$PORT/" || { echo "deploy: the bundle fails in a browser; nothing published"; exit 1; }
kill $SRV; SRV=
if [ -n "${DEPLOY_DRY:-}" ]; then echo "deploy: dry run, bundle v2.0-$V checked, not published"; exit 0; fi
git clone -q git@github.com:sichangheagentvoicechat/sichangheagentvoicechat.github.io.git "$W/p"
cd "$W/p"; PREV=$(git rev-parse HEAD)
# 🧑 2026-12-20 "some way for the user to. Switch back to an earlier version ... very easy too. Like perhaps, like a picker.": the build being replaced
# moves to v/<version>/ (its keyword-model folder stays at the root, shared), the newest KEEP_OLD are kept, and versions.json lists them for the picker.
# An old build polls its own v/<version>/version.txt, so it never swaps itself to the newest.
KEEP_OLD=10
OLDV=$(cat version.txt 2>/dev/null || true)
rm -rf "$W/keep"; mkdir -p "$W/keep/v"; [ -d v ] && cp -r v/. "$W/keep/v/"; for k in kws-*; do [ -d "$k" ] && cp -r "$k" "$W/keep/"; done
if [ -n "$OLDV" ] && [ ! -d "$W/keep/v/$OLDV" ]; then
  mkdir -p "$W/keep/v/$OLDV"
  for f in *; do case $f in v|kws-*|versions.json) ;; *) cp -r "$f" "$W/keep/v/$OLDV/" ;; esac; done
  sed -i.bak 's#\./kws-\([0-9a-f]*\)/#../../kws-\1/#g; s#\([^./]\)kws-\([0-9a-f]\{10\}\)/#\1../../kws-\2/#g' "$W/keep/v/$OLDV/index.html" "$W/keep/v/$OLDV/kws.mjs" && rm -f "$W/keep/v/$OLDV/"*.bak
  date -u +%FT%TZ > "$W/keep/v/$OLDV/replaced_at.txt"
fi
git rm -rq . ; cp -r "$W/build/." . ; mkdir -p v && cp -r "$W/keep/v/." v/
# the newest KEEP_OLD old builds stay; a keyword-model folder stays while any kept build uses it
if [ -d v ]; then for d in $(for x in v/*; do echo "$(cat "$x/replaced_at.txt" 2>/dev/null) $(basename "$x")"; done | sort -r | tail -n +$((KEEP_OLD + 1)) | cut -d" " -f2); do rm -rf "v/$d"; done; fi
for k in "$W/keep"/kws-*; do [ -d "$k" ] || continue; n=$(basename "$k"); [ -d "$n" ] || ! grep -rqs "$n" v || cp -r "$k" "$n"; done
node -e 'const fs=require("fs");const d=fs.existsSync("v")?fs.readdirSync("v"):[];const l=d.map(v=>({v,replaced:(fs.existsSync(`v/${v}/replaced_at.txt`)?fs.readFileSync(`v/${v}/replaced_at.txt`,"utf8").trim():"")})).sort((a,b)=>b.replaced.localeCompare(a.replaced));fs.writeFileSync("versions.json",JSON.stringify(l)+"\n")'
git add -A
git commit -qm "v2.0-$V: ${1:-deploy} (source $(git -C "$R" rev-parse --short HEAD))"
git push -q
for _ in $(seq 60); do [ "$(curl -s "https://sichangheagentvoicechat.github.io/version.txt?r=$RANDOM")" = "$V" ] && break; sleep 10; done
if node "$R/v2/test/live-check.mjs"; then echo "deploy: v2.0-$V live and checked"; exit 0; fi
echo "deploy: live check failed; rolling back to $PREV"
git revert --no-edit HEAD >/dev/null; git push -q
exit 1
