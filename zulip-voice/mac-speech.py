#!/usr/bin/env python3
"""Speech worker for Apple Silicon Macs with the HTTP API of audio-service.py, backed by wtts (TTS) and wstt (STT).
(authored by agents)

Usage: mac-speech.py tts|stt  (port: $VOICE_AUDIO_PORT, default 8770 for tts, 8771 for stt). `stt` needs numpy and faster-whisper (its Silero VAD), and sherpa-onnx for keywords:
run it with the TTS environment's Python.
"""
from __future__ import annotations
import json, os, re, shutil, subprocess, sys, tempfile, threading, time, urllib.parse, wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

BIN = Path.home() / ".local/bin"
FFMPEG = shutil.which("ffmpeg") or "/opt/homebrew/bin/ffmpeg"
MAX_AUDIO_BYTES = 100 * 1024 * 1024
MAX_AUDIO_S = 120


class Tts:
    """One warm `wtts --lines` process; each request is one line, answered by a WAV path."""
    kind, device, model = "tts", "mlx", "Kokoro-82M"

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.dir = Path(tempfile.mkdtemp(prefix="mac-speech-tts-"))
        self.proc = None
        self.start()

    def start(self) -> None:
        self.proc = subprocess.Popen([str(BIN / "wtts"), "--lines", str(self.dir)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
        while (line := self.proc.stdout.readline()) and line.strip() != "ready":
            pass
        if self.proc.poll() is not None:
            raise RuntimeError("wtts exited")

    def speak(self, text: str) -> bytes | str:
        line = " ".join(text.replace("\r", "\n").split("\n")).strip(" \t")  # a line cannot hold a newline; a trailing U+2029 stays
        with self.lock:
            if self.proc.poll() is not None:
                self.start()
            self.proc.stdin.write(line + "\n")
            self.proc.stdin.flush()
            while line := self.proc.stdout.readline():
                if line.strip().endswith(".wav"):
                    path = Path(line.strip())
                    out = subprocess.run([FFMPEG, "-v", "error", "-i", str(path), "-ac", "1", "-c:a", "pcm_s16le", "-map_metadata", "-1", "-fflags", "+bitexact", "-flags:a", "+bitexact", "-y", str(path) + ".s16.wav"], capture_output=True, timeout=30)
                    path.unlink(missing_ok=True)
                    s16 = Path(str(path) + ".s16.wav")
                    data = s16.read_bytes() if s16.exists() else b""
                    s16.unlink(missing_ok=True)  # 16-bit PCM with a plain 44-byte header, as audio-service.py gives and the relay's bundleWavs expects (wtts writes float32 with a JUNK chunk)
                    return data if len(data) > 44 else "No speech produced for this text."
            self.proc.kill()
            raise RuntimeError("wtts exited")


class Stt:
    """Decodes with ffmpeg to 16 kHz mono WAV, then `wstt transcribe` (runs inside the warm `wstt serve`)."""
    kind, device, model = "stt", "mlx", "Qwen3-ASR-1.7B (wstt)"

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.kws = None
        self.load_kws()
        self.speech_only(None)  # load the speech check now: a missing package must fail at startup, not on the first clip
        self.transcribe_file(None)  # warm the models
        threading.Thread(target=self.keep_warm, daemon=True).start()

    def keep_warm(self) -> None:
        """`wstt serve` exits after 10 min idle and the next clip then waits for a cold model load: touch it every 4 min."""
        while True:
            time.sleep(240)
            try:
                self.transcribe_file(None)
            except Exception as e:
                print(f"keep_warm: {type(e).__name__}", file=sys.stderr, flush=True)

    def load_kws(self) -> None:
        """Keyword spotter as in audio-service.py: on only when `"kws": true` is in ~/.config/zulip-voice/settings.json."""
        try:
            enabled = json.loads((Path.home() / ".config/zulip-voice/settings.json").read_text()).get("kws") is True
        except (OSError, ValueError):
            enabled = False
        print(f"kws: {'enabled' if enabled else 'disabled'}", flush=True)
        if not enabled:
            return
        import sherpa_onnx
        base = Path(os.environ.get("VOICE_KWS_DIR", Path.home() / ".local/share/zulip-voice/kws"))
        model = base / "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01"
        chunk = "chunk-16-left-64.int8.onnx"
        self.kws = sherpa_onnx.KeywordSpotter(
            tokens=str(model / "tokens.txt"), encoder=str(model / f"encoder-epoch-12-avg-2-{chunk}"),
            decoder=str(model / f"decoder-epoch-12-avg-2-{chunk}"), joiner=str(model / f"joiner-epoch-12-avg-2-{chunk}"),
            keywords_file=str(base / "kw.txt"), keywords_threshold=0.25, keywords_score=1.0, num_threads=1, provider="cpu")

    def spot(self, wav: Path) -> list:
        """Keywords heard in a 16 kHz mono 16-bit WAV (100 ms chunks, then 0.5 s of silence to flush)."""
        import numpy as np
        samples = np.frombuffer(wav.read_bytes()[44:], dtype=np.int16).astype(np.float32) / 32768
        stream, hits = self.kws.create_stream(), []
        for chunk in [*np.array_split(samples, max(1, len(samples) // 1600)), np.zeros(8000, dtype=np.float32)]:
            stream.accept_waveform(16000, chunk)
            while self.kws.is_ready(stream):
                self.kws.decode_stream(stream)
                if hit := self.kws.get_result(stream):
                    hits.append(hit)
                    self.kws.reset_stream(stream)
        return hits

    def transcribe_file(self, path, language=None) -> str:
        if path is None:
            with tempfile.TemporaryDirectory() as d:
                silence = str(Path(d) / "silence.wav")
                subprocess.run([FFMPEG, "-v", "error", "-y", "-f", "lavfi", "-i", "anullsrc=r=16000:cl=mono", "-t", "1", silence], check=True)
                return self.transcribe_file(silence, language)
        args = [str(BIN / "wstt"), "transcribe", "--no-clipboard", *(["--language", language] if language else []), path]
        with self.lock:
            out = subprocess.run(args, capture_output=True, text=True, timeout=120)
        if out.returncode:
            raise RuntimeError(out.stderr[-500:])
        return self.said(out.stdout)

    @staticmethod
    def said(stdout: str) -> str:
        return re.sub(r"^\s*language\s+[A-Za-z]+\s*<asr_text>", "", stdout).strip()  # as audio-service.py 516ee04: drop a leaked language prefix

    def transcribe_background(self, path, language=None) -> str:
        """For a clip nobody waits for: wstt lets every other job go first at each step (`--background`), so this holds no lock. "" when the installed wstt lacks it: run as a
        normal job it would make the human's next words wait seconds."""
        wstt = str(BIN / "wstt")
        about = subprocess.run([wstt, "help"], capture_output=True, text=True, timeout=10)
        if "--background" not in about.stdout + about.stderr:
            return ""
        out = subprocess.run([wstt, "transcribe", "--no-clipboard", "--background", *(["--language", language] if language else []), path], capture_output=True, text=True, timeout=40)
        if out.returncode:
            raise RuntimeError(out.stderr[-500:])
        return self.said(out.stdout)

    def speech_only(self, wav) -> bool:
        """Cuts a 16 kHz mono 16-bit WAV down to its speech, in place; False when it holds none. The same check as audio-service.py
        (Whisper's Silero VAD, default options): Qwen3-ASR has no silence rejection and writes words such as "Oh, oh, oh" for noise."""
        import numpy as np
        from faster_whisper.vad import VadOptions, get_speech_timestamps
        if wav is None:
            get_speech_timestamps(np.zeros(16000, dtype=np.float32), VadOptions())
            return False
        with wave.open(str(wav), "rb") as f:
            samples = np.frombuffer(f.readframes(f.getnframes()), dtype=np.int16)
        stamps = get_speech_timestamps(samples.astype(np.float32) / 32768, VadOptions())
        if not stamps:
            return False
        speech = np.concatenate([samples[s["start"]:s["end"]] for s in stamps])
        with wave.open(str(wav), "wb") as f:
            f.setnchannels(1); f.setsampwidth(2); f.setframerate(16000)
            f.writeframes(speech.tobytes())
        return True

    def transcribe(self, data: bytes, prompt: str = "", kws: bool = False, language: str | None = None, background: bool = False):
        with tempfile.TemporaryDirectory(prefix="mac-speech-stt-") as d:
            src, wav = Path(d, "in"), Path(d, "in.wav")
            src.write_bytes(data)
            try:
                decoded = subprocess.run([FFMPEG, "-v", "error", "-i", str(src), "-ac", "1", "-ar", "16000", "-t", str(MAX_AUDIO_S + 1), str(wav)], capture_output=True, timeout=30)
            except subprocess.TimeoutExpired:
                return "Audio decoding timed out."
            if decoded.returncode or not wav.exists():
                return "Cannot decode this audio recording."
            seconds = (wav.stat().st_size - 44) / 32000
            if seconds <= 0 or seconds > MAX_AUDIO_S:
                return "Record between a fraction of a second and two minutes."
            heard = self.spot(wav) if kws and self.kws else None   # before speech_only, which rewrites the file
            text = (self.transcribe_background if background else self.transcribe_file)(str(wav), language) if self.speech_only(wav) else ""
        return {"text": text, "no_speech_prob": 0.0 if text else 1.0, "avg_logprob": -0.1 if text else -9.0, "kws": heard}  # wstt gives no scores: neutral values


def handler(speech, port: int):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format, *args):
            """Do not log request bodies, transcripts, or URLs."""

        def reply(self, code, data):
            body = data if isinstance(data, bytes) else json.dumps(data).encode()
            self.send_response(code)
            self.send_header("Content-Type", "audio/wav" if isinstance(data, bytes) else "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

        def allowed(self):
            return self.headers.get("Host") == f"127.0.0.1:{port}" and not self.headers.get("Origin")

        def do_GET(self):
            if not self.allowed():
                self.reply(403, {"error": "Use the voice UI server."})
            elif self.path == "/health":
                self.reply(200, {"ready": True, "kind": speech.kind, "device": speech.device, "model": speech.model})
            else:
                self.reply(404, {"error": "Not found."})

        def do_POST(self):
            if not self.allowed():
                return self.reply(403, {"error": "Use the voice UI server."})
            if self.path != f"/{speech.kind}":
                return self.reply(404, {"error": "Not found."})
            try:
                size = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                size = 0
            if not 0 < size <= (16000 if speech.kind == "tts" else MAX_AUDIO_BYTES):
                return self.reply(413, {"error": "Missing or oversized audio/text body."})
            data = self.rfile.read(size)
            if len(data) != size:
                return self.reply(400, {"error": "Incomplete request body."})
            started = time.monotonic()
            try:
                if speech.kind == "tts":
                    request = json.loads(data)
                    text = request.get("text") if isinstance(request, dict) else None
                    if not isinstance(text, str) or not 0 < len(text.strip()) <= 2000:
                        return self.reply(400, {"error": "Provide 1–2000 characters of text."})
                    result = speech.speak(text)
                else:
                    prompt = urllib.parse.unquote(self.headers.get("X-Prompt", ""))[:200]
                    lang = {"en": "en", "zh": "zh"}.get(self.headers.get("X-Lang", ""))
                    result = speech.transcribe(data, prompt, self.headers.get("X-Kws") == "1", lang, self.headers.get("X-Background") == "1")
                self.reply(422, {"error": result}) if isinstance(result, str) else self.reply(200, result)
            except (ValueError, RuntimeError, OSError, subprocess.SubprocessError) as e:
                print(f"error: {type(e).__name__}", file=sys.stderr, flush=True)
                self.reply(503, {"error": "Speech processing failed; retry this recording or sentence."})
            finally:
                print(json.dumps({"kind": speech.kind, "bytes": size, "duration_ms": round((time.monotonic() - started) * 1000)}), flush=True)

    return Handler


if __name__ == "__main__":
    kind = sys.argv[1] if len(sys.argv) > 1 else "tts"
    port = int(os.environ.get("VOICE_AUDIO_PORT", "8770" if kind == "tts" else "8771"))
    speech = Tts() if kind == "tts" else Stt()
    ThreadingHTTPServer.request_queue_size = 128
    server = ThreadingHTTPServer(("127.0.0.1", port), handler(speech, port))
    print(f"Speech worker ready on loopback port {port}", flush=True)
    server.serve_forever()
