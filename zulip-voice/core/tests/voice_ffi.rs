//! The C ABI of voice control: text in, `0x1e`/`0x1f` separated actions out.
use voice_core::ffi::*;

fn step(h: u32, tag: u32, text: &str, a: f64, now: f64) -> String {
    unsafe {
        let n = vs_step(h, tag, text.as_ptr(), text.len() as u32, a, 800.0, 0.0, -0.1, now);
        String::from_utf8_lossy(std::slice::from_raw_parts(vs_out(), n as usize)).into_owned()
    }
}
/// Amended in migration step 2: `error` plays nothing (a generic failure sound tells nothing), `disconnected` is the connection's state ("Connection lost." once),
/// named problems are their own sentences, the end of messages is the `end` beep, not words.
#[test]
fn problem_cues_are_sentences_through_the_sound_queue() {
    for (cue, sentence) in [
        ("nothing", "There is nothing new to play here."),
        ("updated", "The message was updated."),
        ("interrupted", "Playback was interrupted."),
        ("disconnected", "Connection lost."),
        ("limited", "The service is rate limited. Please wait."),
        ("notice", "There is a new notification."),
        ("reload", "The app was reloaded."),
        ("upload_failed", "The upload failed."),
        ("transcribe_failed", "The transcription failed."),
        ("no_previous", "There is no previous conversation."),
        ("no_other", "There is no other conversation."),
        ("no_earlier", "There is no earlier message."),
        ("autoplay_held", "There are new messages, but autoplay is off."),
        ("autoplay_off", "Autoplay is off."),
        ("autoplay_on", "Autoplay is on."),
    ] {
        let h = vs_new();
        step(h, 2, "", 1.0, 0.0);
        let out = step(h, 20, cue, 0.0, 100.0);
        assert!(out.contains(&format!("say\u{1f}help\u{1d}{sentence}")), "{cue}: {out:?}");
        assert!(!out.contains("\u{1f}earcon\u{1f}"), "{cue}: {out:?}");
    }
    let h = vs_new();
    let out = step(h, 20, "error", 0.0, 100.0);
    assert!(!out.contains("sound\u{1f}"), "a generic error sounded: {out:?}");
    let out = step(h, 29, "", 0.0, 200.0);
    assert!(out.contains("sound\u{1f}1\u{1f}earcon\u{1f}end") && !out.contains("say"), "end of messages: {out:?}");
}
/// Tags 27 (loading) and 28 (connection) through the C ABI, as both shells send them: the waiting sound after the core's timer 8, none while offline.
#[test]
fn loading_and_connection_through_the_c_abi() {
    let h = vs_new();
    step(h, 2, "", 1.0, 0.0);   // the connection sentences need voice control on
    let out = step(h, 27, "", 1.0, 0.0);
    assert!(out.contains("start_timer\u{1f}8\u{1f}150") && !out.contains("waiting"), "{out:?}");
    let out = step(h, 14, "", 8.0, 150.0);
    assert!(out.contains("sound\u{1f}1\u{1f}waiting"), "{out:?}");
    let out = step(h, 28, "", 2.0, 1000.0);
    // the stopped waiting sound frees the line at once (its `SoundDone` is not awaited): the sentence follows the stop in the same answer
    assert!(out.contains("stop_sound") && out.find("stop_sound") < out.find("say\u{1f}help\u{1d}Connection lost."), "{out:?}");
    let out = step(h, 15, "", 1.0, 1010.0);
    assert!(!out.contains("sound\u{1f}"), "the stopped waiting sound's late SoundDone started something: {out:?}");
    let out = step(h, 15, "", 2.0, 2500.0);
    assert!(!out.contains("waiting"), "loading sound while offline: {out:?}");
    let out = step(h, 28, "", 0.0, 3000.0);
    assert!(out.contains("Reconnected."), "{out:?}");
}
#[test]
fn keyword_then_transcript_sends_once() {
    let h = vs_new();
    step(h, 0, "autoplay=1\nzh=attention:启动口令", 0.0, 0.0);
    step(h, 2, "", 1.0, 0.0);
    let out = step(h, 4, "", 0.0, 100.0);
    assert!(out.contains("sound\u{1f}1\u{1f}earcon\u{1f}ready"), "{out:?}");
    assert_eq!(vs_state(h) & 1, 1);
    step(h, 15, "", 1.0, 400.0);
    step(h, 5, "", 7.0, 500.0);
    let out = step(h, 7, "hello there tomato", 7.0, 1500.0);
    assert!(out.contains("send\u{1f}hello there"), "{out:?}");
    assert!(!step(h, 7, "hello there tomato", 7.0, 1600.0).contains("send"));
}

fn step4(h: u32, tag: u32, a: f64, b: f64, c: f64, now: f64) -> String {
    unsafe {
        let n = vs_step(h, tag, std::ptr::null(), 0, a, b, c, 0.0, now);
        String::from_utf8_lossy(std::slice::from_raw_parts(vs_out(), n as usize)).into_owned()
    }
}
/// A deleted message being read (tag 26: id, sender, chunk) and its replacement (tag 11 with ids) come out as `read_from`; without one reading goes on (`play`) after the timer (7).
#[test]
fn deleted_message_replacement_is_read_from_the_chunk_reached() {
    assert_eq!(vs_replaces(), 1);
    let h = vs_new();
    step(h, 0, "autoplay=1", 0.0, 0.0);
    step(h, 2, "", 1.0, 0.0);
    step(h, 9, "", 0.0, 100.0);
    let out = step4(h, 26, 10.0, 7.0, 3.0, 2000.0);
    assert!(out.contains("start_timer\u{1f}7\u{1f}4000") && !out.contains("play"), "{out:?}");
    assert_eq!(vs_state(h) >> 6 & 1, 1);
    let out = step4(h, 11, 1.0, 11.0, 7.0, 3000.0);
    assert!(out.contains("read_from\u{1f}11\u{1f}3"), "{out:?}");
    assert_eq!(vs_state(h) >> 6 & 1, 0);
    step4(h, 9, 0.0, 0.0, 0.0, 3100.0);
    step4(h, 26, 11.0, 7.0, 1.0, 4000.0);
    assert!(step4(h, 14, 7.0, 0.0, 0.0, 8000.0).contains("play"));
}
