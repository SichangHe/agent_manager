//! Message chunking and speech text, one implementation for the web app, the relay's pre-render and nvim_zulip.
//! 🧑 2026-12-19 (the manager's request, the human's rule): "the web app and Neovim get the same features via the core; the shells only render core actions."
//!
//! `message_chunks(content, flags)` reads a message's Markdown and returns its blocks (paragraph, bullet, heading, code, table, attachment mark), the
//! chunks to speak (one speech request each) and the footer line ranges. `speech_text` is what a speech engine should say for a piece of Markdown.
//!
//! Picks between the two older implementations (web `text.mjs`, nvim `voice.lua`), see `core/BUGS.md` "chunking":
//! - sentences end at `.!?` (and the fullwidth `。！？`) followed by white space; `63.7`, `v2.0`, `vs. `, and a `.` before a lowercase word ("e.g. this") do not end one (web's ICU rules; nvim's pattern had none of the last two)
//! - the 240-character limit counts the spoken text (nvim), not the Markdown, so a long link target does not split a chunk
//! - a chunk's speech over 1800 characters is split into several chunks (web), not cut off (nvim)
//! - tables, attachments (never spoken), footers by the web's rule, `#` to six, quotes wrapped per chunk (web)
//! - a block with no letter or digit in its speech ("---") is not spoken, in any script (nvim's rule, but Unicode; its `%w` dropped Chinese)
//! - the paragraph mark is part of the speech of the chunk that ends a paragraph, bullet or heading (web; nvim added it at play time)
//! - with local speech the first chunk is split short (nvim only so far, now for both)
//!
//! Wire form of the result (`message_chunks`): records separated by `\x1e`, fields by `\x1f`, cells by `\x1d`, table rows by `\x1c`; the input's own
//! `\x1c` to `\x1f` become spaces.
//! - `B kind text quote first last n head rows`: a block; `kind` is `p li h code table att`, `quote` the block quote's number or empty, `first`/`last` its 1-based lines in the input
//! - `C block idx r c flags text speech`: a chunk of block number `block` (0-based); `idx` numbers the spoken ones (`-1`: not spoken); `r`/`c` only in tables; `flags` bit 0 ends its block, 1 starts a quote, 2 ends a quote
//! - `F first last`: a footer (heading and bullets), lines in the input

/// Characters of speech in a chunk before the next sentence starts a new one.
pub const MAX_CHUNK_CHARS: usize = 240;
/// Characters a speech engine gets in one request.
pub const MAX_TTS_CHARS: usize = 1800;
/// With local speech, the first chunk of a message is split short: as many sentences as fit in this many characters (at least one).
pub const FIRST_CHUNK_CHARS: usize = 80;
/// Appended to the speech of the chunk that ends a paragraph, bullet or heading: the speech engine adds a pause there.
pub const PARAGRAPH_END: char = '\u{2029}';
const ATT: char = '\u{e000}';

/// `message_chunks` flags: the input is a whole message (its `[task] title` first line is not text); the first spoken chunk is split short; only the footers are wanted.
pub const CONTENT: u32 = 1;
pub const FIRST_SHORT: u32 = 2;
pub const FOOTERS_ONLY: u32 = 4;

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | '\u{a0}' | '\u{1680}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}') || ('\u{2000}'..='\u{200a}').contains(&c)
}
fn is_word(c: char) -> bool { c.is_ascii_alphanumeric() || c == '_' }
fn trim(s: &str) -> &str { s.trim_matches(is_space) }
fn trim_start(s: &str) -> &str { s.trim_start_matches(is_space) }
fn len(s: &str) -> usize { s.chars().count() }

// ---- sentences ----

fn is_term(c: char) -> bool { matches!(c, '.' | '!' | '?' | '。' | '！' | '？') }
fn is_wide_term(c: char) -> bool { matches!(c, '。' | '！' | '？') }
fn is_closer(c: char) -> bool { matches!(c, '"' | '\'' | '”' | '’' | ')' | ']' | '}' | '»' | '」' | '』' | '）' | '】') }

