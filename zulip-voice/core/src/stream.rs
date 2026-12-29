//! Utterance tracking over a streaming recognizer: the recognizer (`wstt record`) reports the whole take so far, again and again; this says what is new speech.
//! Pure, like the rest of the core: events carry their time. Moved here from nvim's `stream.lua`; `tests/stream_traces/*.strace` are goldens recorded from that Lua code.
//!
//! Input: `partial(text)` (the whole take), `commit(index, text)` (a segment the recognizer will no longer change), `tick`, `done(id)` (the reply of that utterance ended), `seed` (a take that was already running).
//! Output: `Out::Utterance{id, text, quiet}` (the words said since the last quiet each time they change, `quiet` once more when the speech stopped) and `Out::Log`.
//! `Out::Revised{id, old, text}`: the recognizer now words or punctuates an utterance that already ended differently. An utterance ends at a quiet moment, on a hearing the recognizer
//! still changes: it closes every partial with a full stop ("We should have.") and takes it back when the sentence goes on (measured: 50-70 such stops in 1000 words).
//! An utterance ends when some words are followed by a repeated partial or by `STALL_MS` without change.
//! Without segments the new words are found by aligning the take with the last `WINDOW` words of the previous take (longest common subsequence); with them, by word position.

/// A partial that no longer changes for this long counts as the end of an utterance even when no further partial arrives.
pub const STALL_MS: u64 = 4000;
const WINDOW: usize = 80;
/// New input must not be lost with the previous one repeated in its place: the words of the take searched for the end of the last utterance were the last WINDOW too, so an utterance
/// longer than that pushed the anchor out of the window and the old tail came back as the start of the new reply. The base keeps its last WINDOW words; the take is searched far wider.
const TAKE_WINDOW: usize = 600;
/// How many words the used part of the take may have lost since it was counted (words heard anew) and still be found.
const SLACK: usize = 40;

#[derive(Clone, Debug, PartialEq)]
pub struct Tok { raw: String, norm: String }

#[derive(Clone, Debug, PartialEq)]
pub enum Out { Utterance { id: u64, text: String, quiet: bool }, Revised { id: u64, old: String, text: String }, Log(String) }

/// Words of `text`: `norm` is lower case ASCII without punctuation (non-ASCII kept) and never empty.
fn tokens(text: &str) -> Vec<Tok> {
    text.split(|c: char| matches!(c, ' ' | '\t'..='\r')).filter(|w| !w.is_empty()).filter_map(|raw| {
        let norm: String = raw.chars().map(|c| c.to_ascii_lowercase()).filter(|c| c.is_ascii_alphanumeric() || !c.is_ascii()).collect();
        (!norm.is_empty()).then(|| Tok { raw: raw.to_string(), norm })
    }).collect()
}

fn tail(words: &[Tok], n: usize) -> &[Tok] { &words[words.len().saturating_sub(n)..] }

fn join(words: &[Tok]) -> String { words.iter().map(|w| w.raw.as_str()).collect::<Vec<_>>().join(" ") }

fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut row = vec![i];
        for j in 1..=b.len() { row.push((prev[j] + 1).min(row[j - 1] + 1).min(prev[j - 1] + (a[i - 1] != b[j - 1]) as usize)); }
        prev = row;
    }
    prev[b.len()]
}

