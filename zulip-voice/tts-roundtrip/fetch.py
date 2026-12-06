"""Read-only: newest messages of Zulip stream AMH into data/amh_raw.json (local only, never committed)."""
import configparser, json, sys, os, urllib.request, urllib.parse, base64
c = configparser.ConfigParser(); c.read(os.path.expanduser("~/.config/zulip-voice/zuliprc"))
a = c["api"]; auth = base64.b64encode(f"{a['email']}:{a['key']}".encode()).decode()
def get(path, **q):
    r = urllib.request.Request(a["site"] + "/api/v1/" + path + "?" + urllib.parse.urlencode(q), headers={"Authorization": "Basic " + auth})
    return json.load(urllib.request.urlopen(r, timeout=60))
streams = [s["name"] for s in get("streams")["streams"]]
print("streams:", len(streams), "AMH" in streams, file=sys.stderr)
out, anchor = [], "newest"
while len(out) < 1500:
    r = get("messages", anchor=anchor, num_before=500, num_after=0, narrow=json.dumps([{"operator": "stream", "operand": "AMH"}]), apply_markdown="false")
    ms = r["messages"]
    if not ms: break
    out = ms + out; anchor = ms[0]["id"] - 1 if False else ms[0]["id"]
    if r.get("found_oldest"): break
    anchor = ms[0]["id"] - 1
json.dump([{"id": m["id"], "sender": m["sender_full_name"], "topic": m["subject"], "content": m["content"]} for m in out], open("data/amh_raw.json", "w"))
print(len(out), "messages", file=sys.stderr)
