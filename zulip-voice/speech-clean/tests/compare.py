"""Random texts made of the pieces the rules care about: the library must say exactly what `speech_clean.py` says. Prints only differences.
usage: compare.py LIBRARY [SEED] [FILE...]   (FILEs: also compare each of their lines)"""
import ctypes
import pathlib
import random
import sys
import tomllib

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2]))
import speech_clean

lib = ctypes.CDLL(sys.argv[1])
lib.sc_new.restype = lib.sc_clean.restype = ctypes.c_void_p
lib.sc_new.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_void_p]
lib.sc_clean.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_size_t]
lib.sc_free_text.argtypes = [ctypes.c_void_p]
cleaner = lib.sc_new(b"", 0, None)
cfg = speech_clean.build_config([tomllib.loads(speech_clean.DEFAULT.read_text())])
PIECES = ["$", "5", "1,000", ".", "...", "…", "—", "–", "/", "\\", '"', "“", "”", "‘", "’", "'", "%", "ms", "s", "x", "3x4", "中", "年", "二", "?", "？", "=", "->", "^", "-", "_", "abi3", "fooBar",
          "JSON", "v1.2", "http://a.b/c", " ", "  ", "\n", "\u2029", "·", "％", "５", "e-5", "the 80s", "0x1F", "1st", "PhD", "é", "\u200b"]


def shared(text: str) -> str:
    raw = text.encode()
    ptr = lib.sc_clean(cleaner, raw, len(raw))
    out = ctypes.string_at(ptr).decode()
    lib.sc_free_text(ptr)
    return out


random.seed(int(sys.argv[2]) if len(sys.argv) > 2 else 1)
texts = ["".join(random.choice(PIECES) for _ in range(random.randint(1, 9))) for _ in range(40000)]
for name in sys.argv[3:]:
    texts += pathlib.Path(name).read_text(errors="ignore").splitlines()
differ = [(t, speech_clean.clean(t, cfg), shared(t)) for t in texts if speech_clean.clean(t, cfg) != shared(t)]
for text, python, rust in differ[:20]:
    print(f"{text!r}\n  speech_clean.py {python!r}\n  shared          {rust!r}")
sys.exit(f"{len(differ)} of {len(texts)} texts differ" if differ else 0)
