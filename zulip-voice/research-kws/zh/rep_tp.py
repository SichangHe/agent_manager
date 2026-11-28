import json,sys
sys.path.insert(0,"/tmp/zhkws/work"); from cands import ALL, ROLE
d=json.load(open("tp.json"))
for cfg,v in d.items():
    print("==",cfg); 
    for w in ALL:
        c=v["tp"][w]; tot=sum(x[0] for x in c.values()); n=sum(x[1] for x in c.values())
        clean=[c[k] for k in ("normal","fast","slow","quiet","pitchup","pitchdown")]; cl=sum(a for a,b in clean)/sum(b for a,b in clean)
        nz=[c[k] for k in c if k.startswith(("white","pink"))]; nzr=sum(a for a,b in nz)/sum(b for a,b in nz)
        w0=[c[k] for k in ("white0","pink0")]; 
        print(f"{ROLE[w]:8}{w:8} all {100*tot/n:5.1f}  clean6 {100*cl:5.1f}  noisy(0.03) {100*c['noisy'][0]/c['noisy'][1]:5.1f}  snr10/5/0 {100*nzr:5.1f}  cross {sum(v['cross'].get(w,{}).values())}")
