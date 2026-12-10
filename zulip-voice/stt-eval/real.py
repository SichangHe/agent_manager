"""The human's real speech, local only: transcripts the two paths produced (a relay `client.log`: nvim `stream: utterance N ended` and web `vc heard` lines) into `data/real_text.jsonl`,
and kept recordings (`data/m1/clips/*.wav`) into `data/real.jsonl`. `data/real_lang.json` ({clip id: en|zh|mixed|none}, labelled by hand) gives a recording its language.
usage: python -I real.py"""
import json, re, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent))
import soundfile as sf
from lib import DATA, save, split_of


def unquote(s: str) -> str:
    return re.sub(r"\\u\{([0-9a-f]+)\}", lambda m: chr(int(m[1], 16)), s).replace('\\"', '"').replace("\\n", " ").replace("\\\\", "\\")


rows, seen = [], set()
for line in (DATA / "m1" / "client.log").open(errors="replace"):
    for path, kind, pattern in (("nvim", "final", r'stream: utterance \d+ ended: "(.*)"$'), ("nvim", "partial", r'stream: partial ".*" -> utterance \d+ "(.*)"$'), ("web", "final", r'vc +heard "(.*)" \(speech \d+ms')):
        if (m := re.search(pattern, line.rstrip("\n"))) and (text := unquote(m[1]).strip()) and (path, kind, text) not in seen:
            seen.add((path, kind, text))
            rows.append({"id": f"{path}-{kind}-{len(rows)}", "path": path, "kind": kind, "text": text, "split": split_of(text)})
save("real_text.jsonl", rows)
print({(p, k): sum(1 for r in rows if (r["path"], r["kind"]) == (p, k)) for p, k in {(r["path"], r["kind"]) for r in rows}}, file=sys.stderr)
labels = json.loads(p.read_text()) if (p := DATA / "real_lang.json").exists() else {}
clips = [{"id": f"real-{w.stem[-8:]}", "set": "real", "wav": f"m1/clips/{w.name}", "lang": labels.get(f"real-{w.stem[-8:]}"), "split": split_of(w.stem), "s": round(sf.info(w).duration, 2)} for w in sorted((DATA / "m1" / "clips").glob("*.wav"))]
save("real.jsonl", clips)
print("clips", len(clips), "labelled", sum(1 for c in clips if c["lang"]), file=sys.stderr)