/// The sentences of `text`, each with its trailing white space.
pub fn split_sentences(text: &str) -> Vec<String> {
    let cs: Vec<char> = text.chars().collect();
    let n = cs.len();
    let (mut out, mut start, mut i) = (Vec::new(), 0, 0);
    while i < n {
        if !is_term(cs[i]) { i += 1; continue; }
        let run_start = i;
        while i < n && is_term(cs[i]) { i += 1; }
        let run_end = i;
        while i < n && is_closer(cs[i]) { i += 1; }
        if i >= n { break; }
        if is_wide_term(cs[run_end - 1]) {
            while i < n && is_space(cs[i]) { i += 1; }
            out.push(cs[start..i].iter().collect());
            start = i;
            continue;
        }
        if !is_space(cs[i]) { continue; }   // "63.7", "v2.0": no white space after the dot
        let mut j = i;
        while j < n && is_space(cs[j]) { j += 1; }
        let dots = cs[run_start..run_end].iter().all(|&c| c == '.');
        let lower_next = dots && j < n && cs[j].is_lowercase();
        let vs = dots && run_end - run_start == 1 && run_start >= 2 && cs[run_start - 2] == 'v' && cs[run_start - 1] == 's' && (run_start == 2 || !is_word(cs[run_start - 3]));
        if lower_next || vs { i = j; continue; }
        out.push(cs[start..j].iter().collect());
        start = j;
        i = j;
    }
    if start < n { out.push(cs[start..].iter().collect()); }
    out
}

// ---- speech text ----

/// `![alt](target)` and `[text](target)` become their text.
fn strip_links(s: &[char]) -> Vec<char> {
    let n = s.len();
    let (mut out, mut i) = (Vec::new(), 0);
    'next: while i < n {
        let from = if s[i] == '!' && i + 1 < n && s[i + 1] == '[' { i + 1 } else if s[i] == '[' { i } else { out.push(s[i]); i += 1; continue };
        if let Some(close) = (from + 1..n).find(|&k| s[k] == ']') {
            if close + 1 < n && s[close + 1] == '(' {
                if let Some(end) = (close + 2..n).find(|&k| s[k] == ')') {
                    out.extend_from_slice(&s[from + 1..close]);
                    i = end + 1;
                    continue 'next;
                }
            }
        }
        out.push(s[i]);
        i += 1;
    }
    out
}

fn strip_urls(s: &[char]) -> Vec<char> {
    let n = s.len();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < n {
        let rest = |p: &str| p.chars().enumerate().all(|(k, c)| s.get(i + k) == Some(&c));
        let head = if rest("https://") { 8 } else if rest("http://") { 7 } else { 0 };
        if head > 0 && i + head < n && !is_space(s[i + head]) {
            let mut j = i + head;
            while j < n && !is_space(s[j]) { j += 1; }
            out.extend("link".chars());
            i = j;
        } else { out.push(s[i]); i += 1; }
    }
    out
}

fn strip_code_ticks(s: &[char]) -> Vec<char> {
    let n = s.len();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < n {
        if s[i] == '`' {
            if let Some(close) = (i + 1..n).find(|&k| s[k] == '`') {
                out.extend_from_slice(&s[i + 1..close]);
                i = close + 1;
                continue;
            }
        }
        out.push(s[i]);
        i += 1;
    }
    out
}

fn strip_emphasis(s: &[char]) -> Vec<char> {
    let n = s.len();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < n {
        if s[i] == '*' { i += 1; }
        else if (s[i] == '_' || s[i] == '~') && s.get(i + 1) == Some(&s[i]) { i += 2; }
        else { out.push(s[i]); i += 1; }
    }
    out
}

/// "terminal_viz" is said "terminal viz".
fn underscores(s: &[char]) -> Vec<char> {
    let n = s.len();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < n {
        if is_word(s[i]) && i + 2 < n && s[i + 1] == '_' && is_word(s[i + 2]) { out.push(s[i]); out.push(' '); i += 2; } else { out.push(s[i]); i += 1; }
    }
    out
}

fn digit(s: &[char], i: usize) -> bool { s.get(i).is_some_and(|c| c.is_ascii_digit()) }
fn has(s: &[char], i: usize, c: char) -> bool { s.get(i) == Some(&c) }
fn space_at(s: &[char], i: usize) -> bool { s.get(i).is_some_and(|&c| is_space(c)) }
/// `[signs]?\$?\d` at `i`.
fn number_ahead(s: &[char], i: usize, signs: &str, dollar: bool) -> bool {
    let mut k = i;
    if s.get(k).is_some_and(|c| signs.contains(*c)) { k += 1; }
    if dollar && has(s, k, '$') { k += 1; }
    digit(s, k)
}
/// `\d+(\.\d+)?` at `i`: the end of the number, if there is one.
fn number_end(s: &[char], i: usize) -> Option<usize> {
    if !digit(s, i) { return None; }
    let mut k = i;
    while digit(s, k) { k += 1; }
    if has(s, k, '.') && digit(s, k + 1) { k += 1; while digit(s, k) { k += 1; } }
    Some(k)
}
fn push_str(out: &mut Vec<char>, t: &str) { out.extend(t.chars()); }

