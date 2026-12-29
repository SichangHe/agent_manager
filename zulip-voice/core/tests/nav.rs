//! The one owner of playback position and next target (`nav.rs`, DESIGN.md migration step 1): what nvim `player.last`/`run.resume_ms`/`position_after`
//! and web `voice2-pos`/`voice2-last`/`voice2-wm:*`/`pausedItem` kept, each with the regression that made it move.
use voice_core::nav::*;
use voice_core::plan::Msg;

const K: &str = "AMH > alpha";
const fn m(id: u64, read: bool, chunks: u32) -> Msg { Msg { id, mine: false, read, chunks } }
fn msgs() -> Vec<Msg> { vec![m(1, false, 3), m(2, false, 2), Msg { id: 3, mine: true, read: true, chunks: 1 }, m(4, false, 2)] }
fn nav() -> Nav { let mut n = Nav::new(); n.event(K, Ev::Msgs(msgs())); n }
fn nav_skip(whole: bool, dir: i32) -> Ask { Ask::Nav { whole, dir, count: 1, anchor: None, defer: false } }
/// The shell plays chunks one after another to the end of the queue.
fn hear(n: &mut Nav, q: &[(u64, u32)]) { for &a in q { n.event(K, Ev::Started(a)); n.event(K, Ev::Ended(a)); } }

#[test]
fn previous_message_after_the_reading_ran_out_reads_the_message_heard_last() {
    // decf169: nvim kept `player.last = { done = true }` (no id) after the end, the skip found no message and "previous message" loaded nothing
    let mut n = nav();
    hear(&mut n, &[(1, 0), (1, 1), (1, 2), (2, 0), (2, 1), (4, 0), (4, 1)]);
    n.event(K, Ev::QueueEnd);
    let o = n.ask(K, nav_skip(true, -1), 10_000);
    assert_eq!(o.play, Some((vec![(4, 0)], 0)), "the message heard last, from its start");
    let o = n.ask(K, Ask::Continue, 20_000);
    assert!(o.nothing, "read to the end: nothing to continue");
}

#[test]
fn a_seek_goes_only_with_the_chunk_it_was_paused_in() {
    // chunks after "next message" must not be cut short: nvim's `run.resume_ms` was a number with no chunk; a later start of another chunk used it
    let mut n = nav();
    n.event(K, Ev::Started((1, 0)));
    n.event(K, Ev::Progress(1700));
    n.event(K, Ev::Paused);
    assert_eq!(n.spot(K).resume, Some(((1, 0), 1700)));
    let o = n.ask(K, nav_skip(true, 1), 1000);
    assert_eq!(o.play, Some((vec![(2, 0), (4, 0)], 0)), "next message: from the start of message 2, no seek");
    n.event(K, Ev::Started((2, 0)));
    assert_eq!(n.spot(K).resume, Some(((2, 0), 0)), "a start forgets the old seek");
    n.event(K, Ev::Progress(800));
    n.event(K, Ev::Paused);
    n.event(K, Ev::Halted);
    assert_eq!(n.ask(K, Ask::Continue, 3000).play, Some((vec![(2, 0), (4, 0)], 800)), "continue: the paused chunk, from where it was paused");
    n.event(K, Ev::Moved);
    assert_eq!(n.ask(K, Ask::Continue, 3000).play, Some((vec![(2, 0), (4, 0)], 0)), "a speed change or replay restarts the chunk");
    n.event(K, Ev::Started((2, 0)));
    n.event(K, Ev::Progress(900));
    n.event(K, Ev::Paused);
    assert_eq!(n.seek(K, (2, 0)), 900, "the audio of the paused chunk starts where it was paused");
    assert_eq!(n.seek(K, (4, 0)), 0, "any other chunk from its start");
    n.ask(K, Ask::From((2, 0)), 4000);
    assert_eq!(n.seek(K, (2, 0)), 0, "read from that chunk by hand: from its start");
}

#[test]
fn a_heard_chunk_is_not_resumed_again() {
    let mut n = nav();
    n.event(K, Ev::Started((1, 2)));
    n.event(K, Ev::Progress(1900));
    n.event(K, Ev::Ended((1, 2)));
    n.event(K, Ev::Halted);
    assert_eq!(n.ask(K, Ask::Continue, 0).play, Some((vec![(2, 0), (4, 0)], 0)), "on with the next message, never the chunk heard");
    hear(&mut n, &[(2, 0), (2, 1), (4, 0), (4, 1)]);
    assert!(n.ask(K, Ask::Continue, 0).nothing, "after the last chunk nothing resumes");
}

