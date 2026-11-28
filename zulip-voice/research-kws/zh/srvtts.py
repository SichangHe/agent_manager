import urllib.request, json, sys
sys.path.insert(0,"/tmp/zhkws/work")
from cands import ALL
for i,w in enumerate(ALL):
    r=urllib.request.Request("http://127.0.0.1:8770/tts",data=json.dumps({"text":w}).encode(),headers={"Content-Type":"application/json"})
    open(f"/tmp/zhkws/raw/srv__{i:02d}.wav","wb").write(urllib.request.urlopen(r,timeout=60).read())
