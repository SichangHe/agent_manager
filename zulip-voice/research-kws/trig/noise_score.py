import json,sys,os,collections as C
D=os.path.expanduser("~/.cache/kws-noise/")
def pct(a,b): return f"{100*a/max(1,b):5.1f}"
if os.path.exists(D+"pos.json"):
    R=json.load(open(D+"pos.json")); V=list(R[0][5]); print("words, hit % (gained/lost against none)"); 
    g=C.defaultdict(list)
    for r in R:
        g[("ALL",str(r[2]),r[3])].append(r); g[(r[0],"all noise" if r[2] is not None else "clean",r[3])].append(r)
        if r[2] is not None: g[("ALL","any noise",r[3])].append(r); g[(r[1],"noise",.2 if r[3]==.2 else r[3])].append(r)
    for k in sorted(g,key=str):
        q=g[k]; h={v:[r[0] in r[5][v][0] for r in q] for v in V}
        print(f"{k[0]:10}{k[1]:>10} lvl {k[2]:<5} n={len(q):4}", *(f"{v} {pct(sum(h[v]),len(q))}"+("" if v=="none" else f" (+{sum(b and not a for a,b in zip(h['none'],h[v]))}/-{sum(a and not b for a,b in zip(h['none'],h[v]))})") for v in V), sep="  ")
    print("wrong word fired:", {v:sum(any(t!=r[0] for t in r[5][v][0]) for r in R) for v in V})
    print("either none or v:", {v:pct(sum(r[0] in r[5]["none"][0]+r[5][v][0] for r in R if r[2] is not None),sum(r[2] is not None for r in R)) for v in V})
    print("work per second of audio:", {v:round(sum(r[5][v][1] for r in R)/len(R),3) for v in V})
if os.path.exists(D+"neg.json"):
    R=json.load(open(D+"neg.json")); V=list(R[0][5]); g=C.defaultdict(list)
    for r in R: g[(r[0],str(r[2]),r[3] if r[0]=="NOISE" else 0)].append(r)
    for k,q in sorted(g.items(),key=str): print(k,f"{sum(r[4] for r in q)/3600:.2f} h", {v:dict(C.Counter(t for r in q for t in r[5][v][0])) for v in V})
