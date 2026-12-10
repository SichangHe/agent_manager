"""Stratified sample of real read-aloud pieces (pieces.jsonl from extract.mjs): per language class, rare tricky tokens first.
usage: sample.py pieces.jsonl N_EN N_ZH N_MIXED > lines.jsonl   (each line: {id, msg, text, lang, tags, split})
`lang`: `en` (no Han), `mixed` (Han and a Latin word of 2+ letters), `zh` (other Han). `split`: `dev` or `test` by message, so the pieces of one message stay together."""
import json, random, re, sys, zlib
HAN = "㐀-鿿"
FEATURES = {
    "abbrev": r"\b(?:[A-Za-z]\.){2,}|\b(?:e\.g|i\.e|etc|vs|Ph\.?D|approx|Fig|No|Dr|Mr|Mrs|Prof|incl)\b",
    "path": r"[\w.~-]*/[\w./-]+|\\\w+",
    "file": r"\w\.(?:py|rs|js|mjs|ts|md|json|toml|sh|txt|yml|html|swift)\b",
    "ident": r"\b[a-z]+_[a-z_0-9]+\b|\b[a-z]+[A-Z][A-Za-z]+\b|--[a-z-]+",
    "number": r"\d",
    "decimal": r"\d\.\d",
    "percent": r"\d\s?%",
    "unit": r"\d\s?(?:ms|s|KB|MB|GB|TB|px|fps|FPS|x|k|M|G|h|min)\b",
    "range": r"\d\s?[-–]\s?\d",
    "version": r"\bv?\d+\.\d+(?:\.\d+)+",
    "date_time": r"\b\d{4}-\d\d-\d\d|\b\d{1,2}:\d\d|\b(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[a-z]*\.? \d",
    "acronym": r"\b[A-Z]{2,}[a-z]?\b",
    "mixedcase": r"\b[A-Z][a-z]+[A-Z]\w*",
    "symbol": r"[=<>+*&|#@$^~{}\[\]()]",
    "quote": r"[\"“”‘’']|^quote: | unquote$",
    "table": r"^(?:Table start|Row \d+)\.$",
    "emoji": r"[\U0001F300-\U0001FAFF☀-➿]",
    "url": r"\blink\b|\w+\.(?:com|org|io|dev)\b",
    "hash": r"\b(?=[0-9a-f]*\d)(?=[0-9a-f]*[a-f])[0-9a-f]{7,40}\b",
}
quota_of = dict(zip(("en", "zh", "mixed"), map(int, sys.argv[2:5])))
random.seed(1)
seen, by_lang = set(), {k: [] for k in quota_of}
for r in map(json.loads, open(sys.argv[1])):
    t = r["text"].replace(" ", "").strip()
    if 3 <= len(t) <= 400 and t not in seen:
        seen.add(t)
        lang = "en" if not re.search(f"[{HAN}]", t) else "mixed" if re.search(r"[A-Za-z]{2,}", t) else "zh"
        by_lang[lang].append(dict(r, text=t, lang=lang, tags=[k for k, p in FEATURES.items() if re.search(p, t)]))
picked = []
for lang, rows in by_lang.items():
    n, got, ids = quota_of[lang], [], set()
    by = {k: [r for r in rows if k in r["tags"]] for k in FEATURES}
    per = max(8, n // (len(by) + 1))
    for k, rs in sorted(by.items(), key=lambda kv: len(kv[1])):   # rarest feature first
        random.shuffle(rs)
        have = sum(k in p["tags"] for p in got)
        for r in rs:
            if have >= per or len(got) >= n: break
            if r["text"] not in ids: ids.add(r["text"]); got.append(r); have += 1
    rest = [r for r in rows if r["text"] not in ids]; random.shuffle(rest)
    picked += got + rest[: max(0, n - len(got))]
    print(lang, len(rows), {k: len(v) for k, v in by.items() if v}, file=sys.stderr)
for i, r in enumerate(picked):
    split = "test" if zlib.crc32(str(r["msg"]).encode()) % 2 else "dev"
    print(json.dumps({"id": i, "msg": r["msg"], "text": r["text"], "lang": r["lang"], "tags": r["tags"], "split": split}, ensure_ascii=False))
