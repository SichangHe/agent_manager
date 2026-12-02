//! The C ABI of voice control: text in, `0x1e`/`0x1f` separated actions out.
use voice_core::ffi::*;

fn step(h: u32, tag: u32, text: &str, a: f64, now: f64) -> String {
    unsafe {
        let n = vs_step(h, tag, text.as_ptr(), text.len() as u32, a, 800.0, 0.0, -0.1, now);
        String::from_utf8_lossy(std::slice::from_raw_parts(vs_out(), n as usize)).into_owned()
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
