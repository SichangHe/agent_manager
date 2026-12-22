//! Read state (`read.rs`): the policy and the flag queue behind one owner. Each test is a rule the shells used to keep themselves.
use voice_core::flags::{FLAG_BATCH_MS, FLAG_RETRY_MS};
use voice_core::read::{Ev, ReadState};
use voice_core::reads::Ev as P;

fn known(r: &mut ReadState, id: u64, thread: u64, read: bool, now: u64) { r.step(Ev::Policy(P::Known { id, thread, read, at: now, text: &format!("text number {id} with words") }), now); }

/// web `onItemStart` called `markRead`, which did not exist since 667d15e (a ReferenceError on every start with earlier unread messages: no highlight, nothing marked).
/// The rule is the core's now: a start reads every earlier unread message of its thread, never itself and never another thread.
#[test]
fn a_start_reads_the_earlier_unread_of_its_thread_only() {
    let mut r = ReadState::new();
    for (id, t) in [(1, 7), (2, 7), (3, 8), (4, 7), (5, 7)] { known(&mut r, id, t, false, 0); }
    let out = r.step(Ev::Started(4), 10);
    assert_eq!(out.read, vec![1, 2]);
    assert!(out.send.is_empty(), "sent before the batch delay");
    let out = r.step(Ev::Tick, 10 + FLAG_BATCH_MS);
    assert_eq!(out.send, vec![1, 2]);
    assert_eq!(r.step(Ev::Started(5), 20).read, vec![4], "the message started before is read once the next starts");
    assert!(r.step(Ev::Started(99), 30).read.is_empty(), "an unknown message reads nothing");
}

/// nvim made a failed mark unread again; the web kept it read and asked again after 15 s (adopted, DESIGN "flag failure").
#[test]
fn a_failed_request_keeps_its_ids_read_and_asks_again() {
    let mut r = ReadState::new();
    known(&mut r, 1, 1, false, 0);
    assert_eq!(r.step(Ev::Policy(P::Heard(1)), 0).read, vec![1]);
    let out = r.step(Ev::Flush, 1);
    assert_eq!(out.send, vec![1]);
    let out = r.step(Ev::Answered { ok: false }, 2);
    assert!(out.send.is_empty());
    assert_eq!(out.persist, vec![1]);
    assert_eq!(out.wake_ms, Some(FLAG_RETRY_MS));
    assert!(r.step(Ev::Policy(P::Heard(1)), 3).read.is_empty(), "still read: nothing to mark again");
    assert_eq!(r.step(Ev::Tick, 2 + FLAG_RETRY_MS).send, vec![1]);
    let out = r.step(Ev::Answered { ok: true }, 3 + FLAG_RETRY_MS);
    assert!(out.persist.is_empty() && out.wake_ms.is_none());
}

/// After a reload the server still lists what this client read and had not confirmed: it stays read (web `model.markRead(reads.pending())`).
#[test]
fn restored_ids_stay_read_whatever_the_server_lists() {
    let mut r = ReadState::new();
    let out = r.step(Ev::Restore(vec![5]), 100_000);
    assert_eq!(out.read, vec![5]);
    assert_eq!(out.send, vec![5], "an earlier run's ids go out at once");
    known(&mut r, 4, 1, false, 1);
    known(&mut r, 5, 1, false, 1);
    known(&mut r, 6, 1, false, 1);
    assert_eq!(r.step(Ev::Started(6), 2).read, vec![4], "5 is read already");
}

/// Read on another device: no longer ours to send; our own flag echoed back is not that.
#[test]
fn a_read_elsewhere_is_not_sent_again_but_our_echo_changes_nothing() {
    let mut r = ReadState::new();
    for id in [1, 2] { known(&mut r, id, 1, false, 0); }
    r.step(Ev::Policy(P::Hand(2)), 0);
    r.step(Ev::Policy(P::ReadRemotely(1)), 1);   // ours (we flagged it a moment ago): the echo
    assert_eq!(r.step(Ev::Flush, 2).send, vec![1, 2]);
    let mut r = ReadState::new();
    known(&mut r, 3, 1, false, 0);
    known(&mut r, 4, 2, false, 0);
    r.step(Ev::Policy(P::Hand(3)), 0);
    let mut s = ReadState::new();
    known(&mut s, 3, 1, false, 0);
    s.step(Ev::Policy(P::ReadRemotely(3)), 0);
    assert!(s.step(Ev::Flush, 1).send.is_empty(), "read elsewhere first: nothing to send");
    r.step(Ev::Policy(P::Deleted { id: 3, at: 1 }), 1);
    assert!(r.step(Ev::Flush, 2).send.is_empty(), "a deleted message is not flagged");
}

