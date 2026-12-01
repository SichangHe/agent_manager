"""Run the shared speech-cleanup vectors (`speech-clean-vectors.json`, copy of works-tts `tests/clean-vectors.json`) through `speech_clean.clean`; prints only failures."""
import json
import pathlib
import sys

import speech_clean

here = pathlib.Path(__file__).parent
bad = [c for c in json.loads((here / "speech-clean-vectors.json").read_text())["cases"] if speech_clean.clean(c["in"]) != c["out"]]
for c in bad:
    print(f"{c['in']!r}: got {speech_clean.clean(c['in'])!r}, want {c['out']!r}")
sys.exit(bool(bad))
