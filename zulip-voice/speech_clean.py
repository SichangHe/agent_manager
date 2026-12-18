"""Text cleanup before speech: the one rule set shared with wtts (Sources/wtts/Clean.swift).
Source of truth for the rules' test vectors and default config: the works-tts repo (`tests/clean-vectors.json`, `config.default.toml`); `speech-clean-vectors.json`, `wtts-config.default.toml` and `speech-clean-words.txt` (works-tts `clean-words.txt`) here are copies (sync them when that changes).
🧑 "We should have Mac TTS share some code with current AMH. A pre-processing about numbers, perhaps slash and backslash. And things like Unicode punctuation. Because the current model produces glitchy sounds when it sees. Unicode, punctuation"
🧑 "Mac TTS should share some sort of. Dot file config file with AMH in some way to configure how to pre process. The. Text before sending them to the TTS model."
Config: `wtts-config.default.toml` overlaid with `~/.config/wtts/config.toml` (or `$WTTS_CONFIG`), re-read when that file's modification time changes; format in the works-tts README, "Text cleanup config".
Rules, applied in this order by `clean`:
- the user's `[[clean.replace]]` rules, on the raw text.
- `drop` characters are removed; `space` characters (Unicode spaces, bullets, dingbats, `·`, CJK brackets) become spaces.
- fullwidth digits, letters, `％`, `．` become ASCII; the Chinese pause marks `，。！？；：、` stay (see `zh_g2p.clauses`).
- `‐‑‒` become `-`; a dash between digits is `range` (` to `); other dashes (`—–―`) become `dash` (`dash_han` beside Han).
- ellipses (`…`, `⋯`, 2+ dots outside words, numbers, paths): dropped beside other punctuation ("Really…?" is "Really?"); `ellipsis_han` after Han; `ellipsis_end` at the end; else `ellipsis`.
- `[clean.symbols]`: arrows `→` `->` `=>` are ` to `, `←` is ` from `, `↔` is ` and `.
- slash: beside Han it is `、`; alone it is `, `; inside a word or path each `/` is ` slash ` and `\\` is ` backslash `, a URL scheme is dropped, and `.` inside a path is ` dot ` (not between digits, not a final period).
- numbers: `spoken_numbers.spell`: a decimal ("63.7" is "sixty-three point seven"), a percent and a number with a `[clean.units]` unit after it ("68.4 FPS") are spelled as words; plain integers stay digits.
- identifiers and codes (`spell_codes`): in-word `-` and `_` are spaces, camelCase and letter-digit runs are split; a word the engine's lexicon lacks is split into known words or spelled letter by letter with pauses.
- `quotes` are dropped (apostrophes inside words stay) and whitespace is collapsed."""
import os
import pathlib
import re
import sys
import tomllib

import spoken_numbers

HAN = spoken_numbers.HAN
DOT = r"(?<![0-9])\.(?=[A-Za-z0-9_/\\.])|(?<=[0-9])\.(?=[A-Za-z_/\\])"


def spell_slashes(text: str) -> str:
    text = re.sub(f"(?<=[{HAN}])/(?=[{HAN}])", "、", text)
    text = re.sub(r"\s[/\\]\s", ", ", text)

    def path(m: re.Match) -> str:
        t = re.sub(r"^[A-Za-z][A-Za-z0-9+.-]*://", "", m.group())
        t = re.sub(DOT, " dot ", t)
        return t.replace("/", " slash ").replace("\\", " backslash ")
    return re.sub(r"\S*[/\\]\S*", path, text)


ELLIPSIS = r"(?:[…⋯]|(?<![\w./\\])\.{2,}(?![\w./\\])|(?<=[A-Za-z])\.{3,}|(?<=[A-Za-z0-9])\.{2}(?=\s|$)|(?<=[0-9])\.{3,}(?=\s|$))"
PUNCT = "[.,!?;:，。！？；：、]"
DEFAULT = pathlib.Path(__file__).with_name("wtts-config.default.toml")
STRINGS = ["drop", "space", "quotes", "dash", "dash_han", "range", "ellipsis", "ellipsis_end", "ellipsis_han"]
_cache: tuple = (None, None)


