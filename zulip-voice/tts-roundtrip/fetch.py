"""Read-only: messages of the given Zulip streams, newest first up to --max each, into OUT.json (local only, never committed).
usage: fetch.py OUT.json [--max 1500] STREAM..."""
import argparse, base64, configparser, json, os, sys, urllib.parse, urllib.request
p = argparse.ArgumentParser(); p.add_argument("out"); p.add_argument("streams", nargs="+"); p.add_argument("--max", type=int, default=1500)
args = p.parse_args()
c = configparser.ConfigParser(); c.read(os.path.expanduser("~/.config/zulip-voice/zuliprc"))
a = c["api"]; auth = base64.b64encode(f"{a['email']}:{a['key']}".encode()).decode()
def get(path, **q):
    r = urllib.request.Request(a["site"] + "/api/v1/" + path + "?" + urllib.parse.urlencode(q), headers={"Authorization": "Basic " + auth})
    return json.load(urllib.request.urlopen(r, timeout=60))
out = []
for stream in args.streams:
    got, anchor = [], "newest"
    while len(got) < args.max:
        r = get("messages", anchor=anchor, num_before=1000, num_after=0, include_anchor="false", narrow=json.dumps([{"operator": "stream", "operand": stream}]), apply_markdown="false")
        ms = r["messages"]
        if not ms: break
        got = ms + got; anchor = ms[0]["id"]
        if r.get("found_oldest"): break
    print(stream, len(got), file=sys.stderr)
    out += [{"id": m["id"], "stream": stream, "sender": m["sender_full_name"], "topic": m["subject"], "content": m["content"]} for m in got]
json.dump(out, open(args.out, "w"), ensure_ascii=False)