#[test]
fn skips_while_playing_and_bursts() {
    let mut n = nav();
    n.event(K, Ev::Started((1, 1)));
    let o = n.ask(K, nav_skip(false, 1), 0);
    assert_eq!(o.play.unwrap().0[0], (1, 2));
    let o = n.ask(K, nav_skip(false, 1), 100);
    assert_eq!(o.target, Some((2, 0)), "a second tap within the debounce moves the target only");
    let o = n.ask(K, nav_skip(false, 1), 200);
    assert_eq!(o.target, Some((2, 1)));
    assert!(n.ask(K, Ask::Due, 300).play.is_some_and(|(q, _)| q[0] == (2, 1)), "the last target plays when the taps stop");
    assert_eq!(n.ask(K, Ask::Due, 700), Out::default(), "once");
    n.event(K, Ev::Started((4, 1)));
    assert!(n.ask(K, nav_skip(false, 1), 5000).end, "forward past the last chunk ends, never wraps");
    assert!(n.ask(K, Ask::Continue, 5000).nothing);
}

#[test]
fn previous_message_goes_to_the_beginning_of_the_one_being_read_first() {
    let mut n = nav();
    let from = |n: &mut Nav, at, ms| { n.event(K, Ev::Halted); n.event(K, Ev::Started(at)); n.event(K, Ev::Progress(ms)); };
    from(&mut n, (2, 1), 100);
    assert_eq!(n.ask(K, nav_skip(true, -1), 0).play.unwrap().0[0], (2, 0), "in the middle: its beginning");
    from(&mut n, (2, 0), 300);
    assert_eq!(n.ask(K, nav_skip(true, -1), 10_000).play.unwrap().0[0], (1, 0), "at its beginning: the message before");
    from(&mut n, (2, 0), 2500);
    assert_eq!(n.ask(K, nav_skip(true, -1), 20_000).play.unwrap().0[0], (1, 0), "well into its first chunk too");
    from(&mut n, (2, 1), 100);
    assert_eq!(n.ask(K, Ask::Nav { whole: true, dir: -1, count: 2, anchor: None, defer: false }, 30_000).play.unwrap().0[0], (1, 0), "two back: its beginning, then the one before");
}
/// Likewise, a skip back by chunk always leaves the current one, however long it has played.
#[test]
fn chunk_back_goes_to_the_chunk_before() {
    let mut n = nav();
    n.event(K, Ev::Started((2, 1))); n.event(K, Ev::Progress(5000));
    assert_eq!(n.ask(K, nav_skip(false, -1), 0).play.unwrap().0[0], (2, 0));
}

#[test]
fn latest_and_restart() {
    let mut n = nav();
    assert_eq!(n.ask(K, Ask::Restart, 0).play.unwrap().0[0], (4, 0), "nothing heard: the same as previous message (the last message), in both shells");
    let mut n = nav();
    assert_eq!(n.ask(K, Ask::Latest, 0).play, Some((vec![(4, 0)], 0)));
    n.event(K, Ev::Started((2, 1)));
    assert_eq!(n.ask(K, Ask::Restart, 0).play.unwrap().0[0], (2, 0));
}

#[test]
fn autoplay_resumes_a_reading_cut_off_then_reads_the_unread() {
    let mut n = nav();
    n.event(K, Ev::Started((1, 1)));
    n.event(K, Ev::Progress(500));
    n.event(K, Ev::Paused);
    n.event(K, Ev::Halted);
    assert_eq!(n.cut(K), Some((1, 1)), "a reading cut off in an unread message");
    let o = n.ask(K, Ask::Autoplay, 0);
    assert_eq!(n.cut(K), Some((1, 1)));
    assert_eq!(o.play, Some((vec![(1, 1), (2, 0), (4, 0)], 500)), "the chunk cut off, from the pause, then the unread after it");
    assert!(o.mark_heard.is_empty());
    let mut n = nav();
    hear(&mut n, &[(1, 0), (1, 1), (1, 2), (2, 0)]);
    n.event(K, Ev::Started((2, 1)));
    n.event(K, Ev::QueueEnd);
    let o = n.ask(K, Ask::Autoplay, 0);
    assert_eq!(o.play, Some((vec![(4, 0)], 0)), "nothing at or before the watermark");
}

