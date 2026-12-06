"""Round trip: line -> speech_clean -> Kokoro (CPU, the audio-service.py `Speech.speak` path) -> WAV -> faster-whisper (int8, CPU) -> normalized diff.
usage: run.py lines.jsonl out.jsonl [--workers 4] [--threads 3] [--model small] [--wav-dir DIR]
Input line: {"id", "text", "lang"?: "en"|"zh", "expected"?: spoken form}. Output adds clean, heard, norm_expected, norm_heard, err (WER, CER for zh), ops (diff), tts_s, stt_s.
Each worker loads Kokoro + Whisper once and keeps them warm for its shard. Run under cpu-run LOW; never starts the zulip-voice services."""
import argparse, difflib, importlib.util, io, json, multiprocessing as mp, os, re, sys, time
ZV = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ZV)
HAN = "㐀-鿿"

def normalize(text, lang):
    if lang == "zh":
        t = re.sub(rf"([{HAN}])", r" \1 ", text.lower())   # Han characters one by one, Latin words and digits as words
        return " ".join(re.sub(r"[^\w ]+", " ", t).split())
    from whisper_normalizer.english import EnglishTextNormalizer
    global _norm
    try: _norm
    except NameError: _norm = EnglishTextNormalizer()
    t = re.sub(r"[-_/]", " ", text)
    return _norm(t)

def edit_ops(ref, hyp):
    r, h = ref.split(), hyp.split()
    sm = difflib.SequenceMatcher(None, r, h, autojunk=False)
    ops, errs = [], 0
    for tag, i1, i2, j1, j2 in sm.get_opcodes():
        if tag != "equal":
            ops.append([" ".join(r[i1:i2]), " ".join(h[j1:j2])]); errs += max(i2 - i1, j2 - j1)
    return errs / max(1, len(r)), ops

def load_speech(threads):
    import torch
    torch.set_num_threads(threads)
    spec = importlib.util.spec_from_file_location("audio_service", os.path.join(ZV, "audio-service.py"))
    mod = importlib.util.module_from_spec(spec); spec.loader.exec_module(mod)   # imports only; Speech.__init__ (GPU/KWS) is not run
    s = object.__new__(mod.Speech)
    from kokoro import KPipeline
    s.tts = KPipeline(lang_code="a", repo_id="hexgrad/Kokoro-82M", device="cpu")
    s.tts_zh = KPipeline(lang_code="z", repo_id="hexgrad/Kokoro-82M", device="cpu", model=s.tts.model)
    if mod.ZH_G2P == "fix":
        mod.zh_g2p.load(); s.tts_zh.g2p = mod.zh_g2p.g2p
    return s, mod

def worker(args):
    shard, a = args
    os.environ["WTTS_CONFIG"] = "/nonexistent"   # default rules only, so results do not depend on a user's config
    import numpy as np, soundfile as sf
    from faster_whisper import WhisperModel
    speech, mod = load_speech(a.threads)
    stt = WhisperModel(a.model, device="cpu", compute_type="int8", cpu_threads=a.threads)
    out = []
    for row in shard:
        cleaned = mod.speech_clean.clean(mod.speech_clean.split_paragraph_mark(row["text"])[0])
        t0 = time.time(); wav = speech.speak(row["text"]); t1 = time.time()
        rec = dict(row, clean=cleaned)
        if isinstance(wav, str):
            rec.update(error=wav)
        else:
            if a.wav_dir: open(os.path.join(a.wav_dir, f"{row['id']}.wav"), "wb").write(wav)
            audio, sr = sf.read(io.BytesIO(wav), dtype="float32")
            lang = row.get("lang") or ("zh" if re.search(f"[{HAN}]", cleaned) else "en")
            segs, _ = stt.transcribe(audio, language=lang, beam_size=1, vad_filter=False, condition_on_previous_text=False)
            heard = " ".join(s.text.strip() for s in segs).strip(); t2 = time.time()
            ref = normalize(row.get("expected") or cleaned, lang); hyp = normalize(heard, lang)
            err, ops = edit_ops(ref, hyp)
            rec.update(heard=heard, norm_expected=ref, norm_heard=hyp, err=round(err, 3), ops=ops, audio_s=round(len(audio) / sr, 2), tts_s=round(t1 - t0, 2), stt_s=round(t2 - t1, 2))
        out.append(rec)
    return out

if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("lines"); p.add_argument("out")
    p.add_argument("--workers", type=int, default=4); p.add_argument("--threads", type=int, default=3)
    p.add_argument("--model", default="small"); p.add_argument("--wav-dir")
    a = p.parse_args()
    if a.wav_dir: os.makedirs(a.wav_dir, exist_ok=True)
    rows = [json.loads(l) for l in open(a.lines) if l.strip()]
    shards = [rows[i::a.workers] for i in range(a.workers)]
    t0 = time.time()
    with mp.get_context("spawn").Pool(a.workers) as pool:
        results = [r for part in pool.map(worker, [(s, a) for s in shards if s]) for r in part]
    results.sort(key=lambda r: r["id"])
    with open(a.out, "w") as f:
        for r in results: f.write(json.dumps(r, ensure_ascii=False) + "\n")
    ok = [r for r in results if "err" in r]
    print(f"{len(results)} lines, {len(ok)} ok, mean err {sum(r['err'] for r in ok) / max(1, len(ok)):.3f}, wall {time.time() - t0:.0f}s", file=sys.stderr)
