#!/usr/bin/env python3
"""A background clip never holds up another in `mac-speech.py stt`, and is not run at all by a wstt that lacks `--background` (it would run as a normal job).
A stand-in `wstt`; no models, no audio tools. Prints only failures."""
import importlib.util, os, pathlib, sys, tempfile, threading, time

spec = importlib.util.spec_from_file_location("mac_speech", pathlib.Path(__file__).with_name("mac-speech.py"))
m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
failed = []


def check(name, got, want):
    if got != want:
        failed.append(name); print(f"FAIL {name}: got {got!r}, want {want!r}")


with tempfile.TemporaryDirectory() as d:
    m.BIN = pathlib.Path(d)
    ran = m.BIN / "ran"
    stt = object.__new__(m.Stt); stt.lock = threading.Lock()

    def install(usage):
        ran.write_text("")
        wstt = m.BIN / "wstt"
        wstt.write_text(f'#!/bin/sh\n[ "$1" = help ] && {{ echo "{usage}"; exit; }}\necho "$*" >> "{ran}"\ncase "$*" in *--background*) sleep 1.5; echo behind ;; *) echo "language English<asr_text>front" ;; esac\n')
        wstt.chmod(0o755)

    install("transcribe FILE [--background]")
    out = []
    behind = threading.Thread(target=lambda: out.append(stt.transcribe_background("a.wav", "en"))); behind.start(); time.sleep(0.3)
    t = time.monotonic(); check("text", stt.transcribe_file("b.wav"), "front")
    check("a clip does not wait for a background one", time.monotonic() - t < 1 and behind.is_alive(), True)
    behind.join(); check("background text", out, ["behind"])
    with stt.lock: check("a background clip needs no lock", stt.transcribe_background("a.wav"), "behind")
    install("transcribe FILE")
    check("an older wstt", (stt.transcribe_background("a.wav"), ran.read_text()), ("", ""))
sys.exit(bool(failed))
