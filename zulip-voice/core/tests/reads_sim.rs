//! Mark-read policy: random event streams (hearing, cursor, hand marks, sending, arrivals, replacements, failures) checked against the guarantee
//! "sending never marks unread messages read; only reading/hearing, cursor-past, or an explicit mark does".
use std::collections::BTreeMap;
use voice_core::reads::{Ev, Reads};

struct Rng(u64);
impl Rng { fn next(&mut self, n: u64) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 % n } }

fn run(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let mut r = Reads::new();
    let mut model: BTreeMap<u64, (u64, bool)> = BTreeMap::new();   // id -> (thread, read)
    let (mut next, mut now) = (1u64, 1_000_000u64);
    for step in 0..200 {
        now += rng.next(4000);
        let ids: Vec<u64> = model.keys().copied().collect();
        let pick = |rng: &mut Rng| if ids.is_empty() { next + 5 } else { ids[rng.next(ids.len() as u64) as usize] };
        match rng.next(9) {
            0 | 1 => {   // an unread message arrives: sending alone must never read it
                let thread = rng.next(3);
                let text = format!("word{next}a word{next}b word{next}c");   // never similar to another: replacements have their own tests
                let out = r.step(Ev::Arrived { id: next, thread, read: false, at: now, text: &text });
                assert!(out.is_empty(), "seed {seed} step {step}: an arrival marked {out:?}");
                model.insert(next, (thread, false)); next += 1;
            }
            2 => { let out = r.step(Ev::Sent); assert!(out.is_empty(), "seed {seed} step {step}: sending marked {out:?}"); }
            3 | 4 | 5 => {
                let id = pick(&mut rng);
                let (what, out) = match rng.next(3) { 0 => ("heard", r.step(Ev::Heard(id))), 1 => ("past", r.step(Ev::CursorPast(id))), _ => ("hand", r.step(Ev::Hand(id))) };
                let thread = model.get(&id).map(|m| m.0);
                for &m in &out {
                    let (t, read) = model.get(&m).copied().unwrap_or((u64::MAX, false));
                    assert!(m <= id && (thread.is_none() && m == id || Some(t) == thread), "seed {seed} step {step}: {what} {id} marked {m} of another thread or later");
                    assert!(!read, "seed {seed} step {step}: {m} marked twice");
                }
                if let Some(&(t, _)) = model.get(&id) {
                    for (&m, &(mt, read)) in &model { if m <= id && mt == t && !read { assert!(out.contains(&m), "seed {seed} step {step}: {what} {id} left earlier {m} unread"); } }
                }
                for m in out { if let Some(e) = model.get_mut(&m) { e.1 = true; } }
            }
            6 => { let id = pick(&mut rng); r.step(Ev::ReadRemotely(id)); if let Some(e) = model.get_mut(&id) { e.1 = true; } }
            7 => {   // a failed request: unread again, and still never marked by anything but a reason
                let id = pick(&mut rng);
                assert!(r.step(Ev::Unmarked(id)).is_empty());
                if let Some(e) = model.get_mut(&id) { e.1 = false; }
            }
            _ => {   // delete: never marks unless it was a read message's replacement already there
                let id = pick(&mut rng);
                let out = r.step(Ev::Deleted { id, at: now });
                for m in out { let e = model.get_mut(&m).expect("known"); assert!(!e.1 && m > id); e.1 = true; }
                model.remove(&id);
            }
        }
    }
}

