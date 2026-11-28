import sys, json, glob
sys.path.insert(0,"/tmp/zhkws/work")
from lib import *
import cands, cands2
W = cands.ALL + cands2.ALL
CW = ["发射完毕","番茄","发送完毕","全部作废","整个作废","龙卷风","发布指令","下达指令","启动口令","听我号令","注意注意","土豆"]
sp = spotter(W, 0.15, 2.0, "ctx")
res = {}
for wi, w in enumerate(CW):
    for p in sorted(glob.glob(f"/tmp/zhkws/ctx/zf_xiaoxiao__{wi:02d}_*.wav")):
        x, sr = sf.read(p, dtype="float32"); y = ff(x, sr, "anull")
        y = np.concatenate([np.zeros(8000, dtype=np.float32), y, np.zeros(16000, dtype=np.float32)])
        h = set(live(sp, y)); d = res.setdefault(w, [0, 0, 0]); d[0] += w in h; d[1] += 1; d[2] += len(h - {w})
print(json.dumps(res, ensure_ascii=False)); json.dump(res, open("/tmp/zhkws/work/ctx.json", "w"), ensure_ascii=False)
