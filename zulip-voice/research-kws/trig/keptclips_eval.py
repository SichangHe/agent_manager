"""Replays kept clips through the app's spotter setup (AGC, continuous stream + onset-primed stream). Usage: ev.py OUT.json THRESH AGC_TARGET AGC_MAXGAIN KWFILE. Env CLIPS overrides the clip directory. Writes per-clip tag lists."""
import sys, os, json, numpy as np, soundfile as sf, sherpa_onnx
from multiprocessing import Pool
M = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01")
D = os.environ.get("CLIPS") or os.path.expanduser("~/.local/state/zulip-voice/relay/keep/clips")
out, thr, tgt, mg = sys.argv[1], float(sys.argv[2]), float(sys.argv[3]), float(sys.argv[4])
kwf = sys.argv[5]
FR = 1365; MODE = os.environ.get("AGC", "step"); SCALE = float(os.environ.get("SCALE", "1")); WARM = os.environ.get("WARM") == "1"
LEVEL = float(os.environ.get("LEVEL", "0")); PRE = float(os.environ.get("PRE", "0")); GAP = float(os.environ.get("GAP", "1"))   # PRE: the AGC peak left by earlier loud input (echo, loud speech) GAP s before the clip
ONSET = os.environ.get("ONSET", ""); ALT_GAIN = os.environ.get("ALT_GAIN", "")   # "app": onset as recorder.mjs (raw rms over max(0.004, 2.5x floor) for 60 ms); ALT_GAIN=onset: the primed stream's gain from the onset's own peak
def mk():
    c = "chunk-16-left-64.int8.onnx"
    return sherpa_onnx.KeywordSpotter(tokens=f"{M}/tokens.txt", encoder=f"{M}/encoder-epoch-12-avg-2-{c}", decoder=f"{M}/decoder-epoch-12-avg-2-{c}", joiner=f"{M}/joiner-epoch-12-avg-2-{c}", keywords_file=kwf, keywords_threshold=thr, keywords_score=1.0, max_active_paths=4, num_trailing_blanks=1, num_threads=1, provider="cpu")
sp = None
def run(f):
    global sp
    if sp is None: sp = mk()
    x, sr = sf.read(os.path.join(D, f), dtype="float32")
    if x.ndim > 1: x = x[:, 0]
    # pad 1 s of near silence before (the live stream has been running) and 0.5 s after
    x = x * SCALE; rng = np.random.default_rng(len(f))
    if LEVEL: x = x * (LEVEL / max(float(np.abs(x).max()), 1e-6))   # the clip's peak set to LEVEL (the real mic level; the recorder normalised it)
    x = np.concatenate([np.zeros(int(16000 * GAP), np.float32), x, np.zeros(8000, np.float32)]); x = x + (rng.standard_normal(len(x)) * 0.0005).astype(np.float32)
    peak = float(np.abs(x).max()) if WARM else PRE; ys = []; gprev = mg; raws = []
    for i in range(0, len(x), FR):
        c = x[i:i+FR]; cp = float(np.abs(c).max()) if len(c) else 0; raws.append(c)
        if MODE == "hold": peak = cp if cp > peak else (peak * 0.9985 if cp > 0.25 * peak else peak)   # decays only while speech goes on
        else: peak = max(cp, peak * 0.9985)
        g = max(1, min(mg, tgt / max(peak, 0.01)))
        if MODE == "ramp": ramp = np.linspace(gprev, g, len(c), endpoint=False, dtype=np.float32) if len(c) else c; ys.append(np.clip(c * ramp, -1, 1))
        else: ys.append(np.clip(c * g, -1, 1))
        gprev = g
    hits = []
    def pump(st, chunk, t, who):
        st.accept_waveform(16000, chunk)
        while sp.is_ready(st):
            sp.decode_stream(st); r = sp.get_result(st)
            if r: hits.append((r, round(t, 2), who)); sp.reset_stream(st)
    main = sp.create_stream(); alt = None; altend = 0; quiet = 0; pos = 0; ring = np.zeros(0, np.float32); rawring = np.zeros(0, np.float32); floor = 0.0; apeak = 0.0
    for c, r in zip(ys, raws):
        rms = float(np.sqrt((c ** 2).mean())) if len(c) else 0; rrms = float(np.sqrt((r ** 2).mean())) if len(r) else 0
        ring = np.concatenate([ring, c])[-16000:]; rawring = np.concatenate([rawring, r])[-16000:]
        t = pos / 16000; pos += len(c)
        if ONSET == "app": sp_ = rrms > max(0.004, 2.5 * floor); onset = sp_ and quiet >= 1; floor = floor if sp_ else floor * 0.98 + rrms * 0.02
        else: sp_ = rms > 0.02; onset = sp_ and quiet >= 5
        if onset:   # speech onset after a pause: primed restart (0.6 s preroll), 4 s
            alt = sp.create_stream(); altend = pos + 64000
            if ALT_GAIN == "onset":   # the primed stream's own gain, from the peak of the speech so far (not the peak earlier, louder input left)
                pre = rawring[-(9600 + len(c)):]; apeak = float(np.abs(pre).max()); ga = max(1, min(mg, tgt / max(apeak, 0.01))); pump(alt, np.clip(pre * ga, -1, 1), t, "alt")
            else: pump(alt, ring[-(9600 + len(c)):], t, "alt")
        elif alt is not None and pos <= altend:
            if ALT_GAIN == "onset": apeak = max(apeak, float(np.abs(r).max()) if len(r) else 0); pump(alt, np.clip(r * max(1, min(mg, tgt / max(apeak, 0.01))), -1, 1), t, "alt")
            else: pump(alt, c, t, "alt")
        quiet = 0 if sp_ else quiet + 1
        pump(main, c, t, "main")
    return f, hits, len(x) / 16000 - 1.5, float(np.abs(x).max()), float(np.sqrt((x ** 2).mean()))
if __name__ == "__main__":
    fs = sorted(os.listdir(D))
    with Pool(int(os.environ.get("J", "6"))) as p: res = p.map(run, fs, chunksize=8)
    json.dump([{"f": f, "hits": h, "dur": d, "peak": pk, "rms": r} for f, h, d, pk, r in res], open(out, "w"))
