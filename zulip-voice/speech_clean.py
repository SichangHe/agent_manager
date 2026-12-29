"""Text cleanup before speech, what the engine is asked to speak, and how its audio is joined: calls the Rust library `speech-clean/`, the one copy of the rules, which wtts (Neovim) links too.
On import the library is built if it is missing or older than its sources (`cargo`, a moment when nothing changed), so a pull and a restart are enough.
Without cargo, or when the build fails, the library already there is used.
Config: `wtts-config.default.toml` (built in) overlaid with `~/.config/wtts/config.toml` (or `$WTTS_CONFIG`), re-read when that file's modification time changes."""
import ctypes
import os
import pathlib
import shutil
import subprocess
import sys
from collections.abc import Callable, Iterable
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    import numpy as np

CRATE = pathlib.Path(__file__).resolve().with_name("speech-clean")
LIBRARY = CRATE / "target/release" / ("libspeech_clean.dylib" if sys.platform == "darwin" else "libspeech_clean.so")
BUILD_TIMEOUT_S = 300
STEP_END, PAUSE_END = "\x1e", "\x1f"  # in what `sc_steps` returns


def build() -> None:
    cargo = shutil.which("cargo") or shutil.which("cargo", path=pathlib.Path("~/.cargo/bin").expanduser())
    if cargo:
        env = {**os.environ, "PATH": f"{pathlib.Path(cargo).parent}:{os.environ.get('PATH', '')}"}  # cargo looks for rustc there
        try:
            done = subprocess.run([cargo, "build", "--release", "--locked", "--quiet", "--manifest-path", CRATE / "Cargo.toml", "--target-dir", CRATE / "target"],
                                  env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, timeout=BUILD_TIMEOUT_S)
            problem = done.stderr.strip() if done.returncode else ""
        except (OSError, subprocess.TimeoutExpired) as e:
            problem = str(e)
    else:
        problem = "cargo not found"
    if problem:
        print(f"speech-clean: not built ({problem}); " + ("using the library already there" if LIBRARY.exists() else f"and there is no {LIBRARY}"), file=sys.stderr)


build()
_lib = ctypes.CDLL(str(LIBRARY))
_text = (ctypes.c_char_p, ctypes.c_size_t)
for _name, _args, _result in [
    ("sc_new", (*_text, ctypes.POINTER(ctypes.c_void_p)), ctypes.c_void_p),
    ("sc_free", (ctypes.c_void_p,), None),
    ("sc_free_text", (ctypes.c_void_p,), None),
    ("sc_clean", (ctypes.c_void_p, *_text), ctypes.c_void_p),
    ("sc_steps", (ctypes.c_void_p, *_text), ctypes.c_void_p),
    ("sc_join_new", (ctypes.c_void_p, ctypes.c_uint32), ctypes.c_void_p),
    ("sc_join_sentence", (ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t, *_text), None),
    ("sc_join_end_part", (ctypes.c_void_p, ctypes.c_uint32), None),
    ("sc_join_finish", (ctypes.c_void_p, ctypes.c_bool, ctypes.POINTER(ctypes.c_size_t)), ctypes.c_void_p),
    ("sc_free_audio", (ctypes.c_void_p, ctypes.c_size_t), None),
    ("sc_before_paragraph_mark", _text, ctypes.c_ssize_t),
    ("sc_question_ms", (ctypes.c_void_p,), ctypes.c_uint32),
    ("sc_paragraph_ms", (ctypes.c_void_p,), ctypes.c_uint32),
]:
    getattr(_lib, _name).argtypes, getattr(_lib, _name).restype = _args, _result


def _bytes(text: str) -> tuple[bytes, int]:
    data = text.encode("utf-8", "replace")
    return data, len(data)


def _take(pointer: int) -> str:
    """The text the library returned at `pointer`, which is given back."""
    text = ctypes.string_at(pointer).decode()
    _lib.sc_free_text(pointer)
    return text


class Cleaner:
    """The rules with the user's config text over the defaults; `problems` says what of it was skipped."""

    def __init__(self, user: str = ""):
        problems = ctypes.c_void_p()
        self._handle = _lib.sc_new(*_bytes(user), ctypes.byref(problems))
        self.problems = _take(problems.value)
        self.question_ms: int = _lib.sc_question_ms(self._handle)
        self.paragraph_ms: int = _lib.sc_paragraph_ms(self._handle)

    def __del__(self):
        if getattr(self, "_handle", None):
            _lib.sc_free(self._handle)

    def clean(self, text: str) -> str:
        return _take(_lib.sc_clean(self._handle, *_bytes(text)))

    def speak(self, text: str, paragraph: bool, rate: int, say: Callable[[bool, str], Iterable[tuple["np.ndarray", str]]]) -> "np.ndarray":
        """The audio of `text` (float32, `rate` samples a second), empty when nothing was spoken. `say(is_chinese, text)` is the engine: its audio, with the text of each piece."""
        import numpy as np  # here: the rules alone are used without it

        joiner = _lib.sc_join_new(self._handle, rate)
        n = ctypes.c_size_t()
        try:
            for step in filter(None, _take(_lib.sc_steps(self._handle, *_bytes(self.clean(text)))).split(STEP_END)):
                head, part = step.split(PAUSE_END, 1)
                for audio, said in say(head[0] == "z", part):
                    audio = np.ascontiguousarray(audio, dtype=np.float32)
                    _lib.sc_join_sentence(joiner, audio.ctypes.data, audio.size, *_bytes(said))
                if head[1:] != "-":
                    _lib.sc_join_end_part(joiner, int(head[1:]))
        finally:
            joined = _lib.sc_join_finish(joiner, paragraph, ctypes.byref(n))
            audio = np.ctypeslib.as_array(ctypes.cast(joined, ctypes.POINTER(ctypes.c_float)), (n.value,)).copy() if n.value else np.zeros(0, dtype=np.float32)
            _lib.sc_free_audio(joined, n)
        return audio


def split_paragraph_mark(text: str) -> tuple[str, bool]:
    """`text` without trailing paragraph marks (and spaces around them), and whether there were any."""
    data, size = _bytes(text)
    kept = _lib.sc_before_paragraph_mark(data, size)
    return (text, False) if kept < 0 else (data[:kept].decode(), True)


_cache: tuple[object, Cleaner | None] = (None, None)


def current() -> Cleaner:
    """The cleaner for the config in effect now."""
    global _cache
    path = pathlib.Path(os.environ.get("WTTS_CONFIG") or "~/.config/wtts/config.toml").expanduser()
    try:
        stamp = (path, path.stat().st_mtime_ns)
    except OSError:
        stamp = (path, None)
    if _cache[0] != stamp:
        user = ""
        if stamp[1] is not None:
            try:
                user = path.read_text(encoding="utf-8")
            except (OSError, ValueError) as e:
                print(f"wtts config {path}: {e}; using the default cleanup rules", file=sys.stderr)
        cleaner = Cleaner(user)
        if cleaner.problems:
            print(f"wtts config {path}: {cleaner.problems}", file=sys.stderr)
        _cache = (stamp, cleaner)
    return _cache[1]


def clean(text: str) -> str:
    return current().clean(text)
