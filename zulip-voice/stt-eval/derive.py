"""Clips cut from the other sets into `data/wav/derived/` and `data/derived.jsonl`, to reproduce how the two paths feed the model:
- `partial`: the first 1.5 s, 3 s, 4.5 s of an utterance: what `wstt record` decodes while the human still speaks (a partial about every 1.5 s);
- `fragment`: 0.25 to 0.6 s out of the middle of English speech: a cut-off word, like the end word after the spotter cut the clip;
- `noise`: 0.5 to 3 s of the noise files given with --noise: no speech at all;
- `piece`: an utterance of 6 s or more cut in two at its quietest moment near the middle, as the recorders cut a reply at a pause; both halves are decoded alone and joined again when scored.
usage: python -I derive.py [--noise WAV ...]"""
import argparse, random, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent))
import librosa, numpy as np, soundfile as sf
from lib import DATA, load, save

p = argparse.ArgumentParser(); p.add_argument("--noise", nargs="*", default=[])
args = p.parse_args()
rng = random.Random(1)
out_dir = DATA / "wav" / "derived"; out_dir.mkdir(parents=True, exist_ok=True)
items = [r for f in ("public.jsonl", "real.jsonl", "tts.jsonl") for r in load(f)]
rows = []


def add(key: str, kind: str, samples: np.ndarray, parent: dict | None, **more) -> None:
    sf.write(out_dir / f"{key}.wav", samples, 16000, subtype="PCM_16")
    rows.append({"id": key, "set": kind, "wav": f"wav/derived/{key}.wav", "lang": parent["lang"] if parent else "none", "split": parent["split"] if parent else "test", "s": round(len(samples) / 16000, 2), **({"parent": parent["id"]} if parent else {}), **more})


def audio(r: dict) -> np.ndarray:
    return librosa.load(DATA / r["wav"], sr=16000, mono=True)[0]


by_kind: dict[tuple[str, str], list[dict]] = {}
for r in items:
    by_kind.setdefault((r["set"], r["lang"]), []).append(r)
for (name, lang), group in sorted(by_kind.items(), key=str):
    rng.shuffle(group)
    for r in [g for g in group if g["s"] >= 3][:60]:
        a = audio(r)
        for k in (1, 2, 3):
            if k * 1.5 < r["s"] - 0.5:
                add(f"{r['id']}@{k}", "partial", a[: int(k * 24000)], r)
    if (name, lang) == ("libri", "en"):
        for r in group[:150]:
            a = audio(r)
            n = int(rng.uniform(0.25, 0.6) * 16000); start = rng.randrange(len(a) // 4, len(a) * 3 // 4)
            add(f"{r['id']}~", "fragment", a[start : start + n], r)
    if name in ("tts", "fleurs_zh", "fleurs_en"):
        for r in [g for g in group if g["s"] >= 6][:80]:
            a = audio(r)
            frame = 3200   # 200 ms
            lo, hi = len(a) // 3, len(a) * 2 // 3
            cut = min(range(lo, hi, 800), key=lambda i: float(np.abs(a[i : i + frame]).mean())) + frame // 2
            add(f"{r['id']}#a", "piece", a[:cut], r, part=0)
            add(f"{r['id']}#b", "piece", a[cut:], r, part=1)
for path in args.noise:
    a = librosa.load(path, sr=16000, mono=True)[0]
    for i in range(10):
        n = int(rng.uniform(0.5, 3) * 16000); start = rng.randrange(0, max(1, len(a) - n))
        add(f"noise-{Path(path).stem}-{i}", "noise", a[start : start + n] * rng.choice((0.05, 0.3, 1.0)), None)
save("derived.jsonl", rows)
print({k: sum(1 for r in rows if r["set"] == k) for k in ("partial", "fragment", "noise", "piece")}, file=sys.stderr)
