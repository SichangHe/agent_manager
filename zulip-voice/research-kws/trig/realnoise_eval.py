"""Does a local denoiser in front of the on-device keyword spotter help on the human's REAL noise?
Usage (cwd = this dir, needs raw11/ Kokoro words): `../.venv/bin/python realnoise_eval.py NOISE_DIR OUT.json RNNOISE_SO`.
NOISE_DIR holds real noise-only wavs (private: never commit them). Outputs only aggregates.
Per denoiser (`none`, `rnnoise`, `afftdn`): keyword hit rate with the words mixed into the noise at SNR dB (speech RMS vs noise RMS),
false hits per hour on the noise alone, and denoiser CPU ms per audio second. The spotter and feeding are the app's (`cancelstudy10.live`)."""
import sys, json, glob, time, ctypes, subprocess, numpy as np, soundfile as sf
import cancelstudy10 as cs
PH = json.load(open("phrases11.json")); WORDS = ["attention", "tomato", "katana", "macaroni"]; SNRS = [0, 5, 10, 20]; FRAME = 480
noise_dir, out_path, so = sys.argv[1:4]
lib = ctypes.CDLL(so); lib.rnnoise_create.restype = ctypes.c_void_p; lib.rnnoise_create.argtypes = [ctypes.c_void_p]
lib.rnnoise_process_frame.restype = ctypes.c_float; lib.rnnoise_process_frame.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_float), ctypes.POINTER(ctypes.c_float)]
def resample(x, a, b):
    p = subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "f32le", "-ar", str(a), "-ac", "1", "-i", "pipe:0", "-ar", str(b), "-f", "f32le", "pipe:1"], input=x.astype(np.float32).tobytes(), capture_output=True, check=True)
    return np.frombuffer(p.stdout, np.float32)
def rnnoise(y):
    st = lib.rnnoise_create(None); x = resample(y, 16000, 48000) * 32768; x = np.pad(x, (0, -len(x) % FRAME)); out = np.empty_like(x)
    for i in range(0, len(x), FRAME):
        fi = np.ascontiguousarray(x[i:i + FRAME]); fo = np.empty(FRAME, np.float32)
        lib.rnnoise_process_frame(st, fo.ctypes.data_as(ctypes.POINTER(ctypes.c_float)), fi.ctypes.data_as(ctypes.POINTER(ctypes.c_float))); out[i:i + FRAME] = fo
    return resample(out / 32768, 48000, 16000)[:len(y)]
MODES = {"none": lambda y: y, "rnnoise": rnnoise, "afftdn": lambda y: cs.ff(y, 16000, "afftdn=nr=20:nf=-35:tn=1")}
sp = cs.spotter(WORDS, 0.15, 2.0, "rn"); rng = np.random.default_rng(5)
noises = []
for p in sorted(glob.glob(noise_dir + "/*.wav")):
    n, sr = sf.read(p, dtype="float32"); n = n if n.ndim == 1 else n[:, 0]; noises.append(cs.ff(n, sr, "anull"))
rms = lambda a: float(np.sqrt((a ** 2).mean())) + 1e-9
res = {m: {"hit": {}, "false_hits": 0, "noise_s": 0.0, "cpu_ms_per_s": 0.0} for m in MODES}
for m, f in MODES.items():
    cpu = 0.0; secs = 0.0
    for nz in noises:
        t0 = time.perf_counter(); y = f(nz); cpu += time.perf_counter() - t0; secs += len(nz) / 16000
        res[m]["false_hits"] += len(cs.live(sp, y)); res[m]["noise_s"] += len(nz) / 16000
    res[m]["cpu_ms_per_s"] = 1000 * cpu / max(secs, 1e-9)
    res[m]["false_hits_per_h"] = res[m]["false_hits"] / (res[m]["noise_s"] / 3600)
for v in cs.VOICES:
    for i, w in enumerate(WORDS):
        x, sr = sf.read(f"raw11/{v}__{PH.index(w):02d}.wav", dtype="float32"); x = cs.ff(x, sr, "anull")
        for snr in SNRS:
            nz = noises[int(rng.integers(len(noises)))]; n = 32000 + len(x) + 24000
            seg = np.resize(nz, n); seg = seg / rms(seg) * rms(x) / 10 ** (snr / 20)
            mix = seg.copy(); mix[32000:32000 + len(x)] += x
            for m, f in MODES.items():
                d = res[m]["hit"].setdefault(f"{w}|{snr}", [0, 0]); d[0] += w.upper() in {k.upper() for k in cs.live(sp, f(mix))}; d[1] += 1
for m in res:
    h = res[m]["hit"]; res[m]["hit_rate_by_snr"] = {s: sum(v[0] for k, v in h.items() if k.endswith(f"|{s}")) / sum(v[1] for k, v in h.items() if k.endswith(f"|{s}")) for s in SNRS}
json.dump({m: {k: v for k, v in r.items() if k != "hit"} for m, r in res.items()}, open(out_path, "w"), indent=1)
print(open(out_path).read())