def build_config(docs: list[dict]) -> dict:
    """The default config overlaid with each of `docs` (parsed TOML): strings replaced, symbols merged by key, replace rules appended."""
    cfg: dict = {"symbols": {}, "units": {}, "replace": []}
    for doc in docs:
        for key in ("question_ms", "paragraph_ms"):
            v = doc.get("pauses", {}).get(key)
            if isinstance(v, int) and not isinstance(v, bool) and v >= 0:
                cfg[key] = v
        clean_ = doc.get("clean", {})
        cfg.update({k: clean_[k] for k in STRINGS if isinstance(clean_.get(k), str)})
        cfg["symbols"].update({k: v for k, v in clean_.get("symbols", {}).items() if isinstance(v, str)})
        cfg["units"].update({k: v for k, v in clean_.get("units", {}).items() if isinstance(v, str)})
        for r in clean_.get("replace", []):
            if not isinstance(r.get("with"), str):
                print("wtts config: [[clean.replace]] needs `with`; skipped", file=sys.stderr)
            elif isinstance(r.get("literal"), str):
                cfg["replace"].append((False, r["literal"], r["with"]))
            elif isinstance(r.get("regex"), str):
                try:
                    re.compile(r["regex"])
                except re.error as e:
                    print(f"wtts config: bad regex {r['regex']!r}: {e}; skipped", file=sys.stderr)
                    continue
                cfg["replace"].append((True, r["regex"], r["with"]))
            else:
                print("wtts config: [[clean.replace]] needs `literal` or `regex`; skipped", file=sys.stderr)
    cfg["symbols"] = sorted(cfg["symbols"].items(), key=lambda kv: (-len(kv[0]), kv[0]))
    chars = {ord(c): None for c in cfg["drop"]}
    chars.update({ord(c): " " for c in cfg["space"]})
    chars.update({ord("‐"): "-", ord("‑"): "-", ord("‒"): "-", ord("％"): "%", ord("．"): "."})
    for start, stop in [(0xFF10, 0xFF1A), (0xFF21, 0xFF3B), (0xFF41, 0xFF5B)]:
        chars.update({c: chr(c - 0xFEE0) for c in range(start, stop)})
    cfg["chars"] = chars
    return cfg


PARAGRAPH_MARK = "\u2029"  # the end of a paragraph or bullet, put at the end of a chunk's text by service/text.mjs


def split_paragraph_mark(text: str) -> tuple[str, bool]:
    """`text` without trailing paragraph marks (and spaces around them), and whether there were any."""
    stripped = text.rstrip()  # str.rstrip() strips U+2029 too
    return (stripped, True) if PARAGRAPH_MARK in text[len(stripped):] else (text, False)


def ends_with_question(text: str) -> bool:
    """Whether the sentence `text` ends with a question mark (closing brackets and quotes may follow)."""
    return text.rstrip(")]）】\"'”’」』»› \t\n\r").endswith(("?", "？"))


def split_questions(text: str) -> list[str]:
    """`text` cut after each `?` that is followed by a space and after each `？`, so each question can get its own pause."""
    return [p for p in re.split(r"(?<=\?)\s+|(?<=？)", text) if p.strip()]


def config_path() -> pathlib.Path:
    return pathlib.Path(os.environ.get("WTTS_CONFIG") or "~/.config/wtts/config.toml").expanduser()


