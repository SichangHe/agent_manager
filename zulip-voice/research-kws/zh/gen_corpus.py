import sys, os, time
sys.path.insert(0, "/ssd1/sichangheagent/agent_managers/zulip-voice")
os.environ["CUDA_VISIBLE_DEVICES"] = ""
import numpy as np, torch
torch.set_num_threads(4)
from kokoro import KPipeline
import zh_g2p; zh_g2p.load()
p = KPipeline(lang_code="z", repo_id="hexgrad/Kokoro-82M", device="cpu"); p.g2p = zh_g2p.g2p
sents = list(dict.fromkeys(l.split("\t")[3] if False else l.split("\t")[2] for l in open("/tmp/zhkws/fleurs/train.tsv") if l.count("\t")>=3))
sents = sents[:int(sys.argv[2])]
voice = sys.argv[1]; out = []; t0 = time.time(); gap = np.zeros(9600, dtype=np.float32); secs = 0
for i, s in enumerate(sents):
    try: a = [r.audio.numpy() for r in p(s, voice=voice) if r.audio is not None]
    except Exception as e: continue
    if not a: continue
    x = np.concatenate(a + [gap]); out.append(x); secs += len(x)/24000
    if i % 100 == 0: print(i, round(secs/3600,2), "h audio in", round(time.time()-t0), "s", flush=True)
y = np.concatenate(out)
import subprocess
r = subprocess.run(["ffmpeg","-nostdin","-v","error","-f","f32le","-ar","24000","-ac","1","-i","pipe:0","-ar","16000","-f","f32le","pipe:1"],input=y.tobytes(),capture_output=True)
np.save(f"/tmp/zhkws/fa_tts_{voice}.npy", np.frombuffer(r.stdout, dtype=np.float32)); print("DONE", secs/3600, "h")
