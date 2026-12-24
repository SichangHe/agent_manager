//! What the engine is asked to speak, and how its audio is joined: one pacing for both apps. Until 2026-12-23 only the web's speech server had it; Neovim kept the silence
//! Kokoro makes around every call (about 860 ms between sentences for the web's 360, about 1 s between English and Chinese for 100).
use crate::numbers::HAN;
use crate::{ends_with_question, Cleaner};
use fancy_regex::Regex as Re;

/// Between two sentences. 🧑 "no gap between chunks of audio ... squashed": trimmed sentences need a pause back.
const SENTENCE_MS: u32 = 350;
/// Between two runs or clauses; with what trimming keeps at the edges about 100 ms are heard.
const PART_MS: u32 = 30;
/// After a chunk: chunks are played back to back, this is the gap between them.
const TAIL_MS: u32 = 450;
/// Quieter than this is silence.
const SILENCE: f32 = 0.01;
/// Kept before the first and after the last loud sample.
const KEEP_LEAD_MS: u32 = 10;
const KEEP_TAIL_MS: u32 = 60;
/// Shorter clauses ("好，") are joined to the next one: a few syllables alone sound clipped.
const MIN_CLAUSE: usize = 4;

/// The pause after a Chinese mark: Kokoro itself cuts only at ASCII `.!?`, so each clause is spoken by itself.
fn mark_ms(c: char) -> u32 {
    match c {
        '。' | '！' | '？' | '.' | '!' | '?' => 200,
        '；' | ';' => 150,
        '：' | ':' => 130,
        '，' | ',' => 70,
        '、' => 40,
        _ => 0,
    }
}

/// One text for the engine. `pause_ms` is set on the last step of a run or clause: the pause its punctuation asks for.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Step {
    pub chinese: bool,
    pub text: String,
    pub pause_ms: Option<u32>,
}

/// `text` cut into `(is Chinese, run)` in order: a Chinese run starts with a Han character and keeps CJK punctuation and digits inside it. What holds no word is left out.
fn runs(text: &str) -> Vec<(bool, &str)> {
    let chinese = Re::new(&format!("[{HAN}](?:[{HAN}\u{3000}-\u{303f}\u{ff00}-\u{ffef}0-9\\s]*[{HAN}\u{3000}-\u{303f}\u{ff00}-\u{ffef}])?")).expect("valid");
    let says = |t: &str| t.chars().any(|c| c.is_alphanumeric() || c == '_');
    let (mut out, mut at) = (Vec::new(), 0);
    for m in chinese.find_iter(text).map_while(Result::ok) {
        out.push((false, &text[at..m.start()]));
        out.push((true, m.as_str()));
        at = m.end();
    }
    out.push((false, &text[at..]));
    out.retain(|(chinese, t)| *chinese || says(t));
    out
}

/// `part` without its brackets when one's partner is in another part: Kokoro makes a noise like a syllable of a lone one.
fn without_lone_brackets(part: &str) -> String {
    let n = |marks: &str| part.chars().filter(|&c| marks.contains(c)).count();
    let lone = n("（(") != n("）)");
    part.chars().filter(|&c| !(lone && "（）()".contains(c))).collect()
}

/// An English run beside Chinese: its full-width marks in ASCII, which the English voice knows, and the pause after its last mark (none after a list number, `1.`).
fn beside_chinese(run: &str) -> (String, u32) {
    let run = run.trim();
    let list_number = run.strip_suffix('.').is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()));
    let pause = if list_number { 0 } else { run.chars().rev().map(mark_ms).take_while(|&ms| ms > 0).max().unwrap_or(0) };
    let mut out = String::new();
    for c in run.chars() {
        match "，、；：。！？（）".chars().position(|full| full == c).and_then(|i| ",,;:.!?()".chars().nth(i)) {
            Some('(') => out += " (",
            Some(mark) => out.extend([mark, ' ']),
            None => out.push(c),
        }
    }
    (out.trim_end().into(), pause)
}

