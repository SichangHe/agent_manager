"""Shared by the STT eval scripts: the manifest, scripts of a text, error rate, and the rule-based punctuation and language checks.
An item of `data/manifest.jsonl`: {id, set, wav, ref?, lang?: en|zh|mixed|none, split: dev|test, parent?}."""
import hashlib, json, re, unicodedata
from pathlib import Path

DATA = Path(__file__).parent / "data"
HAN = "㐀-鿿"
CJK_PUNCT = "。，、？！：；…—「」『』（）《》“”‘’"
ASCII_PUNCT = ".,?!:;"
# Words an English sentence does not end on: a full stop right after one is a seam of two transcribed pieces, not an end.
NEVER_FINAL = set("a an the to of and or but if so because that which who with for from in on at by as is are was were be been am my your our their his its this these those we they he she i you not very just can could will would should may might must than then when while where".split())


def split_of(key: str) -> str:
    return "test" if int(hashlib.sha1(key.encode()).hexdigest(), 16) % 2 else "dev"


def load(name: str) -> list[dict]:
    p = DATA / name
    return [json.loads(l) for l in p.open()] if p.exists() else []


def save(name: str, rows: list[dict]) -> None:
    with (DATA / name).open("w") as f:
        for r in rows:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")


def scripts(text: str) -> dict[str, int]:
    """Letters of `text` per script: `latin`, `han`, `other` (Thai, Kana, Hangul, Cyrillic, Arabic ...: never the human's)."""
    n = {"latin": 0, "han": 0, "other": 0}
    for c in text:
        if re.match(f"[{HAN}]", c):
            n["han"] += 1
        elif c.isalpha() or unicodedata.category(c) in ("Mn", "Mc"):
            n["latin" if c.isascii() or "LATIN" in unicodedata.name(c, "") else "other"] += 1
    return n


def tokens(text: str) -> list[str]:
    """Words for the error rate: lower case, punctuation dropped, each Han character its own token."""
    t = unicodedata.normalize("NFKC", text).lower()
    t = re.sub(f"([{HAN}])", r" \1 ", t)
    return [w for w in (re.sub(r"[^\w]|_", "", w) for w in t.split()) if w]


def edits(ref: list[str], hyp: list[str]) -> int:
    prev = list(range(len(hyp) + 1))
    for i, r in enumerate(ref, 1):
        row = [i]
        for j, h in enumerate(hyp, 1):
            row.append(min(prev[j] + 1, row[j - 1] + 1, prev[j - 1] + (r != h)))
        prev = row
    return prev[-1]


def lang_of(ref: str) -> str:
    s = scripts(ref)
    return "mixed" if s["han"] and s["latin"] else "zh" if s["han"] else "en" if s["latin"] else "none"


def wrong_language(hyp: str, lang: str) -> bool:
    """The transcript is in a language the speech was not: Han for English speech, no Han for Chinese speech, a mixed utterance with one script missing, or any other script.
    An empty transcript is a deletion (it counts in the error rate), not a wrong language; `none` (noise) is wrong whenever it has Han or another script."""
    s = scripts(hyp)
    if s["other"]:
        return True
    if not (s["han"] or s["latin"]):
        return False
    return {"en": s["han"] > 0, "zh": s["han"] == 0, "mixed": s["han"] == 0 or s["latin"] == 0, "none": s["han"] > 0}[lang]


def garbage(hyp: str) -> bool:
    return scripts(hyp)["other"] > 0


def punct_faults(hyp: str) -> list[str]:
    """Punctuation that cannot be right whatever was said (no reference needed). Each name is one kind of fault."""
    t, out = hyp.strip(), []
    s = scripts(t)
    words = t.split()
    if re.search(r"…|\.\.\.|。。", t):
        out.append("ellipsis")
    if re.match(rf"[{CJK_PUNCT}{re.escape(ASCII_PUNCT)}]", t):
        out.append("leading")
    if re.search(rf"[{CJK_PUNCT}.,?!:;]\s*[。，、.,:;]", re.sub(r"…|\.\.\.", "", t)):
        out.append("doubled")
    if re.search(rf"[A-Za-z0-9][。，、？！：；]|[。，、？！：；]\s*[A-Za-z]", t) and s["latin"] > s["han"] * 2:
        out.append("cjk_in_english")
    if re.search(rf"[{HAN}][.,?!;]", t):
        out.append("ascii_in_chinese")
    if any(a.lower().rstrip(".") in NEVER_FINAL and a.endswith(".") and not a.endswith("..") for a in words[:-1]) or (len(words) > 2 and words[-1].lower().rstrip(".") in NEVER_FINAL - {"i", "you", "so", "then", "that", "this", "is", "are", "was", "were", "be", "can", "could", "will", "would", "should", "may", "might", "must", "not", "in", "on", "at", "by", "to", "of", "for", "from", "with", "it", "he", "she", "they", "we", "these", "those", "been", "am", "when", "where", "while", "who", "which", "than", "as"} and words[-1].endswith(".")):
        out.append("stop_after_function_word")
    if 0 < len(tokens(t)) <= 2 and s["han"] <= 3 and re.search(rf"[.。,，…、;；:：]$", t):
        out.append("stop_on_short")
    return out


def punct_vs_ref(ref: str, hyp: str) -> tuple[int, int, int]:
    """(spurious, missed, words): over the words of `hyp` that match `ref` in order, how many carry a mark where the reference has none, and the reverse."""
    def marked(text: str) -> list[tuple[str, bool]]:
        t = re.sub(f"([{HAN}])", r" \1", unicodedata.normalize("NFKC", text))
        out = []
        for w in t.split():
            k = re.sub(r"[^\w]|_", "", w).lower()
            if k:
                out.append((k, bool(re.search(r"[.,?!:;。，、？！：；…]\W*$", w))))
            elif out and re.search(r"[.,?!:;。，、？！：；…]", w):
                out[-1] = (out[-1][0], True)
        return out
    a, b = marked(ref), marked(hyp)
    n, m = len(a), len(b)
    lcs = [[0] * (m + 1) for _ in range(n + 1)]
    for i in range(n - 1, -1, -1):
        for j in range(m - 1, -1, -1):
            lcs[i][j] = lcs[i + 1][j + 1] + 1 if a[i][0] == b[j][0] else max(lcs[i + 1][j], lcs[i][j + 1])
    i = j = spurious = missed = words = 0
    while i < n and j < m:
        if a[i][0] == b[j][0]:
            words += 1
            # the last word's mark is not compared: a clip's end is a sentence end in the reference or not, by how the text was cut
            if i < n - 1 and j < m - 1:
                spurious += b[j][1] and not a[i][1]
                missed += a[i][1] and not b[j][1]
            i += 1
            j += 1
        elif lcs[i + 1][j] >= lcs[i][j + 1]:
            i += 1
        else:
            j += 1
    return spurious, missed, words