/// Sending marks nothing, also through the one owner.
#[test]
fn sending_marks_nothing() {
    let mut r = ReadState::new();
    for id in 1..4 { known(&mut r, id, 1, false, 0); }
    let out = r.step(Ev::Policy(P::Sent), 1);
    assert!(out.read.is_empty() && out.persist.is_empty());
}

/// Through the C ABI the shells use: five lines.
#[test]
fn read_state_through_the_c_abi() {
    use voice_core::ffi::*;
    let h = rs_new();
    let call = |tag: u32, text: &str, id: f64, thread: f64, flag: u32, now: f64| unsafe {
        let n = rs_step(h, tag, text.as_ptr(), text.len() as u32, id, thread, flag, 0.0, now);
        String::from_utf8(std::slice::from_raw_parts(rs_out(), n as usize).to_vec()).unwrap()
    };
    call(0, "first message text", 10.0, 1.0, 0, 0.0);
    call(0, "second message text", 11.0, 1.0, 0, 0.0);
    assert_eq!(call(11, "", 11.0, 0.0, 0, 5.0), "10\n\n1500\n10\n-");
    assert_eq!(call(12, "", 0.0, 0.0, 0, 1505.0), "\n10\n-\n10\n-");
    assert_eq!(rs_ours(h, 10.0, 1506.0), 1);
    assert_eq!(call(14, "", 0.0, 0.0, 1, 1510.0), "\n\n-\n\n-");
    assert_eq!(call(16, "20 21", 0.0, 0.0, 0, 1520.0), "20 21\n20 21\n-\n20 21\n-");
}

/// 🧑 2026-12-19 "when the connection is unstable. Sometimes the web app would replay the previous message from the agent after I finish my input":
/// on reconnect the page reloads the thread while its flag request is in flight; the request is answered first, then the older copy (unread) arrives.
/// A fetched unread copy of an id we flagged lately is stale: it stays read. The server's unread event still makes it unread.
#[test]
fn a_stale_fetched_copy_does_not_unread_our_own_flag() {
    let mut r = ReadState::new();
    known(&mut r, 1, 1, false, 0);
    r.step(Ev::Policy(P::Heard(1)), 0);
    assert_eq!(r.step(Ev::Flush, 1).send, vec![1]);
    assert!(r.step(Ev::Answered { ok: true }, 2).persist.is_empty());
    let out = r.step(Ev::FetchedUnread(1), 3);
    assert_eq!(out.read, vec![1], "the stale copy is shown read again");
    assert!(out.send.is_empty() && out.persist.is_empty());
    assert!(r.step(Ev::Started(2), 4).read.is_empty());
    known(&mut r, 2, 1, false, 5);
    assert!(r.step(Ev::Started(2), 6).read.is_empty(), "1 is still read: nothing earlier to read");
    r.step(Ev::Policy(P::Unmarked(1)), 7);
    assert_eq!(r.step(Ev::Started(2), 8).read, vec![1], "the server's unread event does make it unread");
}

/// A fetched unread copy of an id this client never flagged (read elsewhere, then unread there) is unread here too.
#[test]
fn a_fetched_unread_copy_of_a_foreign_read_is_unread() {
    let mut r = ReadState::new();
    known(&mut r, 1, 1, true, 0);
    known(&mut r, 2, 1, false, 0);
    assert!(r.step(Ev::FetchedUnread(1), 1).read.is_empty());
    assert_eq!(r.step(Ev::Started(2), 2).read, vec![1]);
}