/// A Chinese run cut after its punctuation marks, each clause with the pause after it.
fn clauses(run: &str) -> Vec<(String, u32)> {
    let mut out: Vec<(String, u32)> = Vec::new();
    let mut piece = String::new();
    let mut chars = run.chars().peekable();
    while let Some(c) = chars.next() {
        piece.push(c);
        if chars.peek().is_some_and(|&next| mark_ms(c) == 0 || mark_ms(next) > 0) {
            continue;
        }
        let pause = piece.chars().rev().map(mark_ms).take_while(|&ms| ms > 0).max().unwrap_or(0);
        let han = piece.chars().filter(|c| ('㐀'..='鿿').contains(c)).count();
        if han >= MIN_CLAUSE || pause >= mark_ms('。') {
            out.push((std::mem::take(&mut piece), pause));
        }
    }
    match out.last_mut() {
        _ if piece.is_empty() => {}
        Some((last, _)) => last.push_str(&piece),
        None => out.push((piece, 0)),
    }
    out
}

impl Cleaner {
    /// The steps that speak the cleaned `text`.
    pub fn steps(&self, text: &str) -> Vec<Step> {
        let mut out = Vec::new();
        let runs = runs(text);
        let mixed = runs.iter().any(|(chinese, _)| *chinese);
        for (chinese, run) in runs {
            let parts = match (chinese, mixed) {
                (true, _) => clauses(run).into_iter().map(|(part, pause)| (without_lone_brackets(&part), pause)).collect(),
                (false, true) => vec![beside_chinese(&without_lone_brackets(run))],
                (false, false) => vec![(run.to_string(), 0)],
            };
            for (part, pause) in parts {
                let texts = self.split_questions(&part);
                let last = texts.len().saturating_sub(1);
                out.extend(texts.iter().enumerate().map(|(i, t)| Step { chinese, text: t.to_string(), pause_ms: (i == last).then_some(pause) }));
            }
        }
        out
    }
}

/// `audio` without the near-silence at its ends.
fn trim(audio: &[f32], rate: u32) -> &[f32] {
    let loud = |s: &f32| s.abs() > SILENCE;
    let (Some(first), Some(last)) = (audio.iter().position(loud), audio.iter().rposition(loud)) else { return &[] };
    &audio[first.saturating_sub(samples(KEEP_LEAD_MS, rate))..audio.len().min(last + 1 + samples(KEEP_TAIL_MS, rate))]
}

fn samples(ms: u32, rate: u32) -> usize {
    ms as usize * rate as usize / 1000
}

/// Joins the engine's audio of one chunk: for each step `sentence` for each piece of audio, then `end_part` when the step has a pause; `finish` at the end.
pub struct Joiner {
    rate: u32,
    question_ms: u32,
    paragraph_ms: u32,
    out: Vec<f32>,
    /// Silence owed before the next audio.
    owed: usize,
    /// The part so far ends with speech; and that speech was a question.
    spoke: bool,
    asked: bool,
    /// The question's pause of the last part, for the end of the chunk.
    last_question_ms: u32,
    /// Something was to be spoken. When the engine then made no audio the chunk is its closing pause, not an error that would stop the reading.
    any: bool,
}
impl Joiner {
    pub fn new(rate: u32, rules: &Cleaner) -> Self {
        Joiner { rate, question_ms: rules.question_ms, paragraph_ms: rules.paragraph_ms, out: Vec::new(), owed: 0, spoke: false, asked: false, last_question_ms: 0, any: false }
    }

    fn silence(&mut self, n: usize) {
        self.out.resize(self.out.len() + n, 0.0);
    }

    /// Audio of one sentence whose text is `text`: it decides whether a question's pause follows.
    pub fn sentence(&mut self, audio: &[f32], text: &str) {
        let owed = std::mem::take(&mut self.owed);
        self.silence(owed);
        if self.spoke {
            let ms = if self.asked { SENTENCE_MS.max(self.question_ms) } else { SENTENCE_MS };
            self.silence(samples(ms, self.rate));
        }
        self.out.extend_from_slice(trim(audio, self.rate));
        (self.spoke, self.asked) = (true, ends_with_question(text));
    }

