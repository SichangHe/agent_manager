#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["sherpa-onnx==2.0.4", "soundfile", "numpy"]
# ///
"""Keyword-spotter eval on the public keyword test set (local only, not CI).

Usage: research-kws/kws-testset-eval.py   (needs uv; or any python with sherpa-onnx, soundfile, numpy)
- downloads kws-testset-v1.tar.gz from the GitHub release `kws-testset-v1` once (cache: ~/.cache/kws-testset; NO_CACHE=1 refetches)
- fetches the spotter model (fetch-models.sh), reads the keyword lines and threshold from v2/kws.mjs
- replays each clip as the web app does (trig/keptclips_eval.py: 85 ms frames, the worker's hold AGC 0.3/12x (the primed stream gains from its own onset),
  continuous + onset-primed stream) and prints per keyword: hit rate, false-alarm clips, cross-fires
Test set: 646 kept clips whose transcript is only keywords/control phrases, or short non-speech/filler negatives
(labels.json: transcript from Qwen3-ASR, keywords, peak, rms, dur)."""
import json, os, re, subprocess, sys, tarfile, tempfile, urllib.request
H = os.path.dirname(os.path.abspath(__file__))
URL = "https://github.com/SichangHe/agent_manager/releases/download/kws-testset-v1/kws-testset-v1.tar.gz"
C = os.path.expanduser(os.environ.get("KWS_TESTSET_CACHE", "~/.cache/kws-testset"))
T = os.path.join(C, "kws-testset-v1")
if os.environ.get("NO_CACHE") == "1": subprocess.run(["rm", "-rf", T])
if not os.path.exists(os.path.join(T, "labels.json")):
    os.makedirs(C, exist_ok=True); tgz = os.path.join(C, "kws-testset-v1.tar.gz")
    print("downloading", URL, file=sys.stderr); urllib.request.urlretrieve(URL, tgz)
    with tarfile.open(tgz) as t: t.extractall(C, filter="data")
    os.remove(tgz)
subprocess.run(["bash", os.path.join(H, "fetch-models.sh")], check=True)
# keyword lines + threshold exactly as v2/kws.mjs builds them for English
src = open(os.path.join(H, "../v2/kws.mjs")).read()
bi = dict(re.findall(r"(\w+): '([^']+)'", re.search(r"const builtIn = \{([^}]*)\}", src).group(1)))
role = dict(re.findall(r"(\w+): '([A-Z]+)'", re.search(r"const ROLE_TAG = \{([^}]*)\}", src).group(1)))
thr = re.search(r"const THRESHOLD = ([\d.]+)", src).group(1)
work = tempfile.mkdtemp(prefix="kwsts-"); kw = os.path.join(work, "kw.txt"); out = os.path.join(work, "res.json")
open(kw, "w").write("".join(f"{bi[r]} @{role[r]}\n" for r in bi))
print(f"keywords (threshold {thr}):", open(kw).read().strip().replace("\n", " | "))
env = dict(os.environ, CLIPS=os.path.join(T, "clips"), AGC="hold", ONSET="app", ALT_GAIN="onset")
subprocess.run([sys.executable, os.path.join(H, "trig/keptclips_eval.py"), out, thr, "0.3", "12", kw], env=env, check=True)
R = {r["f"]: r for r in json.load(open(out))}
L = json.load(open(os.path.join(T, "labels.json")))["clips"]
TAGS = ["ATTENTION", "POTATO", "TOMATO", "TORNADO"]
neg_h = sum(c["dur"] for c in L if not c["keywords"]) / 3600
print(f"{len(L)} clips; {sum(not c['keywords'] for c in L)} keyword-free ({neg_h * 60:.1f} min)")
for tag in TAGS:
    fired = lambda c: any(h[0] == tag for h in R[os.path.basename(c["file"])]["hits"])
    pos = [c for c in L if tag in c["keywords"]]; neg = [c for c in L if not c["keywords"]]
    cross = [c for c in L if c["keywords"] and tag not in c["keywords"]]
    hit, fa, cf = sum(map(fired, pos)), sum(map(fired, neg)), sum(map(fired, cross))
    print(f"{tag:9} hit {hit:3}/{len(pos):3} ({100 * hit / max(1, len(pos)):3.0f}%)  false-alarm clips {fa:2}/{len(neg)}  cross-fires {cf:2}/{len(cross)}")