/// The words of the take `text` that come after those of `base` (the tokens of the take when the last utterance ended).
/// Aligned by longest common subsequence over the last `WINDOW` words, so that a segment finishing with slightly different words, or one briefly missing while it is transcribed, does not count as new speech.
/// `used`: how many words the take had then. The base is the end of them, so the words long before it are not searched: in a long take taken over by a reload, the words
/// before the base, more than the anchor rule below allows, and all of it was new speech again after every reply (one reply was posted 7 times).
fn utterance(base: &[Tok], used: usize, text: &str) -> String {
    let all = tokens(text);
    let old = used.saturating_sub(WINDOW + SLACK);
    // far fewer words than were used: a part is missing while it is transcribed, nothing is new
    if all.len() < old { return String::new(); }
    let words = tail(&all[old..], TAKE_WINDOW);
    let base_tail = tail(base, WINDOW);
    let (n, m) = (base_tail.len(), words.len());
    // `len[i][j]`: the longest common subsequence of `base_tail[i..]` and `words[j..]` (0-based)
    let mut len = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            len[i][j] = if base_tail[i].norm == words[j].norm { len[i + 1][j + 1] + 1 } else { len[i + 1][j].max(len[i][j + 1]) };
        }
    }
    // Walk from the start so that a repeated word (a command word said twice) matches its first occurrence and the repeat stays new.
    // A match that stands alone (neither neighbour matched) far from the end of the base is a coincidence of an old word, not an anchor.
    // `last_i` and `last_j` count the words up to and including the anchor (1-based ends).
    let (mut last_i, mut last_j, mut run, mut kept, mut i, mut j) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut close_run = |run: &mut usize, end_i: usize, end_j: usize| {
        if *run >= 2 || (*run == 1 && (n <= 3 || end_i + 3 > n)) {
            // The words of the take before this anchor must be mostly the old text. If not, the take moved on by more than the window while nothing was heard,
            // and the anchor is the human repeating a phrase ("tomato, potato, switch next" twice): everything before it is new speech, not to be dropped.
            if (kept + *run) * 2 >= end_j { last_i = end_i; last_j = end_j; kept += *run; } else { last_i = 0; last_j = 0; kept = 0; }
        }
        *run = 0;
    };
    while i < n && j < m {
        if base_tail[i].norm == words[j].norm { run += 1; i += 1; j += 1; } else {
            if run > 0 { close_run(&mut run, i, j); }
            if len[i + 1][j] >= len[i][j + 1] { i += 1 } else { j += 1 }
        }
    }
    if run > 0 { close_run(&mut run, i, j); }
    let mut from = last_j;
    // a word right after the last match that only differs from the old text's word there is that word revised
    let mut k = 0;
    while last_i > 0 && from < m && last_i + k < n && edit_distance(&words[from].norm, &base_tail[last_i + k].norm) <= 2 { from += 1; k += 1; }
    join(&words[from.min(m)..])
}

/// An utterance that ended: its words are `from..to` of the take, and `text` is what was last given for it.
struct Span { id: u64, from: usize, to: usize, text: String }
/// Ended utterances whose words may still change. With segments one is dropped once its words are committed; an older recognizer reports none.
const MAX_SPANS: usize = 64;
/// Changed parts longer than this are not aligned (the cost is quadratic).
const MAX_ALIGN: usize = 400;

/// Where each boundary of `at` (ascending word positions in `old`) lies in `new`, by the alignment with the fewest changed words; `None` when too much changed.
fn moved(old: &[Tok], new: &[Tok], at: &[usize]) -> Option<Vec<usize>> {
    let same = |a: &Tok, b: &Tok| a.norm == b.norm;
    let pre = old.iter().zip(new).take_while(|(a, b)| same(a, b)).count();
    let post = old[pre..].iter().rev().zip(new[pre..].iter().rev()).take_while(|(a, b)| same(a, b)).count();
    let (o, n) = (&old[pre..old.len() - post], &new[pre..new.len() - post]);
    if o.len() > MAX_ALIGN || n.len() > MAX_ALIGN { return None; }
    let mut cost = vec![vec![0usize; n.len() + 1]; o.len() + 1];   // of making `n[j..]` of `o[i..]`
    for i in (0..=o.len()).rev() {
        for j in (0..=n.len()).rev() {
            cost[i][j] = if i == o.len() { n.len() - j } else if j == n.len() { o.len() - i }
                else { (cost[i + 1][j + 1] + !same(&o[i], &n[j]) as usize).min(cost[i + 1][j] + 1).min(cost[i][j + 1] + 1) };
        }
    }
    let mut to = vec![0; o.len() + 1];   // the first place reached: words put in at a boundary belong to what follows it
    let (mut i, mut j) = (0, 0);
    while i < o.len() {
        if j < n.len() && cost[i][j] == cost[i + 1][j + 1] + !same(&o[i], &n[j]) as usize { i += 1; j += 1; to[i] = j; }
        else if cost[i][j] == cost[i + 1][j] + 1 { i += 1; to[i] = j; } else { j += 1; }
    }
    Some(at.iter().map(|&b| if b <= pre { b } else if b - pre <= o.len() { pre + to[b - pre] } else { b + new.len() - old.len() }).collect())
}

