//! The utterance tracker and the voice core together, as Neovim runs them: a reply says what the recognizer finally heard, not its first guess at each pause.
//! `take_traces/*.tsv`: what a real `wstt record` wrote for made-up sentences read by a computer voice and for public-domain LibriSpeech.
//! Lines: ms, `P` (partial) or `S` (committed segment), segment index, text.
use voice_core::stream::{Out, Tracker};
use voice_core::voice::{Act, Core, Ev, Kw};

struct Nvim { t: Tracker, c: Core, now: u64, seen: u64, draft: String, sent: Vec<String>, timers: Vec<(u64, voice_core::voice::Timer)> }
impl Nvim {
    fn new() -> Nvim {
        let mut n = Nvim { t: Tracker::new(0), c: Core::new(), now: 0, seen: 0, draft: String::new(), sent: vec![], timers: vec![] };
        n.ev(Ev::VoiceOn(true)); n
    }
    fn ev(&mut self, e: Ev) {
        for a in self.c.step(e, self.now) { match a {
            Act::Draft(t) => self.draft = t,
            Act::Send(text, _) => self.sent.push(text),
            Act::StartTimer(t, ms) => { self.timers.retain(|x| x.1 != t); self.timers.push((self.now + ms, t)); }
            Act::CancelTimer(t) => self.timers.retain(|x| x.1 != t),
            _ => {}
        } }
    }
    fn heard(&mut self, out: Vec<Out>) {
        for o in out { match o {
            Out::Utterance { id, text, quiet } => {
                if id > self.seen { self.seen = id; self.ev(Ev::Onset { utt: id }); }
                self.ev(if quiet { Ev::Final { utt: id, text, speech_ms: 1000, no_speech: 0.0, logprob: 0.0 } } else { Ev::Partial { utt: id, text } });
            }
            Out::Revised { id, old, text } => self.ev(Ev::Revised { utt: id, old, new: text }),
            Out::Log(_) => {}
        } }
    }
    /// The plugin's 250 ms tick up to `to`.
    fn until(&mut self, to: u64) {
        while self.now + 250 <= to {
            self.now += 250;
            let o = self.t.tick(self.now); self.heard(o);
            while let Some(i) = self.timers.iter().position(|x| x.0 <= self.now) { let (_, t) = self.timers.remove(i); self.ev(Ev::TimerFired(t)); }
        }
        self.now = to;
    }
    fn partial(&mut self, text: &str, after: u64) { self.until(self.now + after); let o = self.t.partial(text, self.now); self.heard(o); }
    fn segment(&mut self, index: u64, text: &str) { let o = self.t.commit(index, text); self.heard(o); self.ev(Ev::Segment { start_ms: 0, text: text.into() }); }
    fn start(&mut self) { self.ev(Ev::Keyword { word: Kw::Attention, end_ms: 0 }); }
}
fn words(t: &str) -> Vec<String> { t.split_whitespace().map(|w| w.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>()).filter(|w| !w.is_empty()).collect() }