const UNITS: [&str; 14] = ["hour", "hr", "h", "day", "week", "month", "mo", "year", "yr", "minute", "min", "second", "sec", "s"];
fn unit_word(u: &str) -> &str { match u { "hr" | "h" => "hour", "mo" => "month", "yr" => "year", "min" => "minute", "sec" | "s" => "second", other => other } }

/// Spoken form of numbers next to symbols. The speech engine drops or garbles a number in these cases (measured with the production TTS and STT workers, 2026-11-17):
/// "~2%/hour" is spoken as "hour", "≈6.0%" as "percent", "~$5" as nothing, "6.0–8.0%" as "six zero eight zero percent", "+6.0%" as "plus six zero percent",
/// "3%→8%" as "three percent. Tried eight percent"; "<6%" and ">6%" lose the comparison.
pub fn speak_numbers(text: &str) -> String {
    let mut s: Vec<char> = text.chars().collect();
    // "~5", "≈6.0%", "~$5"
    s = scan(&s, |s, i, out| {
        if !matches!(s[i], '~' | '≈' | '∼') { return None; }
        let k = if space_at(s, i + 1) && number_ahead(s, i + 2, "$+-−", true) { i + 2 } else if number_ahead(s, i + 1, "$+-−", true) { i + 1 } else { return None };
        push_str(out, "about ");
        Some(k)
    });
    // arrows
    s = scan(&s, |s, i, out| {
        let arrow = |k: usize| -> usize { if has(s, k, '→') || has(s, k, '⇒') { 1 } else if has(s, k, '-') && has(s, k + 1, '>') { 2 } else { 0 } };
        let (start, a) = if space_at(s, i) && arrow(i + 1) > 0 { (i + 1, arrow(i + 1)) } else if arrow(i) > 0 { (i, arrow(i)) } else { return None };
        let mut k = start + a;
        if space_at(s, k) { k += 1; }
        push_str(out, " to ");
        Some(k)
    });
    // "<6%", ">4%"
    for (mark, said) in [('<', "less than "), ('>', "more than ")] {
        s = scan(&s, |s, i, out| {
            let (prefix, at) = if i == 0 && s[0] == mark { (None, 0) } else if (is_space(s[i]) || s[i] == '(') && has(s, i + 1, mark) { (Some(s[i]), i + 1) } else { return None };
            let k = if space_at(s, at + 1) && number_ahead(s, at + 2, "", true) { at + 2 } else if number_ahead(s, at + 1, "", true) { at + 1 } else { return None };
            if let Some(p) = prefix { out.push(p); }
            push_str(out, said);
            Some(k)
        });
    }
    // "1–2", "6.0–8.0%": an en or em dash between numbers is a range
    s = scan(&s, |s, i, out| {
        if !digit(s, i) { return None; }
        let dash = |k: usize| has(s, k, '–') || has(s, k, '—');
        let d = if space_at(s, i + 1) && dash(i + 2) { i + 2 } else if dash(i + 1) { i + 1 } else { return None };
        let k = if space_at(s, d + 1) && number_ahead(s, d + 2, "-+", true) { d + 2 } else if number_ahead(s, d + 1, "-+", true) { d + 1 } else { return None };
        out.push(s[i]);
        push_str(out, " to ");
        Some(k)
    });
    // "50-60%" (a hyphen between plain numbers may be a date or an id: left alone)
    s = scan(&s, |s, i, out| {
        let e = number_end(s, i)?;
        let h = if space_at(s, e) && has(s, e + 1, '-') { e + 1 } else if has(s, e, '-') { e } else { return None };
        let ahead = |k: usize| number_end(s, k).is_some_and(|m| has(s, m, '%') || (space_at(s, m) && has(s, m + 1, '%')));
        let k = if space_at(s, h + 1) && ahead(h + 2) { h + 2 } else if ahead(h + 1) { h + 1 } else { return None };
        out.extend_from_slice(&s[i..e]);
        push_str(out, " to ");
        Some(k)
    });
    // "6.0%" and "6.0 to 8.0%": the spoken ".0" garbles
    s = scan(&s, |s, i, out| {
        if !digit(s, i) || !has(s, i + 1, '.') || !has(s, i + 2, '0') { return None; }
        let mut k = i + 2;
        while has(s, k, '0') { k += 1; }
        let pct = has(s, k, '%') || (space_at(s, k) && has(s, k + 1, '%'));
        let to = {
            let mut m = k;
            while space_at(s, m) { m += 1; }
            m > k && has(s, m, 't') && has(s, m + 1, 'o') && { let mut q = m + 2; while space_at(s, q) { q += 1; } q > m + 2 && number_ahead(s, q, "-+", false) }
        };
        if !(pct || to) { return None; }
        out.push(s[i]);
        Some(k)
    });
    // "10k", "$1.5k" (spoken as the letter K otherwise)
    s = scan(&s, |s, i, out| {
        if !digit(s, i) { return None; }
        let mut e = i + 1;
        if has(s, e, '.') && digit(s, e + 1) { e += 1; while digit(s, e) { e += 1; } }
        let k = if space_at(s, e) && matches!(s.get(e + 1), Some('k' | 'K')) { e + 2 } else if matches!(s.get(e), Some('k' | 'K')) { e + 1 } else { return None };
        if s.get(k).is_some_and(|&c| is_word(c) || c == '-') { return None; }
        out.extend_from_slice(&s[i..e]);
        push_str(out, " thousand");
        Some(k)
    });
    // "2.5M", "779M"; "M1" (a chip) has no digit before the M
    s = scan(&s, |s, i, out| {
        if !digit(s, i) { return None; }
        let mut e = i + 1;
        if has(s, e, '.') && digit(s, e + 1) { e += 1; while digit(s, e) { e += 1; } }
        if !has(s, e, 'M') || s.get(e + 1).is_some_and(|&c| is_word(c) || c == '-') { return None; }
        out.extend_from_slice(&s[i..e]);
        push_str(out, " million");
        Some(e + 1)
    });
    // ratio "3:1"; a time such as 12:30 has two digits after the colon
    s = {
        let mut out = Vec::new();
        let mut i = 0;
        while i < s.len() {
            if digit(&s, i) && (i == 0 || !digit(&s, i - 1)) && (i == 0 || !is_word(s[i - 1])) {
                let mut c = i;
                while digit(&s, c) { c += 1; }
                if c - i <= 3 && has(&s, c, ':') && digit(&s, c + 1) && !s.get(c + 2).is_some_and(|&x| is_word(x) || x == ':') {
                    out.extend_from_slice(&s[i..c]);
                    push_str(&mut out, " to ");
                    out.push(s[c + 1]);
                    i = c + 2;
                    continue;
                }
            }
            out.push(s[i]);
            i += 1;
        }
        out
    };
    // "%/hour"
    s = scan(&s, |s, i, out| {
        if s[i] != '%' { return None; }
        let mut k = i + 1;
        if space_at(s, k) { k += 1; }
        if !has(s, k, '/') { return None; }
        k += 1;
        if space_at(s, k) { k += 1; }
        let mut e = k;
        while s.get(e).is_some_and(|&c| is_word(c)) { e += 1; }
        let word: String = s[k..e].iter().collect::<String>().to_lowercase();
        if !UNITS.contains(&word.as_str()) { return None; }
        push_str(out, " percent per ");
        push_str(out, unit_word(&word));
        Some(e)
    });
    s.into_iter().collect()
}