    pub fn end_part(&mut self, pause_ms: u32) {
        let owed = std::mem::take(&mut self.owed);
        self.silence(owed);
        self.last_question_ms = if self.spoke && self.asked { self.question_ms } else { 0 };
        self.owed = samples(PART_MS + pause_ms + self.last_question_ms, self.rate);
        (self.spoke, self.asked, self.any) = (false, false, true);
    }

    /// The whole audio, empty when there was nothing to speak. A question gets its pause, the end of a paragraph or bullet its own, the longer one when both.
    pub fn finish(mut self, paragraph: bool) -> Vec<f32> {
        if !self.any {
            return Vec::new();
        }
        let tail = TAIL_MS.max(self.last_question_ms).max(if paragraph { self.paragraph_ms } else { 0 });
        self.silence(samples(tail, self.rate));
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Cleaner {
        Cleaner::new("").0
    }
    /// Kokoro-like audio: `ms` of sound with 400 ms of silence before it and 500 ms after, at 1 kHz.
    fn sound(ms: usize) -> Vec<f32> {
        [vec![0.0; 400], vec![0.5; ms], vec![0.0; 500]].concat()
    }
    fn silences(audio: &[f32]) -> Vec<usize> {
        audio.split(|s| *s != 0.0).map(<[f32]>::len).filter(|&n| n > 0).collect()
    }

    #[test]
    fn a_mixed_text_is_cut_into_runs_clauses_and_questions() {
        let step = |chinese, text: &str, pause_ms| Step { chinese, text: text.into(), pause_ms };
        assert_eq!(
            rules().steps("Is it on? It is. 好，服务器已经重启，可以用了吗？Yes."),
            [step(false, "Is it on?", None), step(false, "It is.", Some(200)), step(true, "好，服务器已经重启，", Some(70)), step(true, "可以用了吗？", Some(200)), step(false, "Yes.", Some(200))]
        );
        assert_eq!(
            rules().steps("用 Rust，再重启 server。那是 VR？Rust（很快）"),
            [
                step(true, "用", Some(0)), step(false, "Rust,", Some(70)), step(true, "再重启", Some(0)), step(false, "server.", Some(200)),
                step(true, "那是", Some(0)), step(false, "VR?", None), step(false, "Rust", Some(0)), step(true, "很快", Some(0))
            ]
        );
        assert_eq!(rules().steps("用 Rust (fast) 很好")[1], step(false, "Rust (fast)", Some(0)));
        assert_eq!(rules().steps("很快（Rust）。")[1], step(false, "Rust.", Some(200)));
        assert_eq!(rules().steps("1. 打开"), [step(false, "1.", Some(0)), step(true, "打开", Some(0))]);
        assert_eq!(rules().steps(" ... "), []);
    }

    #[test]
    fn sentences_are_trimmed_and_a_fixed_pause_apart() {
        let mut j = Joiner::new(1000, &rules());
        j.sentence(&sound(300), "One.");
        j.sentence(&sound(300), "Two?");
        j.sentence(&sound(300), "Three.");
        j.end_part(0);
        j.sentence(&sound(300), "好的。");
        j.end_part(200);
        // 10 ms before, 60 ms after each sentence are kept
        assert_eq!(silences(&j.finish(false)), [10, 60 + 350 + 10, 60 + 1500 + 10, 60 + 30 + 10, 60 + 450]);
    }

    #[test]
    fn the_longest_pause_ends_a_chunk() {
        let tail = |text: &str, paragraph| {
            let mut j = Joiner::new(1000, &rules());
            j.sentence(&sound(300), text);
            j.end_part(0);
            *silences(&j.finish(paragraph)).last().expect("a tail") - 60
        };
        assert_eq!([tail("Yes.", false), tail("Yes.", true), tail("Yes?", true)], [450, 800, 1500]);
        assert!(Joiner::new(1000, &rules()).finish(true).is_empty());
    }
}