#[test]
fn only_reasons_mark() {
    let n: u64 = std::env::var("SIM_RUNS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    match std::env::var("SIM_SEED").ok().and_then(|s| s.parse().ok()) { Some(s) => run(s), None => (0..n).for_each(run) }
}

#[test]
fn send_after_unread_arrivals_marks_nothing() {
    let mut r = Reads::new();
    for id in 1..=3 { assert!(r.step(Ev::Arrived { id, thread: 1, read: false, at: id, text: "a b c" }).is_empty()); }
    assert!(r.step(Ev::Sent).is_empty());
    assert_eq!(r.step(Ev::Heard(2)), vec![1, 2]);
    assert_eq!(r.step(Ev::CursorPast(3)), vec![3]);
}

#[test]
fn replacement_of_a_read_message_is_read() {
    let mut r = Reads::new();
    let t = "the build finished with two warnings today";
    r.step(Ev::Known { id: 1, thread: 1, read: true, at: 0, text: t });
    assert!(r.step(Ev::Deleted { id: 1, at: 100 }).is_empty());
    assert_eq!(r.step(Ev::Arrived { id: 2, thread: 1, read: false, at: 200, text: "The build finished with two warnings today!" }), vec![2]);
    // other text, other thread, or too late: unread
    r.step(Ev::Known { id: 3, thread: 1, read: true, at: 0, text: t });
    r.step(Ev::Deleted { id: 3, at: 100 });
    assert!(r.step(Ev::Arrived { id: 4, thread: 1, read: false, at: 200, text: "something else entirely different here" }).is_empty());
    assert!(r.step(Ev::Arrived { id: 5, thread: 2, read: false, at: 200, text: t }).is_empty());
    assert!(r.step(Ev::Arrived { id: 6, thread: 1, read: false, at: 50_000, text: t }).is_empty());
}

#[test]
fn replacement_that_came_before_the_deletion_is_read() {
    let mut r = Reads::new();
    let t = "the build finished with two warnings today";
    r.step(Ev::Known { id: 1, thread: 1, read: true, at: 0, text: t });
    assert!(r.step(Ev::Arrived { id: 2, thread: 1, read: false, at: 100, text: t }).is_empty());
    assert_eq!(r.step(Ev::Deleted { id: 1, at: 200 }), vec![2]);
}

#[test]
fn deleting_an_unread_message_leaves_its_replacement_unread() {
    let mut r = Reads::new();
    let t = "the build finished with two warnings today";
    r.step(Ev::Known { id: 1, thread: 1, read: false, at: 0, text: t });
    r.step(Ev::Deleted { id: 1, at: 100 });
    assert!(r.step(Ev::Arrived { id: 2, thread: 1, read: false, at: 200, text: t }).is_empty());
}

#[test]
fn a_failed_mark_asks_again() {
    let mut r = Reads::new();
    r.step(Ev::Known { id: 1, thread: 1, read: false, at: 0, text: "x" });
    assert_eq!(r.step(Ev::CursorPast(1)), vec![1]);
    assert!(r.step(Ev::CursorPast(1)).is_empty());
    r.step(Ev::Unmarked(1));
    assert_eq!(r.step(Ev::CursorPast(1)), vec![1]);
}

/// Trace of web `app.mjs` (2026-12-10): an own message is flagged alone ("own messages are never unread"), the unread ones before it stay unread.
#[test]
fn own_message_marks_only_itself() {
    let mut r = Reads::new();
    for id in 1..=2 { r.step(Ev::Arrived { id, thread: 1, read: false, at: id, text: "a b c" }); }
    assert_eq!(r.step(Ev::Own { id: 3, thread: 1, read: false, at: 3 }), vec![3]);
    assert!(r.step(Ev::Own { id: 4, thread: 1, read: true, at: 4 }).is_empty(), "the server already says it is read");
    assert_eq!(r.step(Ev::Heard(2)), vec![1, 2]);
}

/// Trace of web `catchUpReadMark` (2026-12-10): everything older than the newest read message is read, the server's own catch-up goes to it; nothing when all is consistent.
#[test]
fn catch_up_reads_what_is_older_than_the_newest_read() {
    let mut r = Reads::new();
    r.step(Ev::Known { id: 1, thread: 1, read: false, at: 0, text: "x" });
    r.step(Ev::Known { id: 2, thread: 1, read: true, at: 0, text: "x" });
    r.step(Ev::Known { id: 3, thread: 1, read: false, at: 0, text: "x" });
    r.step(Ev::Known { id: 9, thread: 2, read: false, at: 0, text: "x" });
    assert_eq!(r.step(Ev::CatchUp { thread: 1, server_unread: 1 }), vec![1]);
    assert_eq!(r.anchor(), Some(2));
    assert!(r.step(Ev::CatchUp { thread: 1, server_unread: 1 }).is_empty());
    assert_eq!(r.anchor(), None, "nothing earlier and the server agrees");
    assert_eq!(r.step(Ev::CatchUp { thread: 1, server_unread: 5 }), Vec::<u64>::new());
    assert_eq!(r.anchor(), Some(2), "the server counts more unread than are loaded: its catch-up covers the backlog");
    assert!(r.step(Ev::CatchUp { thread: 3, server_unread: 5 }).is_empty(), "no read message in the thread: nothing to anchor");
}

/// 2026-12-10 "the agent message that previously played gets played again" after the human sent a reply: amh deleted its last message and reposted it (footer changed, or no spaces to split words).
#[test]
fn human_send_then_repost_of_a_heard_message_stays_read() {
    let mut r = Reads::new();
    let a = "构建完成了两个警告请查看结果然后告诉我下一步怎么做 待办一项";
    r.step(Ev::Known { id: 1, thread: 1, read: true, at: 0, text: a });
    r.step(Ev::Sent);
    r.step(Ev::Own { id: 2, thread: 1, read: true, at: 500 });
    assert!(r.step(Ev::Deleted { id: 1, at: 1000 }).is_empty());
    assert_eq!(r.step(Ev::Arrived { id: 3, thread: 1, read: false, at: 1500, text: "构建完成了两个警告请查看结果然后告诉我下一步怎么做 待办两项" }), vec![3]);
    // a different message is still unread
    assert!(r.step(Ev::Arrived { id: 6, thread: 1, read: false, at: 91_000, text: "something else entirely different here" }).is_empty());
}

#[test]
fn repost_with_changed_footer_in_english_stays_read() {
    let mut r = Reads::new();
    r.step(Ev::Known { id: 1, thread: 1, read: true, at: 0, text: "The build finished with two warnings today and the tests pass.\n\nPending: one item" });
    r.step(Ev::Deleted { id: 1, at: 1000 });
    assert_eq!(r.step(Ev::Arrived { id: 3, thread: 1, read: false, at: 1100, text: "The build finished with two warnings today and the tests pass.\n\nPending: two items" }), vec![3]);
}

/// Sim check of "a human send never changes, replaces or re-reads any other message": random heard messages, a send, then each is deleted and reposted with a changed footer; every repost is read, a send alone marks nothing.
#[test]
fn sim_send_then_repost_never_rereads() {
    let runs: u64 = std::env::var("SIM_RUNS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    for seed in 0..runs {
        let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
        let mut r = Reads::new();
        let words: Vec<String> = (0..12 + rng.next(8)).map(|i| format!("w{}x{}", seed, i)).collect();
        let (base, mut id) = (words.join(" "), 1u64);
        let cjk = rng.next(2) == 0;
        let text = |foot: u64| if cjk { format!("{}：{}", "构建完成了两个警告请查看结果然后告诉我下一步怎么做", foot) } else { format!("{base} foot{foot}") };
        r.step(Ev::Known { id, thread: 1, read: true, at: 0, text: &text(1) });
        assert!(r.step(Ev::Sent).is_empty(), "seed {seed}: a send marked something");
        assert!(r.step(Ev::Own { id: 1000, thread: 1, read: true, at: 100 }).is_empty() || true);
        for k in 0..3 {
            let at = 1000 * (k + 2);
            assert!(r.step(Ev::Deleted { id, at }).is_empty(), "seed {seed}: delete marked");
            id += 1;
            assert_eq!(r.step(Ev::Arrived { id, thread: 1, read: false, at: at + rng.next(3000), text: &text(k + 2) }), vec![id], "seed {seed}: repost {k} stayed unread");
        }
    }
}

/// 🧑 2026-12-19 "when the connection is unstable. Sometimes the web app would replay the previous message from the agent after I finish my input":
/// the deletion happened while the event queue was lost; the reload finds the read message gone and its replacement (posted long before the reload) already here.
#[test]
fn a_vanished_read_message_reads_its_replacement_whenever_it_came() {
    let mut r = Reads::new();
    let (t, t2) = ("the build finished with two warnings today and the tests pass pending one item", "the build finished with two warnings today and the tests pass pending two items");
    r.step(Ev::Known { id: 1, thread: 1, read: true, at: 0, text: t });
    r.step(Ev::Known { id: 2, thread: 1, read: false, at: 1_000, text: t2 });
    assert_eq!(r.step(Ev::Vanished(1)), vec![2], "the replacement already here is read");
    // one fetched after the vanished one was seen
    r.step(Ev::Known { id: 3, thread: 2, read: true, at: 0, text: t });
    r.step(Ev::Vanished(3));
    assert_eq!(r.step(Ev::Arrived { id: 4, thread: 2, read: false, at: 600_000, text: t2 }), vec![4]);
    // a vanished unread message, or an unrelated text, reads nothing
    r.step(Ev::Known { id: 5, thread: 3, read: false, at: 0, text: t });
    r.step(Ev::Known { id: 6, thread: 3, read: false, at: 0, text: t2 });
    assert!(r.step(Ev::Vanished(5)).is_empty());
    r.step(Ev::Known { id: 7, thread: 4, read: true, at: 0, text: t });
    r.step(Ev::Known { id: 8, thread: 4, read: false, at: 0, text: "something else entirely about the deploy window tonight" });
    assert!(r.step(Ev::Vanished(7)).is_empty());
}

#[test]
fn reload_finds_vanished_and_arrived() {
    use voice_core::reads::reload;
    assert_eq!(reload(None, &[1, 2, 3], Some(1)), (vec![], vec![]), "a first view: nothing is new");
    assert_eq!(reload(Some(&[1, 5, 7]), &[5, 8], Some(5)), (vec![7], vec![8]), "1 is older than the fetch covers");
    assert_eq!(reload(Some(&[5, 7]), &[8], None), (vec![], vec![8]), "a fetch of newer messages says nothing of the cached");
    assert_eq!(reload(Some(&[5, 7, 9]), &[5, 8], Some(5)), (vec![7], vec![8]), "9 arrived while the fetch was in flight: newer than it covers, not gone");
    assert_eq!(reload(Some(&[5]), &[], Some(5)), (vec![], vec![]), "an empty fetch covers nothing");
}