/// Runs `rule(chars, i, out)` at each position: `Some(next)` means it matched, wrote its replacement and the scan goes on at `next`; `None` copies the character.
fn scan(s: &[char], rule: impl Fn(&[char], usize, &mut Vec<char>) -> Option<usize>) -> Vec<char> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match rule(s, i, &mut out) {
            Some(next) => i = next.max(i + 1),
            None => { out.push(s[i]); i += 1; }
        }
    }
    out
}

/// What a speech engine should say for Markdown `text`.
pub fn speech_text(text: &str) -> String {
    let mut s: Vec<char> = text.chars().collect();
    if s.is_empty() { return String::new(); }
    s = strip_links(&s);
    s = strip_urls(&s);
    s = strip_code_ticks(&s);
    s = strip_emphasis(&s);
    s = underscores(&s);
    let mut t: String = s.into_iter().collect();
    if let Some(rest) = t.strip_prefix('>') {
        let rest = if rest.chars().next().is_some_and(is_space) { &rest[rest.chars().next().unwrap().len_utf8()..] } else { rest };
        let (open, close) = quote_words(rest);
        t = format!("{open}{rest}{close}");
    }
    let t = speak_numbers(&t);
    t.split(is_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// What is said before and after the block quote `text`: Chinese when it has at least as many Han characters as Latin words (speech-clean's `is_chinese_around`).
fn quote_words(text: &str) -> (&'static str, &'static str) {
    let n_han = text.chars().filter(|c| ('㐀'..='鿿').contains(c)).count();
    let n_words = text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.contains(|c: char| c.is_ascii_alphabetic())).count();
    if n_han == 0 || n_han < n_words { return ("quote: ", " unquote"); }
    ("引用：", if text.trim_end().ends_with(char::is_alphanumeric) { "，引用完" } else { "引用完" })
}

fn speakable(speech: &str) -> bool { speech.chars().any(|c| c.is_alphanumeric()) }

// ---- blocks ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind { P, Li, H, Code, Table, Att }
impl Kind {
    fn name(self) -> &'static str { match self { Kind::P => "p", Kind::Li => "li", Kind::H => "h", Kind::Code => "code", Kind::Table => "table", Kind::Att => "att" } }
}

#[derive(Clone, Debug)]
pub struct Block {
    pub kind: Kind,
    pub text: String,
    /// The block quote it is in (numbered from 1), 0 when none.
    pub quote: u32,
    pub first: usize,
    pub last: usize,
    /// The attachment's number (`Att`).
    pub n: usize,
    pub head: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct Chunk {
    pub block: usize,
    pub text: String,
    pub speech: String,
    pub idx: i64,
    pub r: Option<i64>,
    pub c: Option<i64>,
    pub ends_block: bool,
    pub quote_start: bool,
    pub quote_end: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Message {
    pub blocks: Vec<Block>,
    pub chunks: Vec<Chunk>,
    pub footers: Vec<(usize, usize)>,
}

/// The input's lines with the 1-based line each came from; a Zulip upload link becomes its own attachment-mark line.
fn lines_of(content: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut n_att = 0;
    for (no, raw) in content.split('\n').enumerate() {
        let cs: Vec<char> = raw.chars().collect();
        let (mut text, mut i) = (String::new(), 0);
        while i < cs.len() {
            if let Some(end) = upload_at(&cs, i) {
                                text.push('\n');
                text.push(ATT);
                text.push_str(&n_att.to_string());
                text.push(ATT);
                text.push('\n');
                n_att += 1;
                i = end;
            } else { text.push(cs[i]); i += 1; }
        }
        for piece in text.split('\n') { out.push((no + 1, piece.to_string())); }
    }
    out
}

/// `!?[name](/user_uploads/...)` at `i`: the end of it.
fn upload_at(cs: &[char], i: usize) -> Option<usize> {
    let from = if cs[i] == '!' && cs.get(i + 1) == Some(&'[') { i + 1 } else if cs[i] == '[' { i } else { return None };
    let close = (from + 1..cs.len()).find(|&k| cs[k] == ']')?;
    if cs.get(close + 1) != Some(&'(') { return None; }
    let prefix: Vec<char> = "/user_uploads/".chars().collect();
    let t = close + 2;
    if cs.len() < t + prefix.len() || cs[t..t + prefix.len()] != prefix[..] { return None; }
    let mut e = t + prefix.len();
    let body = e;
    while e < cs.len() && cs[e] != ')' && !is_space(cs[e]) { e += 1; }
    if e == body || cs.get(e) != Some(&')') { return None; }
    Some(e + 1)
}

fn is_bullet(line: &str) -> bool {
    let t = trim_start(line);
    let mut cs = t.chars();
    matches!(cs.next(), Some('-' | '*')) && cs.next().is_some_and(is_space)
}

/// The list marker `[-*+]` or `1.` / `1)` followed by white space at the start of `line`: the rest of the line.
fn list_item(line: &str) -> Option<&str> {
    let t = trim_start(line);
    let after = if let Some(r) = t.strip_prefix(['-', '*', '+']) { r } else {
        let d = t.chars().take_while(|c| c.is_ascii_digit()).count();
        if d == 0 { return None; }
        t[d..].strip_prefix(['.', ')'])?
    };
    if !after.chars().next().is_some_and(is_space) { return None; }
    Some(trim_start(after))
}

fn heading_text(line: &str) -> Option<&str> {
    let hashes = line.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&hashes) { return None; }
    let rest = &line[hashes..];
    if !rest.chars().next().is_some_and(is_space) { return None; }
    Some(trim_start(rest))
}

/// `pending item created:`, `Removed open item`, `open items:` and the like.
fn footer_heading(line: &str) -> bool {
    let t = trim(line).to_lowercase();
    for prefix in ["pending item", "removed open item", "open item"] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let rest = rest.strip_prefix('s').unwrap_or(rest);
            if !rest.chars().next().is_some_and(is_word) { return true; }
        }
    }
    false
}

