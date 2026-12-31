//! Text cleanup before speech: the one copy of the rules, called by the web app's speech server and by wtts (`ffi.rs`).
//! Every speech engine gets the same preparation of numbers, slashes and Unicode punctuation, set by one config file.
//! Rules, their order and the config format: `README.md`.
mod ffi;
mod numbers;
mod pace;
mod words;

use fancy_regex::{Captures, Regex as Re};
use numbers::{Numbers, HAN};
pub use pace::{Joiner, Step};
use std::collections::BTreeMap;

const DEFAULT_TOML: &str = include_str!("../../wtts-config.default.toml");
const PUNCT: &str = "[.,!?;:，。！？；：、]";
const ELLIPSIS: &str = r"(?:[…⋯]|(?<![\w./\\])\.{2,}(?![\w./\\])|(?<=[A-Za-z])\.{3,}|(?<=[A-Za-z0-9])\.{2}(?=\s|\z)|(?<=[0-9])\.{3,}(?=\s|\z))";
/// The end of a paragraph or bullet, put at the end of a chunk's text by the voice core's chunker.
const PARAGRAPH_MARK: char = '\u{2029}';

/// A match and the text around it.
struct Hit<'t> {
    caps: Captures<'t>,
    text: &'t str,
}
impl<'t> Hit<'t> {
    /// Group `i`, empty when it did not take part.
    fn g(&self, i: usize) -> &'t str {
        self.caps.get(i).map_or("", |m| m.as_str())
    }
    fn all(&self) -> &'t str {
        self.g(0)
    }
    fn before(&self) -> &'t str {
        &self.text[..self.caps.get(0).map_or(0, |m| m.start())]
    }
    fn after(&self) -> &'t str {
        &self.text[self.caps.get(0).map_or(0, |m| m.end())..]
    }
    /// The text of the match's own sentence, before and after it.
    fn sentence(&self) -> (&'t str, &'t str) {
        let ends = |t: &str, i: usize, c: char| match c {
            '。' | '！' | '？' | '\n' => true,
            '.' | '!' | '?' => t[i + 1..].starts_with(char::is_whitespace),
            _ => false,
        };
        let (before, after) = (self.before(), self.after());
        // `text`, not `before`: the match itself may start with the blank after a full stop
        let start = before.char_indices().rev().find(|&(i, c)| ends(self.text, i, c)).map_or(0, |(i, c)| i + c.len_utf8());
        let end = after.char_indices().find(|&(i, c)| ends(after, i, c)).map_or(after.len(), |(i, _)| i);
        (&before[start..], &after[..end])
    }
    /// Whether this match of `re` is read in Chinese: the nearest character on either side in its sentence, past blanks and marks, is Han, or its sentence is Chinese.
    /// One English sentence in a Chinese message is English: "测试。So n - 1 agents are left" was read with a Chinese minus.
    fn in_chinese(&self, re: &Re) -> bool {
        let (before, after) = self.sentence();
        let spoken = |c: &char| c.is_alphanumeric();
        let touches = [before.chars().rev().find(spoken), after.chars().find(spoken)].into_iter().flatten().any(is_han);
        let around = format!("{} {}", put(re, before, " "), put(re, after, " "));
        touches || if around.contains(char::is_alphabetic) { is_chinese(&around) } else { is_chinese_around(re, self.text) }
    }
}

/// `text` with every match replaced by `f`; a rule that exceeds the engine's backtracking limit leaves the rest of the text as it is.
fn sub(re: &Re, text: &str, f: impl Fn(&Hit) -> String) -> String {
    let (mut out, mut at) = (String::with_capacity(text.len()), 0);
    for caps in re.captures_iter(text).map_while(Result::ok) {
        let Some(m) = caps.get(0) else { break };
        out += &text[at..m.start()];
        at = m.end();
        out += &f(&Hit { caps, text });
    }
    out + &text[at..]
}

fn is_han(c: char) -> bool {
    ('㐀'..='鿿').contains(&c)
}

/// At least as many Han characters as Latin words.
fn is_chinese(text: &str) -> bool {
    let n_han = text.chars().filter(|&c| is_han(c)).count();
    let n_words = text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.contains(|c: char| c.is_ascii_alphabetic())).count();
    n_han > 0 && n_han >= n_words
}

/// Whether the text outside the matches of `re` is Chinese; when no word is outside, the whole text decides.
fn is_chinese_around(re: &Re, text: &str) -> bool {
    let outside = put(re, text, " ");
    is_chinese(if outside.contains(char::is_alphabetic) { &outside } else { text })
}

fn put(re: &Re, text: &str, with: &str) -> String {
    sub(re, text, |_| with.into())
}

