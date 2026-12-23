"""Run the shared speech-cleanup vectors through `speech_clean.py`, as the speech server calls the library; prints only failures.
`speech-clean-vectors.json` runs on the default config alone;
`speech-clean-user-vectors.json` runs with `wtts-clean-user-config.toml` overlaid. Also checks that edits to `$WTTS_CONFIG` apply without restart."""
import json
import os
import pathlib
import sys
import tempfile

import speech_clean

here = pathlib.Path(__file__).parent
os.environ["WTTS_CONFIG"] = "/nonexistent/wtts-config.toml"
default, user = speech_clean.Cleaner(), speech_clean.Cleaner((here / "wtts-clean-user-config.toml").read_text())
failed = False


def check(got, want, label):
    global failed
    if got != want:
        print(f"{label!r}: got {got!r}, want {want!r}")
        failed = True


for file, rules in [("speech-clean-vectors.json", default), ("speech-clean-user-vectors.json", user)]:
    for c in json.loads((here / file).read_text())["cases"]:
        check(rules.clean(c["in"]), c["out"], c["in"])

for c in json.loads((here / "pause-vectors.json").read_text())["cases"]:
    text, paragraph = speech_clean.split_paragraph_mark(c["in"])
    check(text, c["text"], f"pause text of {c['in']!r}")
    check(paragraph, c["paragraph"], f"pause paragraph of {c['in']!r}")
    check(speech_clean.ends_with_question(c["text"]), c["question"], f"pause question of {c['in']!r}")
check(default.split_questions("Is it? Yes. Why? 你好吗？好的。 Ok"), ["Is it?", "Yes. Why?", "你好吗？", "好的。 Ok"], "split_questions")
check((default.question_ms, default.paragraph_ms), (1500, 800), "pause defaults")
check((user.question_ms, user.paragraph_ms), (700, 0), "pause user overlay")

with tempfile.TemporaryDirectory() as d:
    path = pathlib.Path(d, "config.toml")
    os.environ["WTTS_CONFIG"] = str(path)
    check(speech_clean.clean("Wait... what"), "Wait, what", "reload: no file")
    for i, (text, want) in enumerate([('[clean]\nellipsis = " -- "\n', "Wait -- what"), ('[clean]\nellipsis = " ; "\n', "Wait ; what"), ("[clean\nbroken", "Wait, what")]):
        path.write_text(text)
        os.utime(path, ns=(10**18 + i, 10**18 + i))
        check(speech_clean.clean("Wait... what"), want, f"reload: {text!r}")
sys.exit(failed)
