"""Public speech into `data/wav/SET/` (16 kHz mono) and `data/public.jsonl`: ASCEND test (Mandarin-English code-switching, each utterance labelled zh, en or mixed),
LibriSpeech test-clean (English, no punctuation) and FLEURS test of cmn_hans_cn (Mandarin) and en_us (English), both with punctuation; all but ASCEND sampled.
usage: python -I fetch.py [--n 300]   (python of a venv with huggingface_hub, pyarrow, soundfile, librosa)"""
import argparse, io, random, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent))
import librosa, pyarrow.parquet as pq, soundfile as sf
from huggingface_hub import hf_hub_download
from lib import DATA, lang_of, save, split_of

p = argparse.ArgumentParser(); p.add_argument("--n", type=int, default=300)
args = p.parse_args()
SETS = {   # set: (repo, file, text column, id column, language column)
    "ascend": ("CAiRE/ASCEND", "main/test-00000-of-00001.parquet", "transcription", "id", "language"),
    "libri": ("openslr/librispeech_asr", "clean/test/0000.parquet", "text", "id", None),
    "fleurs_zh": ("google/fleurs", "parquet-data/cmn_hans_cn/test-00000-of-00001.parquet", "raw_transcription", "id", None),
    "fleurs_en": ("google/fleurs", "parquet-data/en_us/test-00000-of-00001.parquet", "raw_transcription", "id", None),
}
rows = []
for name, (repo, file, text_col, id_col, lang_col) in SETS.items():
    table = pq.read_table(hf_hub_download(repo, file, repo_type="dataset", local_dir=DATA / "dl" / name)).to_pylist()
    if name != "ascend":
        random.Random(1).shuffle(table); table = table[: args.n]
    out = DATA / "wav" / name; out.mkdir(parents=True, exist_ok=True)
    for i, r in enumerate(table):
        key = f"{name}-{r[id_col]}-{i}"
        samples, rate = sf.read(io.BytesIO(r["audio"]["bytes"]), dtype="float32", always_2d=True)
        samples = librosa.resample(samples.mean(axis=1), orig_sr=rate, target_sr=16000) if rate != 16000 else samples.mean(axis=1)
        sf.write(out / f"{key}.wav", samples, 16000, subtype="PCM_16")
        ref = r[text_col].strip()
        rows.append({"id": key, "set": name, "wav": f"wav/{name}/{key}.wav", "ref": ref, "lang": r[lang_col] if lang_col else lang_of(ref), "split": split_of(key), "s": round(len(samples) / 16000, 2)})
    print(name, len(table), file=sys.stderr)
save("public.jsonl", rows)