def load_config() -> dict:
    """The config in effect now; re-read when the user file's modification time changes, so edits apply to the next call."""
    global _cache
    path = config_path()
    try:
        stamp = (str(path), path.stat().st_mtime_ns)
    except OSError:
        stamp = (str(path), None)
    if _cache[0] == stamp:
        return _cache[1]
    docs = [tomllib.loads(DEFAULT.read_text())]
    if stamp[1] is not None:
        try:
            docs.append(tomllib.loads(path.read_text()))
        except (OSError, ValueError) as e:
            print(f"wtts config {path}: {e}; using the default cleanup rules", file=sys.stderr)
    cfg = build_config(docs)
    _cache = (stamp, cfg)
    return cfg


def expand(template: str, m: re.Match) -> str:
    """`template` with `$1` replaced by group 1 of the match, `$$` by a dollar sign."""
    def one(d: re.Match) -> str:
        g = d.group(1)
        if g == "$":
            return "$"
        return (m.group(int(g)) or "") if int(g) <= (m.re.groups) else d.group()
    return re.sub(r"\$([0-9$])", one, template)


def strip_quotes(text: str, cfg: dict) -> str:
    """Drop quotation marks (they become noise or a long pause in Kokoro), keeping apostrophes inside words such as don't."""
    text = re.sub(r"(?<=[A-Za-z])['’](?=[A-Za-z])", "\x00", text)
    if cfg["quotes"]:
        text = re.sub(f"[{re.escape(cfg['quotes'])}]", "", text)
    return re.sub(r"\s+", " ", text.replace("\x00", "'")).strip()



# 🧑 2026-12-14 "AMH and STT should be spelled out"; "words that contain numbers" read as one weird word; "hyphen as a long pause ... inside words, just as shorter spacing".
# 🧑 2026-12-17 "It doesn't pronounce things like "plugin" correctly when there's no space ... see if the software recognizes all the words. And if it does not, try to break them down into words ... or maybe just chop it up so it pronounces each letter individually ... add some spacing between each letter".
# "Known" is `speech-clean-words.txt`: the Kokoro English lexicon's words (what the G2P says from its dictionary; anything else goes to its guessing fallback) plus a few tech words.
WORDS = frozenset(w for w in pathlib.Path(__file__).with_name("speech-clean-words.txt").read_text().split("\n") if w and not w.startswith("#"))
SHORT_PIECES = {"in", "on", "up", "to", "do", "no", "so", "my", "me", "we", "us", "it", "is", "at", "of", "by", "or", "an", "be", "go", "he", "if"}
SUFFIXES = [("s", ""), ("es", ""), ("ies", "y"), ("ed", ""), ("ed", "e"), ("d", ""), ("ing", ""), ("ing", "e")]


def known(w: str) -> bool:
    """Whether the lowercase word `w` is in the word list, or is one plus -s, -es, -ies, -ed, -ing."""
    return w in WORDS or any(w.endswith(suf) and len(w) - len(suf) >= 3 and w[:-len(suf)] + add in WORDS for suf, add in SUFFIXES)


def split_known(w: str, memo: dict) -> list[str] | None:
    """The fewest known words (3+ letters, or a common 2-letter word) that make up the lowercase `w`, earliest cut first; None if there are none."""
    if w in memo:
        return memo[w]
    best = None
    for i in range(2, len(w) - 1):
        head = w[:i]
        if (i == 2 and head not in SHORT_PIECES) or (i > 2 and not known(head)):
            continue
        rest = w[i:]
        tail = [rest] if rest in SHORT_PIECES or (len(rest) > 2 and known(rest)) else split_known(rest, memo)
        if tail and (best is None or len(tail) + 1 < len(best)):
            best = [head, *tail]
    memo[w] = best
    return best


def letters(w: str) -> str:
    """`w` spelled letter by letter with a short pause after each: "abi" is "A, B, I"."""
    return ", ".join(w.upper())


