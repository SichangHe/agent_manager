#!/usr/bin/env python3
"""Rules for workflows and the voice service's source that no running test sees. Each keeps out a fault that came up before (zulip-voice/pitfalls.md).
usage: scripts/check-rules.py    (from anywhere; needs PyYAML; reads only files known to Git, takes under 1 s)
Every rule is first tried on a sample with its fault, so a rule that stopped working fails too."""
import re, subprocess, sys
from pathlib import Path
import yaml

ROOT = Path(__file__).resolve().parent.parent


def workflow(text):
    """What is wrong with one workflow."""
    d = yaml.safe_load(text)
    on = d.get(True, d.get("on"))
    push = on.get("push") if isinstance(on, dict) else None
    if push and "paths" in push and not {"branches", "branches-ignore"} & set(push):
        yield "push with `paths` but no `branches` also runs for every tag"

    def shell(x):
        return (((x.get("defaults") or {}).get("run")) or {}).get("shell")

    for name, job in d["jobs"].items():
        for step in job.get("steps", []):
            piped = "|" in step.get("run", "").replace("||", "")
            if piped and not (step.get("shell") or shell(job) or shell(d)):
                yield f"job {name}: a pipe without `shell: bash`: GitHub's own default has no pipefail, so a failing test before the pipe passes"
            if "actions/download-artifact" in step.get("uses", "") and not {"name", "pattern"} & set(step.get("with") or {}):
                yield f"job {name}: download-artifact without `name` or `pattern` also takes the logs of a failed attempt"


PRIVATE = [r"/(home|Users)/(?!user\b|runner\b|you\b|someone\b)[a-z]", r"/ssd\d/", r"/mnt/", "🧑 *20\\d\\d"]


def private(line):
    """Whether a line of the public voice service names a folder of a real account or holds a dated quote."""
    return any(re.search(p, line) for p in PRIVATE)


JOB = "jobs: {a: {steps: [%s]}}"
BAD = ["on: {push: {paths: [x]}}\n" + JOB % "", "on: push\n" + JOB % "{run: 'test | tee log'}", "on: push\n" + JOB % "{uses: actions/download-artifact@v4, with: {path: dist}}"]
GOOD = "on: {push: {paths: [x], branches: [main]}}\ndefaults: {run: {shell: bash}}\n" + JOB % "{run: 'a | b || c'}, {uses: actions/download-artifact@v4, with: {pattern: 'x-*'}}"


def main():
    wrong = [f"the rules no longer find: {b}" for b in BAD if len(list(workflow(b))) != 1] + [f"the rules refuse: {w}" for w in workflow(GOOD)]
    wrong += [f"the rules no longer find: {b}" for b in ("# /ho" "me/somebody/x", "// 🧑 " '2026 "too slow"') if not private(b)]
    files = subprocess.run(["git", "ls-files"], cwd=ROOT, check=True, capture_output=True, text=True).stdout.splitlines()
    flows = [f for f in files if f.startswith(".github/workflows/")]
    if not flows:
        wrong.append("no workflows found")
    for f in flows:
        wrong += [f"{f}: {w}" for w in workflow((ROOT / f).read_text())]
    for f in files:
        if f.startswith("zulip-voice/") and re.search(r"\.(mjs|js|py|rs|md|sh|lua|html|toml|json)$", f) and (ROOT / f).stat().st_size < 2_000_000:
            for n, line in enumerate((ROOT / f).read_text(errors="replace").splitlines(), 1):
                if private(line):
                    wrong.append(f"{f}:{n}: a folder of a real account or a dated quote; this repository is public")
    print("\n".join(wrong) or "rules ok")
    return bool(wrong)


sys.exit(main())
