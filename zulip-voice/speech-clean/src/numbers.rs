//! Numbers written as digits, spelled out (🧑 "The speech drops numbers. E.g. 6.0% gets pronounced as zero percent").
//! Chinese reading when the number touches Chinese text, else English words for the parts Kokoro misreads.
use crate::{sub, Re};
use std::collections::BTreeMap;

pub const HAN: &str = "㐀-䶿一-鿿豈-﫿";
const DIGITS: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
const EN: [&str; 10] = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"];
const TEENS: [&str; 10] = ["ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen"];
const TENS: [&str; 10] = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
const SCALES: [&str; 5] = ["", " thousand", " million", " billion", " trillion"];
const NUM: &str = r"[0-9]+(?:,[0-9]{3})*(?:\.[0-9]+)?";

pub fn is_cjk(c: char) -> bool {
    matches!(c, '㐀'..='䶿' | '一'..='鿿' | '豈'..='﫿' | '\u{3000}'..='〿' | '\u{ff00}'..='\u{ffef}')
}

fn digit(c: char) -> usize {
    c.to_digit(10).unwrap_or(0) as usize
}

fn each_digit(digits: &str) -> String {
    digits.chars().map(|c| EN[digit(c)]).collect::<Vec<_>>().join(" ")
}

fn zh_digits(digits: &str) -> String {
    digits.chars().filter(|&c| c != ',').map(|c| DIGITS[digit(c)]).collect()
}

fn en_small(n: usize) -> String {
    match n {
        0..=9 => EN[n].into(),
        10..=19 => TEENS[n - 10].into(),
        20..=99 if n.is_multiple_of(10) => TENS[n / 10].into(),
        20..=99 => format!("{}-{}", TENS[n / 10], EN[n % 10]),
        _ if n.is_multiple_of(100) => format!("{} hundred", EN[n / 100]),
        _ => format!("{} hundred {}", EN[n / 100], en_small(n % 100)),
    }
}

/// English reading of the integer `digits` ("1005" is "one thousand five"); digit by digit from 10^15 up.
fn en_int(digits: &str) -> String {
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return EN[0].into();
    }
    if digits.len() > 15 {
        return each_digit(digits);
    }
    let groups: Vec<usize> = digits.as_bytes().rchunks(3).map(|g| g.iter().fold(0, |n, d| n * 10 + (d - b'0') as usize)).collect();
    let parts: Vec<String> = groups.iter().enumerate().rev().filter(|(_, &g)| g > 0).map(|(k, &g)| en_small(g) + SCALES[k]).collect();
    parts.join(" ")
}

/// Chinese reading of the integer `digits` ("105" is 一百零五); digit by digit beyond 万亿.
fn zh_int(digits: &str) -> String {
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return "零".into();
    }
    if trimmed.len() > 16 {
        return zh_digits(digits);
    }
    let groups: Vec<usize> = trimmed.as_bytes().rchunks(4).map(|g| g.iter().fold(0, |n, d| n * 10 + (d - b'0') as usize)).collect();
    let (mut out, mut need_zero) = (String::new(), false);
    for (gi, &g) in groups.iter().enumerate().rev() {
        if g == 0 {
            need_zero = !out.is_empty();
            continue;
        }
        let (mut part, mut zero) = (String::new(), false);
        for (d, unit) in [(g / 1000, "千"), (g / 100 % 10, "百"), (g / 10 % 10, "十"), (g % 10, "")] {
            if d == 0 {
                zero = !part.is_empty();
            } else {
                if zero {
                    part.push('零');
                }
                part.push(DIGITS[d]);
                part += unit;
                zero = false;
            }
        }
        if !out.is_empty() && (need_zero || g < 1000) {
            out.push('零');
        }
        out += &part;
        out += ["", "万", "亿", "万亿"][gi];
        need_zero = false;
    }
    if out.starts_with("一十") {
        out.remove(0);
    }
    let mut chars = out.chars();
    if chars.next() == Some('二') && matches!(chars.next(), Some('百' | '千' | '万' | '亿')) {
        out.replace_range(..'二'.len_utf8(), "两");
    }
    out
}

/// Digits with an optional fraction, commas allowed, as `(whole, fraction)` without commas.
fn halves(num: &str) -> (String, String) {
    let num = num.replace(',', "");
    let (whole, frac) = num.split_once('.').unwrap_or((&num, ""));
    (whole.into(), frac.into())
}

/// "63.75" is "sixty-three point seven five".
fn words(num: &str) -> String {
    let (whole, frac) = halves(num);
    en_int(&whole) + &if frac.is_empty() { String::new() } else { format!(" point {}", each_digit(&frac)) }
}

fn zh_words(num: &str) -> String {
    let (whole, frac) = halves(num);
    zh_int(&whole) + &if frac.is_empty() { String::new() } else { format!("点{}", zh_digits(&frac)) }
}

/// Whether the number between `before` and `after` is read in Chinese: Chinese touches it, blanks aside. What lies past the end of its sentence does not count:
/// "测试。3 agents are left" and "took 5 ms。" are English.
fn in_chinese(before: &str, after: &str) -> bool {
    let (left, next) = (before.trim_end().chars().next_back(), after.trim_start().chars().next());
    let ends = |c: char| "。！？".contains(c);
    let sentence_over = next.is_some_and(ends) || after[..after.len() - after.trim_start().len()].contains('\n');
    let english_before = left.is_some_and(|c| c.is_ascii_alphabetic());
    left.is_some_and(|c| is_cjk(c) && !ends(c)) || (next.is_some_and(is_cjk) && !(sentence_over && english_before))
}