fn att_mark(line: &str) -> Option<usize> {
    let t = trim(line);
    let inner = t.strip_prefix(ATT)?.strip_suffix(ATT)?;
    if inner.is_empty() || !inner.chars().all(|c| c.is_ascii_digit()) { return None; }
    inner.parse().ok()
}

fn cells(line: &str) -> Vec<String> {
    let t = trim(line);
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = t.strip_suffix('|').unwrap_or(t);
    t.split('|').map(|c| trim(c).to_string()).collect()
}

/// The blocks of `content` and its footers.
pub fn parse(content: &str, whole: bool) -> (Vec<Block>, Vec<(usize, usize)>) {
    let all = lines_of(content);
    // `[switch: TASK]` lines are not text
    let mut lines: Vec<(usize, String)> = all.into_iter().filter(|(_, l)| !(l.starts_with("[switch: ") && l.ends_with(']') && l.len() > 10)).collect();
    // footers: a heading and the bullets right after it
    let mut footers = Vec::new();
    let mut body = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let next_bullet = lines.get(i + 1).is_some_and(|(_, l)| is_bullet(l));
        if footer_heading(&lines[i].1) && (trim(&lines[i].1).ends_with(':') || next_bullet) {
            let first = lines[i].0;
            let mut last = first;
            while lines.get(i + 1).is_some_and(|(_, l)| is_bullet(l)) { i += 1; last = lines[i].0; }
            footers.push((first, last));
        } else { body.push(std::mem::take(&mut lines[i])); }
        i += 1;
    }
    let mut lines = body;
    if whole && lines.first().is_some_and(|(_, l)| { let t = l.as_str(); t.starts_with('[') && t[1..].find(']').is_some_and(|c| c > 0 && !t[1..1 + c].contains('\n')) }) { lines.remove(0); }

    let mut blocks: Vec<Block> = Vec::new();
    let (mut quoted, mut quote_id) = (false, 0u32);
    let mut paragraph: Vec<(usize, String)> = Vec::new();
    let mut code: Option<(usize, usize, Vec<String>)> = None;
    let mut table: Vec<(usize, String)> = Vec::new();
    let block = |kind, text: String, first, last, quote| Block { kind, text, quote, first, last, n: 0, head: vec![], rows: vec![] };
    macro_rules! push { ($b:expr) => {{ let mut b: Block = $b; if quoted && !matches!(b.kind, Kind::Table | Kind::Att) { b.quote = quote_id; } blocks.push(b); }}; }
    macro_rules! flush { () => {{
        if !paragraph.is_empty() {
            let text = paragraph.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join(" ");
            let (first, last) = (paragraph[0].0, paragraph[paragraph.len() - 1].0);
            push!(block(Kind::P, text, first, last, 0));
            paragraph.clear();
        }
    }}; }
    macro_rules! flush_table { () => {{
        if !table.is_empty() {
            let is_table = table.len() >= 2 && { let t = &table[1].1; t.chars().all(|c| is_space(c) || matches!(c, '|' | ':' | '-')) && t.contains('-') };
            if is_table {
                let mut b = block(Kind::Table, String::new(), table[0].0, table[table.len() - 1].0, 0);
                b.head = cells(&table[0].1);
                b.rows = table[2..].iter().map(|(_, l)| cells(l)).collect();
                blocks.push(b);
            } else { for (no, l) in table.iter() { paragraph.push((*no, trim(l).to_string())); } }
            table.clear();
        }
    }}; }
    for (no, raw) in lines {
        let mut line = raw.as_str();
        let was = quoted;
        quoted = trim_start(line).starts_with('>');
        if quoted && !was { quote_id += 1; }
        if quoted {
            line = trim_start(line);
            while let Some(r) = line.strip_prefix('>') { line = r; if line.chars().next().is_some_and(is_space) { line = &line[line.chars().next().unwrap().len_utf8()..]; } }
        }
        if quoted != was && code.is_none() { let now = quoted; quoted = was; flush_table!(); flush!(); quoted = now; }
        if code.is_none() {
            if let Some(n) = att_mark(line) { flush_table!(); flush!(); let mut b = block(Kind::Att, String::new(), no, no, 0); b.n = n; blocks.push(b); continue; }
            let t = trim(line);
            if t.len() >= 2 && t.starts_with('|') && t.ends_with('|') { flush!(); table.push((no, line.to_string())); continue; }
        }
        flush_table!();
        if trim_start(line).starts_with("```") {
            if let Some((first, _, text)) = code.take() { push!(block(Kind::Code, text.join("\n"), first, no, 0)); } else { flush!(); code = Some((no, no, Vec::new())); }
        } else if let Some(c) = code.as_mut() { c.2.push(line.to_string()); c.1 = no; }
        else if trim(line).is_empty() { flush!(); }
        else if let Some(rest) = list_item(line) { flush!(); push!(block(Kind::Li, rest.to_string(), no, no, 0)); }
        else if let Some(rest) = heading_text(line) { flush!(); push!(block(Kind::H, rest.to_string(), no, no, 0)); }
        else { paragraph.push((no, trim(line).to_string())); }
    }
    if let Some((first, last, text)) = code.take() { push!(block(Kind::Code, text.join("\n"), first, last, 0)); }
    flush_table!();
    flush!();
    (blocks, footers)
}