#[test]
fn a_deleted_message_moves_the_position_on() {
    let mut n = nav();
    n.event(K, Ev::Started((2, 1)));
    n.event(K, Ev::Halted);
    n.event(K, Ev::Deleted(2));
    n.event(K, Ev::Msgs(vec![m(1, false, 3), m(4, false, 2)]));
    assert_eq!(n.ask(K, Ask::Continue, 0).play, Some((vec![(4, 0)], 0)));
    assert!(n.ask(K, nav_skip(true, -1), 0).play.is_some(), "nothing heard left: the skip still finds a message");
}

#[test]
fn threads_keep_their_own_position_and_it_survives_a_dump() {
    let mut n = nav();
    n.event("beta x", Ev::Msgs(vec![m(10, false, 2)]));
    n.event(K, Ev::Started((1, 2)));
    n.event(K, Ev::Progress(300));
    n.event(K, Ev::Paused);
    n.event("beta x", Ev::Started((10, 1)));
    let mut d = Nav::new();
    d.restore(&n.dump());
    assert_eq!(d.spot(K), n.spot(K));
    assert_eq!(d.spot("beta x"), n.spot("beta x"));
    d.event(K, Ev::Msgs(msgs()));
    assert_eq!(d.ask(K, Ask::Continue, 0).play, Some((vec![(1, 2), (2, 0), (4, 0)], 300)));
}

#[test]
fn the_watermark_only_moves_forward() {
    let mut n = nav();
    n.event(K, Ev::Started((2, 1)));
    n.event(K, Ev::Started((1, 0)));
    assert_eq!(n.spot(K).wm, Some((2, 1)));
    assert_eq!(n.spot(K).last, Some((1, 0)));
}

#[test]
fn a_skip_while_the_audio_loads_moves_from_what_was_asked() {
    // nvim: "latest message", then "previous message" before any audio started, went from the run's first message; the core must know it too
    let mut n = nav();
    n.event(K, Ev::Started((1, 0)));
    n.event(K, Ev::Halted);
    assert_eq!(n.ask(K, Ask::Latest, 0).play.unwrap().0[0], (4, 0));
    assert_eq!(n.ask(K, nav_skip(true, -1), 1000).play.unwrap().0[0], (2, 0), "the message before the latest, not before the one heard");
}

#[test]
fn again_replays_the_chunk_playing_or_heard_last() {
    let mut n = nav();
    n.event(K, Ev::Started((2, 1)));
    n.event(K, Ev::Progress(1500));
    let again = Ask::Nav { whole: false, dir: 0, count: 1, anchor: None, defer: false };
    assert_eq!(n.ask(K, again, 0).play, Some((vec![(2, 1), (4, 0)], 0)));
    n.event(K, Ev::QueueEnd);
    assert_eq!(n.ask(K, again, 5000).play.unwrap().0[0], (2, 1), "nothing playing: the chunk heard last");
}

/// The C ABI both shells call (`nav_step`, `nav_out`): the text protocol of `ffi.rs`.
#[test]
fn c_abi_round_trip() {
    use voice_core::ffi::{nav_new, nav_out, nav_step};
    let h = nav_new();
    let step = |t: &str| unsafe { let n = nav_step(h, t.as_ptr(), t.len() as u32, 0.0); String::from_utf8_lossy(std::slice::from_raw_parts(nav_out(), n as usize)).into_owned() };
    assert_eq!(step("M\nAMH > a b\n1 0 0 2\n2 1 1 1\n3 0 0 1"), "");
    assert!(step("S 1 1\nAMH > a b").starts_with("Persist\nAMH%20>%20a%20b 1 1 0 "));
    step("P 640\nAMH > a b");
    step("Z\nAMH > a b");
    assert_eq!(step("K 1 1\nAMH > a b"), "Seek 640\n");
    assert_eq!(step("I\nAMH > a b"), "Cut 1 1\n");
    step("H\nAMH > a b");
    assert!(step("C\nAMH > a b").starts_with("Play 640\n1 1\n3 0\n"));
    assert!(step("Q\nAMH > a b").starts_with("Persist\n"));
    assert!(step("N 1 -1 1 0 - 0\nAMH > a b").starts_with("Play 0\n1 0\n3 0\n"), "previous message after the end: the message heard last");
    let dump = step("W\n");
    let h2 = nav_new();
    let t = format!("R\n\n{}", dump.trim_start_matches("Persist\n"));
    unsafe { nav_step(h2, t.as_ptr(), t.len() as u32, 0.0) };
    let t = "W\n";
    let n = unsafe { nav_step(h2, t.as_ptr(), t.len() as u32, 0.0) };
    assert_eq!(unsafe { String::from_utf8_lossy(std::slice::from_raw_parts(nav_out(), n as usize)).into_owned() }, dump, "a dump restores to the same state");
}

