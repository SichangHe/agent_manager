"""Real speech, there and back: starts `audio-service.py` (TTS, then STT, on the CPU), speaks lines, transcribes the audio and compares the words.
No screen, microphone or loudspeaker is used. Loads the real models (about 1 GB), so it runs in CI (`speech-server.yml`), not on the machines the voice app runs on.
usage: speech-server-test.py COMMAND...   the command that starts a server, e.g. `uv run audio-service.py`"""
import io
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
import wave

START_TIMEOUT_S = 600  # the first start downloads the model
LINES = [  # text sent, words that must be heard, in this order
    ("The build is green and all tests passed.", "build is green and all tests passed"),
    ("11 = 8 + 3", "11 equals 8 plus 3"),
    ("It costs $63.05 now.", "costs 63 .05 dollars now"),
]
NUMBERS = {"eleven": "11", "eight": "8", "three": "3", "+": " plus ", "=": " equals "}


def words(text: str) -> str:
    text = text.lower().replace("sixty-three point zero five", "63.05").replace("$63.05", "63.05 dollars")
    for spoken, written in NUMBERS.items():
        text = text.replace(spoken, written)
    return " ".join(re.sub(r"[^a-z0-9.]+", " ", text).replace("63.05", "63 .05").rstrip(". ").split())


def call(port: int, path: str, data: bytes | None = None) -> bytes:
    with urllib.request.urlopen(urllib.request.Request(f"http://127.0.0.1:{port}{path}", data=data), timeout=120) as response:
        return response.read()


class Server:
    """One worker of `kind`, ready when entered, stopped when left."""

    def __init__(self, kind: str, port: int):
        self.kind, self.port = kind, port

    def __enter__(self) -> "Server":
        env = {**os.environ, "VOICE_AUDIO_KIND": self.kind, "VOICE_AUDIO_PORT": str(self.port), "VOICE_DEVICE": "cpu", "WTTS_CONFIG": "/nonexistent"}
        self.process = subprocess.Popen(sys.argv[1:], env=env)
        started = time.monotonic()
        while True:
            try:
                print(self.kind, json.loads(call(self.port, "/health")), f"ready after {time.monotonic() - started:.0f} s", flush=True)
                return self
            except (urllib.error.URLError, ConnectionError):
                if self.process.poll() is not None or time.monotonic() - started > START_TIMEOUT_S:
                    self.process.kill()
                    sys.exit(f"the {self.kind} server did not start")
                time.sleep(1)

    def __exit__(self, *_) -> None:
        self.process.terminate()
        self.process.wait(30)


def main() -> None:
    clips = []
    with Server("tts", 18770) as tts:
        for text, want in LINES:
            started = time.monotonic()
            clip = call(tts.port, "/tts", json.dumps({"text": text}).encode())
            with wave.open(io.BytesIO(clip)) as wav:
                seconds = wav.getnframes() / wav.getframerate()
            print(f"spoke {text!r}: {seconds:.1f} s of audio in {time.monotonic() - started:.1f} s", flush=True)
            assert 0.5 < seconds < 20, "length of the audio"
            clips.append((text, want, clip))
    failed = []
    with Server("stt", 18771) as stt:
        for text, want, clip in clips:
            heard = json.loads(call(stt.port, "/stt", clip))["text"]
            print(f"heard {heard!r}", flush=True)
            if want not in words(heard):
                failed.append(f"{text!r}: heard {words(heard)!r}, want {want!r}")
    sys.exit("\n".join(failed) if failed else 0)


if __name__ == "__main__":
    main()
