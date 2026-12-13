//! The web app's playback and dictation decisions: traces of `app.mjs` / `dictation.mjs` on 2026-12-10, now the core's.
use voice_core::app::*;

#[test]
fn nothing_starts_over_a_prompt_a_session_or_dictation() {
    let free = Ctx::default();
    assert!(may_play(&free));
    for c in [Ctx { saying: true, tap_force: true, ..free }, Ctx { session_open: true, tap_force: true, ..free }, Ctx { dictating: true, mid_message: true, ..free }] { assert!(!may_play(&c)); }
    assert!(!may_play(&Ctx { speaking: true, ..free }), "background speech holds the start of a new message");
    assert!(may_play(&Ctx { speaking: true, mid_message: true, ..free }), "never the next chunk of one being read");
    assert!(may_play(&Ctx { speaking: true, tap_force: true, ..free }), "a play tap overrides it");
}

#[test]
fn resume_waits_for_quiet_and_chimes_and_never_past_a_hold() {
    let c = Ctx { mic_quiet_ms: 5000, ..Ctx::default() };
    assert_eq!(resume_gate(&c), Gate::Go);
    assert_eq!(resume_gate(&Ctx { user_hold: true, ..c }), Gate::No);
    assert_eq!(resume_gate(&Ctx { mic_quiet_ms: 799, ..c }), Gate::Recheck(250));
    assert_eq!(resume_gate(&Ctx { session_open: true, ..c }), Gate::Recheck(250));
    assert_eq!(resume_gate(&Ctx { sound_left_ms: 1000, ..c }), Gate::Recheck(1060));
    assert_eq!(resume_gate(&Ctx { sound_left_ms: 3000, ..c }), Gate::Go, "a long sound is a waiting sound, not a chime");
}

#[test]
fn autoplay_waits_for_quiet_and_chimes() {
    let c = Ctx { autoplay: true, has_thread: true, idle: true, mic_quiet_ms: 5000, ..Ctx::default() };
    assert_eq!(autoplay_gate(&c), Gate::Go);
    assert_eq!(autoplay_gate(&Ctx { paused_across_swap: true, ..c }), Gate::No);
    assert_eq!(autoplay_gate(&Ctx { replacing: true, ..c }), Gate::No);
    assert_eq!(autoplay_gate(&Ctx { speaking: true, ..c }), Gate::No, "while the human speaks nothing starts; the end of the speech asks again");
    assert_eq!(autoplay_gate(&Ctx { mic_quiet_ms: 100, ..c }), Gate::Recheck(250));
    assert_eq!(autoplay_gate(&Ctx { autoplay: false, ..c }), Gate::No);
    assert_eq!(autoplay_gate(&Ctx { idle: false, ..c }), Gate::No);
    assert_eq!(autoplay_gate(&Ctx { sound_left_ms: 500, ..c }), Gate::Recheck(560));
}

#[test]
fn hold_for_speech_ends_when_the_speech_does() {
    let c = Ctx { paused: true, autoplay: true, mic_quiet_ms: 900, ..Ctx::default() };
    assert!(hold_over(&c));
    for c in [Ctx { user_hold: true, ..c }, Ctx { session_open: true, ..c }, Ctx { dictating: true, ..c }, Ctx { speaking: true, ..c }, Ctx { mic_quiet_ms: 700, ..c }, Ctx { autoplay: false, ..c }] { assert!(!hold_over(&c)); }
}

#[test]
fn dictation_draft_and_finish() {
    assert_eq!(draft_text("  hello ", &[(Clip::Done, "one"), (Clip::Failed, "x"), (Clip::Pending, "")]), "hello one …");
    assert_eq!(draft_text("", &[(Clip::Done, "one"), (Clip::Done, "two")]), "one two");
    assert_eq!(finish(false, &[Clip::Done], true, true, false), Finish::Wait);
    assert_eq!(finish(true, &[Clip::Done, Clip::Pending], true, true, false), Finish::Wait);
    assert_eq!(finish(true, &[Clip::Done], true, true, true), Finish::Done { offer_retry: false, send: true, then: Then::Resume });
    assert_eq!(finish(true, &[Clip::Done, Clip::Failed], true, true, false), Finish::Done { offer_retry: true, send: false, then: Then::Autoplay }, "never send with a clip missing");
    assert_eq!(finish(true, &[Clip::Done], true, false, false), Finish::Done { offer_retry: false, send: false, then: Then::Autoplay }, "nothing to send");
    assert_eq!(send_now(false, false), Then::Nothing);
    assert_eq!(send_now(false, true), Then::Resume);
    assert_eq!(send_now(true, false), Then::Autoplay);
    assert_eq!(clip_retry_ms(1), Some(1000));
    assert_eq!(clip_retry_ms(11), Some(8000));
    assert_eq!(clip_retry_ms(12), None, "the 12th failure gives up");
}

#[test]
fn after_a_switch_resume_then_unread_then_nothing_new() {
    assert_eq!(after_switch(true, false, true, true), After::Resume, "a reading cut off here goes on first, even with unread");
    assert_eq!(after_switch(true, false, false, true), After::Unread);
    assert_eq!(after_switch(true, false, false, false), After::NothingNew);
    assert_eq!(after_switch(false, false, true, true), After::Quiet, "autoplay off: nothing plays");
    assert_eq!(after_switch(true, true, true, true), After::Quiet, "a session or dictation is open: nothing starts");
}
