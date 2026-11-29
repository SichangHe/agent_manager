"""Numbers written as digits, spelled out for text-to-speech (🧑 "The speech drops numbers. E.g. 6.0% gets pronounced as zero percent"; "I think we preprocess the numbers").
Chinese reading when the number touches Chinese text (降到 6.0% -> 降到百分之六点零), else English words for the parts Kokoro misreads (6.0% -> 6 point zero percent)."""
import re

HAN = "㐀-䶿一-鿿豈-﫿"
CJK = f"{HAN}　-〿＀-￯"
# not part of a version, IP, time or identifier: no letter, digit or "." glued before, and no ".digit" / ":digit" / letter after
NUMBER = re.compile(r"(?<![A-Za-z0-9_.:/])([-−]?)([0-9]{1,3}(?:,[0-9]{3})+|[0-9]+)(?:\.([0-9]+))?(%?)(?![A-Za-z0-9_%]|[.:][0-9])")
DIGITS = "零一二三四五六七八九"
EN = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"]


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


def spell(text: str) -> str:
    def repl(m: re.Match) -> str:
        sign, whole, frac, pct = m.groups()
        before = text[: m.start()].rstrip()[-1:]
        after = text[m.end():].lstrip()[:1]
        chinese = bool(re.match(f"[{CJK}]", before) or re.match(f"[{CJK}]", after))
        if chinese:
            if len(whole.replace(",", "")) > 16:
                body = "".join(DIGITS[int(c)] for c in whole if c != ",")   # beyond 万亿: digit by digit
            elif after == "年" and not frac and len(whole) == 4:
                body = "".join(DIGITS[int(c)] for c in whole)   # 2026年 -> 二零二六年
            else:
                body = zh_int(int(whole.replace(",", ""))) + ("点" + "".join(DIGITS[int(c)] for c in frac) if frac else "")
            return ("负" if sign else "") + ("百分之" + body if pct else body)
        if not frac and not pct:
            return m.group(0)   # Kokoro reads plain integers well
        body = whole + (" point " + " ".join(EN[int(c)] for c in frac) if frac else "")
        return ("minus " if sign else "") + body + (" percent" if pct else "")
    return NUMBER.sub(repl, text)
