//! 🧑 2026-12-13 "Just sent you a log input on the web app at my input" (web log uploaded 00:25Z Dec 14, iPhone Safari, build f11fe97b35): two replies were thrown away
//! ("cancel: reply discarded") right after the transcripts "But I cannot ping eight eight eight eight. I've turned off." (00:18:28) and "I don't. I have turned off and on
//! TellScale." (00:20:52). Nobody said the cancel word: "turned" sounded like "tornado" (sound keys `tarnad` and `tarnada`, one edit apart).
use voice_core::grammar::{has_cancel_word, is_cancel_word};

#[test]
fn turned_is_not_the_cancel_word() {
    for heard in ["But I cannot ping eight eight eight eight. I've turned off.", "I don't. I have turned off and on TellScale.", "It turned out fine.", "I returned it."] {
        assert!(!has_cancel_word(heard, "tornado"), "{heard:?} cancelled the reply");
    }
}

#[test]
fn the_cancel_word_and_its_hearings_still_cancel() {
    for w in ["tornado", "Tornado.", "tornato"] { assert!(is_cancel_word(w, "tornado"), "{w}"); }
    assert!(has_cancel_word("Some reply. Tornado.", "tornado"));
}
