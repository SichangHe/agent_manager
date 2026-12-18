# Labels the kept clips with the local STT worker (private output, outside git).
import os, json, sys, urllib.request
D = os.path.expanduser("~/.local/state/zulip-voice/relay/keep/clips"); out = "/tmp/kwseval/labels.jsonl"   # private transcripts: outside git
done = set()
if os.path.exists(out): done = {json.loads(l)["f"] for l in open(out)}
with open(out, "a") as fo:
    for f in sorted(os.listdir(D)):
        if f in done: continue
        b = open(os.path.join(D, f), "rb").read()
        try:
            r = urllib.request.urlopen(urllib.request.Request("http://127.0.0.1:8771/stt", data=b, headers={"X-Lang": "en"}), timeout=60).read().decode()
        except Exception as e: r = json.dumps({"error": str(e)})
        fo.write(json.dumps({"f": f, "r": r}) + "\n"); fo.flush()