// ---- chunks ----

/// The raw groups of at most `MAX_CHUNK_CHARS` spoken characters of `text`, each sentence kept whole.
fn groups(text: &str) -> Vec<String> {
    let (mut out, mut group, mut used) = (Vec::new(), String::new(), 0);
    for sentence in split_sentences(text) {
        let size = len(&speech_text(&sentence)) + sentence.chars().rev().take_while(|&c| is_space(c)).count();
        if !group.is_empty() && used + size > MAX_CHUNK_CHARS { out.push(std::mem::take(&mut group)); used = 0; }
        group.push_str(&sentence);
        used += size;
    }
    if !group.is_empty() { out.push(group); }
    out
}

/// A first chunk split short: its first sentences up to `FIRST_CHUNK_CHARS` spoken characters (at least one) and the rest; `None` when it is short already or has one sentence.
pub fn split_first(chunk: &str) -> Option<(String, String)> {
    let list = split_sentences(&format!("{chunk} "));
    let (mut head, mut n) = (String::new(), 0);
    for s in &list {
        if n > 0 && len(&speech_text(&format!("{head}{s}"))) > FIRST_CHUNK_CHARS { break; }
        head.push_str(s);
        n += 1;
    }
    if n == 0 || n >= list.len() { return None; }
    Some((trim(&head).to_string(), trim(&list[n..].concat()).to_string()))
}

