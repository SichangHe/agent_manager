import sys, os
sys.path.insert(0, "/ssd1/sichangheagent/agent_managers/zulip-voice"); sys.path.insert(0,"/tmp/zhkws/work")
os.environ["CUDA_VISIBLE_DEVICES"] = ""
import numpy as np, soundfile as sf, torch, random
torch.set_num_threads(3)
from kokoro import KPipeline
import zh_g2p; zh_g2p.load()
p = KPipeline(lang_code="z", repo_id="hexgrad/Kokoro-82M", device="cpu"); p.g2p = zh_g2p.g2p
import cands, cands2
W = ["发射完毕","番茄","发送完毕","全部作废","整个作废","龙卷风","发布指令","下达指令","启动口令","听我号令","注意注意","土豆"]
sents=[l.split("\t")[2] for l in open("/tmp/zhkws/fleurs/test.tsv") if l.count("\t")>=3]
sents=[s for s in dict.fromkeys(sents) if 10<=len(s)<=30 and not any(c in s for c in "（(")]
random.Random(1).shuffle(sents); sents=sents[:12]
os.makedirs("/tmp/zhkws/ctx",exist_ok=True)
for v in ["zf_xiaoxiao","zm_yunxi","zf_xiaoyi"]:
    for wi,w in enumerate(W):
        for si,s in enumerate(sents):
            txt = s.rstrip("。！？，；") + "，" + w   # word at the end of an utterance
            a=[r.audio.numpy() for r in p(txt, voice=v) if r.audio is not None]
            sf.write(f"/tmp/zhkws/ctx/{v}__{wi:02d}_{si:02d}.wav", np.concatenate(a), 24000)
    print(v,flush=True)
