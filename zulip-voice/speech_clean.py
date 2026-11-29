"""Text cleanup before speech: the one rule set shared with mac-tts (Sources/mac-tts/Clean.swift).
Source of truth for the rules' test vectors: the mac_tts repo, `tests/clean-vectors.json`; `speech-clean-vectors.json` here is a copy (sync it when that changes).
🧑 "We should have Mac TTS share some code with current AMH. A pre-processing about numbers, perhaps slash and backslash. And things like Unicode punctuation. Because the current model produces glitchy sounds when it sees. Unicode, punctuations"
Rules, applied in this order by `clean`:
- invisible characters (zero-width, soft hyphen) are dropped; Unicode spaces become spaces; bullets, dingbats, `·`, and `《》〈〉【】〔〕` become spaces.
- fullwidth digits, letters, `％`, `．` become ASCII; the Chinese pause marks `，。！？；：、` stay (see `zh_g2p.clauses`).
- `‐‑‒` become `-`; a dash between digits is `to`; other dashes (`—–―`) become `, ` (`，` beside Han).
- `…` after Han is `。`, else `...`.
- arrows `→` `->` `=>` are `to`; `←` is `from`; `↔` is `and`.
- slash: beside Han it is `、`; alone it is `, `; inside a word or path each `/` is ` slash ` and `\\` is ` backslash `, a URL scheme is dropped, and `.` inside a path is ` dot ` (not between digits, not a final period).
- numbers: `spoken_numbers.spell`.
- quotation marks are dropped (apostrophes inside words stay) and whitespace is collapsed."""
import re

import spoken_numbers

HAN = spoken_numbers.HAN
# 🧑 "Quotation marks screwing up the TTS and making a noise and a large gap"
QUOTES = "\"“”„‟‘’‚‛'`´«»‹›「」『』﹁﹂＂＇〝〞〟"
CHARS = {
    **dict.fromkeys("​‌‍⁠﻿­", ""),
    **dict.fromkeys("              　", " "),
    **dict.fromkeys("•‣◦▪▫●○■□★☆✓✔✗✘·《》〈〉【】〔〕", " "),
    **dict.fromkeys("‐‑‒", "-"),
    "％": "%",
    "．": ".",
}
for start, stop in [(0xFF10, 0xFF1A), (0xFF21, 0xFF3B), (0xFF41, 0xFF5B)]:
    CHARS.update({chr(c): chr(c - 0xFEE0) for c in range(start, stop)})
CHARS = {ord(k): v for k, v in CHARS.items()}
DOT = r"(?<![0-9])\.(?=[A-Za-z0-9_/\\.])|(?<=[0-9])\.(?=[A-Za-z_/\\])"


def spell_slashes(text: str) -> str:
    text = re.sub(f"(?<=[{HAN}])/(?=[{HAN}])", "、", text)
    text = re.sub(r"\s[/\\]\s", ", ", text)

    def path(m: re.Match) -> str:
        t = re.sub(r"^[A-Za-z][A-Za-z0-9+.-]*://", "", m.group())
        t = re.sub(DOT, " dot ", t)
        return t.replace("/", " slash ").replace("\\", " backslash ")
    return re.sub(r"\S*[/\\]\S*", path, text)


def strip_quotes(text: str) -> str:
    """Drop quotation marks (they become noise or a long pause in Kokoro), keeping apostrophes inside words such as don't."""
    text = re.sub(r"(?<=[A-Za-z])['’](?=[A-Za-z])", "\x00", text)
    text = re.sub(f"[{re.escape(QUOTES)}]", "", text)
    return re.sub(r"\s+", " ", text.replace("\x00", "'")).strip()


def clean(text: str) -> str:
    text = text.translate(CHARS)
    text = re.sub(r"(?<=[0-9])\s*[–‒]\s*(?=[0-9])", " to ", text)
    text = re.sub(f"(?<=[{HAN}])\\s*[—–―]+\\s*|\\s*[—–―]+\\s*(?=[{HAN}])", "，", text)
    text = re.sub(r"\s*[—–―]+\s*", ", ", text)
    text = re.sub(f"(?<=[{HAN}])\\s*[…⋯]+", "。", text)
    # 🧑 "It still doesn't handle ellipses well": an ellipsis (… or 2+ dots, not inside a word or number) becomes a comma pause, or a full stop at the end
    text = re.sub(r"(?:[…⋯]|(?<![\w./\\])\.{2,}(?![\w./\\])|(?<=[A-Za-z])\.{3,})+\s*$", ".", text)
    text = re.sub(r"\s*(?:[…⋯]|(?<![\w./\\])\.{2,}(?![\w./\\])|(?<=[A-Za-z])\.{3,})+\s*", ", ", text)
    text = re.sub(r"\s*(?:[→⇒➜➔➡⟶⟹]|->|=>)\s*", " to ", text)
    text = re.sub(r"\s*[←⇐⟵]\s*", " from ", text)
    text = re.sub(r"\s*[↔⇔]\s*", " and ", text)
    return strip_quotes(spoken_numbers.spell(spell_slashes(text)))
