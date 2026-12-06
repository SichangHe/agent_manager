//! The hold policy, from what `player.lua` did before it moved here (2026-12-05).
use voice_core::hold::*;

fn run() -> Hold { let mut h = Hold::new(); h.step(Ev::ReadStart); h }

#[test]
fn last_release_resumes_and_not_before() {
    let mut h = run();
    assert!(h.step(Ev::Hold(VOICE)).pause);
    assert!(h.step(Ev::Hold(ACTOR)).pause);
    assert_eq!(h.step(Ev::Release(ACTOR)).resume, Resume::No);
    assert_eq!(h.step(Ev::Release(VOICE)).resume, Resume::Go);
}

#[test]
fn a_human_pause_outranks_release() {
    let mut h = run();
    h.step(Ev::Toggle);
    h.step(Ev::Hold(VOICE));
    assert_eq!(h.step(Ev::Release(VOICE)).resume, Resume::No);
    assert_eq!(h.step(Ev::Toggle).resume, Resume::Go);
}

#[test]
fn a_hold_without_a_reading_waits_for_the_next_one() {
    let mut h = Hold::new();
    let o = h.step(Ev::Hold(VOICE));
    assert!(o.kill && !o.pause);
    assert!(h.step(Ev::ReadStart).pause, "a new reading starts held");
    assert!(h.held());
}

#[test]
fn a_reading_that_replaces_another_inherits_the_hold() {
    let mut h = run();
    h.step(Ev::Hold(ACTOR));
    assert!(h.step(Ev::ReadStart).pause);
    assert_eq!(h.step(Ev::Release(ACTOR)).resume, Resume::Go);
}

#[test]
fn a_stopped_reading_forgets_its_holds() {
    let mut h = run();
    h.step(Ev::Hold(VOICE));
    h.step(Ev::RunGone);
    assert!(!h.held());
    assert!(!h.step(Ev::Release(VOICE)).pause);
}

#[test]
fn moves_add_up_and_restart_from_the_position_moved_to() {
    let mut h = run();
    let o = h.step(Ev::Move);
    assert!(o.pause && o.timer == Timer::Start && o.pos == Pos::Clear);
    h.step(Ev::Move);
    assert_eq!(h.step(Ev::DebounceFired).resume, Resume::Moved);
    h.step(Ev::Toggle);
    assert_eq!(h.step(Ev::Toggle).resume, Resume::Go, "the move was spent");
}

#[test]
fn a_move_during_a_hold_waits_for_the_release() {
    let mut h = run();
    h.step(Ev::Hold(VOICE));
    h.step(Ev::Move);
    assert_eq!(h.step(Ev::DebounceFired).resume, Resume::No);
    assert_eq!(h.step(Ev::Release(VOICE)).resume, Resume::Moved);
}

#[test]
fn resume_clears_a_leftover_hold() {
    // 🧑 2026-12-01 "It could not resume the playback, even after I said resume"
    let mut h = run();
    h.step(Ev::Hold(VOICE));
    assert_eq!(h.step(Ev::Continue { playing: false }).resume, Resume::Go);
    assert!(!h.held());
    assert_eq!(h.step(Ev::Continue { playing: true }).resume, Resume::No);
}

#[test]
fn toggle_with_nothing_playing_says_so() {
    assert!(Hold::new().step(Ev::Toggle).nothing);
}

#[test]
fn a_hold_whose_reason_is_gone_is_released_after_two_seconds() {
    // 🧑 2026-12-04 "switching agents makes playback pause"
    let mut h = run();
    h.step(Ev::Hold(ACTOR));
    let w = |now, actor_live| Ev::Watch { now, actor_live, voice_live: true };
    assert_eq!(h.step(w(1000, false)).resume, Resume::No);
    assert_eq!(h.step(w(2900, false)).resume, Resume::No);
    let o = h.step(w(3100, false));
    assert_eq!((o.resume, o.stale), (Resume::Go, ACTOR));
    // a live reason resets the clock
    h.step(Ev::Hold(ACTOR));
    h.step(w(4000, false));
    h.step(w(5000, true));
    assert_eq!(h.step(w(6500, false)).resume, Resume::No);
}

#[test]
fn stale_release_keeps_the_human_pause() {
    let mut h = run();
    h.step(Ev::Hold(VOICE));
    h.step(Ev::Toggle);
    let w = |now| Ev::Watch { now, actor_live: true, voice_live: false };
    h.step(w(0));
    assert_eq!(h.step(w(2500)).resume, Resume::No);
    assert!(!h.held());
}
