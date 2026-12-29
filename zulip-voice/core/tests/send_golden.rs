//! Replays `tests/send_traces/*.sndtrace` through the C ABI (the outgoing queue, `send.rs`).
//! Event lines (DT: ms since the previous line): `submit DT ID KEY FLAGS ONLINE TEXT`, `tick DT ONLINE`, `posted DT ID OUTCOME [SERVER]`,
//! `checked DT ID answered|noanswer [SID,MINE,TS_S,CONTENT ...]` (separated by `|`), `echo DT ID SID`, `retry DT ID`, `cancel DT ID`, `online DT`, `restore DT ID KEY VOICE SENT ATTEMPT TEXT`.
//! `> ACTION` lines: the actions that event must give, in order (`post ID`, `check ID`, `state ID NAME`, `restored ID KEY VOICE TEXT`, `timer MS`, `persist N` N records);
//! `timer` and `persist` are compared only when listed.
use voice_core::ffi::*;

fn step(h: u32, tag: u32, text: &str, a: f64, b: f64, now: u64) -> Vec<String> {
    let out = unsafe {
        let n = snd_step(h, tag, text.as_ptr(), text.len() as u32, a, b, now as f64);
        String::from_utf8_lossy(std::slice::from_raw_parts(snd_out(), n as usize)).into_owned()
    };
    out.split('\u{1e}').filter(|r| !r.is_empty()).map(|r| {
        if let Some(p) = r.strip_prefix("persist\u{1f}") { return format!("persist {}", if p.is_empty() { 0 } else { p.split('\u{1d}').count() }); }
        r.replace('\u{1f}', " ")
    }).collect()
}

fn replay(name: &str, trace: &str) {
    let h = snd_new();
    let (mut now, mut want, mut got): (u64, Vec<String>, Vec<String>) = (1_000_000, vec![], vec![]);
    let check = |at: usize, want: &mut Vec<String>, got: &mut Vec<String>| {
        let listed = |p: &str, w: &Vec<String>| w.iter().any(|x| x.starts_with(p));
        got.retain(|g| (!g.starts_with("timer ") || listed("timer ", want)) && (!g.starts_with("persist ") || listed("persist ", want)));
        assert_eq!(want, got, "{name}: before line {at}");
        want.clear(); got.clear();
    };
    for (n, line) in trace.lines().enumerate().filter(|(_, l)| !l.starts_with('#') && !l.trim().is_empty()) {
        if let Some(rest) = line.strip_prefix("> ") { want.push(rest.to_string()); continue; }
        check(n + 1, &mut want, &mut got);
        let f: Vec<&str> = line.splitn(2, ' ').collect();
        let rest: Vec<&str> = f[1].split(' ').collect();
        now += rest[0].parse::<u64>().unwrap();
        let id = rest.get(1).copied().unwrap_or("");
        got = match f[0] {
            "submit" => step(h, 0, &format!("{id}\u{1f}{}\u{1f}{}", rest[2], rest[5..].join(" ")), rest[3].parse().unwrap(), rest[4].parse().unwrap(), now),
            "tick" => step(h, 1, "", id.parse().unwrap(), 0.0, now),
            "posted" => step(h, 2, id, ["delivered", "retry", "refused", "unknown"].iter().position(|x| *x == rest[2]).unwrap() as f64, rest.get(3).map_or(0.0, |s| s.parse().unwrap()), now),
            "checked" => {
                let msgs: String = (rest.len() > 3).then(|| rest[3..].join(" ")).map(|s| s.split('|').map(|m| format!("\u{1e}{}", m.replace(',', "\u{1f}"))).collect()).unwrap_or_default();
                step(h, 3, &format!("{id}{msgs}"), (rest[2] == "noanswer") as u32 as f64, 0.0, now)
            }
            "echo" => step(h, 4, id, rest[2].parse().unwrap(), 0.0, now),
            "retry" => step(h, 5, id, 0.0, 0.0, now),
            "cancel" => step(h, 6, id, 0.0, 0.0, now),
            "online" => step(h, 7, "", 0.0, 0.0, now),
            "restore" => step(h, 8, &format!("{id}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}", rest[2], rest[3], rest[4], rest[5], rest[6..].join(" ")), 0.0, 0.0, now),
            k => panic!("{name}: line {}: unknown event {k}", n + 1),
        };
    }
    check(usize::MAX, &mut want, &mut got);
}

#[test]
fn send_goldens() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/send_traces");
    let mut n = 0;
    for f in std::fs::read_dir(dir).expect("send_traces").filter_map(|f| f.ok()).map(|f| f.path()).filter(|p| p.extension().is_some_and(|x| x == "sndtrace")) {
        replay(&f.file_name().unwrap().to_string_lossy(), &std::fs::read_to_string(&f).unwrap());
        n += 1;
    }
    assert!(n >= 8, "only {n} send traces");
}