/// `pattern` with each bare `$` also matching before a final newline, as in Python and ICU, where the config's rules were written.
fn with_line_end(pattern: &str) -> String {
    let (mut out, mut escaped, mut in_class) = (String::new(), false, false);
    for c in pattern.chars() {
        match c {
            '$' if !escaped && !in_class => out += r"(?=\n?\z)",
            _ => out.push(c),
        }
        in_class = if escaped { in_class } else { c == '[' || (in_class && c != ']') };
        escaped = c == '\\' && !escaped;
    }
    out
}

enum Rule {
    Literal(String, String),
    /// In the replacement `$1` is group 1 and `$$` a dollar sign.
    /// `with_han` replaces instead for a match read in Chinese (`Hit::in_chinese`).
    Regex { re: Box<Re>, with: String, with_han: Option<String> },
}

fn expand(template: &str, m: &Hit) -> String {
    let (mut out, mut chars) = (String::new(), template.chars().peekable());
    while let Some(c) = chars.next() {
        match (c, chars.peek().copied()) {
            ('$', Some('$')) => out.push('$'),
            ('$', Some(d)) if d.is_ascii_digit() && (d as usize - '0' as usize) < m.caps.len() => out += m.g(d as usize - '0' as usize),
            _ => {
                out.push(c);
                continue;
            }
        }
        chars.next();
    }
    out
}

/// The merged config (the defaults overlaid with the user's), compiled.
pub struct Cleaner {
    /// Silence after a sentence that is a question.
    pub question_ms: u32,
    /// Silence after a paragraph or bullet.
    pub paragraph_ms: u32,
    rules: Vec<Rule>,
    drop: String,
    space: String,
    quotes: String,
    symbols: Vec<(Re, String)>,
    numbers: Numbers,
    /// Dashes and ellipses in rule order, with what they become.
    marks_before_end: Vec<(Re, String)>,
    ellipsis_at_end: (Re, String),
    ellipsis: (Re, String),
    fixed: Fixed,
}

/// The patterns no config changes.
struct Fixed {
    slash_in_han: Re,
    slash_alone: Re,
    path: Re,
    scheme: Re,
    path_dot: Re,
    code_joint: Re,
    identifier: Re,
    camel: Re,
    letters_digits: Re,
    run: Re,
    word: Re,
    apostrophe: Re,
    digit_joint: Re,
    /// What no voice can say: anything but letters, digits and the punctuation the engines know.
    unsayable: Re,
    blanks: Re,
    /// Left where a silent symbol or a word for one stood before a mark ("∞, ").
    blank_before_mark: Re,
    question: Re,
}

fn built_in(pattern: &str) -> Re {
    Re::new(pattern).expect("built-in pattern")
}

impl Fixed {
    fn new() -> Self {
        Self {
            slash_in_han: built_in(&format!("(?<=[{HAN}])/(?=[{HAN}])")),
            slash_alone: built_in(r"\s[/\\]\s"),
            path: built_in(r"\S*[/\\]\S*"),
            scheme: built_in(r"^[A-Za-z][A-Za-z0-9+.-]*://"),
            path_dot: built_in(r"(?<![0-9])\.(?=[A-Za-z0-9_/\\.])|(?<=[0-9])\.(?=[A-Za-z_/\\])"),
            code_joint: built_in(r"(?<=[A-Za-z])_(?=[A-Za-z0-9])|(?<=[0-9])_(?=[A-Za-z])|(?<=[A-Za-z0-9])-(?=[A-Za-z])"),
            identifier: built_in(r"(?<![0-9])(?<![0-9] )\b[A-Za-z][A-Za-z0-9]*\b"),
            camel: built_in(r"(?<=[a-z])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])(?![A-Z]s\b)"), // "RCUs" stays whole
            letters_digits: built_in(r"(?<![0-9A-Za-z.])[A-Za-z]+[0-9][A-Za-z0-9]*\b(?![.:]+[0-9])"),
            run: built_in("[A-Za-z]+|[0-9]+"),
            word: built_in(r"(?<![0-9])(?<![0-9] )(?<!['‘’])\b[A-Za-z]+\b(?!['’][A-Za-z])"),
            apostrophe: built_in(r"(?<=[A-Za-z])['’](?=[A-Za-z])"),
            digit_joint: built_in(r"(?<=[0-9])_(?=[0-9])"),
            unsayable: built_in(r"[^\p{L}\p{Mn}\p{Mc}\p{Nd}\s\x00.,;:!?()%&+@$£€¥\-—…，。！？；：、（）]"),
            blanks: built_in(r"\s+"),
            blank_before_mark: built_in(r"(?<=\w) (?=[,.:!?)](?:\s|\z)|[，。！？；：、）])|(?<=\() "),
            question: built_in(r"(?<=\?)\s+|(?<=？)"),
        }
    }
}

