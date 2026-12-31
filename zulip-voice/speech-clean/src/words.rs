//! How to say one run of letters. Initialisms such as STT are spelled out.
//! A run-together word the engine does not know, such as "plugin", is split into known words.
//! "Known" is `speech-clean-words.txt`: the Kokoro English lexicon's words plus a few tech words; anything else goes to the engine's guessing fallback.
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

static WORDS: LazyLock<HashSet<&str>> =
    LazyLock::new(|| include_str!("../../speech-clean-words.txt").split('\n').filter(|w| !w.is_empty() && !w.starts_with('#')).collect());
const SHORT_PIECES: [&str; 22] =
    ["in", "on", "up", "to", "do", "no", "so", "my", "me", "we", "us", "it", "is", "at", "of", "by", "or", "an", "be", "go", "he", "if"];
const SUFFIXES: [(&str, &str); 8] = [("s", ""), ("es", ""), ("ies", "y"), ("ed", ""), ("ed", "e"), ("d", ""), ("ing", ""), ("ing", "e")];

fn short_piece(w: &str) -> bool {
    SHORT_PIECES.contains(&w)
}

/// Whether the lowercase word `w` is in the word list, or is one plus -s, -es, -ies, -ed, -ing.
fn known(w: &str) -> bool {
    WORDS.contains(w)
        || SUFFIXES.iter().any(|(suffix, add)| w.strip_suffix(suffix).is_some_and(|stem| stem.len() >= 3 && WORDS.contains(format!("{stem}{add}").as_str())))
}

/// The fewest known words (3+ letters, or a common 2-letter word) that make up `w`, earliest cut first.
fn split_known<'w>(w: &'w str, memo: &mut HashMap<&'w str, Option<Vec<&'w str>>>) -> Option<Vec<&'w str>> {
    if let Some(done) = memo.get(w) {
        return done.clone();
    }
    let mut best: Option<Vec<&str>> = None;
    for i in 2..w.len().saturating_sub(1) {
        let (head, rest) = w.split_at(i);
        if !(if i == 2 { short_piece(head) } else { known(head) }) {
            continue;
        }
        let tail = if short_piece(rest) || (rest.len() > 2 && known(rest)) { Some(vec![rest]) } else { split_known(rest, memo) };
        if let Some(tail) = tail.filter(|t| best.as_ref().is_none_or(|b| t.len() + 1 < b.len())) {
            best = Some([vec![head], tail].concat());
        }
    }
    memo.insert(w, best.clone());
    best
}

/// `w` spelled letter by letter with a short pause after each: "rcu" is "R, C, U".
/// The letter A is "eh", which both engines say like the letter's name; a lone "A" they often read as the article ("I, S, uh").
fn letters(w: &str) -> String {
    w.to_uppercase().chars().map(|c| if c == 'A' { "eh".into() } else { c.to_string() }).collect::<Vec<_>>().join(", ")
}

/// The two consonants an English word can start with; a word starting with others ("btop") cannot be said as one.
const ONSETS: [&str; 44] = [
    "bl", "br", "ch", "cl", "cr", "dr", "dw", "fl", "fr", "gh", "gl", "gn", "gr", "kh", "kl", "kn", "kr", "ph", "pl", "pr", "ps", "qu", "qw", "rh", "sc", "sh", "sk", "sl", "sm", "sn", "sp", "sq", "st",
    "sv", "sw", "th", "tr", "ts", "tw", "vl", "vr", "wh", "wr", "zh",
];

/// "btop" is "B top" and "nvtop" is "N, V top": one letter, or up to `most`, before a known word of 3 or more, when no English word starts like that.
fn letters_then_word(lower: &str, most: usize) -> Option<String> {
    let consonant = |c: &u8| c.is_ascii_lowercase() && !b"aeiouy".contains(c);
    if lower.len() < 4 || !lower.as_bytes()[..2].iter().all(consonant) || ONSETS.contains(&&lower[..2]) {
        return None;
    }
    (1..=most).map(|i| lower.split_at(i)).find(|(_, rest)| rest.len() >= 3 && known(rest)).map(|(head, rest)| format!("{} {rest}", letters(head)))
}

/// The singular of a plural initialism: "RCU" of "RCUs".
fn initialism_of_plural(w: &str) -> Option<&str> {
    w.strip_suffix('s').filter(|stem| stem.len() >= 2 && stem.chars().all(|c| c.is_ascii_uppercase()))
}

/// Kept when the engine knows it. An all-caps word it does not know is lowercased when that is known (JSON), else spelled when 2 to 6 letters.
/// The plural of an all-caps word ("RCUs") is spelled when the word is, else left to the engine.
/// Letters before a known word that no word starts with are spelled ("btop" is "B top"), also in "Btop".
/// A lowercase one is split into known words ("plugin" is "plug in") or, when 3 letters or shorter or without a vowel, spelled.
pub fn say(w: &str) -> String {
    if w.len() < 2 || WORDS.contains(w) {
        return w.into();
    }
    if let Some(stem) = initialism_of_plural(w) {
        // "RCUs" is "R, C, U's": the engines say "U's" as the letter with a plural s, but "Us" as "us".
        let said = say(stem);
        return if said.contains(", ") { said + "'s" } else { w.into() };
    }
    let lower = w.to_lowercase();
    if w == w.to_uppercase() {
        return if known(&lower) { lower } else if w.len() <= 6 { letters(w) } else { w.into() };
    }
    if known(&lower) {
        return w.into();
    }
    if w[1..] == lower[1..] {
        if let Some(said) = letters_then_word(&lower, if w == lower { 2 } else { 1 }) {   // a capital may be a name: "Szabo"
            return said;
        }
    }
    if w != lower {
        return w.into();
    }
    if let Some(pieces) = (w.len() >= 5).then(|| split_known(w, &mut HashMap::new())).flatten() {
        return pieces.join(" ");
    }
    if w.len() <= 3 || !w.contains(['a', 'e', 'i', 'o', 'u', 'y']) { letters(w) } else { w.into() }
}
