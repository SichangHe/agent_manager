//! Which message plays next: traces of what web `app.mjs` (`playFrom`, `maybeAutoplay`, `jump`) and nvim `conversation.lua` (`read_from`, `step`) did, now one rule.
use voice_core::plan::*;

const fn m(id: u64, mine: bool, read: bool, chunks: u32) -> Msg { Msg { id, mine, read, chunks } }

fn skip() -> Skip { Skip { whole: false, dir: 1, from: None, burst: false, heard: None, anchor: None } }

#[test]
fn queue_starts_at_the_chunk_and_goes_through_later_messages_of_others() {
    let msgs = [m(1, false, true, 3), m(2, true, true, 1), m(3, false, true, 2), m(4, false, false, 0), m(5, false, false, 4)];
    assert_eq!(queue(&msgs, 1, 2, false), vec![(1, 2), (3, 0), (5, 0)], "web playFrom / nvim read_from: later messages even when read; the account's own and empty ones are skipped");
    assert_eq!(queue(&msgs, 1, 2, true), vec![(1, 2), (5, 0)], "autoplay's resume: only unread later ones");
    assert_eq!(queue(&msgs, 2, 0, false), vec![(3, 0), (5, 0)], "nvim: when the start is the account's own, reading starts at the next message of someone else");
    assert_eq!(queue(&msgs, 5, 9, false), vec![(5, 3)], "a replacement shorter than the chunk reached: the last chunk");
    assert!(queue(&msgs, 6, 0, false).is_empty());
}

#[test]
fn autoplay_plays_the_unread_past_the_watermark() {
    let msgs = [m(1, false, false, 2), m(2, false, false, 3), m(3, false, false, 0)];
    let a = autoplay(&msgs, None, true, false, None);
    assert_eq!(a.queue, vec![(1, 0), (2, 0)]);
    assert_eq!(a.mark_heard, vec![3], "nothing to hear: read at once");
    let a = autoplay(&msgs, None, true, false, Some((1, 0)));
    assert_eq!(a.queue, vec![(1, 1), (2, 0)], "the chunk started last is not queued again");
    let a = autoplay(&msgs, None, true, false, Some((2, 2)));
    assert!(a.queue.is_empty());
    assert_eq!(a.mark_heard, vec![3, 1, 2], "all chunks started: stale, marked heard instead of left unread");
}

#[test]
fn autoplay_forward_only_and_resume() {
    let msgs = [m(1, false, false, 2), m(2, false, true, 2), m(3, false, false, 2), m(4, false, false, 1)];
    let a = autoplay(&msgs, None, true, false, None);
    assert_eq!(a.mark_hand, vec![1], "older than the newest read message: read, never played");
    assert_eq!(a.queue, vec![(3, 0), (4, 0)]);
    let a = autoplay(&msgs, Some((3, 1)), true, false, Some((3, 1)));
    assert!(a.clear_pos, "the saved position is at the watermark: older than what remains");
    let a = autoplay(&msgs, Some((3, 1)), true, false, Some((2, 1)));
    assert!(a.resumed && !a.clear_pos);
    assert_eq!(a.queue, vec![(3, 1), (4, 0)], "resume exactly where listening stopped, then forward");
    let a = autoplay(&msgs, Some((3, 1)), false, false, Some((2, 1)));
    assert!(!a.resumed, "the saved position belongs to another thread");
    let a = autoplay(&msgs, Some((3, 1)), true, true, None);
    assert!(a.clear_pos, "a finished message is never resumed");
}

#[test]
fn skip_forward_and_back_by_chunk() {
    let msgs = [m(1, false, true, 2), m(2, false, false, 2)];
    let mut s = skip();
    s.from = Some((1, 0));
    assert_eq!(jump(&msgs, &s), Jump::To(1, 1));
    s.from = Some((1, 1));
    assert_eq!(jump(&msgs, &s), Jump::To(2, 0), "across a message boundary");
    s.from = Some((2, 1));
    assert_eq!(jump(&msgs, &s), Jump::End, "skipping forward at the end runs out, it never wraps to the beginning");
    s.dir = -1;
    s.from = Some((2, 0));
    assert_eq!(jump(&msgs, &s), Jump::To(1, 1));
    s.burst = true;
    assert_eq!(jump(&msgs, &s), Jump::To(1, 1), "a burst of taps never restarts");
    s.from = Some((1, 0)); s.burst = false;
    assert_eq!(jump(&msgs, &s), Jump::NoEarlier);
}

#[test]
fn skip_by_message() {
    let msgs = [m(1, false, true, 2), m(2, false, false, 2), m(3, true, true, 1), m(4, false, false, 1)];
    let mut s = skip();
    s.whole = true;
    s.from = Some((2, 1));
    assert_eq!(jump(&msgs, &s), Jump::To(4, 0));
    s.dir = -1;
    assert_eq!(jump(&msgs, &s), Jump::To(2, 0), "back inside a message replays it from the start");
    s.from = Some((2, 0));
    assert_eq!(jump(&msgs, &s), Jump::To(1, 0), "back in the first chunk goes to the message before");
    s.dir = 0;
    assert_eq!(jump(&msgs, &s), Jump::To(2, 0), "again");
}

#[test]
fn idle_skips() {
    let msgs = [m(1, false, true, 2), m(2, false, false, 2), m(3, false, true, 1)];
    let mut s = skip();
    assert_eq!(jump(&msgs, &s), Jump::To(2, 0), "web: idle next goes to the first unread chunk");
    s.dir = -1;
    assert_eq!(jump(&msgs, &s), Jump::To(3, 0), "web: idle previous with nothing heard goes to the last chunk");
    s.heard = Some((2, 0));
    assert_eq!(jump(&msgs, &s), Jump::To(2, 0), "previous replays the last chunk heard");
    s.whole = true;
    assert_eq!(jump(&msgs, &s), Jump::To(1, 0), "previous message, stopped in the first chunk: the message before");
    s.heard = Some((2, 1));
    assert_eq!(jump(&msgs, &s), Jump::To(2, 0), "previous message replays the message last heard to its end");
    s.heard = Some((3, 0));
    assert_eq!(jump(&msgs, &s), Jump::To(3, 0), "also one of a single chunk");
    s.heard = Some((1, 0));
    assert_eq!(jump(&msgs, &s), Jump::NoEarlier);
    let all_read = [m(1, false, true, 2), m(2, false, true, 1)];
    let s = Skip { heard: Some((1, 0)), ..skip() };
    assert_eq!(jump(&all_read, &s), Jump::To(1, 1), "no unread: next goes after the last heard");
    let s = Skip { heard: Some((2, 0)), ..skip() };
    assert_eq!(jump(&all_read, &s), Jump::End, "and past the last chunk it ends");
    let s = Skip { anchor: Some(2), ..skip() };
    assert_eq!(jump(&msgs, &s), Jump::To(2, 0), "nvim: nothing heard yet, reading starts at the message under the cursor");
    let s = Skip { anchor: Some(1), dir: -1, ..skip() };
    assert_eq!(jump(&msgs, &s), Jump::To(1, 1), "nvim: previous chunk with nothing heard: the last chunk of that message");
    assert_eq!(jump(&[], &skip()), Jump::Nothing);
}
