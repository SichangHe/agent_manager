"""Stratified sample of real read-aloud pieces (data/pieces.jsonl from extract.mjs) so rare tricky tokens are well covered.
usage: sample.py pieces.jsonl N > lines.jsonl   (each line: {id, text, lang, tags})"""
import json, random, re, sys
HAN = "㐀-鿿"
FEATURES = {
    "han": rf"[{HAN}]",
    "abbrev": r"\b(?:[A-Za-z]\.){2,}|\b(?:e\.g|i\.e|etc|vs|Ph\.?D|approx|Fig|No|Dr|Mr|Mrs|Prof)\b",
    "path": r"[\w.~-]*/[\w./-]+|\\\w+",
    "file": r"\w\.(?:py|rs|js|mjs|ts|md|json|toml|sh|txt|yml|html|swift)\b",
    "ident": r"\b[a-z]+_[a-z_0-9]+\b|\b[a-z]+[A-Z][A-Za-z]+\b|--[a-z-]+",
    "number": r"\d",
    "decimal": r"\d\.\d",
    "percent": r"\d\s?%",
    "unit": r"\d\s?(?:ms|s|KB|MB|GB|TB|px|fps|FPS|x|k|M|G|h|min)\b",
    "version": r"\bv?\d+\.\d+(?:\.\d+)+",
    "date_time": r"\b\d{4}-\d\d-\d\d|\b\d{1,2}:\d\d|\b(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[a-z]*\.? \d",
    "acronym": r"\b[A-Z]{2,}[a-z]?\b",
    "mixedcase": r"\b[A-Z][a-z]+[A-Z]\w*",
    "symbol": r"[=<>+*&|#@$^~{}\[\]()]",
    "quote": r"[\"“”‘’']",
    "emoji": r"[\U0001F300-\U0001FAFF☀-➿]",
    "url": r"\blink\b|\w+\.(?:com|org|io|dev)\b",
    "hash": r"\b[0-9a-f]{7,40}\b",
}
rows = [json.loads(l) for l in open(sys.argv[1])]
n = int(sys.argv[2]); random.seed(1)
seen, uniq = set(), []
for r in rows:
    t = re.sub(r" ", "", r["text"]).strip()
    if 3 <= len(t) <= 400 and t not in seen:
        seen.add(t); r["text"] = t; r["tags"] = [k for k, p in FEATURES.items() if re.search(p, t)]; uniq.append(r)
by = {k: [r for r in uniq if k in r["tags"]] for k in FEATURES}
by["plain"] = [r for r in uniq if not r["tags"]]
picked, ids = [], set()
quota = max(8, n // (len(by) + 1))
for k, rs in sorted(by.items(), key=lambda kv: len(kv[1])):   # rarest feature first
    random.shuffle(rs)
    got = sum(1 for p in picked if k in p["tags"] or (k == "plain" and not p["tags"]))
    for r in rs:
        if got >= quota: break
        if r["text"] not in ids: ids.add(r["text"]); picked.append(r); got += 1
rest = [r for r in uniq if r["text"] not in ids]; random.shuffle(rest)
picked += rest[: max(0, n - len(picked))]
for i, r in enumerate(picked[:n]):
    han = len(re.findall(f"[{HAN}]", r["text"]))
    print(json.dumps({"id": i, "msg": r["msg"], "text": r["text"], "lang": "zh" if han else "en", "tags": r["tags"]}, ensure_ascii=False))
print({k: len(v) for k, v in by.items()}, file=sys.stderr)
