"""Cheap-model judge for lines with a large diff. usage: judge.py out.jsonl judged.jsonl [--min-err 0.25] [--batch 25] [--model claude-haiku-5-5]
One `claude -p` call per batch with an empty CLAUDE_CONFIG_DIR (no global agent instructions). The judge sees the cleaned text TTS received,
what the STT heard, and the normalized diff; it returns per line: verdict real|stt_artifact|ok, category, and what it should say."""
import argparse, json, os, subprocess, sys, tempfile
PROMPT = """You judge a text-to-speech (TTS) round trip. For each item, "tts_input" is the text fed to TTS (Kokoro, voice af_heart), "heard" is a speech-to-text (Whisper small, int8) transcript of the audio, "ops" are word-level differences [expected, heard] after normalization.
Decide: "real" = TTS most likely pronounced it wrongly or skipped/garbled it; "stt_artifact" = TTS likely fine, STT mis-transcribed (homophones, number/format spelling, name spelling, hallucination); "ok" = acceptable difference.
Reply with ONLY a JSON array, one object per item: {"id":..., "verdict":"real|stt_artifact|ok", "category":"short snake_case problem class e.g. abbreviation, file_path, version_number, code_identifier, unit, date, symbol, number, url, hash, emoji, chinese, quote, other", "token":"the offending source token(s)", "should_say":"how a human would read the token aloud", "safe_rule":true|false (true if a simple regex rule on the text could fix it for all occurrences)}.
Items:
"""
p = argparse.ArgumentParser(); p.add_argument("inp"); p.add_argument("out")
p.add_argument("--min-err", type=float, default=0.25); p.add_argument("--batch", type=int, default=25); p.add_argument("--model", default="claude-haiku-5-5")
a = p.parse_args()
rows = [json.loads(l) for l in open(a.inp)]
bad = [r for r in rows if r.get("err", 0) >= a.min_err or "error" in r]
env = dict(os.environ, CLAUDE_CONFIG_DIR=tempfile.mkdtemp(prefix="empty-claude-"))
for k in ("ANTHROPIC_API_KEY",):  # keep auth env if present; an empty config dir has no login of its own
    pass
calls = 0
with open(a.out, "w") as f:
    for i in range(0, len(bad), a.batch):
        batch = bad[i:i + a.batch]
        items = [{"id": r["id"], "tts_input": r["clean"], "heard": r.get("heard", ""), "ops": r.get("ops", [])[:12]} for r in batch]
        res = subprocess.run(["claude", "-p", "--model", a.model], input=PROMPT + json.dumps(items, ensure_ascii=False), capture_output=True, text=True, env=env, timeout=600)
        calls += 1
        txt = res.stdout[res.stdout.find("["): res.stdout.rfind("]") + 1]
        try: verdicts = {v["id"]: v for v in json.loads(txt)}
        except Exception: print("bad judge reply", res.stdout[:200], res.stderr[:200], file=sys.stderr); verdicts = {}
        for r in batch: f.write(json.dumps(dict(r, judge=verdicts.get(r["id"])), ensure_ascii=False) + "\n")
print(f"{len(bad)} judged in {calls} calls", file=sys.stderr)