#[derive(Default)]
pub struct Tracker {
    /// The utterances that ended, oldest first, and the words of the take they were last compared with.
    spans: Vec<Span>,
    seen: Vec<Tok>,
    base: Vec<Tok>,
    /// How many words the take had when `base` was taken from its end.
    used: usize,
    text: String,
    utt: String,
    id: u64,
    same: u32,
    changed_ms: u64,
    /// Committed segments by index; `head` holds the words of those that follow one another from the start (`head_n` of them).
    segs: std::collections::BTreeMap<u64, String>,
    head: Vec<Tok>,
    head_n: u64,
    segmented: bool,
    /// Words consumed by closed utterances (segmented mode).
    pos: usize,
    words: Vec<Tok>,
    /// The control word the last closed utterance ended with, and its place: a wording that comes back to it is not that word said again.
    ended_with: Option<(usize, String)>,
}
/// The built-in control words, as the recognizer writes them.
const CONTROL: [&str; 4] = ["attention", "tomato", "potato", "tornado"];

impl Tracker {
    pub fn new(now: u64) -> Self { Tracker { id: 1, changed_ms: now, ..Default::default() } }

    /// A take that was already running (code reload): everything it says now counts as consumed, so nothing said before is delivered again; ids go on from `id`.
    pub fn seed(&mut self, text: &str, id: u64, now: u64) {
        *self = Tracker { id, changed_ms: now, text: text.to_string(), ..Default::default() };
        self.use_up();
    }

    /// Every word of the take so far is used.
    fn use_up(&mut self) {
        let all = tokens(&self.text);
        (self.used, self.base) = (all.len(), tail(&all, WINDOW).to_vec());
    }

    /// A segment was committed (`seg: INDEX START TEXT`): its text can no longer change. What was consumed stays consumed:
    /// a position inside the unfinished tail moves with that tail into the committed segment.
    pub fn commit(&mut self, index: u64, text: &str) -> Vec<Out> {
        if !self.segmented {
            // positions start here: every word of the take before the running utterance was used by an earlier one (at 0, the first segment brought back everything said before
            // it: words of a sent reply came again in the next one; `first_segment_during_second_reply`)
            self.segmented = true;
            self.words = tokens(&self.text);
            self.pos = self.words.len().saturating_sub(tokens(&self.utt).len());
        }
        if self.segs.contains_key(&index) { return vec![]; }
        let (before, k) = (self.head.len(), self.head_n);
        self.segs.insert(index, text.to_string());
        while let Some(s) = self.segs.get(&self.head_n) { self.head.extend(tokens(s)); self.head_n += 1; }
        if index == k && self.pos > before { self.pos = before + (self.pos - before).min(tokens(text).len()); }
        // the last segment of a take may have no partial after it; what follows the segment comes with the next partial
        let head = self.head.clone();
        let mut out = vec![];
        if index == k && self.pos <= head.len() { self.revise(&head, self.pos, &mut out); }
        self.spans.retain(|s| s.to > self.head.len());
        out
    }

