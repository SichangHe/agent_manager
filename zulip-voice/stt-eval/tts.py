"""Speech of the human's own Zulip messages (what the human dictates), local only: plain-prose messages of one sender from a `fetch.py` dump of `../tts-roundtrip`,
spoken by Kokoro on the CPU (that harness's `load_speech`: the relay's TTS path), into `data/wav/tts/` (Kokoro's 24 kHz) and `data/tts.jsonl`. The reference is the message text, punctuation included.
usage: python -I tts.py RAW.json SENDER [--n 300] [--workers 8]   (python of the tts-roundtrip venv; run under cpu-run LOW)"""
import argparse, io, json, multiprocessing as mp, random, re, sys
from pathlib import Path
HERE = Path(__file__).parent
sys.path[:0] = [str(HERE), str(HERE.parent / "tts-roundtrip")]
from lib import DATA, HAN, lang_of, save, split_of


def worker(rows: list[dict]) -> list[dict]:
    import soundfile as sf
    from run import load_speech
    speech, _ = load_speech(2)
    out = []
    for r in rows:
        wav = speech.speak(r["ref"])
        if isinstance(wav, str):
            continue
        (DATA / r["wav"]).write_bytes(wav)
        out.append(dict(r, s=round(sf.info(io.BytesIO(wav)).duration, 2)))
    return out


if __name__ == "__main__":
    p = argparse.ArgumentParser(); p.add_argument("raw"); p.add_argument("sender"); p.add_argument("--n", type=int, default=300); p.add_argument("--workers", type=int, default=8)
    a = p.parse_args()
    # prose only: letters, Han and sentence punctuation, so that what is spoken is what is written
    texts = sorted({m["content"].strip() for m in json.load(open(a.raw)) if a.sender in m["sender"] and re.fullmatch(rf"[A-Za-z{HAN} ,.?!'，。？！、；：:;-]{{15,300}}", m["content"].strip())})
    random.Random(1).shuffle(texts)
    han = [t for t in texts if re.search(f"[{HAN}]", t)]
    texts = han + [t for t in texts if t not in han][: a.n - len(han)]
    (DATA / "wav" / "tts").mkdir(parents=True, exist_ok=True)
    rows = [{"id": f"tts-{i}", "set": "tts", "wav": f"wav/tts/tts-{i}.wav", "ref": t, "lang": lang_of(t), "split": split_of(t)} for i, t in enumerate(texts)]
    with mp.get_context("spawn").Pool(a.workers) as pool:
        done = [r for part in pool.map(worker, [rows[i :: a.workers] for i in range(a.workers)]) for r in part]
    save("tts.jsonl", sorted(done, key=lambda r: r["id"]))
    print(len(texts), "texts,", len(han), "with Han,", len(done), "spoken", file=sys.stderr)