/// The compiled number rules for one `[clean.units]` table: a unit written after a number ("FPS", "ms") to its words, "singular|plural" when they differ.
pub struct Numbers {
    units: BTreeMap<String, String>,
    /// "14x14px", "3 × 3".
    dimension: Re,
    /// A number glued to letters ("16abc").
    glued: Re,
    money: Re,
    /// Not part of a version, IP, time or identifier; a one-letter unit must touch the number ("5s").
    number: Re,
    after_the: Re,
}

impl Numbers {
    pub fn new(units: BTreeMap<String, String>) -> Self {
        let mut keys: Vec<&String> = units.keys().collect();
        keys.sort_by_key(|k| (std::cmp::Reverse(k.chars().count()), k.as_str()));
        let any = |long: bool| {
            let names: Vec<_> = keys.iter().filter(|k| (k.chars().count() > 1) == long).map(|k| fancy_regex::escape(k)).collect();
            if names.is_empty() { r"[^\s\S]".into() } else { names.join("|") }
        };
        let (spaced, touching) = (any(true), any(false));
        let re = |p: &str| Re::new(p).expect("built-in pattern");
        Self {
            dimension: re(&format!(r"(?<![A-Za-z0-9_.:/])({NUM})[ ]?[x×X][ ]?({NUM})(?:[ ]?({spaced}))?(?![A-Za-z0-9_])")),
            glued: re(r"(?<![A-Za-z0-9_.:/])([0-9]+(?:[.,][0-9]+)*)([A-Za-z]+)(?![A-Za-z0-9_])"),
            money: re(&format!(r"(?<![A-Za-z0-9_])([-−]?)([$€£¥])({NUM})(?![0-9])")),
            number: re(&format!(
                r"(?<![A-Za-z0-9_.:/])([-−]?)([0-9]{{1,3}}(?:,[0-9]{{3}})+|[0-9]+)(?:\.([0-9]+))?(?:(%)|[ ]?({spaced})|({touching}))?(?![A-Za-z0-9_%]|[.:][0-9])"
            )),
            after_the: re(r"\bthe$"),
            units,
        }
    }

    pub fn spell(&self, text: &str) -> String {
        let text = sub(&self.dimension, text, |m| {
            if m.all().starts_with("0x") {
                return m.all().into();
            }
            let unit = self.units.get(m.g(3)).and_then(|w| w.split('|').next_back());
            format!("{} by {}{}", words(m.g(1)), words(m.g(2)), unit.map(|w| format!(" {w}")).unwrap_or_default())
        });
        let text = sub(&self.glued, &text, |m| {
            let (num, letters) = (m.g(1), m.g(2));
            let ordinal = matches!(letters.to_lowercase().as_str(), "st" | "nd" | "rd" | "th");
            if self.units.contains_key(letters) || ordinal || (num == "0" && letters.starts_with(['x', 'X'])) {
                return m.all().into();
            }
            format!("{num} {letters}")
        });
        // 🧑 "where it screws up all the numbers. That's after a dollar sign"
        let text = sub(&self.money, &text, |m| {
            let (minus, amount) = (!m.g(1).is_empty(), m.g(3));
            let (one, more, chinese) = match m.g(2) {
                "€" => ("euro", "euros", "欧元"),
                "£" => ("pound", "pounds", "英镑"),
                "¥" => ("yuan", "yuan", "元"),
                _ => ("dollar", "dollars", "美元"),
            };
            // blanks between do not matter, as for every other number: "这个要 $5.5" was read in English
            if in_chinese(m.before(), m.after()) {
                return format!("{}{}{chinese}", if minus { "负" } else { "" }, zh_words(amount));
            }
            format!("{}{} {}", if minus { "minus " } else { "" }, words(amount), if amount == "1" { one } else { more })
        });
        sub(&self.number, &text, |m| {
            let (minus, whole, frac, percent) = (!m.g(1).is_empty(), m.g(2), m.g(3), !m.g(4).is_empty());
            let unit = if m.g(5).is_empty() { m.g(6) } else { m.g(5) };
            let (before, after) = (m.before().trim_end(), m.after().trim_start().chars().next());
            let chinese = in_chinese(m.before(), m.after());
            let digits = whole.replace(',', "");
            let decade = unit == "s" && ((frac.is_empty() && digits.len() >= 4) || self.after_the.is_match(before).unwrap_or(false));
            if !unit.is_empty() && (chinese || decade) {
                return m.all().into(); // "5GB的"; a year or decade ("1990s", "the 80s") is not seconds
            }
            let num = if frac.is_empty() { digits.clone() } else { format!("{digits}.{frac}") };
            if chinese {
                let body = if digits.len() > 16 || (after == Some('年') && frac.is_empty() && whole.len() == 4) {
                    zh_digits(&digits) // 2026年 -> 二零二六年
                } else {
                    zh_words(&num)
                };
                return format!("{}{}{body}", if minus { "负" } else { "" }, if percent { "百分之" } else { "" });
            }
            if frac.is_empty() && !percent && unit.is_empty() {
                return m.all().into(); // plain integers are read well as they are
            }
            let name = if percent {
                Some("percent")
            } else {
                self.units.get(unit).and_then(|w| if num == "1" { w.split('|').next() } else { w.split('|').next_back() })
            };
            format!("{}{}{}", if minus { "minus " } else { "" }, words(&num), name.map(|w| format!(" {w}")).unwrap_or_default())
        })
    }
}