fn table<'a>(doc: &'a toml::Table, key: &str) -> Option<&'a toml::Table> {
    doc.get(key)?.as_table()
}

impl Cleaner {
    /// The defaults overlaid with `user` (TOML): strings replaced, symbols and units merged by key, replace rules appended.
    /// Also what in `user` was skipped and why, one line each; a file that is not TOML is skipped whole.
    pub fn new(user: &str) -> (Self, Vec<String>) {
        let mut problems = Vec::new();
        let default: toml::Table = DEFAULT_TOML.parse().expect("the default config is TOML");
        let user = user.parse::<toml::Table>().unwrap_or_else(|e| {
            problems.push(format!("{}; using the default cleanup rules", e.message()));
            toml::Table::new()
        });
        let (mut strings, mut symbols, mut units) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
        let (mut rules, mut question_ms, mut paragraph_ms) = (Vec::new(), 0, 0);
        for doc in [&default, &user] {
            let pause = |key, old| table(doc, "pauses").and_then(|t| t.get(key)?.as_integer()?.try_into().ok()).unwrap_or(old);
            (question_ms, paragraph_ms) = (pause("question_ms", question_ms), pause("paragraph_ms", paragraph_ms));
            let Some(clean) = table(doc, "clean") else { continue };
            let texts = |t: &toml::Table| t.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect::<Vec<_>>();
            strings.extend(texts(clean));
            symbols.extend(table(clean, "symbols").map(texts).unwrap_or_default());
            units.extend(table(clean, "units").map(texts).unwrap_or_default());
            for rule in clean.get("replace").and_then(|r| r.as_array()).into_iter().flatten() {
                let field = |k| rule.get(k).and_then(|v| v.as_str());
                match (field("with"), field("literal"), field("regex")) {
                    (None, _, _) => problems.push("[[clean.replace]] needs `with`; skipped".into()),
                    (Some(with), Some(literal), _) => rules.push(Rule::Literal(literal.into(), with.into())),
                    (Some(with), _, Some(regex)) => match Re::new(&with_line_end(regex)) {
                        Ok(re) => rules.push(Rule::Regex { re: Box::new(re), with: with.into(), with_han: field("with_han").map(Into::into) }),
                        Err(e) => problems.push(format!("bad regex {regex:?}: {e}; skipped")),
                    },
                    _ => problems.push("[[clean.replace]] needs `literal` or `regex`; skipped".into()),
                }
            }
        }
        let mut symbols: Vec<_> = symbols.into_iter().collect();
        symbols.sort_by_key(|(k, _)| std::cmp::Reverse(k.chars().count())); // stable: ties stay in key order
        let string = |key: &str| strings.get(key).cloned().unwrap_or_default();
        let mark = |pattern: String, with: String| (built_in(&pattern), with);
        let cleaner = Self {
            question_ms,
            paragraph_ms,
            rules,
            drop: string("drop"),
            space: string("space"),
            quotes: string("quotes"),
            symbols: symbols.into_iter().map(|(k, v)| (built_in(&format!(r"\s*{}\s*", fancy_regex::escape(&k))), v)).collect(),
            numbers: Numbers::new(units),
            marks_before_end: vec![
                mark(r"(?<=[0-9])\s*[–‒]\s*(?=[0-9])".into(), string("range")),
                mark(format!(r"(?<=[{HAN}])\s*[—–―]+\s*|\s*[—–―]+\s*(?=[{HAN}])"), string("dash_han")),
                mark(r"\s*[—–―]+\s*".into(), string("dash")),
                // an ellipsis is a pause, never read as dots; dropped beside other punctuation
                mark(format!(r"\s*{ELLIPSIS}+(?![.…⋯])\s*(?={PUNCT})"), String::new()),
                mark(format!(r"(?<={PUNCT})\s*{ELLIPSIS}+"), String::new()),
                mark(format!(r"(?<=[{HAN}])\s*(?:[…⋯]|\.{{2,}}|。{{2,}})+"), string("ellipsis_han")),
            ],
            ellipsis_at_end: mark(format!(r"\s*{ELLIPSIS}+\z"), string("ellipsis_end")),
            ellipsis: mark(format!(r"\s*{ELLIPSIS}+\s*"), string("ellipsis")),
            fixed: Fixed::new(),
        };
        (cleaner, problems)
    }