/// Full stops inside dictated sentences: the full stop the recognizer puts after every partial goes when the sentence goes on.
#[test]
fn a_pause_leaves_no_full_stop() {
    for start in ["", "Attention. "] {
        let mut n = Nvim::new(); n.start();
        for p in ["The ferry can carry.", "The ferry can carry.", "The ferry can carry the grey horses.", "The ferry can carry the grey horses.", "The ferry can carry the grey horses and the old cart."] { n.partial(&format!("{start}{p}"), 1500); }
        n.until(n.now + 5000);
        assert_eq!(n.draft, "The ferry can carry the grey horses and the old cart.");
        n.partial(&format!("{start}The ferry can carry the grey horses and the old cart. Tomato."), 500); n.until(n.now + 8000);
        assert_eq!(n.sent, ["The ferry can carry the grey horses and the old cart."]);
    }
}
/// The first words of a reply, heard from too little audio, become quite different ones: the later wording stands alone.
#[test]
fn a_wrong_first_hearing_goes() {
    // said twice (the utterance ended on it) or once (it is still open), with the segment's own line or without
    for (twice, segment) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut n = Nvim::new(); n.start();
        n.partial("Witch cloak.", 1500); if twice { n.partial("Witch cloak.", 1500); }
        n.partial("How can a heron balance on one leg all day?", 1500);
        if segment { n.segment(0, "How can a heron balance on one leg all day?"); }
        n.until(n.now + 5000);
        assert_eq!(n.draft, "How can a heron balance on one leg all day?");
    }
}
/// A reply that went stays as it went, and none of its words come again in the next one, however the recognizer words them later.
#[test]
fn a_sent_reply_does_not_change() {
    let mut n = Nvim::new(); n.start();
    for p in ["Please go and fix a build.", "Please go and fix a build.", "Please go and fix a build on the server now. Tomato."] { n.partial(p, 1500); }
    n.until(n.now + 6000); assert_eq!(n.sent, ["Please go and fix a build on the server now."]);
    n.start();
    for p in ["Please go and fix the build on the server now. Tomato. Attention. Then.", "Please go and fix the build on the server now. Tomato. Attention. Then.", "Please go and fix the build on the server now. Tomato. Attention. Then rest."] { n.partial(p, 1500); }
    n.segment(0, "Please go and fix the build on the server now. Tomato. Attention. Then rest.");
    n.until(n.now + 5000);
    assert_eq!((n.sent.len(), n.draft.as_str()), (1, "Then rest."));
}
/// Real takes, with a pause wherever the recognizer said the same twice or nothing for 4 s: the reply is the recognizer's final text, words and marks.
#[test]
fn real_takes() {
    for f in ["t1_Samantha", "t2_Daniel", "public60"] {
        let trace = std::fs::read_to_string(format!("{}/tests/take_traces/{f}.tsv", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let mut n = Nvim::new(); n.start();
        let mut segments = vec![];
        for l in trace.lines() {
            let c: Vec<&str> = l.splitn(4, '\t').collect();
            n.until(c[0].parse().unwrap());
            if c[1] == "S" { n.segment(c[2].parse().unwrap(), c[3]); segments.push(c[3]); } else { let o = n.t.partial(c[3], n.now); n.heard(o); }
        }
        // a running recognizer goes on with the whole take in every partial
        let take = segments.join(" "); n.partial(&take, 1500); n.partial(&take, 1500);
        assert_eq!(n.draft, segments.join(" ").trim(), "{f}");
    }
}
/// Any take whose words change behind the running utterance: once it is quiet the reply is the whole take, no word lost or twice.
#[test]
fn random_takes() {
    let mut x = 88172645463325252u64;
    let mut rnd = |n: usize| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x % n as u64) as usize };
    const W: [&str; 12] = ["kite", "the", "pond", "sings", "a", "blue", "drum", "then", "goose", "naps", "under", "it"];
    for run in 0..3000 {
        let mut n = Nvim::new(); n.start();
        let (mut head, mut tail, mut index, mut log): (Vec<&str>, Vec<&str>, u64, Vec<String>) = (vec![], vec![], 0, vec![]);
        for _ in 0..4 + rnd(12) {
            match rnd(6) {
                0 if !tail.is_empty() => { let i = rnd(tail.len()); tail[i] = W[rnd(12)]; }
                1 if !tail.is_empty() => { let i = rnd(tail.len()); tail.insert(i, W[rnd(12)]); }
                2 if tail.len() > 6 => { log.push(format!("S {}", tail.join(" "))); n.segment(index, &tail.join(" ")); index += 1; head.append(&mut tail); }
                _ => {}
            }
            for _ in 0..rnd(4) { tail.push(W[rnd(12)]); }
            let take = head.iter().chain(&tail).copied().collect::<Vec<_>>().join(" ");
            if take.is_empty() { continue; }
            for _ in 0..1 + rnd(2) { log.push(format!("P {take}")); n.partial(&take, 1500); }
        }
        n.until(n.now + 5000);
        let take: Vec<&str> = head.iter().chain(&tail).copied().collect();
        assert_eq!(words(&n.draft), take, "run {run}\n{}", log.join("\n"));
    }
}
/// `wstt record --join`: an utterance lies half in the segments heard again and half in the one still open; both the joined text and the later wording of the open half are taken.
#[test]
fn a_join_and_a_later_wording() {
    let mut n = Nvim::new(); n.start();
    let (a, b) = ("Stack the crates behind the red.", "Barn then sweep around them.");
    n.partial(a, 1500); n.partial(a, 1500); n.segment(0, a);
    n.partial(&format!("{a} {b}"), 1500);
    n.partial(&format!("{a} {b} After that we."), 1500); n.partial(&format!("{a} {b} After that we."), 1500);
    n.segment(1, b);
    n.ev(Ev::JoinedText { old: format!("{a} {b}"), new: "Stack the crates behind the red barn, then sweep around them.".into() });
    let end = "After that we paint the doors.";
    for _ in 0..2 { n.partial(&format!("{a} {b} {end}"), 1500); }
    n.until(n.now + 5000);
    assert_eq!(n.draft, format!("Stack the crates behind the red barn, then sweep around them. {end}"));
}
/// The same with joins of the segments so far at any moment, and the end word while the last words may still be open: every word goes out once, in order.
#[test]
fn random_takes_with_joins() {
    let mut x = 0x9E3779B97F4A7C15u64;
    let mut rnd = |n: usize| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x % n as u64) as usize };
    const W: [&str; 12] = ["kite", "the", "pond", "sings", "a", "blue", "drum", "then", "goose", "naps", "under", "it"];
    let mut commas = 0;
    for run in 0..3000 {
        let mut n = Nvim::new(); n.start();
        let (mut segs, mut tail, mut log): (Vec<String>, Vec<&str>, Vec<String>) = (vec![], vec![], vec![]);
        for _ in 0..4 + rnd(12) {
            if tail.len() > 3 && rnd(2) == 0 { let t = format!("{}.", tail.join(" ")); log.push(format!("S {t}")); n.segment(segs.len() as u64, &t); segs.push(t); tail.clear(); }
            if segs.len() > 1 && rnd(2) == 0 {
                let to = 2 + rnd(segs.len() - 1);
                log.push(format!("J 0-{}", to - 1));
                n.ev(Ev::JoinedText { old: segs[..to].join(" "), new: format!("{}.", segs[..to].iter().map(|t| t.trim_end_matches('.')).collect::<Vec<_>>().join(", ")) });
            }
            for _ in 0..rnd(4) { tail.push(W[rnd(12)]); }
            let take = segs.iter().map(String::as_str).chain(tail.iter().copied()).collect::<Vec<_>>().join(" ");
            if take.is_empty() { continue; }
            for _ in 0..1 + rnd(2) { log.push(format!("P {take}")); n.partial(&take, 1500); }
        }
        let take = segs.iter().map(String::as_str).chain(tail.iter().copied()).collect::<Vec<_>>().join(" ");
        if words(&take).len() < 2 { continue; }
        n.partial(&format!("{take} Tomato."), 500); n.until(n.now + 8000);
        assert_eq!(n.sent.iter().map(|t| words(t)).collect::<Vec<_>>(), [words(&take)], "run {run}\n{}\n{:?}", log.join("\n"), n.sent);
        commas += n.sent[0].matches(',').count();
    }
    assert!(commas > 1000, "{commas} joins seen in what went out");
}
/// The same while the recognizer also words the running segment anew.
#[test]
fn random_takes_reworded_with_joins() {
    let mut x = 0xD1B54A32D192ED03u64;
    let mut rnd = |n: usize| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x % n as u64) as usize };
    const W: [&str; 24] = ["kite", "the", "pond", "sings", "a", "blue", "drum", "then", "goose", "naps", "under", "it", "to", "barn", "red", "we", "paint", "door", "crates", "rain", "stack", "and", "didn't", "I'm"];
    let (mut bad, mut first, mut total) = (0, String::new(), 0);
    for run in 0..3000 {
        let mut n = Nvim::new(); n.start();
        let (mut segs, mut tail, mut log): (Vec<String>, Vec<&str>, Vec<String>) = (vec![], vec![], vec![]);
        for _ in 0..4 + rnd(12) {
            match rnd(5) {
                0 if !tail.is_empty() => { let i = rnd(tail.len()); tail[i] = W[rnd(24)]; }
                1 if !tail.is_empty() => { let i = rnd(tail.len()); tail.insert(i, W[rnd(24)]); }
                _ => {}
            }
            if tail.len() > 3 && rnd(2) == 0 { let t = format!("{}.", tail.join(" ")); log.push(format!("S {t}")); n.segment(segs.len() as u64, &t); segs.push(t); tail.clear();
                if segs.len() > 1 && rnd(3) > 0 {
                    log.push(format!("J 0-{}", segs.len() - 1));
                    n.ev(Ev::JoinedText { old: segs.join(" "), new: format!("{}.", segs.iter().map(|t| t.trim_end_matches('.')).collect::<Vec<_>>().join(", ")) });
                }
            }
            for _ in 0..rnd(4) { tail.push(W[rnd(24)]); }
            let take = segs.iter().map(String::as_str).chain(tail.iter().copied()).collect::<Vec<_>>().join(" ");
            if take.is_empty() { continue; }
            for _ in 0..1 + rnd(2) { log.push(format!("P {take}")); n.partial(&take, 1500); }
        }
        let take = segs.iter().map(String::as_str).chain(tail.iter().copied()).collect::<Vec<_>>().join(" ");
        if words(&take).len() < 2 { continue; }
        n.partial(&format!("{take} Tomato."), 500); n.until(n.now + 8000); total += 1;
        if n.sent.iter().map(|t| words(t)).collect::<Vec<_>>() != [words(&take)] {
            bad += 1;
            let m = format!("run {run}\n{}\nsent {:?}", log.join("\n"), n.sent);
            if first.is_empty() || m.len() < first.len() { first = m; }
        }
    }
    assert_eq!(bad, 0, "of {total}; the shortest: {first}");
}
/// A join that comes while the utterance with its last words goes on waits for them: it is taken when that utterance ends, or when the end word sends the reply first.
#[test]
fn a_join_waits_for_an_open_utterance() {
    let (a, b, c) = ("Stack the crates behind the red.", "Barn then sweep around them.", "Before the rain.");
    let (ab, abc) = ("Stack the crates behind the red barn, then sweep around them.", "Stack the crates behind the red barn, then sweep around them before the rain.");
    for (longer, quiet) in [(false, true), (false, false), (true, true), (true, false)] {
        let mut n = Nvim::new(); n.start();
        n.partial(a, 1500); n.partial(a, 1500); n.segment(0, a);
        n.partial(&format!("{a} {b}"), 1500);
        n.segment(1, b);
        n.ev(Ev::JoinedText { old: format!("{a} {b}"), new: ab.into() });
        assert_eq!(n.draft, format!("{a} {b}"));   // open: the next partial words it anew
        n.partial(&format!("{a} {b} {c}"), 1000);
        if longer { n.segment(2, c); n.ev(Ev::JoinedText { old: format!("{a} {b} {c}"), new: abc.into() }); }
        let whole = if longer { abc.to_string() } else { format!("{ab} {c}") };
        if quiet { n.until(n.now + 5000); assert_eq!(n.draft, whole); }
        n.partial(&format!("{a} {b} {c} Tomato."), 500); n.until(n.now + 8000);
        assert_eq!(n.sent, [whole], "longer {longer}, quiet {quiet}");
    }
    // one that waited for a reply that is gone does nothing to the next
    let mut n = Nvim::new(); n.start();
    n.partial("Paint the door.", 1500); n.ev(Ev::JoinedText { old: "Fix it. Now please.".into(), new: "Fix it now please.".into() });
    n.partial("Paint the door. Tomato.", 500); n.until(n.now + 8000); n.start();
    n.partial("Paint the door. Tomato. Attention. Fix it. Now please.", 1500); n.until(n.now + 5000);
    assert_eq!((n.sent.as_slice(), n.draft.as_str()), (&["Paint the door.".to_string()][..], "Fix it. Now please."));
}
/// `wstt record --standby` repeats its text only every 5 s: a committed segment is text as soon as the recognizer says that it is up to date, and is not given twice by the next partial.
#[test]
fn a_segment_no_partial_showed_is_text_when_the_recognizer_is_up_to_date() {
    use voice_core::stream::{Out, Tracker};
    let texts = |o: Vec<Out>| o.into_iter().filter_map(|o| match o { Out::Utterance { text, quiet: false, .. } => Some(text), _ => None }).collect::<Vec<_>>();
    let mut t = Tracker::new(0);
    assert!(texts(t.partial("", 100)).is_empty());
    assert!(texts(t.commit(0, "Attention! Move the chair.")).is_empty());
    assert_eq!(texts(t.caught_up(200)), ["Attention! Move the chair."]);
    assert!(texts(t.caught_up(300)).is_empty());
    assert!(texts(t.partial("Attention! Move the chair.", 5000)).is_empty());
    assert_eq!(texts(t.partial("Attention! Move the chair. And the table", 6000)), ["And the table"]);
}
