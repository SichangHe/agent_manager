//! Pure text rules of voice control: normalization, control-word matching by sound (incl. the Chinese hearings), the command grammar, agent-name ranking.
//! Port of `../v2/grammar.mjs` and the control-word half of `../v2/text.mjs`; no state, no I/O.

pub fn is_han(c: char) -> bool { ('\u{3400}'..='\u{9fff}').contains(&c) }
#[derive(Clone, Copy, PartialEq)]
enum Script { Latin, Han, Thai }
fn script_of(c: char) -> Option<Script> { if c.is_ascii_alphabetic() { Some(Script::Latin) } else if is_han(c) { Some(Script::Han) } else if ('\u{0e00}'..='\u{0e7f}').contains(&c) { Some(Script::Thai) } else { None } }
/// The end word the spotter heard comes out of the recognizer as a short run of another script at the tail of the reply (Thai, Han in a Latin reply, a Latin word in a Han reply).
/// Returns the reply without that tail: the tail is a trailing run of one script (spaces and punctuation inside it count) that appears nowhere else in the reply, short (Han up to 4 letters,
/// Thai up to 12, Latin one word), after at least 2 words (or 4 letters of Han or Thai) of the reply's main script. A reply entirely in one script, or one that already mixes the tail's script, is untouched.
pub fn drop_foreign_tail(t: &str) -> Option<&str> {
    let cs: Vec<(usize, char)> = t.char_indices().collect();
    let tail_script = cs.iter().rev().find_map(|&(_, c)| script_of(c))?;
    let start = cs.iter().rposition(|&(_, c)| script_of(c).is_some_and(|x| x != tail_script)).map_or(0, |k| k + 1);
    let start = start + cs[start..].iter().position(|&(_, c)| script_of(c) == Some(tail_script)).unwrap_or(0);   // punctuation before the tail stays with the reply
    let (head, tail) = (&t[..cs.get(start).map_or(t.len(), |x| x.0)], &t[cs.get(start).map_or(t.len(), |x| x.0)..]);
    if head.chars().any(|c| script_of(c) == Some(tail_script)) { return None; }
    let n = |h: &str, x: Script| h.chars().filter(|c| script_of(*c) == Some(x)).count();
    let main = [Script::Latin, Script::Han, Script::Thai].into_iter().filter(|x| *x != tail_script).max_by_key(|x| n(head, *x))?;
    let enough = if main == Script::Latin { head.split_whitespace().filter(|w| w.chars().any(|c| c.is_ascii_alphabetic())).count() >= 2 } else { n(head, main) >= 4 };
    let short = match tail_script { Script::Han => n(tail, Script::Han) <= 4, Script::Thai => n(tail, Script::Thai) <= 12, Script::Latin => tail.split_whitespace().filter(|w| w.chars().any(|c| c.is_ascii_alphabetic())).count() <= 1 };
    (enough && short).then(|| head.trim_end())
}
pub fn has_han(t: &str) -> bool { t.chars().any(is_han) }

/// Lowercase letters, digits and Han characters only, single spaces. Han is kept: dropping it made an all-Chinese piece look empty.
pub fn normalize(t: &str) -> String {
    let s: String = t.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || is_han(c) { c } else { ' ' }).collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut next = vec![i];
        for j in 1..=b.len() { next.push((row[j] + 1).min(next[j - 1] + 1).min(row[j - 1] + usize::from(a[i - 1] != b[j - 1]))); }
        row = next;
    }
    row[b.len()]
}

fn letters(w: &str) -> String { w.to_lowercase().chars().filter(|c| c.is_ascii_lowercase()).collect() }

/// Rough phonetic key: c/q/ck -> k, doubled letters collapsed, every vowel run -> `a`.
pub fn sound_key(word: &str) -> String {
    let s = letters(word).replace("ck", "k").replace(['c', 'q'], "k");
    let mut out = String::new();
    let mut prev = ' ';
    for c in s.chars() {
        if c == prev { continue; }
        prev = c;
        let v = "aeiouy".contains(c);
        if v && out.ends_with('a') { continue; }
        out.push(if v { 'a' } else { c });
    }
    out
}

/// Whether the spoken words `parts` (1 to 3 adjacent words) sound like control word `name` (`tomato` or `attention`); split forms must match exactly for tomato.
pub fn sounds_like(name: &str, parts: &[&str]) -> bool {
    let raw = letters(&parts.concat());
    let k = sound_key(&raw);
    let (key, max, multi, ok) = match name {
        // the sound after the m is a t (or d): "timely" (`tamala`) is one edit from `tamata` but is not the end word (else it would cut a reply off)
        "tomato" => (sound_key("tomato"), 1, 0, (raw == "tomatoes" || raw == "tomatos") || (k.starts_with('t') && k.ends_with('a') && k.len() >= 5
            && k.split_once('m').is_some_and(|(_, r)| r.trim_start_matches('a').starts_with(['t', 'd'])))),
        "attention" => (sound_key("attention"), 1, 1, raw.starts_with('a') && k.starts_with('a') && k.contains('t') && k.contains('n') && k.len() >= 6),
        _ => return false,
    };
    ok && edit_distance(&k, &key) <= if parts.len() > 1 { multi } else { max }
}

/// Sound match for any configured keyword: one edit on the sound key (exact for split forms).
pub fn sounds_like_word(word: &str, parts: &[&str]) -> bool {
    let (t, k) = (sound_key(word), sound_key(&parts.concat()));
    t.len() >= 3 && k.len() >= 3 && edit_distance(&k, &t) <= if parts.len() > 1 { 0 } else if t.len() >= 5 { 1 } else { 0 }
}

/// The server's Chinese hearings of the end word and the start word (草莓头, 二天神).
const TOMATO_ZH: [&str; 5] = ["草莓头", "番茄", "西红柿", "托马托", "偷马头"];
pub const START_ZH: [&str; 8] = ["二天神", "二天身", "爱天神", "阿天神", "额天神", "艾天神", "阿腾神", "二腾神"];
/// Readings of Han character `c` without tone: (main reading, every reading), from the web app's pinyin table.
pub fn readings(c: char) -> Option<(&'static str, &'static str)> {
    crate::zhpinyin::ZH_PINYIN.binary_search_by_key(&c, |r| r.0).ok().map(|i| (crate::zhpinyin::ZH_PINYIN[i].1, crate::zhpinyin::ZH_PINYIN[i].2))
}
/// Whether Han character `c` can be read as toneless syllable `syllable` (a character not in the table only matches itself, handled by the caller).
fn reads_as(c: char, syllable: &str) -> bool { readings(c).is_some_and(|(_, all)| all.split(' ').any(|s| s == syllable)) }
/// The server's Chinese hearing of "tomato" by sound: three Han characters read tuo/tou-ma-tuo/tou (any of their readings), however written (托马托, 头马头, 拖妈偷).
pub fn tomato_by_sound(w: &str) -> bool {
    let cs: Vec<char> = w.chars().collect();
    if cs.len() != 3 || !cs.iter().all(|c| is_han(*c)) { return false; }
    let to = |c: char| ["tuo", "tou", "duo", "dou", "to", "tu", "tao"].iter().any(|s| reads_as(c, s));
    to(cs[0]) && ["ma", "me", "mo"].iter().any(|s| reads_as(cs[1], s)) && to(cs[2])
}
/// A Chinese hearing of "tomato": the known ones (草莓头 ...) or any by sound.
/// `text` with each Chinese hearing of the end word replaced by `end` (so dropping the other Han text keeps the end).
pub fn zh_end_to_en(text: &str, end: &str) -> String { TOMATO_ZH.iter().fold(text.to_string(), |t, z| t.replace(z, &format!(" {end} "))) }
fn tomato_zh(w: &str) -> bool { TOMATO_ZH.contains(&w) || tomato_by_sound(w) }
/// The Chinese hearing of "tomato" that `text` (no trailing punctuation) ends with, as its byte length.
fn tomato_zh_suffix(text: &str) -> Option<usize> {
    if let Some(z) = TOMATO_ZH.iter().find(|z| text.ends_with(**z)) { return Some(z.len()); }
    let tail: String = { let cs: Vec<char> = text.chars().collect(); if cs.len() >= 3 { cs[cs.len() - 3..].iter().collect() } else { return None } };
    tomato_by_sound(&tail).then_some(tail.len())
}
const ZH_PUNCT: &[char] = &['。', '.', '!', '！', ',', '，', '、', '?', '？'];