#[test]
fn a_burst_whose_due_never_came_does_not_stop_recording() {
    // review: the shell's timer may never send `Due` (the thread changed); Started ignored the position forever
    let mut n = nav();
    n.event_at(K, Ev::Started((1, 0)), 0);
    n.ask(K, nav_skip(false, 1), 0);
    assert!(n.ask(K, nav_skip(false, 1), 100).target.is_some());
    n.event_at(K, Ev::Started((1, 1)), 200);
    assert_eq!(n.spot(K).last, Some((1, 0)), "inside the debounce: the old reading's chunk is not recorded");
    n.event_at(K, Ev::Started((2, 0)), 1000);
    assert_eq!(n.spot(K).last, Some((2, 0)), "after it, with no Due, it is");
    assert!(n.ask(K, nav_skip(false, 1), 1100).play.is_some());
    assert!(n.ask(K, nav_skip(false, 1), 1150).target.is_some());
    n.ask(K, Ask::Autoplay, 1200);
    n.event_at(K, Ev::Started((4, 0)), 1250);
    assert_eq!(n.spot(K).last, Some((4, 0)), "autoplay ends a burst");
}

#[test]
fn queues_after_the_first_message_start_at_chunk_zero() {
    // review: nvim plays later messages from chunk 0; a later one starting past it (watermark inside) ends the queue
    let mut n = nav();
    n.event(K, Ev::Started((2, 0)));
    n.event(K, Ev::Halted);
    n.event(K, Ev::Started((1, 1)));
    n.event(K, Ev::Progress(10));
    n.event(K, Ev::Paused);
    n.event(K, Ev::Halted);
    let q = n.ask(K, Ask::Autoplay, 0).play.unwrap().0;
    assert!(q.iter().skip(1).all(|e| e.1 == 0), "{q:?}");
}

/// After a switch to a thread whose final message is only a footer, it must not stay unread and draw "switch next" back:
/// an unread message that is only an amh footer has no chunks. Autoplay plays nothing and marks it read (`mark_heard`), so the thread
/// stops counting as unread for "switch next"; an earlier unread with speech still plays first.
#[test]
fn autoplay_marks_an_unread_message_with_nothing_to_say_read() {
    let mut n = Nav::new();
    n.event(K, Ev::Msgs(vec![m(1, true, 2), m(2, false, 0)]));
    let o = n.ask(K, Ask::Autoplay, 0);
    assert!(o.nothing && o.play.is_none(), "{o:?}");
    assert_eq!(o.mark_heard, vec![2]);
    n.event(K, Ev::Msgs(vec![m(1, true, 2), m(2, true, 0)]));
    assert!(n.ask(K, Ask::Autoplay, 0).mark_heard.is_empty(), "marked once");
    let mut n = Nav::new();
    n.event(K, Ev::Msgs(vec![m(1, false, 2), m(2, false, 0)]));
    let o = n.ask(K, Ask::Autoplay, 0);
    assert_eq!(o.play, Some((vec![(1, 0)], 0)));
    assert_eq!(o.mark_heard, vec![2], "the footer-only message after it is read with it");
}

#[test]
fn more_steps_back_than_there_are_go_to_the_first() {
    // "back twenty" must not say "back 20" and go on where it was
    let mut n = nav();
    hear(&mut n, &[(1, 0), (1, 1)]);
    n.event(K, Ev::Started((1, 2)));
    let back = |count| Ask::Nav { whole: false, dir: -1, count, anchor: None, defer: false };
    assert_eq!(n.ask(K, back(20), 10_000).play.map(|p| p.0[0]), Some((1, 0)));
    n.event(K, Ev::Started((1, 0)));
    assert!(n.ask(K, back(20), 20_000).no_earlier, "at the first already");
}

/// With only the first chunk heard, a skip back goes to the previous message, not the start of this one: however long it has played, paused or not.
#[test]
fn previous_message_in_the_first_chunk_leaves_the_message() {
    for paused in [false, true] {
        for (idx, target) in [(0, (1, 0)), (1, (2, 0))] {
            let mut n = Nav::new();
            n.event(K, Ev::Msgs(vec![m(1, false, 2), m(2, false, 3)]));
            n.event(K, Ev::Started((2, idx)));
            n.event(K, Ev::Progress(9000));
            if paused { n.event(K, Ev::Paused); }
            assert_eq!(n.ask(K, nav_skip(true, -1), 60_000).play.unwrap().0[0], target, "from chunk {idx}, paused {paused}");
        }
    }
}
