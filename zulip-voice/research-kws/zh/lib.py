import sys, subprocess, numpy as np, soundfile as sf, sherpa_onnx
sys.path.insert(0, "/tmp/zhkws/work")
from tok import tokenize, M
from cands import ALL
rng = np.random.default_rng(7)
def ff(x, sr, af):
    p = subprocess.run(["ffmpeg","-nostdin","-v","error","-f","f32le","-ar",str(sr),"-ac","1","-i","pipe:0","-af",af,"-ar","16000","-f","f32le","pipe:1"],input=x.astype(np.float32).tobytes(),capture_output=True); return np.frombuffer(p.stdout,dtype=np.float32)
def spotter(words, thr, boost, tag, thr_each=None):
    toks = tokenize(words)
    lines=[f"{t} {(':%s ' % boost) if boost else ''}@{w}" for t,w in zip(toks,words)]
    open(f"/tmp/zhkws/work/kw_{tag}.txt","w").write("\n".join(lines)+"\n"); c="chunk-16-left-64.int8.onnx"
    return sherpa_onnx.KeywordSpotter(tokens=f"{M}/tokens.txt",encoder=f"{M}/encoder-epoch-12-avg-2-{c}",decoder=f"{M}/decoder-epoch-12-avg-2-{c}",joiner=f"{M}/joiner-epoch-12-avg-2-{c}",keywords_file=f"/tmp/zhkws/work/kw_{tag}.txt",keywords_threshold=thr,keywords_score=1.0,num_threads=1,provider="cpu")
def agc(x, st):
    out=[]
    for i in range(0,len(x),683):
        c=x[i:i+683]; st[0]=max(np.abs(c).max() if len(c) else 0, st[0]*0.9985); g=max(1,min(12,0.3/max(st[0],0.01))); out.append(np.clip(c*g,-1,1))
    return np.concatenate(out)
def live(sp, y, prime=True):
    """Like the app: AGC, continuous stream, plus a stream primed from each energy onset for 4 s (v2/kws.mjs restart). Returns tags heard."""
    y = agc(y, [0.0]); heard = []; main = sp.create_stream(); alt = None; altend = -1; fl = 1600
    e = [np.sqrt((y[i:i+fl]**2).mean()) for i in range(0, len(y)-fl, fl)]
    quiet = 0; onsets=set()
    for k, v in enumerate(e):
        if v > 0.02 and quiet >= 7: onsets.add((k+2)*fl)
        quiet = 0 if v > 0.02 else quiet + 1
    def pump(st, chunk):
        st.accept_waveform(16000, chunk)
        while sp.is_ready(st):
            sp.decode_stream(st); r = sp.get_result(st)
            if r: heard.append(r); sp.reset_stream(st)
    for i in range(0, len(y), fl):
        chunk = y[i:i+fl]
        if prime and i in onsets: alt = sp.create_stream(); altend = i + 64000; pump(alt, y[max(0, i-9600):i+fl])
        elif alt is not None and i < altend: pump(alt, chunk)
        pump(main, chunk)
    main.accept_waveform(16000, np.zeros(8000, dtype=np.float32)); main.input_finished()
    while sp.is_ready(main):
        sp.decode_stream(main); r = sp.get_result(main)
        if r: heard.append(r)
    return heard
def noise(n, kind):
    w = rng.standard_normal(n)
    if kind == "pink":
        f = np.fft.rfft(w); f /= np.sqrt(np.maximum(np.arange(len(f)),1)); w = np.fft.irfft(f, n)
    return (w/ w.std()).astype(np.float32)
def conds(x, sr):
    lead = (rng.standard_normal(32000)*0.002).astype(np.float32); trail = (rng.standard_normal(24000)*0.002).astype(np.float32)
    def mk(w): return np.concatenate([lead, w, trail])
    b = ff(x, sr, "anull"); rms = float(np.sqrt((b**2).mean()))
    out = {"normal": mk(b), "fast": mk(ff(x,sr,"atempo=1.4")), "slow": mk(ff(x,sr,"atempo=0.8")), "quiet": mk(b*0.1), "noisy": mk(b)+(rng.standard_normal(32000+len(b)+24000)*0.03).astype(np.float32), "pitchup": mk(ff(x,sr,"asetrate=%d,atempo=%.4f"%(int(sr*1.15),1/1.15))), "pitchdown": mk(ff(x,sr,"asetrate=%d,atempo=%.4f"%(int(sr*0.87),1/0.87)))}
    for kind in ("white","pink"):
        for snr in (10,5,0):
            m = mk(b); out[f"{kind}{snr}"] = m + noise(len(m), kind) * rms * 10**(-snr/20)
    return out