fn words(t: &str) -> Vec<&str> { t.split_whitespace().collect() }
fn trim_punct(w: &str) -> &str { w.trim_matches(|c: char| ZH_PUNCT.contains(&c)) }

fn end_count(name: &str, ws: &[&str]) -> usize {
    (1..=3).find(|&k| ws.len() >= k && sounds_like(name, &ws[ws.len() - k..])).unwrap_or(0)
}
fn strip_trailing(ws: &[&str], name: &str) -> usize {
    let mut n = ws.len();
    while n > 0 {
        let k = end_count(name, &ws[..n]);
        if k == 0 { break; }
        n -= k;
    }
    n
}

/// `text` without a leading start word (sound match, Chinese hearings, repeats collapsed), or None when it does not start with one.
pub fn after_start(text: &str, word: &str) -> Option<String> {
    let mut ws: Vec<String> = words(text).iter().map(|s| s.to_string()).collect();
    if let Some(first) = ws.first().cloned() {   // "Attention，这是…": a Chinese sentence follows the start word without a space
        if let Some(i) = first.find(is_han) { if i > 0 { ws.splice(0..1, [first[..i].to_string(), first[i..].to_string()]); } }
    }
    if word == "attention" {
        if let Some(f) = ws.first().cloned() {
            let t = trim_punct(&f).to_string();
            if let Some(z) = START_ZH.iter().find(|z| t.starts_with(**z) || f.starts_with(**z)) {
                let rest = f.trim_start_matches(z).trim_start_matches(ZH_PUNCT).to_string();
                ws.remove(0);
                if !rest.is_empty() { ws.insert(0, rest); }
                return Some(ws.join(" "));
            }
        }
        let refs: Vec<&str> = ws.iter().map(|s| s.as_str()).collect();
        let mut i = 0;
        loop {
            let k = (1..=3).find(|&m| i + m <= refs.len() && sounds_like("attention", &refs[i..i + m])).unwrap_or(0);
            if k == 0 { break; }
            i += k;
        }
        return if i > 0 { Some(refs[i..].join(" ")) } else { None };
    }
    let is_start = |w: &str| { let n = normalize(w); !n.is_empty() && (edit_distance(&n, word) <= word.len() / 4 || aliased(&START_ALIASES, word, &n)) };
    let i = ws.iter().take_while(|w| is_start(w)).count();
    if i == 0 { None } else { Some(ws[i..].join(" ")) }
}

/// `text` without a trailing end phrase (sound match; `tomato` also by its Chinese hearings), or None when it does not end with one.
pub fn strip_end(text: &str, phrase: &str) -> Option<String> {
    let mut ws: Vec<String> = words(text).iter().map(|s| s.to_string()).collect();
    let phrase = normalize(phrase);
    if phrase == "tomato" {
        let trimmed = text.trim_end_matches(|c: char| c.is_whitespace() || ZH_PUNCT.contains(&c));
        if let Some(n) = tomato_zh_suffix(trimmed) { return Some(trimmed[..trimmed.len() - n].trim_end().to_string()); }
        if let Some(l) = ws.last_mut() { if tomato_zh(trim_punct(l)) { *l = "tomato".into(); } }
        let refs: Vec<&str> = ws.iter().map(|s| s.as_str()).collect();
        let kept = strip_trailing(&refs.iter().map(|w| trim_punct(w)).collect::<Vec<_>>(), "tomato");
        return if kept < ws.len() { Some(ws[..kept].join(" ")) } else { None };
    }
    let k = phrase.split(' ').count();
    if !phrase.is_empty() && ws.len() >= k && edit_distance(&normalize(&ws[ws.len() - k..].join(" ")), &phrase) <= phrase.len() / 6 { Some(ws[..ws.len() - k].join(" ")) } else { None }
}

/// The end word in the middle of an utterance that goes on: `(text before it, text after it)`. The end word must be followed by nothing, or by a command or start word
/// (a streaming recognizer keeps one utterance running: "... that way, tomato, potato. Switch next."), so "tomato soup" stays text.
pub fn split_end(text: &str, phrase: &str, command: &str) -> Option<(String, String)> {
    let ws = words(text);
    if normalize(phrase) != "tomato" { return strip_end(text, phrase).map(|b| (b, String::new())); }
    let trimmed = text.trim_end_matches(|c: char| c.is_whitespace() || ZH_PUNCT.contains(&c));
    if let Some(n) = tomato_zh_suffix(trimmed) { return Some((trimmed[..trimmed.len() - n].trim_end().to_string(), String::new())); }
    let tomato = |w: &str| sounds_like("tomato", &[trim_punct(w)]) || tomato_zh(trim_punct(w));
    let i = (0..ws.len()).find(|&i| tomato(ws[i]) && ws.get(i + 1..).is_none_or(|r| r.first().is_none_or(|n| is_command_word(n, command) || sounds_like("attention", &[n]) || tomato(n))))?;
    let before = &ws[..i];
    let k = strip_trailing(&before.iter().map(|w| trim_punct(w)).collect::<Vec<_>>(), "tomato");
    let rest: Vec<&str> = ws[i + 1..].iter().copied().skip_while(|w| tomato(w)).collect();
    Some((before[..k].join(" "), rest.join(" ")))
}

/// Mishearings of the start word, from nvim's wstt (restored from the legacy `START_ALIASES`).
const START_ALIASES: [(&str, &[&str]); 1] = [("pause", &["paws", "pose", "pours", "paused", "pawz", "pulse", "pulls", "polls"])];
/// Mishearings of the command word (legacy `COMMAND_ALIASES`); `ALONE` ones are ordinary words ("Poor."), so they count only as the whole utterance.
const COMMAND_ALIASES: [(&str, &[&str]); 1] = [("potato", &["tato", "potatoes", "potatos", "potado", "patato", "podado", "pertato"])];
const COMMAND_ALIASES_ALONE: [(&str, &[&str]); 1] = [("potato", &["poor", "pour"])];
fn aliased(table: &[(&str, &[&str])], word: &str, n: &str) -> bool { table.iter().any(|(w, a)| *w == word && a.contains(&n)) }
pub fn is_command_word(w: &str, command: &str) -> bool { let n = normalize(w); is_rare_word(&n, command) || aliased(&COMMAND_ALIASES, command, &n) }
/// The whole utterance is one mishearing that is also an ordinary word: "potato" said alone can come out as another ordinary word.
pub fn is_command_alone(text: &str, command: &str) -> bool { aliased(&COMMAND_ALIASES_ALONE, command, &normalize(text)) }
/// `n` (normalized) is a hearing of the command word `word`: the same sound within one edit, and as many syllables ("turned" (`tarnad`) must not cancel a reply
/// as "tornado" (`tarnada`); as the command word it would cut the reply off there).
fn is_rare_word(n: &str, word: &str) -> bool {
    let syllables = |x: &str| sound_key(x).matches('a').count();
    !n.is_empty() && (n == word || (sounds_like_word(word, &[n]) && syllables(n) == syllables(word)))
}
/// Only the word itself, never a word that sounds like it: a near miss would throw away a long reply by accident. The human may say the word several times
/// to be heard. It is the only cancel word: "never mind" at the end of a reply is
/// text.
pub fn is_cancel_word(w: &str, cancel: &str) -> bool { let n = normalize(w); !n.is_empty() && n == cancel }
/// In command mode and as the answer to a question, where no reply can be lost: these words leave it too.
pub fn leaves_command(t: &str, cancel: &str) -> bool {
    matches!(t, "cancel" | "cancel that" | "never mind" | "scratch that" | "forget it") || (!t.is_empty() && t.split(' ').all(|x| is_cancel_word(x, cancel)))
}
/// The cancel word counts anywhere in an utterance.
pub fn has_cancel_word(t: &str, cancel: &str) -> bool { normalize(t).split(' ').any(|w| is_cancel_word(w, cancel)) }
/// `ws` without any word that sounds like control word `name`.
pub fn remove_control(ws: &[&str], name: &str) -> Vec<String> { ws.iter().filter(|w| !sounds_like(name, &[w])).map(|w| w.to_string()).collect() }