    /// The take now says `words`, and the running utterance starts at `start`: ended utterances worded or punctuated differently are given again.
    fn revise(&mut self, words: &[Tok], start: usize, out: &mut Vec<Out>) {
        let Some(last) = self.spans.last() else { return };
        // a take that lacks words for a moment (a segment being transcribed) says nothing about them
        if words.len() + 1 < last.to || start > words.len() { return; }
        let at: Vec<usize> = self.spans.iter().map(|s| s.from).collect();
        let Some(mut at) = moved(&self.seen, words, &at) else { return };
        at.push(start);   // the words before the running utterance are the ended ones': together they are the take, no word twice and none lost
        for i in (0..at.len() - 1).rev() { at[i] = at[i].min(at[i + 1]); }
        for (s, w) in self.spans.iter_mut().zip(at.windows(2)) {
            (s.from, s.to) = (w[0], w[1]);
            let text = join(&words[s.from..s.to]);
            // nothing left: the first words, heard from too little audio ("Witch cloak."), became others that the running utterance holds ("Which clock ...")
            if text == s.text || (text.is_empty() && start >= words.len()) { continue; }
            out.push(Out::Log(format!("utterance {} is now {text:?} (was {:?})", s.id, s.text)));
            out.push(Out::Revised { id: s.id, old: std::mem::replace(&mut s.text, text.clone()), text });
        }
        self.seen = words.to_vec();
    }

    /// The words of the take: the committed segments, then what the partial holds after them. `None` when the partial lacks a committed segment
    /// (one still being transcribed is missing from the partials for a moment): the last words stay.
    fn take_words(&self, text: &str) -> Option<Vec<Tok>> {
        let all = tokens(text);
        if all.len() < self.head.len() { return None; }
        Some(self.head.iter().cloned().chain(all.into_iter().skip(self.head.len())).collect())
    }

    /// A word said right after a control word must be heard, without a long wait: while the speaker plays the recognizer invents a word
    /// ("Okay."), which ends an utterance of its own, and then writes the control word the human says in its place ("Tomato."). By position that word was used up, so nobody heard it.
    /// The last word used up, rewritten into a control word before anything after it was settled, is new speech.
    fn give_back(&mut self, old: &[Tok], out: &mut Vec<Out>) {
        let Some(i) = self.pos.checked_sub(1) else { return };
        let (Some(was), Some(now)) = (old.get(i), self.words.get(i)) else { return };
        let settled = old.get(self.pos).is_some_and(|w| self.words.get(self.pos).is_some_and(|n| n.norm == w.norm));
        if settled || was.norm == now.norm || !CONTROL.contains(&now.norm.as_str()) || self.ended_with.as_ref().is_some_and(|e| *e == (i, now.norm.clone())) { return; }
        out.push(Out::Log(format!("{:?}, already used, is now {:?}: new speech", was.raw, now.raw)));
        self.pos = i;
    }

    fn is_quiet(&self, now: u64) -> bool { !self.utt.is_empty() && (self.same >= 1 || now.saturating_sub(self.changed_ms) >= STALL_MS) }

    /// Close the utterance: what the take says now is the base of the next one (by position when the recognizer reports segments).
    fn close(&mut self, now: u64) -> (String, u64) {
        let (utt, id) = (std::mem::take(&mut self.utt), self.id);
        let words = if self.segmented { self.words.clone() } else { tokens(&self.text) };
        let from = if self.segmented { self.pos.min(words.len()) } else { words.len().saturating_sub(tokens(&utt).len()) };
        if from < words.len() && !utt.is_empty() {
            // words between the last ended utterance and this one belong to neither: the ones before can no longer be told apart
            if self.spans.last().is_some_and(|s| s.to != from) { self.spans.clear(); }
            self.spans.push(Span { id, from, to: words.len(), text: utt.clone() });
            if self.spans.len() > MAX_SPANS { self.spans.remove(0); }
            self.seen = words;
        }
        if self.segmented {
            self.pos = self.words.len();
            self.ended_with = self.words.last().filter(|w| !utt.is_empty() && CONTROL.contains(&w.norm.as_str())).map(|w| (self.pos - 1, w.norm.clone()));
        }
        self.use_up();
        self.id += 1;
        self.same = 0;
        self.changed_ms = now;
        (utt, id)
    }

