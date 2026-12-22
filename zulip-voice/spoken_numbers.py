"""Numbers written as digits, spelled out for text-to-speech (🧑 "The speech drops numbers. E.g. 6.0% gets pronounced as zero percent"; "I think we preprocess the numbers").
Chinese reading when the number touches Chinese text (降到 6.0% -> 降到百分之六点零), else English words for the parts Kokoro misreads (6.0% -> 6 point zero percent)."""
import functools
import re

HAN = "㐀-䶿一-鿿豈-﫿"
CJK = f"{HAN}　-〿＀-￯"
DIGITS = "零一二三四五六七八九"
EN = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"]
TEENS = ["ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen"]
TENS = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"]
SCALES = ["", " thousand", " million", " billion", " trillion"]


def en_int(n: int) -> str:
    """English reading of a non-negative integer (63 -> sixty-three, 1005 -> one thousand five); digit by digit from 10^15 up."""
    if n >= 10**15:
        return " ".join(EN[int(c)] for c in str(n))
    if n < 10:
        return EN[n]
    if n < 20:
        return TEENS[n - 10]
    if n < 100:
        return TENS[n // 10] + ("-" + EN[n % 10] if n % 10 else "")
    if n < 1000:
        return EN[n // 100] + " hundred" + (" " + en_int(n % 100) if n % 100 else "")
    groups = []
    while n:
        groups.append(n % 1000)
        n //= 1000
    return " ".join(en_int(g) + SCALES[k] for k, g in reversed(list(enumerate(groups))) if g)


def zh_int(n: int) -> str:
    """Chinese reading of a non-negative integer (12 -> 十二, 105 -> 一百零五, 20000 -> 两万 is read 二万)."""
    if n == 0:
        return "零"
    out, units, big = "", ["", "十", "百", "千"], ["", "万", "亿", "万亿"]
    groups = []
    while n:
        groups.append(n % 10000)
        n //= 10000
    need_zero = False
    for gi in range(len(groups) - 1, -1, -1):
        g = groups[gi]
        if g == 0:
            need_zero = bool(out)
            continue
        part, zero = "", False
        for ui in range(3, -1, -1):
            d = g // 10**ui % 10
            if d == 0:
                zero = bool(part)
            else:
                part += ("零" if zero else "") + DIGITS[d] + units[ui]
                zero = False
        if out and (need_zero or g < 1000):
            out += "零"
        out += part + big[gi]
        need_zero = False
    out = out[1:] if out.startswith("一十") else out
    return re.sub("^二(?=[百千万亿])", "两", out)   # 两万, 两百


@functools.lru_cache(maxsize=8)
def number_regex(units: tuple[str, ...]) -> re.Pattern:
    """A number (groups: sign, whole, fraction, `%`, unit after a space or none, one-letter unit) that is not part of a version, IP, time or identifier:
    no letter, digit or `.` glued before, and no letter, `%` or `.digit` / `:digit` after. A one-letter unit (`s`, `x`) must touch the number ("5s")."""
    keys = sorted(units, key=lambda k: (-len(k), k))
    spaced = "|".join(re.escape(k) for k in keys if len(k) > 1) or "(?!)"
    glued = "|".join(re.escape(k) for k in keys if len(k) == 1) or "(?!)"
    return re.compile(r"(?<![A-Za-z0-9_.:/])([-−]?)([0-9]{1,3}(?:,[0-9]{3})+|[0-9]+)(?:\.([0-9]+))?"
                      rf"(?:(%)|[ ]?({spaced})|({glued}))?(?![A-Za-z0-9_%]|[.:][0-9])")


def words(num: str) -> str:
    """English words of the digits `num` (commas allowed, optional fraction): "63.75" is "sixty-three point seven five"."""
    whole, _, frac = num.replace(",", "").partition(".")
    return en_int(int(whole)) + (" point " + " ".join(EN[int(c)] for c in frac) if frac else "")


ORDINALS = {"st", "nd", "rd", "th"}
NUM = r"[0-9]+(?:,[0-9]{3})*(?:\.[0-9]+)?"


def split_glued(text: str, units: dict[str, str]) -> str:
    """Dimensions ("14x14px", "3 × 3") read "N by M unit"; a number glued to letters that are no unit ("16abc") gets a space, so the engine never reads a digit-letter blob.
    Left alone: units, ordinals (1st), hex (0x1F), and letters followed by a digit (2026-12-01T10:00)."""
    plural = lambda u: units[u].split("|")[-1]
    spaced = "|".join(re.escape(k) for k in sorted(units, key=lambda k: (-len(k), k)) if len(k) > 1) or "(?!)"

    def dim(m: re.Match) -> str:
        a, b, unit = m.groups()
        if m.group(0).startswith("0x"):
            return m.group(0)
        return words(a) + " by " + words(b) + (" " + plural(unit) if unit else "")
    text = re.sub(rf"(?<![A-Za-z0-9_.:/])({NUM})[ ]?[x×X][ ]?({NUM})(?:[ ]?({spaced}))?(?![A-Za-z0-9_])", dim, text)

    def glue(m: re.Match) -> str:
        num, letters = m.groups()
        if letters in units or letters.lower() in ORDINALS or (num == "0" and letters[0] in "xX"):
            return m.group(0)
        return num + " " + letters
    return re.sub(r"(?<![A-Za-z0-9_.:/])([0-9]+(?:[.,][0-9]+)*)([A-Za-z]+)(?![A-Za-z0-9_])", glue, text)


def spell(text: str, units: dict[str, str]) -> str:
    """`units` maps a unit written after a number ("FPS", "ms") to its words, "singular|plural" when they differ ("millisecond|milliseconds")."""
    number = number_regex(tuple(units))
    text = split_glued(text, units)
    # 🧑 "where it screws up all the numbers. That's after a dollar sign": "$63.05" was read "$sixty-three point zero five"; say the amount, then "dollars".
    def money(m: re.Match) -> str:
        sign, amount = m.groups()
        whole, _, frac = amount.replace(",", "").partition(".")
        near = text[max(0, m.start() - 1): m.start()] + text[m.end(): m.end() + 1]
        if re.search(f"[{CJK}]", near):
            return ("负" if sign else "") + zh_int(int(whole)) + ("点" + "".join(DIGITS[int(c)] for c in frac) if frac else "") + "美元"
        one = whole == "1" and not frac
        return ("minus " if sign else "") + words(amount) + (" dollar" if one else " dollars")
    text = re.sub(rf"(?<![A-Za-z0-9_])([-−]?)\$({NUM})(?![0-9])", money, text)

    def repl(m: re.Match) -> str:
        sign, whole, frac, pct, spaced, glued = m.groups()
        unit = spaced or glued
        before = text[: m.start()].rstrip()[-1:]
        after = text[m.end():].lstrip()[:1]
        chinese = bool(re.match(f"[{CJK}]", before) or re.match(f"[{CJK}]", after))
        digits = whole.replace(",", "")
        if unit and (chinese or (unit == "s" and not frac and len(digits) >= 4) or (unit == "s" and re.search(r"\bthe$", text[: m.start()].rstrip()))):
            return m.group(0)   # "5GB的"; a year or decade ("1990s", "the 80s") is not seconds
        if chinese:
            if len(digits) > 16:
                body = "".join(DIGITS[int(c)] for c in whole if c != ",")   # beyond 万亿: digit by digit
            elif after == "年" and not frac and len(whole) == 4:
                body = "".join(DIGITS[int(c)] for c in whole)   # 2026年 -> 二零二六年
            else:
                body = zh_int(int(digits)) + ("点" + "".join(DIGITS[int(c)] for c in frac) if frac else "")
            return ("负" if sign else "") + ("百分之" + body if pct else body)
        if not (frac or pct or unit):
            return m.group(0)   # plain integers are read well as they are
        body = en_int(int(digits)) + (" point " + " ".join(EN[int(c)] for c in frac) if frac else "")
        words = "percent" if pct else (unit and units[unit].split("|")[0 if digits == "1" and not frac else -1])
        return ("minus " if sign else "") + body + (" " + words if words else "")
    return number.sub(repl, text)
