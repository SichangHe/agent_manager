import json, re, sys, numpy as np
L = {}
for l in open("/tmp/kwseval/labels.jsonl"):
    d = json.loads(l)
    try: L[d["f"]] = json.loads(d["r"]).get("text") or ""
    except Exception: pass
W = {"ATTENTION": r"\battention\b", "POTATO": r"\bpotato(e?s)?\b", "TOMATO": r"\btomato(e?s)?\b", "TORNADO": r"\btornado(e?s)?\b"}
def score(path, verbose=True):
    R = [r for r in json.load(open(path)) if r["f"] in L]
    pk = np.array([r["peak"] for r in R]); q = np.median(pk)
    out = {}
    for grp, sel in [("all", lambda r: True), ("quiet", lambda r: r["peak"] < q), ("loud", lambda r: r["peak"] >= q)]:
        rs = [r for r in R if sel(r)]
        for tag, rx in W.items():
            pos = [r for r in rs if re.search(rx, L[r["f"]], re.I)]
            neg = [r for r in rs if not re.search(rx, L[r["f"]], re.I)]
            hit = sum(any(h[0] == tag for h in r["hits"]) for r in pos)
            fa = sum(sum(h[0] == tag for h in r["hits"]) > 0 for r in neg)
            hrs = sum(r["dur"] for r in neg) / 3600
            # cross: fired on a clip that has another keyword but not this one
            cross = sum(any(h[0] == tag for h in r["hits"]) for r in neg if any(re.search(x, L[r["f"]], re.I) for t, x in W.items() if t != tag))
            out[(grp, tag)] = (hit, len(pos), fa, hrs, cross)
            if verbose: print(f"{grp:5} {tag:9} hit {hit:3}/{len(pos):3} ({100*hit/max(1,len(pos)):3.0f}%)  FA clips {fa:3} in {hrs:.2f} h ({fa/max(hrs,1e-9):5.1f}/h)  cross {cross}")
    return out
if __name__ == "__main__":
    for p in sys.argv[1:]: print("==", p); score(p)
