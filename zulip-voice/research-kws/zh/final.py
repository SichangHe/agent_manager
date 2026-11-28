import sys, json
sys.path.insert(0,"/tmp/zhkws/work")
from lib import *
import cands, cands2
VOICES=["zf_xiaoxiao","zf_xiaobei","zf_xiaoni","zf_xiaoyi","zm_yunjian","zm_yunxi","zm_yunxia","zm_yunyang"]
def path(v,w): 
    return f"/tmp/zhkws/raw/{v}__{cands.ALL.index(w):02d}.wav" if w in cands.ALL else f"/tmp/zhkws/raw2/{v}__{cands2.ALL.index(w):02d}.wav"
SETS={"A":["启动口令","发布指令","发射完毕","全部作废"],"B":["注意注意","土豆","番茄","龙卷风"]}
def run(name):
    ws=SETS[name]; sp=spotter(ws,0.15,2.0,"final"+name); out={}
    for v in VOICES:
        for w in ws:
            x,sr=sf.read(path(v,w),dtype="float32")
            for c,y in conds(x,sr).items():
                h=set(live(sp,y)); d=out.setdefault(w,[0,0,0]); d[0]+= w in h; d[1]+=1; d[2]+=len(h-{w})
    return name,out
if __name__=="__main__":
    from multiprocessing import Pool
    r=dict(run(n) for n in ["A","B"])
    json.dump(r,open("/tmp/zhkws/work/final.json","w"),ensure_ascii=False); print(json.dumps(r,ensure_ascii=False))