/// Chinese control words of the settings (token, word) replaced by their internal tokens: same characters, punctuation and spaces between them skipped.
pub fn canon_zh(text: &str, zh: &[(String, String)]) -> String {
    let mut t: Vec<char> = text.chars().collect();
    for (token, word) in zh.iter().filter(|(_, w)| has_han(w)) {
        let want: Vec<char> = word.chars().filter(|c| is_han(*c)).collect();
        // by sound: toneless syllables of the word's characters (main reading), matched against any reading of the heard ones (the web app's `replaceZhWord`)
        let want_sounds: Vec<Option<&str>> = want.iter().map(|c| readings(*c).map(|r| r.0)).collect();
        let mut out: Vec<char> = vec![];
        let mut i = 0;
        while i < t.len() {
            let (mut j, mut n) = (i, 0);
            while is_han(t[i]) && j < t.len() && n < want.len() {
                if t[j] == want[n] || (is_han(t[j]) && want_sounds[n].is_some_and(|s| reads_as(t[j], s))) { n += 1; j += 1; } else if n > 0 && (t[j].is_whitespace() || ZH_PUNCT.contains(&t[j])) { j += 1; } else { break; }
            }
            if n == want.len() && n > 0 { out.extend(format!(" {token} ").chars()); i = j; } else { out.push(t[i]); i += 1; }
        }
        t = out;
    }
    t.iter().collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Han characters (and CJK punctuation) removed: the auto-detecting model writes noise as 嗯/啊 when the interface is English.
pub fn drop_han(t: &str) -> String { t.chars().map(|c| if is_han(c) || ('\u{3000}'..='\u{303f}').contains(&c) || ('\u{ff00}'..='\u{ffef}').contains(&c) { ' ' } else { c }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ") }
/// A lone filler (one or two Han characters, nothing else meaningful).
pub fn han_filler(t: &str) -> bool {
    let n = t.chars().filter(|c| is_han(*c)).count();
    n > 0 && n <= 2 && t.chars().all(|c| !c.is_alphanumeric() || "嗯啊呃哦唔噢诶欸哎嘿哈呀吧了的好".contains(c))
}

// ---- Chinese commands -> the English grammar ----
const ZH_CMD: [(&str, &str); 55] = [
    ("打开自动播放", " autoplay on "), ("开启自动播放", " autoplay on "), ("开始自动播放", " autoplay on "), ("关闭自动播放", " autoplay off "), ("关掉自动播放", " autoplay off "), ("停止自动播放", " autoplay off "), ("自动播放", " autoplay "),
    ("恢复播放", " play "), ("恢复上一条", " restore "), ("撤销取消", " restore "), ("恢复", " restore "), ("撤销", " restore "),
    ("发送日志", " send log "), ("上传日志", " send log "), ("发日志", " send log "),
    ("下一个智能体", " next agent "), ("下一个代理", " next agent "), ("下一个未读", " next agent "), ("下一个线程", " next agent "), ("下一个对话", " next agent "),
    ("切回去", " switch back "), ("切换回去", " switch back "), ("返回上一个智能体", " switch back "), ("回到上一个智能体", " switch back "),
    ("切换到", " switch to "), ("切换至", " switch to "), ("切到", " switch to "), ("转到", " switch to "),
    ("第一条未读", " first unread "), ("跳到未读", " first unread "), ("从头开始", " restart "), ("重新开始", " restart "),
    ("下一条消息", " next message "), ("上一条消息", " previous message "), ("快进", " skip forward "), ("后退", " skip backward "), ("快退", " skip backward "), ("回退", " skip backward "), ("跳回", " skip backward "), ("往回跳", " skip backward "), ("往前跳", " skip forward "), ("跳前", " skip forward "),
    ("最新消息", " latest message "), ("最后一条消息", " latest message "), ("最新一条消息", " latest message "), ("底部", " bottom "),
    ("再说一遍", " again "), ("暂停", " pause "), ("继续播放", " play "),
    ("帮助阅读", " help reading "), ("帮助智能体", " help agents "), ("帮助回复", " help replies "), ("我能说什么", " help "), ("有哪些命令", " help "), ("帮助", " help "),
];
const ZH_CMD2: [(&str, &str); 14] = [
    ("下一句", " next "), ("下一个", " next "), ("下一条", " next "), ("上一句", " back "), ("上一个", " back "), ("上一条", " back "),
    ("跳过", " skip "), ("继续", " play "), ("取消", " cancel "), ("是的", " yes "), ("不对", " no "), ("算了", " no "), ("重复", " again "), ("消息", " message "),
];
fn zh_num(c: char) -> Option<u32> {
    Some(match c { '一' => 1, '二' | '两' => 2, '三' => 3, '四' => 4, '五' => 5, '六' => 6, '七' => 7, '八' => 8, '九' => 9, '十' => 10, _ => return None })
}
/// The run of numeral characters at `cs[i..]` (Chinese or ASCII digits) as a digit string, and where it ends: 十五 -> 15, 二十三 -> 23, 三十 -> 30, 十 -> 10.
fn zh_run(cs: &[char], i: usize) -> (String, usize) {
    let mut j = i;
    while j < cs.len() && (zh_num(cs[j]).is_some() || cs[j].is_ascii_alphanumeric()) { j += 1; }
    let run = &cs[i..j];
    if run.iter().all(|c| zh_num(*c).is_none()) { return (run.iter().collect(), j); }
    if run.iter().any(|c| zh_num(*c).is_none()) { return (run.iter().map(|c| zh_num(*c).map_or(c.to_string(), |n| n.to_string())).collect::<Vec<_>>().join(" "), j); }
    let v = match run.iter().position(|c| *c == '十') {
        Some(p) => (if p == 0 { 1 } else { run[..p].iter().filter_map(|c| zh_num(*c)).fold(0, |a, d| a * 10 + d) }) * 10 + run[p + 1..].iter().filter_map(|c| zh_num(*c)).fold(0, |a, d| a * 10 + d),
        None => run.iter().filter_map(|c| zh_num(*c)).fold(0, |a, d| a * 10 + d),
    };
    (v.to_string(), j)
}
/// Chinese command phrases rewritten to the English command words ("后退三条" -> "skip backward 3"; "下四个" -> "next 4"); other text is kept.
pub fn zh_to_en(text: &str) -> String {
    if !has_han(text) { return text.to_string(); }
    let mut t = text.replace(|c: char| ZH_PUNCT.contains(&c), " ");
    if matches!(t.trim(), "状态" | "查看状态" | "当前状态") { return "status".into(); }   // alone only: the word is also in names and sentences
    if let Some(q) = ["查找命令", "搜索命令", "找命令"].iter().find_map(|p| t.trim().strip_prefix(p)) { return normalize(&format!("find command {q}")); }
    for (z, e) in ZH_CMD.iter().chain(ZH_CMD2.iter()) { t = t.replace(z, e); }
    let cs: Vec<char> = t.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if (c == '下' || c == '上') && i + 1 < cs.len() && (zh_num(cs[i + 1]).is_some() || cs[i + 1].is_ascii_alphanumeric()) {   // 下/上 + count + measure word
            let (num, j) = zh_run(&cs, i + 1);
            if j < cs.len() && "个条句段".contains(cs[j]) { out += &format!(" {} {} ", if c == '下' { "next" } else { "back" }, num); i = j + 1; continue; }
        }
        if zh_num(c).is_some() { let (num, j) = zh_run(&cs, i); out += &format!(" {num} "); i = j; continue; }
        if "个条句次段".contains(c) { out.push(' '); } else { out.push(c); }
        i += 1;
    }
    normalize(&out)
}

// ---- command grammar ----
#[derive(Clone, Debug, PartialEq)]
pub struct Nav { pub dir: i32, pub whole: bool, pub count: u32, pub unread: bool, pub restart: bool, pub end: bool }
#[derive(Clone, Debug, PartialEq)]
pub enum Cmd { SendLog,
    /// The voice command for autoplay: on, off, or the other way (`None`).
    Autoplay(Option<bool>),
     NextAgent, SwitchBack, SwitchTo(String), Cancel, Restore, Nav(Nav), Pause, Stop, Play, Help(Option<Group>),
    /// What voice control is doing, and why nothing is read.
    Status,
    /// Names the commands related to these words; runs none.
    Find(String), Unknown(String) }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Group { Reading, Agents, Replies }
impl Group {
    fn parse(w: &str) -> Option<Group> {
        Some(match w { "reading" | "read" | "playback" => Group::Reading, "agents" | "agent" | "switching" => Group::Agents, "replies" | "reply" | "replying" | "dictation" | "dictate" => Group::Replies, _ => return None })
    }
    fn name(self, zh: bool) -> &'static str { match (self, zh) { (Group::Reading, false) => "reading", (Group::Agents, false) => "agents", (Group::Replies, false) => "replies", (Group::Reading, true) => "阅读", (Group::Agents, true) => "智能体", (Group::Replies, true) => "回复" } }
}
/// One spoken command: the phrase in English and Chinese (`NAME` stands for an agent name), whether the short help lists it, what it does (English, Chinese),
/// and the related words, in either language, that `find_commands` finds it by.
pub struct Doc { pub group: Group, pub en: &'static str, pub zh: &'static str, pub brief: bool, pub does: [&'static str; 2], pub related: &'static str }
const fn doc(group: Group, en: &'static str, zh: &'static str, brief: bool, does: [&'static str; 2], related: &'static str) -> Doc { Doc { group, en, zh, brief, does, related } }
/// Every command the grammar parses, defined once: help is generated from it, "did you mean" and "find command" match against it, and a test parses each phrase so it cannot drift from `parse_commands`.
pub const COMMANDS: [Doc; 22] = [
    doc(Group::Reading, "play", "继续", true, ["starts or resumes reading", "开始或继续朗读"], "resume continue start unpause listen speak 播放 开始 朗读"),
    doc(Group::Reading, "stop", "暂停", true, ["stops reading", "停止朗读"], "quiet silence halt end shut mute 停止 安静"),
    doc(Group::Reading, "pause", "暂停", false, ["pauses reading and voice control", "暂停朗读和语音控制"], "wait hold suspend quiet silence break 等 停止"),
    doc(Group::Reading, "next", "下一个", true, ["skips forward", "向后跳"], "skip forward ahead later jump 跳过 前进"),
    doc(Group::Reading, "back", "上一个", true, ["goes back", "往回跳"], "rewind backward earlier previous repeat jump 后退 之前"),
    doc(Group::Reading, "latest message", "最新消息", true, ["goes to the newest message", "跳到最新消息"], "newest last recent bottom end jump 最后 底部"),
    doc(Group::Reading, "next message", "下一条消息", false, ["skips to the next message", "跳到下一条消息"], "skip forward later jump 跳过"),
    doc(Group::Reading, "previous message", "上一条消息", false, ["goes back one message", "回到上一条消息"], "back earlier last rewind before 之前 后退"),
    doc(Group::Reading, "first unread", "第一条未读", false, ["goes to the first unread message", "跳到第一条未读消息"], "new missed unseen oldest 新消息 错过"),
    doc(Group::Reading, "restart", "从头开始", false, ["reads the message from its start", "从头朗读这条消息"], "beginning start over top replay repeat 开头 重播"),
    doc(Group::Reading, "again", "重复", false, ["repeats the last sentence", "重复上一句"], "repeat replay say pardon missed 再说 重播"),
    doc(Group::Reading, "autoplay", "自动播放", true, ["switches automatic reading on or off", "开关自动朗读"], "automatic automatically toggle setting 自动 开关"),
    doc(Group::Reading, "autoplay on", "打开自动播放", false, ["reads new messages by itself", "自动朗读新消息"], "automatic automatically enable start 自动 打开"),
    doc(Group::Reading, "autoplay off", "关闭自动播放", false, ["stops reading new messages by itself", "不再自动朗读新消息"], "automatic automatically disable stop quiet 自动 关闭"),
    doc(Group::Agents, "next agent", "下一个智能体", true, ["switches to the next agent with news", "切换到下一个有新消息的智能体"], "switch thread topic conversation other change unread 线程 对话 切换"),
    doc(Group::Agents, "switch to NAME", "切换到NAME", true, ["opens that agent", "打开这个智能体"], "open go change thread topic conversation agent choose select 打开 线程 对话"),
    doc(Group::Agents, "switch back", "切回去", true, ["returns to the agent before", "回到之前的智能体"], "return previous last agent thread 返回 之前"),
    doc(Group::Agents, "send log", "发送日志", false, ["sends the log and recent voice for debugging", "发送日志和最近的语音"], "report bug problem debug broken error upload recording 报告 问题 故障"),
    doc(Group::Agents, "status", "状态", true, ["says what voice control is doing", "说明语音控制正在做什么"], "state silent silence nothing why doing happening stuck idle where 为什么 没声音 情况"),
    doc(Group::Agents, "find command", "查找命令", true, ["finds a command by related words", "按相关的词查找命令"], "search look help list how which 搜索 怎么 哪个"),
    doc(Group::Replies, "cancel", "取消", false, ["leaves command mode", "退出命令模式"], "exit quit leave close abort nevermind discard 退出 关闭"),
    doc(Group::Replies, "restore", "恢复", false, ["brings back a cancelled reply", "找回取消的回复"], "undo save recover back lost cancelled deleted draft reply text 找回 丢失 保存"),
];
impl Doc {
    pub fn phrase(&self, zh: bool) -> &'static str { if zh { self.zh } else { self.en } }
    pub fn takes_name(&self) -> bool { self.en.contains("NAME") }
}
/// The command closest to the misheard `heard`: at most one edit per three letters of the phrase (two for `latest message`), compared flat in both languages.
pub fn closest_command(heard: &str) -> Option<&'static Doc> {
    let h = normalize(heard).replace(' ', "");
    if h.chars().count() < 2 { return None; }
    COMMANDS.iter().filter(|d| !d.takes_name()).filter_map(|d| {
        let dist = [d.en, d.zh].iter().map(|p| { let f = p.replace(' ', ""); (edit_distance(&h, &f), f.chars().count()) }).filter(|(e, n)| *e > 0 && e * 3 <= *n).map(|x| x.0).min()?;
        Some((dist, d))
    }).min_by_key(|x| x.0).map(|x| x.1)
}
/// The most `find_commands` names at once: more is too long to listen to.
pub const FOUND_MAX: usize = 3;
/// The commands related to the words of `query`, best first: words of the phrase count most, then `related` words, then those of the description.
pub fn find_commands(query: &str) -> Vec<&'static Doc> {
    const FILLER: [&str; 24] = ["a", "an", "the", "to", "i", "my", "me", "it", "do", "can", "how", "for", "of", "and", "or", "that", "this", "is", "with", "want", "please", "command", "commands", "something"];
    let asked = normalize(query);
    let words: Vec<&str> = asked.split(' ').filter(|w| !w.is_empty() && !FILLER.contains(w)).collect();
    // "canceled" ~ "cancel", "saving" ~ "save": the same beginning; Chinese has no spaces, so there one word contains the other
    let like = |a: &str, b: &str| {
        if a == b { return true; }
        if has_han(a) || has_han(b) { return a.contains(b) || b.contains(a); }
        let same = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
        let (short, long) = (a.len().min(b.len()), a.len().max(b.len()));
        same >= 3 && same + 1 >= short && long - same <= 3
    };
    let hits = |text: &str| { let t = normalize(text); words.iter().filter(|w| t.split(' ').any(|x| !x.is_empty() && !FILLER.contains(&x) && like(w, x))).count() };
    let mut found: Vec<(usize, &Doc)> = COMMANDS.iter().map(|d| (4 * hits(d.en).max(hits(d.zh)) + 3 * hits(d.related) + hits(d.does[0]).max(hits(d.does[1])), d)).filter(|x| x.0 > 0).collect();
    found.sort_by_key(|x| std::cmp::Reverse(x.0));
    let best = found.first().map_or(0, |x| x.0);
    found.into_iter().filter(|x| x.0 * 2 >= best).take(FOUND_MAX).map(|x| x.1).collect()
}
/// The spoken answer to "find command `query`".
pub fn find_text(query: &str, zh: bool) -> String {
    if query.is_empty() { return if zh { "说查找命令，再说你想做什么。".into() } else { "Say find command, and then what you want to do.".into() }; }
    let found = find_commands(query);
    if found.is_empty() { return if zh { format!("没有找到和{query}相关的命令。说帮助查看所有命令。") } else { format!("No command found for {query}. Say help for the list.") }; }
    found.iter().map(|d| if zh { format!("{}：{}。", d.zh.replace("NAME", "某个名字"), d.does[1]) } else { format!("{}: {}.", d.en.replace("NAME", "a name"), d.does[0]) }).collect::<Vec<_>>().join(" ")
}
/// The spoken help: the grouped summary, or `group` in full. `words` are the start, end and cancel words as the human says them.
pub fn help_text(group: Option<Group>, zh: bool, words: [&str; 3]) -> String {
    let [start, end, cancel] = words;
    let list = |g: Group, all: bool| {
        let mut ps: Vec<String> = vec![];
        for d in COMMANDS.iter().filter(|d| d.group == g && (all || d.brief)) {
            let p = d.phrase(zh).replace("NAME", if zh { "某个名字" } else { "a name" });
            if !ps.contains(&p) { ps.push(p); }
        }
        ps.join(if zh { "、" } else { ", " })
    };
    let replies = |long: bool| match (zh, long) {
        (false, false) => format!("say {start} to dictate, {end} to send, {cancel} to cancel. The command restore brings a cancelled reply back"),
        (false, true) => format!("say {start}, then your reply. Say {end} to send it, or {cancel} to throw it away. The command restore brings back what you threw away. Inside command mode, say cancel to leave"),
        (true, false) => format!("说{start}开始口述，{end}发送，{cancel}取消。命令恢复可以找回取消的回复"),
        (true, true) => format!("说{start}，然后说出回复。说{end}发送，说{cancel}丢弃。命令恢复可以找回丢弃的内容。在命令模式里说取消退出"),
    };
    let more = if zh { "。说帮助阅读、帮助智能体或帮助回复了解更多。" } else { ". Say help reading, help agents or help replies for more." };
    let one = |g: Group, long: bool| { let body = match (g, long) { (Group::Replies, l) => replies(l), (g, l) => list(g, l) }; format!("{}{}{}", if zh { g.name(zh).to_string() } else { g.name(zh).replace("reading", "Reading").replace("agents", "Agents").replace("replies", "Replies") }, if zh { "：" } else { ": " }, body) };
    match group {
        Some(g) => format!("{}{}", one(g, true), match (g, zh) { (Group::Reading, false) => ". Add a number to move further, like next 3 or back 2.", (Group::Reading, true) => "。加数字可以多跳几条，比如下三条或上两条。", (Group::Agents, false) => ". For example, switch to human manager.", (Group::Agents, true) => "。比如，切换到某个智能体的名字。", _ => if zh { "。" } else { "." } }),
        None => [Group::Reading, Group::Agents, Group::Replies].iter().map(|g| one(*g, false)).collect::<Vec<_>>().join(if zh { "。" } else { ". " }) + more,
    }
}

fn number(w: &str) -> Option<u32> {
    if !w.is_empty() && w.len() <= 4 && w.bytes().all(|b| b.is_ascii_digit()) { return w.parse().ok().filter(|n| *n > 0); }
    Some(match w {
        "to" | "too" | "two" => 2, "won" | "one" => 1, "for" | "four" => 4, "three" => 3, "five" => 5, "six" => 6, "seven" => 7, "eight" => 8, "nine" => 9, "ten" => 10,
        "eleven" => 11, "twelve" => 12, "thirteen" => 13, "fourteen" => 14, "fifteen" => 15, "sixteen" => 16, "seventeen" => 17, "eighteen" => 18, "nineteen" => 19, "twenty" => 20,
        _ => return tens(w),
    })
}
fn tens(w: &str) -> Option<u32> { Some(match w { "thirty" => 30, "forty" => 40, "fifty" => 50, "sixty" => 60, "seventy" => 70, "eighty" => 80, "ninety" => 90, _ => return None }) }
/// A count that is surely a count (no homophone like "to" or "for"): digits, or a number word.
fn sure_count(w: &str) -> bool { !matches!(w, "to" | "too" | "for" | "won") && number(w).is_some() }
/// Two-token counts joined into one digit token: "twenty three" and "twenty-three" -> "23".
fn join_counts(tokens: &[&str]) -> Vec<String> {
    let flat: Vec<&str> = tokens.iter().flat_map(|t| t.split('-')).filter(|t| !t.is_empty()).collect();
    let mut out = vec![];
    let mut i = 0;
    while i < flat.len() {
        let unit = flat.get(i + 1).and_then(|u| number(u)).filter(|n| (1..=9).contains(n));
        if let (Some(t), Some(u)) = (number(flat[i]).filter(|n| (20..=90).contains(n) && n % 10 == 0), unit) { out.push((t + u).to_string()); i += 2; } else { out.push(flat[i].to_string()); i += 1; }
    }
    out
}
/// A whole phrase that is only navigation: "back", "previous message", "next three", "skip forward two", "again", "restart", "first unread".
pub fn nav_command(phrase: &str) -> Option<Nav> {
    // "skip backward three times", "skip back 3 steps": the count word may be followed by a unit
    let joined = join_counts(&words(phrase));
    let tokens: Vec<&str> = joined.iter().map(|s| s.as_str()).filter(|t| !matches!(*t, "times" | "time" | "steps" | "step")).collect();
    // "latest message", "last message", "final message", "newest message", "bottom": the newest message (so "last" here is not "back")
    let enders = ["latest", "last", "final", "newest"];
    if tokens.iter().all(|t| enders.contains(t) || ["message", "messages", "bottom", "go", "to", "the", "jump", "skip"].contains(t))
        && (tokens.contains(&"bottom") || matches!(tokens.as_slice(), ["latest"] | ["newest"]) || (tokens.iter().any(|t| enders.contains(t)) && tokens.iter().any(|t| t.starts_with("message")))) {
        return Some(Nav { dir: 1, whole: true, count: 1, unread: false, restart: false, end: true });
    }
    let whole = tokens.iter().any(|t| *t == "message" || *t == "messages");
    let mut rest: Vec<&str> = tokens.iter().copied().filter(|t| *t != "message" && *t != "messages").collect();
    if rest.len() >= 3 && rest[0] == "go" && rest[1] == "back" { rest.remove(0); }   // "go back 3 messages" (a bare "go back" switches back)
    let nav = |dir, count| Some(Nav { dir, whole, count, unread: false, restart: false, end: false });
    if !rest.is_empty() && rest.len() <= 5 && rest.contains(&"unread") && rest.iter().all(|t| ["first", "unread", "go", "to", "the", "skip"].contains(t)) { return Some(Nav { dir: 1, whole: true, count: 1, unread: true, restart: false, end: false }); }
    let dir_word = |w: &str| match w { "forward" | "forwards" | "ahead" | "next" => Some(1), "backward" | "backwards" | "back" | "previous" | "last" => Some(-1), _ => None };
    if rest.first() == Some(&"skip") && rest.len() <= 3 {
        if let Some(d) = rest.get(1).and_then(|w| dir_word(w)) {
            let c = if rest.len() == 3 { number(rest[2]) } else { Some(1) };
            if let Some(c) = c { return nav(d, c); }
        }
    }
    let starts = ["restart", "start", "beginning", "top"];
    if !rest.is_empty() && rest.len() <= 3 && rest.iter().all(|t| starts.contains(t) || ["from", "the", "go", "to"].contains(t)) && rest.iter().any(|t| starts.contains(t)) { return Some(Nav { dir: -1, whole: true, count: 1, unread: false, restart: true, end: false }); }
    let kind = |t: &str| match t { "back" | "previous" | "last" => Some(-1), "next" | "skip" | "forward" => Some(1), "again" | "repeat" => Some(0), _ => None };
    if rest.len() == 2 {
        if let (Some(n), None) = (number(rest[1]), number(rest[0])) { if let Some(d) = kind(rest[0]) { if d != 0 { return nav(d, n); } } }
    }
    if rest.is_empty() || rest.len() > 5 { return None; }
    let dirs: Vec<Option<i32>> = rest.iter().map(|t| kind(t)).collect();
    if dirs.iter().any(|d| d.is_none()) || dirs.iter().any(|d| *d != dirs[0]) { return None; }
    let d = dirs[0]?;
    nav(d, if d == 0 { 1 } else { rest.len() as u32 })
}

/// "switch back" and its hearings: fused ("switchback"), "switched back", "which back", "twitch back", "go back", "previous agent".
fn switch_back(ws: &[&str]) -> usize {
    if ws.len() >= 3 && ws[0] == "go" && ws[1] == "back" && (sure_count(ws[2]) || ws[2].starts_with("message")) { return 0; }   // "go back 3 messages" is navigation
    let joined = ws.iter().take(3).copied().collect::<Vec<_>>();
    let sw = |w: &str| matches!(w, "switch" | "switched" | "switching" | "which" | "twitch" | "swish");
    match joined.as_slice() {
        [a, ..] if matches!(*a, "switchback" | "switchedback") => 1,
        [a, "back", "to", ..] if sw(a) || *a == "go" => if joined.get(3).is_some() || ws.len() >= 3 { ws.len().min(5) } else { 2 },
        [a, "back", ..] if sw(a) || *a == "go" => 2,
        ["previous", "agent", ..] => 2,
        ["switch", "to", "previous", ..] | ["switch", "to", "the", "previous", ..] => ws.len().min(4),
        _ => 0,
    }
}
fn next_agent(ws: &[&str]) -> usize {
    let sw = |w: &str| matches!(w, "switch" | "which" | "twitch" | "swish" | "go");
    let tail = |i: usize| matches!(ws.get(i).copied(), Some("agent" | "thread" | "unread" | "one"));
    match ws {
        ["next", "agent" | "thread" | "unread" | "one", ..] => if ws.get(2) == Some(&"agent") || ws.get(2) == Some(&"thread") { 3 } else { 2 },
        [a, "next", ..] if sw(a) => if tail(2) { 3 } else { 2 },
        [a, "to", "next", ..] if sw(a) => if tail(3) { 4 } else { 3 },
        [a, "to", "the", "next", ..] if sw(a) => if tail(4) { 5 } else { 4 },
        _ => 0,
    }
}
/// "autoplay", "autoplay on", "turn off auto play", "turn autoplay off", "toggle autoplay": the words it takes (0: not this) and what is asked.
fn autoplay(ws: &[&str]) -> (usize, Option<bool>) {
    let name = |ws: &[&str]| match ws { ["autoplay" | "autoplays" | "autoplaying" | "autoplayed", ..] => 1, ["auto" | "otto", "play" | "plays" | "playing" | "played" | "player", ..] => 2, _ => 0 };
    let state = |w: Option<&&str>| match w { Some(&"on") => Some(true), Some(&"off" | &"of") => Some(false), _ => None };
    let the = |n: usize| n + usize::from(matches!(ws.get(n), Some(&"the" | &"my")));
    let (n, asked) = match ws {
        ["turn" | "turned" | "switch" | "set", w, ..] if state(Some(w)).is_some() => (the(2), state(Some(w))),
        ["turn" | "turned" | "switch" | "set" | "toggle", ..] => (the(1), None),
        ["enable" | "start", ..] => (the(1), Some(true)),
        ["disable" | "stop", ..] => (the(1), Some(false)),
        _ => (0, None),
    };
    let k = name(&ws[n.min(ws.len())..]);
    if k == 0 { return (0, None); }
    match (asked, state(ws.get(n + k))) { (None, Some(on)) => (n + k + 1, Some(on)), _ => (n + k, asked) }
}
fn send_log(ws: &[&str]) -> usize {
    let v = |w: &str| matches!(w, "send" | "sand" | "stand" | "sat" | "set" | "upload");
    match ws {
        [a, "the", "log" | "logs", ..] if v(a) => 3,
        [a, "debug", "log", ..] if v(a) => 3,
        [a, "log" | "logs", ..] if v(a) => 2,
        // asking to send the voice is a command, not a reply: the log goes with the recent voice
        [a, "the" | "my" | "recent", "voice" | "recording", ..] if v(a) => 3,
        [a, "voice" | "recording", ..] if v(a) => 2,
        [a] if v(&a.trim_end_matches("log")) && a.ends_with("log") && a.len() > 3 => 1,   // "satlog"
        _ => 0,
    }
}

/// "restore", "restore my previous input", "undo", "undo the cancel": the reply a cancel discarded comes back.
const RESTORE_TAIL: [&str; 17] = ["the", "my", "that", "it", "last", "previous", "input", "inputs", "reply", "message", "text", "cancel", "cancelled", "canceled", "cancellation", "please", "back"];
fn restore(ws: &[&str]) -> usize {
    let n = match ws { ["restore" | "restored" | "restores" | "undo", ..] => 1, ["re", "store", ..] | ["un", "do", ..] => 2, _ => return 0 };
    n + ws[n..].iter().take_while(|w| RESTORE_TAIL.contains(w)).count()
}
/// "find command WORDS": how many words the request itself takes; everything after them is what is looked for.
fn find_command(ws: &[&str]) -> usize {
    let n = match ws { ["find" | "fine" | "search" | "look", "command" | "commands", ..] => 2, ["find" | "search" | "look", "a" | "the" | "for", "command" | "commands", ..] => 3, _ => return 0 };
    n + usize::from(matches!(ws.get(n), Some(&"for" | &"to" | &"about")))
}
/// The whole of what is said, so that an agent whose name begins with "status" is still found by its name.
fn status(ws: &[&str]) -> bool { matches!(ws.strip_suffix(&["please"]).unwrap_or(ws), ["status"] | ["voice", "status"] | ["what", "s", "going", "on"] | ["whats", "going", "on"] | ["what", "is", "going", "on"]) }
/// `t`, transcribed in the utterance that said "restore", without the words of that phrase at its start.
pub fn after_restore(t: &str) -> String {
    let ws = words(t);
    let norm: Vec<String> = ws.iter().map(|w| normalize(w)).collect();
    let i = norm.iter().take_while(|w| RESTORE_TAIL.contains(&w.as_str())).count();
    ws[i..].join(" ")
}
/// The text said before the cancel word.
pub fn before_cancel(t: &str, cancel: &str) -> String {
    let ws = words(t);
    ws.iter().position(|w| has_cancel_word(w, cancel)).map_or_else(|| t.to_string(), |i| ws[..i].join(" "))
}

/// Words after the command word, parsed in order: "next three back one switch to human manager". Names after "switch to" take the rest of the utterance.
pub fn parse_commands(text: &str, command: &str, cancel: &str) -> Vec<Cmd> {
    let all = normalize(text);
    let mut owned: Vec<&str> = vec![];
    let mut after_word: Vec<bool> = vec![];   // the command word was said right before it
    let mut word = false;
    for w in all.split(' ').filter(|w| !w.is_empty()) {
        if is_command_word(w, command) { word = true; } else { owned.push(w); after_word.push(word); word = false; }
    }
    let mut ts = owned.clone();
    let mut out = vec![];
    while !ts.is_empty() {
        let n = find_command(&ts);
        if n > 0 { out.push(Cmd::Find(ts[n..].join(" "))); break; }
        if status(&ts) { out.push(Cmd::Status); break; }
        let n = restore(&ts);
        if n > 0 { ts.drain(..n); out.push(Cmd::Restore); break; }
        let (n, on) = autoplay(&ts);
        if n > 0 { ts.drain(..n); out.push(Cmd::Autoplay(on)); continue; }
        let n = send_log(&ts);
        if n > 0 { ts.drain(..n); out.push(Cmd::SendLog); continue; }
        let n = next_agent(&ts);
        if n > 0 { ts.drain(..n); out.push(Cmd::NextAgent); break; }
        let n = switch_back(&ts);
        if n > 0 { ts.drain(..n); out.push(Cmd::SwitchBack); break; }
        if matches!(ts[0], "switch" | "switched" | "switching" | "go") && matches!(ts.get(1), Some(&"to" | &"agent" | &"agents")) {
            let skip = if matches!(ts[1], "agent" | "agents") && ts.get(2) == Some(&"to") { 3 } else { 2 };
            // the name ends where the command word is said again ("switch to beta {command} back one message")
            let (skip, gone) = (skip.min(ts.len()), owned.len() - ts.len());
            let end = (skip + 1..ts.len()).find(|i| after_word[gone + i]).unwrap_or(ts.len());
            out.push(Cmd::SwitchTo(ts[skip..end].join(" ")));
            ts.drain(..end);
            continue;
        }
        if matches!(ts[0], "help" | "commands") || ts.starts_with(&["what", "can", "i", "say"]) {
            let n = if ts[0] == "what" { 4 } else { 1 };
            ts.drain(..n);
            let g = ts.first().and_then(|w| Group::parse(w));
            if g.is_some() { ts.remove(0); }
            out.push(Cmd::Help(g));
            continue;
        }
        if leaves_command(&ts[..ts.len().min(2)].join(" "), cancel) || is_cancel_word(ts[0], cancel) || ts[0] == "cancel" { out.push(Cmd::Cancel); break; }
        if let Some(take) = (1..=ts.len().min(5)).rev().find(|n| nav_command(&ts[..*n].join(" ")).is_some()) {
            let nav = nav_command(&ts[..take].join(" ")).unwrap_or_else(|| unreachable!());
            ts.drain(..take);
            out.push(Cmd::Nav(nav));
            continue;
        }
        let t = ts.remove(0);
        out.push(match t { "stop" | "wait" => Cmd::Stop, "pause" => Cmd::Pause, "play" | "resume" | "continue" => Cmd::Play, _ => Cmd::Unknown(t.to_string()) });
    }
    out
}

pub fn positive(w: &str) -> bool { matches!(w.trim_end_matches(" please"), "positive" | "yes" | "yeah" | "yep" | "sure" | "ok" | "okay" | "correct" | "do it" | "对" | "是" | "对的" | "好的") }
/// What was said after our own question ("Which agent?", in either language) where the microphone heard both; `None`: only the question.
pub fn said_after_question(w: &str) -> Option<String> {
    let mut rest = w;
    for q in ["which agent", "哪个智能体"] { if let Some(i) = rest.find(q) { if i == 0 || rest.starts_with("no agent called") { rest = rest[i + q.len()..].trim_start(); } } }
    if rest.is_empty() { None } else { Some(rest.to_string()) }
}
/// An answer without the words around the name: "the paper one please" -> "paper".
pub fn bare_answer(w: &str) -> String {
    w.split(' ').filter(|x| !["the", "one", "please", "agent", "uh", "um", "i", "said", "mean", "want", "it", "is", "s", "called", "named", "switch", "go", "to", "thread"].contains(x)).collect::<Vec<_>>().join(" ")
}
pub fn negative(w: &str) -> bool { matches!(w, "negative" | "no" | "nope" | "cancel" | "cancel that" | "none" | "never mind" | "scratch that" | "stop") }

// ---- agent names ----
#[derive(Clone, Debug, Default)]
pub struct Topic { pub name: String, pub max_id: u64, pub unread: u32, /** Lower first; negative ones are usual. */ pub prio: Option<i64>, pub closed: bool, pub urgent: bool }
/// Unread threads sort above read ones, urgent ones first: the order of the thread list, one for every shell.
/// Unread urgent-channel threads, other unread, read; inside a group by the human manager's priority (lower first, unset last), then newest first (stable). A closed (retired) thread is left out unless it has unread messages or is the one shown (`cur`).
pub fn rank_threads(raw: &[Topic], cur: &str) -> Vec<Topic> {
    let mut v: Vec<Topic> = raw.iter().filter(|t| !t.closed || t.unread > 0 || t.name == cur).cloned().collect();
    v.sort_by_key(|t| (if t.unread == 0 { 2 } else if t.urgent { 0 } else { 1 }, t.prio.unwrap_or(i64::MAX), std::cmp::Reverse(t.max_id)));
    v
}
/// Only an explicit close retires a thread.
/// An urgent channel only leads to the real one: opening `urgent · X` opens the agents' thread `X` when it exists, named `X` (web)
/// or `AMH > X` (nvim), case aside (nvim's rule; DESIGN step 5, item 10). Returns that thread's name as listed.
pub fn redirect_of(name: &str, all: &[Topic]) -> Option<String> {
    let real = name.strip_prefix("urgent · ")?;
    let is = |n: &str| n.eq_ignore_ascii_case(real);
    all.iter().find(|t| is(&t.name) || t.name.strip_prefix("AMH > ").is_some_and(is)).map(|t| t.name.clone())
}
fn abbreviation(w: &str) -> Option<&'static str> {
    Some(match w { "mgr" => "manager", "manager" => "mgr", "viz" => "visualization", "impl" => "implementation", "cfg" => "config", "config" => "cfg", "dev" => "developer", "ops" => "operations", "eval" => "evaluation", "exp" => "experiment", "doc" | "docs" => "documentation", "repo" => "repository", "infra" => "infrastructure", "ui" => "uiclient", "pr" => "pullrequest", "ci" => "continuous", "ml" => "machinelearning", "db" => "database", _ => return None })
}
fn name_words(name: &str) -> String { normalize(&name.replace(['_', '-'], " ")) }
fn same(a: &str, b: &str) -> bool {
    let ab = |x: &str, y: &str| abbreviation(x).is_some_and(|e| e == y || (y.len() >= 3 && e.starts_with(y)));
    a == b || ab(a, b) || ab(b, a) || (a.len() >= 3 && b.starts_with(a)) || (b.len() >= 3 && a.starts_with(b)) || (a.len() >= 4 && edit_distance(a, b) <= 1)
}
/// 0..1: how well every spoken word matches some word of the topic name ("human manager" ~ human_mgr).
pub fn token_score(query: &str, name: &str) -> f64 {
    let (q, n) = (normalize(query), name_words(name));
    let (qs, ns): (Vec<&str>, Vec<&str>) = (q.split(' ').filter(|s| !s.is_empty()).collect(), n.split(' ').filter(|s| !s.is_empty()).collect());
    if qs.is_empty() || ns.is_empty() { return 0.0; }
    let matched = qs.iter().filter(|x| ns.iter().any(|y| same(x, y))).count() as f64 / qs.len() as f64;
    let cover = ns.iter().filter(|y| qs.iter().any(|x| same(x, y))).count() as f64 / ns.len() as f64;
    if matched == 1.0 { 0.7 + 0.3 * cover } else { matched * 0.7 }
}
/// Letters said by name before a number, as in "em one": "m1".
fn join_letters(q: &str) -> String {
    let ws: Vec<&str> = q.split(' ').filter(|w| !w.is_empty()).collect();
    let (mut out, mut i): (Vec<String>, usize) = (vec![], 0);
    while i < ws.len() {
        let letter = if ws[i] == "em" { "m" } else { ws[i] };
        let digit = ws.get(i + 1).and_then(|n| match *n { "one" | "1" => Some("1"), "two" | "2" => Some("2"), "three" | "3" => Some("3"), "four" | "4" => Some("4"), _ => None });
        match digit { Some(d) if letter.len() == 1 && letter.chars().all(|c| c.is_ascii_lowercase()) && letter != "a" => { out.push(format!("{letter}{d}")); i += 2; } _ => { out.push(ws[i].to_string()); i += 1; } }
    }
    out.join(" ")
}
/// No needless question after a name said in full: the one name of which every word was said, and
/// with no word said beside it. The name as said comes first, then words that are nearly the same, then words that only begin alike ("vids" for "viz").
fn said_in_full(r: &[(Topic, f64)], q: &str) -> Option<usize> {
    let flat = |t: &str| t.replace(' ', "");
    let loose = |a: &str, b: &str| same(a, b) || (a.len() >= 3 && b.len() >= 3 && a.is_char_boundary(2) && b.starts_with(&a[..2]) && edit_distance(a, b) <= 2);
    let qs: Vec<&str> = q.split(' ').filter(|s| !s.is_empty()).collect();
    let full = |name: &str, eq: &dyn Fn(&str, &str) -> bool| { let n = name_words(name); let ns: Vec<&str> = n.split(' ').filter(|s| !s.is_empty()).collect();
        !ns.is_empty() && qs.iter().all(|x| ns.iter().any(|y| eq(x, y))) && ns.iter().all(|y| qs.iter().any(|x| eq(x, y))) };
    let only = |ok: &dyn Fn(&str) -> bool| { let mut hits = r.iter().enumerate().filter(|(_, x)| ok(&x.0.name)).map(|(i, _)| i); let first = hits.next(); (first.is_some(), first.filter(|_| hits.next().is_none())) };
    for step in [only(&|n| flat(&name_words(n)) == flat(q)), only(&|n| full(n, &same)), only(&|n| full(n, &loose))] { if step.0 { return step.1; } }
    None
}
/// Topics ranked by how well they match `query`; urgent-channel threads count only when "urgent" was said or nothing else matches (else an urgent thread is not offered).
pub fn rank_topics(topics: &[Topic], query: &str) -> Vec<(Topic, f64)> {
    let (all, query) = (query, &join_letters(&normalize(query))[..]);
    let q = normalize(query);
    let q_flat = q.replace(' ', "");
    if q_flat.is_empty() { return topics.iter().map(|t| (t.clone(), 1.0)).collect(); }
    let mut r: Vec<(Topic, f64)> = topics.iter().map(|t| {
        let name = name_words(&t.name);
        let flat = name.replace(' ', "");
        let ts = token_score(query, &t.name);
        let score = if ts >= 0.85 { ts } else if flat == q_flat { 1.0 } else if flat.contains(&q_flat) { 0.9 } else if q.split(' ').all(|w| name.contains(w)) { 0.8 }
            else { 1.0 - edit_distance(&flat.chars().take(q_flat.len() + 2).collect::<String>(), &q_flat) as f64 / q_flat.len().max(1) as f64 };
        (t.clone(), score)
    }).filter(|x| x.1 >= 0.4).collect();
    r.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(b.0.max_id.cmp(&a.0.max_id)));
    let urgent = |n: &str| n.starts_with("urgent · ");
    let said_urgent = q.contains("urgent") || all.contains("紧急");
    let any_plain = r.iter().any(|x| !urgent(&x.0.name));
    r.retain(|x| !urgent(&x.0.name) || said_urgent || !any_plain);
    if let Some(i) = said_in_full(&r, &q) {
        let mut one = r.remove(i); one.1 = 1.0;
        for x in &mut r { x.1 = x.1.min(0.84); }   // a clear winner (`clear_winner`)
        r.insert(0, one);
    }
    r
}
/// The top match is clearly better than the next.
pub fn clear_winner(r: &[(Topic, f64)]) -> bool { !r.is_empty() && r[0].1 >= 0.8 && (r.len() == 1 || r[0].1 - r[1].1 >= 0.15) }
/// The answer to an open switch question: the picked name. A numbered list also accepts the name itself.
pub fn choice_answer(w: &str, names: &[String], confirm: bool, topics: &[Topic]) -> Option<String> {
    if confirm { return if positive(w) { names.first().cloned() } else { None }; }
    let t: Vec<&str> = w.split(' ').filter(|s| !s.is_empty()).collect();
    let n = if t.first().is_some_and(|x| *x == "number" || *x == "the") { t.get(1).copied() } else if t.len() == 1 { Some(t[0]) } else { None };
    if let Some(n) = n {
        let i = ["one first 1 won", "two second 2 to too", "three third 3"].iter().position(|g| g.split(' ').any(|x| x == n));
        if let Some(i) = i { return names.get(i).cloned(); }
    }
    let q = w.trim_start_matches("switch to ").trim_start_matches("go to ").trim_start_matches("agent ");
    let r = rank_topics(topics, q);
    if !w.is_empty() && clear_winner(&r) { Some(r[0].0.name.clone()) } else { None }
}
