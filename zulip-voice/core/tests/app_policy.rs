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

/// DESIGN migration step 5, items 8 and 15: what a new agent message in the thread shown does, one rule for the web and nvim (the web's where they differed).
#[test]
fn an_arrival_appends_to_a_reading_here_else_starts_with_autoplay() {
    let c = ArrivalCtx { has_items: true, autoplay: true, unlocked: true, ..ArrivalCtx::default() };
    assert_eq!(arrival(&c), Arrival::Start);
    assert_eq!(arrival(&ArrivalCtx { has_items: false, ..c }), Arrival::Heard, "nothing to hear");
    assert_eq!(arrival(&ArrivalCtx { speaking: true, here_running: true, ..c }), Arrival::Later, "stays unread while the human speaks");
    assert_eq!(arrival(&ArrivalCtx { blocked: true, here_running: true, ..c }), Arrival::Later, "a session, reply, dictation or command mode adds nothing");
    assert_eq!(arrival(&ArrivalCtx { here_running: true, autoplay: false, ..c }), Arrival::Append, "a reading of this thread goes on through it, autoplay or not (web)");
    assert_eq!(arrival(&ArrivalCtx { here_running: true, unlocked: false, ..c }), Arrival::Banner);
    assert_eq!(arrival(&ArrivalCtx { autoplay: false, ..c }), Arrival::Nothing);
    assert_eq!(arrival(&ArrivalCtx { other_manual: true, ..c }), Arrival::Nothing, "a reading of another thread the human started is not cut");
    assert_eq!(arrival(&ArrivalCtx { unlocked: false, ..c }), Arrival::Banner, "audio locked: a tap starts it");
}

/// DESIGN migration step 5, item 10: an urgent-channel thread opens the agent's thread of the same topic in both shells. nvim names it `AMH > topic`
/// (the web `topic`) and matched without case. Before, the core found nothing for nvim, so nvim kept its own lookup and the core warmed and announced the urgent thread.
#[test]
fn an_urgent_thread_redirects_to_its_thread_in_either_naming() {
    use voice_core::grammar::{redirect_of, Topic};
    let t = |n: &str| Topic { name: n.into(), ..Topic::default() };
    assert_eq!(redirect_of("urgent · alpha", &[t("alpha")]).as_deref(), Some("alpha"));
    assert_eq!(redirect_of("urgent · Alpha", &[t("AMH > alpha"), t("urgent · Alpha")]).as_deref(), Some("AMH > alpha"));
    assert_eq!(redirect_of("urgent · alpha", &[t("other > alpha")]), None, "only the agents' channel");
    assert_eq!(redirect_of("alpha", &[t("alpha")]), None);
}

/// 🧑 2026-12-10 "It randomly got rid of my input" (web log uploaded 00:23Z Dec 11, build bf4906e05b): replayed. Clips 34-38 (echo of the waiting sound, 351 ms of speech)
/// arrived while it played and each took a server check; with 6 used in the minute, the human's clips 40-44 (2697, 905, 1289, 991, 1204 ms) were dropped.
#[test]
fn echo_of_the_waiting_sound_does_not_spend_the_start_word_checks() {
    let mut checks = 1;   // 00:21:49 clip 32, during playback
    for _ in 34..=38 { if start_clip(true, 351, checks, true, false, 0.30) == StartClip::Check { checks += 1; } }
    assert_eq!(checks, 1, "clips over the waiting sound took no check");
    for ms in [2697, 905, 1289, 991, 1204] { assert_eq!(start_clip(true, ms, checks, false, false, 1.0), StartClip::Check, "the human's clip {ms} ms"); checks += 1; }
    assert_eq!(start_clip(true, 900, 6, false, false, 1.0), StartClip::Drop, "still at most 6 a minute");
    assert_eq!(start_clip(false, 351, 6, true, false, 0.30), StartClip::Upload, "an on-device keyword always goes");
    assert_eq!(start_clip(true, 5000, 0, false, false, 1.0), StartClip::Drop, "a long clip without a keyword is not a start word");
}

/// 🧑 2026-12-18 "I keep getting cut off, mid input" (web log 03:08Z, build 5beb27f7e7, iPhone): the human spoke while the waiting sound played and every clip was
/// dropped untranscribed ("start-word clip with no local keyword over the waiting sound: not uploaded"). The echo stays dropped, the human's clips are checked.
#[test]
fn the_humans_clips_over_the_waiting_sound_are_checked() {
    let mut checks = 0;
    for (ms, peak) in [(564, 1.00), (777, 0.42), (2100, 1.00), (735, 0.39), (948, 0.51)] {   // clips 22, 25, 27, 28, 30
        assert_eq!(start_clip(true, ms, checks, true, false, peak), StartClip::Check, "clip {ms} ms peak {peak}"); checks += 1;
    }
    for (ms, peak) in [(351, 0.30), (308, 0.31)] { assert_eq!(start_clip(true, ms, 0, true, false, peak), StartClip::Drop, "echo {ms} ms peak {peak}"); }
    assert_eq!(start_clip(true, 351, 0, false, false, 0.30), StartClip::Check, "the same quiet clip without the waiting sound is checked");
    assert_eq!(start_clip(true, 2100, 6, true, false, 1.0), StartClip::Drop, "still at most 6 a minute");
}
