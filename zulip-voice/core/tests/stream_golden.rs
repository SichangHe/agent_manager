//! Replays `tests/stream_traces/*.strace` through the C ABI. The goldens were recorded from nvim's `stream.lua` before the tracker moved here (2026-12-05).
//! Lines: `p DT TEXT` partial, `c INDEX TEXT` commit, `t DT` tick, `d ID` done, `s ID DT TEXT` seed, `q DT` ask the quiet time then `= MS`; `> ID QUIET TEXT` an utterance the event must give, in order, and no others.
use voice_core::ffi::*;

fn step(h: u32, tag: u32, text: &str, a: f64, now: u64) -> Vec<String> {
    let out = unsafe {
        let n = st_step(h, tag, text.as_ptr(), text.len() as u32, a, now as f64);
        String::from_utf8_lossy(std::slice::from_raw_parts(st_out(), n as usize)).into_owned()
    };
    out.split('\u{1e}').filter_map(|r| r.strip_prefix("u\u{1f}")).map(|r| r.replacen('\u{1f}', " ", 2).to_string()).collect()
}

fn replay(name: &str, trace: &str) {
    let (h, mut now, mut want, mut got, mut asked): (u32, u64, Vec<String>, Vec<String>, f64) = (st_new(0.0), 0, vec![], vec![], 0.0);
    let check = |at: usize, want: &mut Vec<String>, got: &mut Vec<String>| { assert_eq!(want, got, "{name}: before line {at}"); want.clear(); got.clear(); };
    for (n, line) in trace.lines().enumerate().filter(|(_, l)| !l.starts_with('#')) {
        let (kind, rest) = line.split_once(' ').unwrap_or((line, ""));
        match kind {
            ">" => { want.push(rest.to_string()); continue; }
            "=" => { assert_eq!(rest.parse::<f64>().unwrap(), asked, "{name}: line {}", n + 1); continue; }
            _ => check(n + 1, &mut want, &mut got),
        }
        let mut f = rest.splitn(2, ' ');
        let (a, text) = (f.next().unwrap_or(""), f.next().unwrap_or(""));
        match kind {
            "p" => { now += a.parse::<u64>().unwrap(); got = step(h, 0, text, 0.0, now); }
            "c" => { step(h, 1, text, a.parse().unwrap(), now); }
            "t" => { now += a.parse::<u64>().unwrap(); got = step(h, 2, "", 0.0, now); }
            "d" => { step(h, 3, "", a.parse().unwrap(), now); }
            "s" => { let (dt, text) = text.split_once(' ').unwrap_or((text, "")); now += dt.parse::<u64>().unwrap(); step(h, 4, text, a.parse().unwrap(), now); }
            "q" => { asked = st_quiet_ms(h, (now + a.parse::<u64>().unwrap()) as f64); }
            k => panic!("{name}: line {}: unknown event {k}", n + 1),
        }
    }
    check(usize::MAX, &mut want, &mut got);
}

#[test]
fn stream_goldens() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stream_traces");
    let mut n = 0;
    for f in std::fs::read_dir(dir).expect("stream_traces").filter_map(|f| f.ok()).map(|f| f.path()).filter(|p| p.extension().is_some_and(|x| x == "strace")) {
        replay(&f.file_name().unwrap().to_string_lossy(), &std::fs::read_to_string(&f).unwrap());
        n += 1;
    }
    assert!(n >= 10, "only {n} stream traces");
}

/// The first committed segment (the first pause after 8 s of a take) brings back nothing said before the running utterance (playtest 2026-12-23: words of a sent reply came in the next one).
#[test]
fn the_first_segment_brings_nothing_back() {
    use voice_core::stream::{Out, Tracker};
    let said = |o: Vec<Out>| o.into_iter().filter_map(|x| match x { Out::Utterance { text, .. } => Some(text), _ => None }).last();
    for running in [true, false] {
        let mut t = Tracker::new(0);
        t.partial("attention first answer tomato", 100); t.partial("attention first answer tomato", 1600);   // said twice: over
        let mut take = "attention first answer tomato".to_string();
        if running { take += " attention second"; assert_eq!(said(t.partial(&take, 3000)).unwrap(), "attention second"); }
        t.commit(0, &take);
        let o = said(t.partial(&format!("{take} answer tomato"), 4500)).unwrap();
        assert_eq!(o, if running { "attention second answer tomato" } else { "answer tomato" });
    }
    // after a reload in the middle of a take, too
    let mut t = Tracker::new(0); t.seed("attention first answer tomato", 5, 0); t.commit(0, "attention first answer tomato");
    assert_eq!(said(t.partial("attention first answer tomato hello there", 500)).unwrap(), "hello there");
}
/// 🧑 2026-12-23 "it pauses for a long time after input mode": the recognizer invented "Okay." over our reading, and wrote the end word in its place when it was said.
#[test]
fn a_control_word_in_the_place_of_a_used_word_is_heard() {
    use voice_core::stream::{Out, Tracker};
    let said = |o: Vec<Out>| o.into_iter().filter_map(|x| match x { Out::Utterance { text, .. } => Some(text), _ => None }).last();
    for word in ["Tomato.", "Potato.", "Attention!"] {
        let mut t = Tracker::new(0); t.commit(0, "Where is the queue?"); let take = |x: &str| format!("Where is the queue? {x}");
        for (x, at) in [("Okay.", 1000), ("Okay.", 2000)] { t.partial(&take(x), at); }
        assert_eq!(said(t.partial(&take(word), 3000)).as_deref(), Some(word));
        assert_eq!(said(t.partial(&take(word), 4000)).as_deref(), Some(word));                        // said twice: over
        assert_eq!(said(t.partial(&take("Okay."), 5000)), None);                                      // it wavers
        assert_eq!(said(t.partial(&take(word), 6000)), None, "the same word is not said again");
        assert_eq!(said(t.partial(&take(&format!("{word} And more.")), 7000)).as_deref(), Some("And more."));
        assert_eq!(said(t.partial(&take("Okay. And more."), 7500)).as_deref(), Some("And more."));
    }
    // any other rewording of a used word stays used, and so does one with settled words after it
    let mut t = Tracker::new(0); t.commit(0, "Where"); t.partial("Where okay", 1); t.partial("Where okay", 2);
    assert_eq!(said(t.partial("Where person", 3)), None);
    assert_eq!(said(t.partial("Where person is it", 4)).as_deref(), Some("is it"));
    assert_eq!(said(t.partial("Where tomato is it", 5)).as_deref(), Some("is it"));
}