    /// Dropped and space characters, and the full-width forms and odd hyphens in ASCII.
    fn character(&self, c: char) -> Option<char> {
        match c {
            '‐' | '‑' | '‒' => Some('-'),
            '％' | '．' | '０'..='９' | 'Ａ'..='Ｚ' | 'ａ'..='ｚ' => char::from_u32(c as u32 - 0xfee0),
            _ if self.space.contains(c) => Some(' '),
            _ if self.drop.contains(c) => None,
            _ => Some(c),
        }
    }

    pub fn clean(&self, text: &str) -> String {
        let mut text = text.to_string();
        for rule in &self.rules {
            text = match rule {
                Rule::Literal(from, to) => text.replace(from, to),
                Rule::Regex { re, with, with_han } => sub(re, &text, |m| expand(with_han.as_ref().filter(|_| m.in_chinese(re)).unwrap_or(with), m)),
            };
        }
        text = text.chars().filter_map(|c| self.character(c)).collect();
        for (re, with) in &self.marks_before_end {
            text = put(re, &text, with);
        }
        // An ellipsis at the end may stand before closing quotes and brackets.
        let body = text.trim_end_matches(|c: char| self.quotes.contains(c) || ")]）】 \t\n\r\x0c\x0b".contains(c));
        text = put(&self.ellipsis_at_end.0, body, &self.ellipsis_at_end.1) + &text[body.len()..];
        text = put(&self.ellipsis.0, &text, &self.ellipsis.1);
        for (re, with) in &self.symbols {
            text = put(re, &text, with);
        }
        self.strip_quotes(&self.numbers.spell(&self.spell_codes(&self.spell_slashes(&text))))
    }

    fn spell_slashes(&self, text: &str) -> String {
        let f = &self.fixed;
        let text = put(&f.slash_alone, &put(&f.slash_in_han, text, "、"), ", ");
        sub(&f.path, &text, |m| put(&f.path_dot, &put(&f.scheme, m.all(), ""), " dot ").replace('/', " slash ").replace('\\', " backslash "))
    }

    /// Identifiers and codes made sayable: in-word hyphens and underscores are spaces, camelCase and letter-digit runs are split ("abi3" is "abi 3"; not versions "v1.2"),
    /// then each word goes through `words::say`. A word right after a number (a unit: 16GB, 3.5mm) is left alone.
    fn spell_codes(&self, text: &str) -> String {
        let f = &self.fixed;
        let text = put(&f.code_joint, text, " ");
        let text = sub(&f.identifier, &text, |m| put(&f.camel, m.all(), " "));
        let text = sub(&f.letters_digits, &text, |m| {
            let runs: Vec<_> = f.run.find_iter(m.all()).map_while(Result::ok).map(|r| r.as_str()).collect();
            runs.join(" ")
        });
        sub(&f.word, &text, |m| words::say(m.all()))
    }

    /// Quotation marks become noise or a long pause in Kokoro; apostrophes inside words such as don't stay.
    /// Emoji and symbols must not be spelled out: one engine spells what it does not know, another is silent. A symbol that has no word by now is a space.
    fn strip_quotes(&self, text: &str) -> String {
        let text: String = put(&self.fixed.apostrophe, text, "\0").chars().filter(|&c| !self.quotes.contains(c)).collect();
        let text = put(&self.fixed.blanks, &put(&self.fixed.unsayable, &put(&self.fixed.digit_joint, &text, ""), " ").replace('\0', "'"), " ");
        put(&self.fixed.blank_before_mark, &text, "").trim().into()
    }

    /// `text` cut after each `?` that is followed by a space and after each `？`, so each question can get its own pause.
    pub fn split_questions<'t>(&self, text: &'t str) -> Vec<&'t str> {
        let (mut out, mut at) = (Vec::new(), 0);
        for m in self.fixed.question.find_iter(text).map_while(Result::ok) {
            out.push(&text[at..m.start()]);
            at = m.end();
        }
        out.push(&text[at..]);
        out.retain(|p| !p.trim().is_empty());
        out
    }
}

/// `text` without trailing paragraph marks (and spaces around them), and whether there were any.
pub fn split_paragraph_mark(text: &str) -> (&str, bool) {
    let stripped = text.trim_end();
    if text[stripped.len()..].contains(PARAGRAPH_MARK) { (stripped, true) } else { (text, false) }
}

/// Whether the sentence `text` ends with a question mark (closing brackets and quotes may follow).
pub fn ends_with_question(text: &str) -> bool {
    text.trim_end_matches([')', ']', '）', '】', '"', '\'', '”', '’', '」', '』', '»', '›', ' ', '\t', '\n', '\r']).ends_with(['?', '？'])
}
