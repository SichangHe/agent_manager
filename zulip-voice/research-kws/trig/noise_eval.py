"""Control words in real noise, with and without a denoiser in front of the app's spotter. usage: noise_eval.py pos|neg OUT.json DATA_DIR TRIG_DIR KWFILE JOBS
pos: MSWC words (Common Voice speakers) in DEMAND places at several SNRs and levels; neg: LibriSpeech in the same noise, and the noise alone. The mix is the same for every variant."""
import sys, os, glob, json, time, zlib, numpy as np, soundfile as sf, soxr, sherpa_onnx
from multiprocessing import Pool
mode, out, D, TRIG, KWF, J = sys.argv[1:7]
os.environ.update(AGC="hold", ONSET="app", ALT_GAIN="onset", GAP="0")
src = open(f"{TRIG}/keptclips_eval.py").read(); argv = sys.argv
sys.argv = ["x", "none", "0.25", "0.3", "12", KWF]; H = {"__name__": "h", "__file__": f"{TRIG}/keptclips_eval.py"}; exec(compile(src, "h", "exec"), H); sys.argv = argv
class Read:   # the harness reads its audio through soundfile: here it gets the array being tested
    x = None
    def read(self, *_a, **_k): return Read.x, 16000
H["sf"] = Read(); DN = {}
VAR = ["none", "gtcrn", "dpdf2", "dpdf8", "rnnoise"]
def denoise(v, x):
    if v == "none": return x
    if v == "rnnoise":
        from pyrnnoise.rnnoise import create, destroy, process_mono_frame
        y = (np.clip(soxr.resample(x, 16000, 48000), -1, 1) * 32767).astype(np.int16); y = np.pad(y, (0, -len(y) % 480)); st = create(); z = []
        for i in range(0, len(y), 480): z.append(np.asarray(process_mono_frame(st, y[i:i+480])[0]))
        destroy(st); return soxr.resample(np.concatenate(z).astype(np.float32) / 32768, 48000, 16000)[:len(x)]
    if v not in DN:
        so = sherpa_onnx; m = f"{D}/models/"
        mc = so.OfflineSpeechDenoiserModelConfig(gtcrn=so.OfflineSpeechDenoiserGtcrnModelConfig(model=m + "gtcrn_simple.onnx"), num_threads=1) if v == "gtcrn" else so.OfflineSpeechDenoiserModelConfig(dpdfnet=so.OfflineSpeechDenoiserDpdfNetModelConfig(model=m + f"dpdfnet{v[4:]}.onnx"), num_threads=1)
        DN[v] = so.OfflineSpeechDenoiser(so.OfflineSpeechDenoiserConfig(model=mc))
    r = DN[v].run(x, 16000); y = np.asarray(r.samples, np.float32); assert r.sample_rate == 16000
    return y[:len(x)] if len(y) >= len(x) else np.pad(y, (0, len(x) - len(y)))
def rd(f):
    x, sr = sf.read(f, dtype="float32"); x = x[:, 0] if x.ndim > 1 else x
    return x if sr == 16000 else soxr.resample(x, sr, 16000)
NOISE = {}
def noise(place, n, rng):
    if place not in NOISE: NOISE[place] = rd(f"{D}/demand/{place}/ch01.wav")
    a = NOISE[place]; i = rng.integers(0, len(a) - n); return a[i:i+n]
active = lambda x: float(np.sqrt(np.mean(np.sort(x ** 2)[len(x) // 2:])))   # level of the louder half: the speech
def job(a):
    tag, f, place, snr, level = a; rng = np.random.default_rng(zlib.crc32(repr(a).encode()))
    if f: x = np.concatenate(([np.zeros(24000, np.float32)] if tag != "SPEECH" else []) + [rd(f)] + [np.zeros(8000, np.float32)])
    else: x = np.zeros(60 * 16000, np.float32)
    lv = active(x[24000:-8000] if tag != "SPEECH" else x) if f else 1
    if f: x = x * (level / max(1e-6, float(np.abs(x).max())))
    if place:
        n = noise(place, len(x), rng); nr = float(np.sqrt((n ** 2).mean()))
        x = x + n * ((active(x[24000:-8000] if tag != "SPEECH" else x) * 10 ** (-snr / 20) if f else level) / max(nr, 1e-6))
    x = np.clip(x, -1, 1).astype(np.float32); res = {}
    for v in VAR:
        t = time.process_time(); y = denoise(v, x); dt = time.process_time() - t; Read.x = y
        res[v] = [sorted({h[0] for h in H["run"]("x")[1]}), round(dt / (len(x) / 16000), 4)]
    return [tag, place, snr, level, len(x) / 16000, res]
PL = sorted(os.listdir(f"{D}/demand"))
if __name__ == "__main__":
    jobs = []; r = np.random.default_rng(7)
    if mode == "neg": VAR.remove("dpdf8")   # 0.4 s of work per second of audio on a server core: too slow for a phone, kept for the words only as an upper bound
    if mode == "pos":
        for w in ["attention", "potato", "tomato", "tornado"]:
            fs = sorted(glob.glob(f"{D}/words/{w}/*")); fs = [fs[i] for i in r.permutation(len(fs))[:90]]
            for k, f in enumerate(fs):
                for snr, level in [(None, .2), (None, .02), (10, .2), (5, .2), (0, .2), (5, .02)]: jobs.append((w.upper(), f, None if snr is None else PL[k % len(PL)], snr, level))
    else:
        fs = sorted(glob.glob(f"{D}/libri/x/LibriSpeech/test-clean/*/*/*.flac")); fs = [fs[i] for i in r.permutation(len(fs))[:900]]
        for k, f in enumerate(fs): jobs += [("SPEECH", f, None, None, .2), ("SPEECH", f, PL[k % len(PL)], 5, .2)]
        jobs += [("NOISE", None, p, 0, l) for p in PL for l in (.005, .03, .1) for _ in range(1)]
    r.shuffle(jobs := [list(j) for j in jobs]) if False else None
    if J == "0": print(job(tuple(jobs[2]))); sys.exit()
    with Pool(int(J)) as p: res = p.map(job, [tuple(j) for j in jobs], chunksize=4)
    json.dump(res, open(out, "w"))
