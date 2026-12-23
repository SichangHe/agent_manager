//! The play/pause tap machine (`tap.rs`), moved from the web's `togglePlay`, feed tap, media keys and reconnect handler (DESIGN migration step 4).
use voice_core::tap::{Act, Ev, Seen, Status, Tap, REPEAT_MS};

fn seen(status: Status) -> Seen { Seen { status, input_open: false, online: true, browser_online: true, paused_across_swap: false } }

/// 🧑 "the play button": a quick second tap while audio loads never restarts or queues; a later one pauses; offline it only says it waits.
#[test]
fn a_tap_while_loading_is_idempotent_then_pauses() {
    let mut t = Tap::new();
    assert_eq!(t.step(Ev::Tap(seen(Status::Idle)), 0), Act::PlayThread);
    assert!(t.tap_force() && !t.user_hold());
    assert_eq!(t.step(Ev::Tap(seen(Status::Loading)), 500), Act::SayLoading);
    assert_eq!(t.step(Ev::Tap(Seen { online: false, ..seen(Status::Loading) }), 600), Act::SayWaitConn);
    assert_eq!(t.step(Ev::Tap(seen(Status::Loading)), 500 + REPEAT_MS + 1), Act::Pause);
    assert!(t.user_hold() && !t.tap_force());
}

/// 🧑 "when we lose connection while playing ... as soon as we get a connection back, resume, unless that's cancelled".
#[test]
fn reconnect_resumes_unless_the_human_paused() {
    let mut t = Tap::new();
    assert_eq!(t.step(Ev::Reconnected(Status::Error), 0), Act::Retry);
    assert_eq!(t.step(Ev::Reconnected(Status::Paused), 0), Act::ResumeGated);
    assert_eq!(t.step(Ev::Reconnected(Status::Playing), 0), Act::Nothing);
    assert_eq!(t.step(Ev::Tap(seen(Status::Playing)), 10), Act::Pause);
    assert_eq!(t.step(Ev::Reconnected(Status::Paused), 20), Act::Nothing, "a pause of the human's was undone by the connection");
    assert_eq!(t.step(Ev::Tap(seen(Status::Paused)), 30), Act::Resume);
    assert!(!t.user_hold());
}

/// 🧑 "I need a way to pause the. Play, so I can think": a spoken pause holds until "resume" or a reading starts; a play tap during an input session is refused.
#[test]
fn a_spoken_pause_holds_until_resume_or_a_start() {
    let mut t = Tap::new();
    t.step(Ev::Hold(true), 0);
    assert_eq!(t.step(Ev::Reconnected(Status::Idle), 1), Act::Nothing);
    t.step(Ev::Started, 2);
    assert!(!t.user_hold());
    assert_eq!(t.step(Ev::Tap(Seen { input_open: true, ..seen(Status::Idle) }), 3), Act::HeldByInput);
    t.step(Ev::Tap(seen(Status::Idle)), 4);
    assert!(t.tap_force());
    t.step(Ev::InputOpen, 5);
    assert!(!t.tap_force(), "the play tap's override lasts until the next input session");
}

#[test]
fn an_error_is_retried_once_per_repeat() {
    let mut t = Tap::new();
    assert_eq!(t.step(Ev::Tap(seen(Status::Error)), 0), Act::Retry);
    assert_eq!(t.step(Ev::Tap(seen(Status::Error)), 100), Act::SayStillLoading);
    assert_eq!(t.step(Ev::Tap(Seen { browser_online: false, ..seen(Status::Blocked) }), 200), Act::SayWaitConn);
    assert_eq!(t.step(Ev::Tap(seen(Status::Error)), REPEAT_MS + 1), Act::Retry);
}

/// 🧑 2026-12-23 "if I have auto play off and voice control on, it still plays. Okay. When I exit input mode, automatically." (web log 05:10:25: a message queued while the human spoke)
#[test]
fn a_feed_tap_during_input_starts_nothing() {
    let mut t = Tap::new();
    for status in [Status::Idle, Status::Paused, Status::Error] {
        for on_sentence in [false, true] {
            let seen = Seen { status, input_open: true, online: true, browser_online: true, paused_across_swap: false };
            assert_eq!(t.step(Ev::FeedTap { seen, on_sentence, sentence_is_now: false, on_message: true }, 0), Act::HeldByInput);
        }
    }
}

/// The feed: while audio plays, a tap on empty space or the playing sentence pauses, another sentence seeks; paused, empty space resumes; idle, a message reads it.
#[test]
fn feed_taps() {
    let mut t = Tap::new();
    let feed = |status, on_sentence, sentence_is_now, on_message| Ev::FeedTap { seen: seen(status), on_sentence, sentence_is_now, on_message };
    assert_eq!(t.step(feed(Status::Playing, true, false, true), 0), Act::Seek);
    assert_eq!(t.step(feed(Status::Playing, true, true, true), 0), Act::Pause);
    assert!(t.user_hold());
    assert_eq!(t.step(feed(Status::Paused, false, false, false), 0), Act::ResumeGated);
    assert!(!t.user_hold());
    assert_eq!(t.step(feed(Status::Paused, true, false, true), 0), Act::Seek);
    assert_eq!(t.step(feed(Status::Idle, false, false, true), 0), Act::PlayTapped);
    assert_eq!(t.step(feed(Status::Idle, false, false, false), 0), Act::Nothing);
    assert_eq!(t.step(Ev::MediaPlay(seen(Status::Paused)), 0), Act::ResumeGated);
    assert_eq!(t.step(Ev::MediaPause, 0), Act::Pause);
    assert_eq!(t.step(Ev::Tap(Seen { paused_across_swap: true, ..seen(Status::Idle) }), 0), Act::ResumeGated);
}

#[test]
fn tap_machine_through_the_c_abi() {
    use voice_core::ffi::*;
    let h = tap_new();
    assert_eq!(tap_step(h, 0, 2, 2 | 4, 0.0), 2, "a tap while playing pauses");
    assert_eq!(tap_hold(h), 1);
    assert_eq!(tap_step(h, 7, 3, 0, 1.0), 0, "held: no resume on reconnect");
    assert_eq!(tap_step(h, 8, 0, 0, 2.0), 0);
    assert_eq!(tap_hold(h), 0, "restored without a hold");
    assert_eq!(tap_step(h, 7, 4, 0, 3.0), 5);
}
