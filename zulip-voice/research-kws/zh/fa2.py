import sys, json
sys.path.insert(0,"/tmp/zhkws/work")
from lib import *
import cands, cands2
W = cands.ALL + cands2.ALL   # all 31 candidate words at once (one spotter), threshold 0.15 boost 2 (most sensitive of the three configs)
src = sys.argv[1]; thr, boost = float(sys.argv[2]), float(sys.argv[3])
sp = spotter(W, thr, boost, "fa_all"+src.split("/")[-1][:-4]+sys.argv[2])
fa=np.load(src,mmap_mode="r"); hours=len(fa)/16000/3600; counts={}
for i in range(0,len(fa),16000*600):
    for k in live(sp,np.asarray(fa[i:i+16000*600])): counts[k]=counts.get(k,0)+1
json.dump({"src":src,"cfg":[thr,boost],"hours":hours,"counts":counts},open(f"/tmp/zhkws/work/fa_all_{src.split('/')[-1][:-4]}_{sys.argv[2]}_{sys.argv[3]}.json","w"),ensure_ascii=False); print("DONE",hours,counts)
