"""Rank judged problems: usage report.py judged.jsonl  (prints category, count, example token -> should_say; no message text beyond the offending token)."""
import collections, json, sys
rows = [json.loads(l) for l in open(sys.argv[1])]
real = [r for r in rows if (r.get("judge") or {}).get("verdict") == "real"]
print(f"judged {len(rows)}, real {len(real)}, stt_artifact {sum((r.get('judge') or {}).get('verdict') == 'stt_artifact' for r in rows)}")
by = collections.defaultdict(list)
for r in real: by[r["judge"].get("category", "other")].append(r["judge"])
for cat, js in sorted(by.items(), key=lambda kv: -len(kv[1])):
    print(f"{len(js):3d} {cat}  safe_rule={sum(bool(j.get('safe_rule')) for j in js)}")
    for j in js[:4]: print(f"      {j.get('token')!r} -> {j.get('should_say')!r}")