def say_word(w: str) -> str:
    """How to say one run of letters: kept when the engine knows it; an all-caps word it does not know is lowercased when the lowercase word is known (JSON, THIS), else spelled when 2-6 letters;
    a lowercase word it does not know is split into known words ("plugin" is "plug in") or, when 3 letters or shorter or without a vowel ("abi", "nvim" is kept), spelled."""
    if len(w) < 2 or w in WORDS:
        return w
    lower = w.lower()
    if w.isupper():
        return lower if known(lower) else letters(w) if len(w) <= 6 else w
    if not w.islower() or known(w):
        return w
    pieces = split_known(w, {}) if len(w) >= 5 else None
    if pieces:
        return " ".join(pieces)
    return letters(w) if len(w) <= 3 or not re.search("[aeiouy]", w) else w


def spell_codes(text):
    """Identifiers and codes made sayable: in-word hyphens and underscores are spaces, camelCase is split, letters and digits are split ("abi3" is "abi 3"; not versions "v1.2"),
    then each word is passed through `say_word`. A word right after a number (a unit: 16GB, 3.5mm) is left alone."""
    text = re.sub(r"(?<=[A-Za-z])_(?=[A-Za-z0-9])|(?<=[0-9])_(?=[A-Za-z])|(?<=[A-Za-z0-9])-(?=[A-Za-z])", " ", text)
    text = re.sub(r"(?<![0-9])(?<![0-9] )\b[A-Za-z][A-Za-z0-9]*\b", lambda m: re.sub(r"(?<=[a-z])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])", " ", m.group()), text)
    text = re.sub(r"(?<![0-9A-Za-z.])[A-Za-z]+[0-9][A-Za-z0-9]*\b(?![.:]+[0-9])", lambda m: " ".join(re.findall("[A-Za-z]+|[0-9]+", m.group())), text)
    return re.sub(r"(?<![0-9])(?<![0-9] )(?<!['‘’])\b[A-Za-z]+\b(?!['’][A-Za-z])", lambda m: say_word(m.group()), text)


def clean(text: str, cfg: dict | None = None) -> str:
    cfg = cfg or load_config()
    for regex, find, with_ in cfg["replace"]:
        text = re.sub(find, lambda m: expand(with_, m), text) if regex else text.replace(find, with_)
    text = text.translate(cfg["chars"])
    text = re.sub(r"(?<=[0-9])\s*[–‒]\s*(?=[0-9])", lambda m: cfg["range"], text)
    text = re.sub(f"(?<=[{HAN}])\\s*[—–―]+\\s*|\\s*[—–―]+\\s*(?=[{HAN}])", lambda m: cfg["dash_han"], text)
    text = re.sub(r"\s*[—–―]+\s*", lambda m: cfg["dash"], text)
    # 🧑 "It still doesn't handle ellipses well": an ellipsis is a pause (never read as dots): dropped beside other punctuation, `ellipsis_han` after Han, `ellipsis_end` at the end, else `ellipsis`
    text = re.sub(f"\\s*{ELLIPSIS}+(?![.…⋯])\\s*(?={PUNCT})", "", text)
    text = re.sub(f"(?<={PUNCT})\\s*{ELLIPSIS}+", "", text)
    text = re.sub(f"(?<=[{HAN}])\\s*(?:[…⋯]|\\.{{2,}}|。{{2,}})+", lambda m: cfg["ellipsis_han"], text)
    # At the end of the text (closing quotes and brackets may follow): split those off, rewrite the ellipsis, put them back.
    body = text.rstrip(cfg["quotes"] + ")]）】" + " \t\n\r\f\v")
    text = re.sub(f"\\s*{ELLIPSIS}+$", lambda m: cfg["ellipsis_end"], body) + text[len(body):]
    text = re.sub(f"\\s*{ELLIPSIS}+\\s*", lambda m: cfg["ellipsis"], text)
    for symbol, word in cfg["symbols"]:
        text = re.sub(r"\s*" + re.escape(symbol) + r"\s*", lambda m: word, text)
    return strip_quotes(spoken_numbers.spell(spell_codes(spell_slashes(text)), cfg["units"]), cfg)
