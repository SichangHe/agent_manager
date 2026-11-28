import sys, os
sys.path.insert(0, "/ssd1/sichangheagent/agent_managers/zulip-voice"); sys.path.insert(0, "/tmp/zhkws/work")
os.environ["CUDA_VISIBLE_DEVICES"] = ""
import numpy as np, soundfile as sf, torch
torch.set_num_threads(4)
from kokoro import KPipeline
import zh_g2p; zh_g2p.load()
from cands2 import ALL
p = KPipeline(lang_code="z", repo_id="hexgrad/Kokoro-82M", device="cpu"); p.g2p = zh_g2p.g2p
os.makedirs("/tmp/zhkws/raw2", exist_ok=True)
for v in ["zf_xiaoxiao","zf_xiaobei","zf_xiaoni","zf_xiaoyi","zm_yunjian","zm_yunxi","zm_yunxia","zm_yunyang"]:
    for i, w in enumerate(ALL):
        a = [r.audio.numpy() for r in p(w, voice=v) if r.audio is not None]
        sf.write(f"/tmp/zhkws/raw2/{v}__{i:02d}.wav", np.concatenate(a), 24000)
    print(v, flush=True)