fn sanitize(s: &str) -> String { s.chars().map(|c| if ('\u{1c}'..='\u{1f}').contains(&c) { ' ' } else { c }).collect() }

/// The blocks, chunks and footers of a message. `flags`: `CONTENT`, `FIRST_SHORT`, `FOOTERS_ONLY`.
pub fn message_chunks(content: &str, flags: u32) -> Message {
    let content = sanitize(content);
    let (blocks, footers) = parse(&content, flags & CONTENT != 0);
    if flags & FOOTERS_ONLY != 0 { return Message { blocks: vec![], chunks: vec![], footers }; }
    // raw chunks: (block, text, r, c)
    let mut raw: Vec<(usize, String, Option<i64>, Option<i64>)> = Vec::new();
    for (b, block) in blocks.iter().enumerate() {
        match block.kind {
            Kind::Code | Kind::Att => {}
            Kind::Table => {   // "Table start.", then per row "Row N." and every cell as its own chunk (its own audio clip: long pauses between cells)
                raw.push((b, "Table start.".into(), Some(-1), Some(-1)));
                let all: Vec<&Vec<String>> = std::iter::once(&block.head).chain(block.rows.iter()).collect();
                for (r, row) in all.iter().enumerate() {
                    if r > 0 { raw.push((b, format!("Row {r}."), Some(r as i64), Some(-1))); }
                    for c in 0..block.head.len() {
                        let text = trim(row.get(c).map_or("", |s| s.as_str()));
                        if !text.is_empty() { raw.push((b, if text.ends_with(['.', '!', '?']) { text.to_string() } else { format!("{text}.") }, Some(r as i64), Some(c as i64))); }
                    }
                }
            }
            _ => for g in groups(&block.text) { raw.push((b, g, None, None)); },
        }
    }
    if flags & FIRST_SHORT != 0 {
        if let Some(at) = raw.iter().position(|(b, t, r, _)| r.is_none() && speakable(&speech_text(t)) && blocks[*b].kind != Kind::Table) {
            if let Some((head, rest)) = split_first(&raw[at].1) {
                let b = raw[at].0;
                raw[at].1 = head;
                raw.insert(at + 1, (b, rest, None, None));
            }
        }
    }
    let quote_of = |i: usize| blocks[raw[i].0].quote;
    // The speech markers ("quote:", "unquote") go on the first / last spoken chunk of a quote, so an unspeakable edge chunk ("---") does not lose them.
    let spoken: Vec<bool> = raw.iter().map(|(_, t, _, _)| speakable(&speech_text(t))).collect();
    let say_start: Vec<bool> = (0..raw.len()).map(|i| spoken[i] && quote_of(i) != 0 && !(0..i).any(|j| spoken[j] && quote_of(j) == quote_of(i))).collect();
    let say_end: Vec<bool> = (0..raw.len()).map(|i| spoken[i] && quote_of(i) != 0 && !(i + 1..raw.len()).any(|j| spoken[j] && quote_of(j) == quote_of(i))).collect();
    let mut chunks = Vec::new();
    let mut idx = 0i64;
    for (i, (b, text, r, c)) in raw.iter().enumerate() {
        let quote_start = quote_of(i) != 0 && (i == 0 || quote_of(i - 1) != quote_of(i));
        let quote_end = quote_of(i) != 0 && (i + 1 == raw.len() || quote_of(i + 1) != quote_of(i));
        let ends_block = blocks[*b].kind != Kind::Table && (i + 1 == raw.len() || raw[i + 1].0 != *b);
        let core = speech_text(text);
        let mut said = if speakable(&core) { core } else { String::new() };
        if say_start[i] || say_end[i] {
            // the language of the whole quote, so that both marks are in one; the punctuation before the end mark is the last chunk's
            let whole: String = (0..raw.len()).filter(|&j| quote_of(j) == quote_of(i) && spoken[j]).map(|j| speech_text(&raw[j].1) + "\n").collect();
            let (open, close) = quote_words(&whole);
            if say_end[i] { said += close; }
            if say_start[i] { said.insert_str(0, open); }
        }
        if said.is_empty() {
            chunks.push(Chunk { block: *b, text: text.clone(), speech: String::new(), idx: -1, r: *r, c: *c, ends_block, quote_start, quote_end });
            continue;
        }
        let cs: Vec<char> = said.chars().collect();
        let parts: Vec<String> = cs.chunks(MAX_TTS_CHARS).map(|p| p.iter().collect()).collect();
        let last = parts.len() - 1;
        for (k, part) in parts.into_iter().enumerate() {
            let speech = if ends_block && k == last { format!("{part}{PARAGRAPH_END}") } else { part };
            chunks.push(Chunk { block: *b, text: if k == 0 { text.clone() } else { String::new() }, speech, idx, r: *r, c: *c, ends_block, quote_start, quote_end });
            idx += 1;
        }
    }
    Message { blocks, chunks, footers }
}

impl Message {
    /// The wire form (see the module documentation).
    pub fn wire(&self) -> String {
        let mut recs: Vec<String> = Vec::new();
        for b in &self.blocks {
            let rows = b.rows.iter().map(|r| r.join("\x1d")).collect::<Vec<_>>().join("\x1c");
            let quote = if b.quote == 0 { String::new() } else { b.quote.to_string() };
            recs.push(["B", b.kind.name(), &b.text, &quote, &b.first.to_string(), &b.last.to_string(), &b.n.to_string(), &b.head.join("\x1d"), &rows].join("\x1f"));
        }
        for c in &self.chunks {
            let num = |x: Option<i64>| x.map_or(String::new(), |v| v.to_string());
            let flags = c.ends_block as u8 | (c.quote_start as u8) << 1 | (c.quote_end as u8) << 2;
            recs.push(["C", &c.block.to_string(), &c.idx.to_string(), &num(c.r), &num(c.c), &flags.to_string(), &c.text, &c.speech].join("\x1f"));
        }
        for (a, b) in &self.footers { recs.push(format!("F\x1f{a}\x1f{b}")); }
        recs.join("\x1e")
    }
}
