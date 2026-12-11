//! The C ABI of voice control: text in, `0x1e`/`0x1f` separated actions out.
use voice_core::ffi::*;

fn step(h: u32, tag: u32, text: &str, a: f64, now: f64) -> String {
    unsafe {
        let n = vs_step(h, tag, text.as_ptr(), text.len() as u32, a, 800.0, 0.0, -0.1, now);
        String::from_utf8_lossy(std::slice::from_raw_parts(vs_out(), n as usize)).into_owned()
    }
}
#[test]
fn problem_cues_are_sentences_through_the_sound_queue() {
    for (cue, sentence) in [
        ("nothing", "There is nothing new to play here."),
        ("error", "Something went wrong."),
        ("updated", "The message was updated."),
        ("interrupted", "Playback was interrupted."),
        ("disconnected", "The connection was lost."),
        ("limited", "The service is rate limited. Please wait."),
        ("notice", "There is a new notification."),
        ("reload", "The app was reloaded."),
    ] {
        let h = vs_new();
        step(h, 2, "", 1.0, 0.0);
        let out = step(h, 20, cue, 0.0, 100.0);
        assert!(out.contains(&format!("say\u{1f}help\u{1d}{sentence}")), "{cue}: {out:?}");
        assert!(!out.contains("\u{1f}earcon\u{1f}"), "{cue}: {out:?}");
    }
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
