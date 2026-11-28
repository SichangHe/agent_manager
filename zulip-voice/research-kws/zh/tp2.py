import sys, json, glob
sys.path.insert(0,"/tmp/zhkws/work")
from lib import *
import cands2; ALL=cands2.ALL
CONFIGS=[(0.15,2.0)]
VOICES=["zf_xiaoxiao","zf_xiaobei","zf_xiaoni","zf_xiaoyi","zm_yunjian","zm_yunxi","zm_yunxia","zm_yunyang"]
def part(ci):
    thr,boost=CONFIGS[ci]; sp=spotter(ALL,thr,boost,f"tp2_{ci}")
    res={}   # word -> cond -> [hit, n]; plus cross
    cross={}
    for v in VOICES:
        for i,w in enumerate(ALL):
            x,sr=sf.read(f"/tmp/zhkws/raw2/{v}__{i:02d}.wav",dtype="float32")
            for c,y in conds(x,sr).items():
                h=set(live(sp,y)); d=res.setdefault(w,{}).setdefault(c,[0,0]); d[0]+= w in h; d[1]+=1
                for o in h-{w}: cross.setdefault(w,{}).setdefault(o,0); cross[w][o]+=1
    return f"{thr}/{boost}", {"tp":res,"cross":cross}
if __name__=="__main__":
    from multiprocessing import Pool
    with Pool(1) as p: out=dict(p.map(part,range(1)))
    json.dump(out,open("/tmp/zhkws/work/tp2.json","w"),ensure_ascii=False); print("DONE")
