"""Run the shared speech-cleanup vectors through `speech_clean.clean`; prints only failures.
`speech-clean-vectors.json` (copy of works-tts `tests/clean-vectors.json`) runs on the default config alone;
`speech-clean-user-vectors.json` runs with `wtts-clean-user-config.toml` overlaid. Also checks that edits to `$WTTS_CONFIG` apply without restart."""
import json
import os
import pathlib
import sys
import tempfile
import tomllib

import speech_clean

here = pathlib.Path(__file__).parent
os.environ["WTTS_CONFIG"] = "/nonexistent/wtts-config.toml"
default = tomllib.loads(speech_clean.DEFAULT.read_text())
user = tomllib.loads((here / "wtts-clean-user-config.toml").read_text())
failed = False


def check(got, want, label):
    global failed
    if got != want:
        print(f"{label!r}: got {got!r}, want {want!r}")
        failed = True


for file, cfg in [("speech-clean-vectors.json", speech_clean.build_config([default])),
                  ("speech-clean-user-vectors.json", speech_clean.build_config([default, user]))]:
    for c in json.loads((here / file).read_text())["cases"]:
        check(speech_clean.clean(c["in"], cfg), c["out"], c["in"])

with tempfile.TemporaryDirectory() as d:
    path = pathlib.Path(d, "config.toml")
    os.environ["WTTS_CONFIG"] = str(path)
    check(speech_clean.clean("Wait... what"), "Wait, what", "reload: no file")
    for i, (text, want) in enumerate([('[clean]\nellipsis = " -- "\n', "Wait -- what"), ('[clean]\nellipsis = " ; "\n', "Wait ; what"), ("[clean\nbroken", "Wait, what")]):
        path.write_text(text)
        os.utime(path, ns=(10**18 + i, 10**18 + i))
        check(speech_clean.clean("Wait... what"), want, f"reload: {text!r}")
sys.exit(failed)