    fn end(&mut self, now: u64, out: &mut Vec<Out>) {
        let (text, id) = self.close(now);
        out.push(Out::Log(format!("utterance {id} ended: {text:?}")));
        out.push(Out::Utterance { id, text, quiet: true });
    }

    /// One partial: the whole take so far.
    pub fn partial(&mut self, text: &str, now: u64) -> Vec<Out> {
        let mut out = vec![];
        let utt = if self.segmented {
            if let Some(w) = self.take_words(text) { let old = std::mem::replace(&mut self.words, w); self.give_back(&old, &mut out); }
            let (words, pos) = (std::mem::take(&mut self.words), self.pos);
            self.revise(&words, pos, &mut out);
            self.words = words;
            join(&self.words[self.pos.min(self.words.len())..])
        } else {
            let (utt, words) = (utterance(&self.base, self.used, text), tokens(text));
            self.revise(&words, words.len() - tokens(&utt).len(), &mut out);
            utt
        };
        self.text = text.to_string();
        let changed = utt != self.utt;
        // the running words all went to the utterance before: they are not to stand in both
        if utt.is_empty() && changed && out.iter().any(|o| matches!(o, Out::Revised { .. })) { out.push(Out::Revised { id: self.id, old: self.utt.clone(), text: String::new() }); }
        if changed { self.utt = utt; self.same = 0; self.changed_ms = now; } else { self.same += 1; }
        let shown: String = text.chars().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect();
        out.push(Out::Log(format!("partial {shown:?} -> utterance {} {:?}{}", self.id, self.utt, if changed { "" } else { " (same)" })));
        if changed && !self.utt.is_empty() { out.push(Out::Utterance { id: self.id, text: self.utt.clone(), quiet: false }); }
        if self.is_quiet(now) { self.end(now, &mut out); }
        out
    }

    /// The recognizer is up to date for now (`done: T` of wstt): a segment it committed that no partial has shown yet is text now. The next partial may be 5 s away (`--standby`,
    /// else the words of a reply came as `seg:` only, and the reply went without them).
    pub fn caught_up(&mut self, now: u64) -> Vec<Out> {
        let same = |a: &[Tok], b: &[Tok]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.raw == y.raw);
        if !self.segmented || self.words.len() > self.head.len() || self.head.len() <= self.pos || same(&self.words, &self.head) { return vec![]; }
        let head = join(&self.head);
        self.partial(&head, now)
    }

    /// Time passes: an utterance that no longer changes ends.
    pub fn tick(&mut self, now: u64) -> Vec<Out> {
        let mut out = vec![];
        if self.is_quiet(now) { self.end(now, &mut out); }
        out
    }

    /// The reply of utterance `id` ended (sent or discarded): what the take says next, the rest of the same breath ("tomato, potato, switch next"), is a new utterance.
    pub fn done(&mut self, id: u64, now: u64) -> Vec<Out> {
        if self.utt.is_empty() || self.id != id { return vec![]; }
        let (text, id) = self.close(now);
        vec![Out::Log(format!("utterance {id} is done, the next words start utterance {} (it said {text:?})", self.id))]
    }

    /// Whether speech is in progress or still being transcribed.
    pub fn busy(&self, now: u64) -> bool { !self.utt.is_empty() && !self.is_quiet(now) }

    /// Milliseconds since the human last changed what was heard; 0 while an utterance is going on.
    pub fn quiet_ms(&self, now: u64) -> u64 { if self.busy(now) { 0 } else { now.saturating_sub(self.changed_ms) } }

    pub fn id(&self) -> u64 { self.id }

    /// The take so far, for the `seed` of the tracker that takes over (a reload onto a new core): with the committed segments no partial has shown yet.
    pub fn take(&self) -> &str { &self.text }
}
