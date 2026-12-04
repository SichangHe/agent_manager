"""TTS parity: renders the same inputs on two loopback workers (old audio-service.py on 8780, live worker on 8770); prints duration, gaps over 80 ms, tail silence, RMS. (authored by agents)"""
import json, urllib.request, io, sys
import numpy as np, soundfile as sf
INPUTS = [
 "我们今天用 Kokoro 模型测试了延迟。",
 "这个 relay 现在跑在 M1 上，不在 exxact 上了。",
 "结果是 6.0% 的提升，比上周快了 3 倍。",
 "你觉得这个方案还行吗？",
 "The test took 68.4 FPS at 14x14px, about 5s per run.",
 "Is the latency acceptable? I think so.",
 "第一段结束。 ",
 "他说 \"this is fine\" 然后就走了……",
 "银行行长说，行人还要注意安全。",
 "Version 2.3 vs 2.4: the new one uses A/B testing… Really?",
]
def get(port, text):
    r = urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{port}/tts", json.dumps({"text": text}).encode(), {"Content-Type": "application/json"}), timeout=60)
    a, sr = sf.read(io.BytesIO(r.read()), dtype="float32")
    return a if a.ndim == 1 else a[:, 0], sr
def gaps(a, sr, min_ms=80):
    w = sr // 100; e = np.array([np.abs(a[i:i+w]).max() for i in range(0, len(a) - w, w)]) > 0.01
    out, run = [], 0
    for i, q in enumerate(e):
        if not q: run += 1
        else:
            if run * 10 >= min_ms and i - run > 0: out.append(run * 10)
            run = 0
    return out, run * 10
def lufs_ish(a): return round(20 * np.log10(np.sqrt(np.mean(a**2)) + 1e-9), 1)
for t in INPUTS:
    print("IN:", t.replace(" ", "¶"))
    for name, port in (("old", 8780), ("new", 8770)):
        a, sr = get(port, t); g, tail = gaps(a, sr)
        print(f"  {name}: dur={len(a)/sr:.2f}s gaps_ms={g} tail_ms={tail} rms_dB={lufs_ish(a)}")
