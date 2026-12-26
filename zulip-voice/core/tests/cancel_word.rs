//! 🧑 2026-12-13 "Just sent you a log input on the web app at my input" (web log uploaded 00:25Z Dec 14, iPhone Safari, build f11fe97b35): two replies were thrown away
//! ("cancel: reply discarded") right after the transcripts "But I cannot ping eight eight eight eight. I've turned off." (00:18:28) and "I don't. I have turned off and on
//! TellScale." (00:20:52). Nobody said the cancel word: "turned" sounded like "tornado" (sound keys `tarnad` and `tarnada`, one edit apart).
use voice_core::grammar::{before_cancel, has_cancel_word, is_cancel_word};

#[test]
fn turned_is_not_the_cancel_word() {
    for heard in ["But I cannot ping eight eight eight eight. I've turned off.", "I don't. I have turned off and on TellScale.", "It turned out fine.", "I returned it."] {
        assert!(!has_cancel_word(heard, "tornado"), "{heard:?} cancelled the reply");
    }
}

/// 🧑 2026-12-26 "cancellation words should be strict, so they don't happen randomly", "we should only have one cancellation word". Replies were lost at "pollute" with the cancel word "potato".
#[test]
fn only_the_cancel_word_itself_cancels() {
    for w in ["potato", "Potato.", "POTATO!"] { assert!(is_cancel_word(w, "potato"), "{w}"); }
    for w in ["pollute", "potatoes", "patato", "tato", "parity", "polite", "petition", "rotate", "mutate", "purity", "palette", "pottery", "pirate"] { assert!(!is_cancel_word(w, "potato"), "{w}"); }
    for w in ["tornato", "tornadoes", "turned"] { assert!(!is_cancel_word(w, "tornado"), "{w}"); }
    for heard in ["These notes don't quite pollute the garden, and otherwise it is fine.", "The plan is bad. Never mind.", "Forget it.", "Scratch that.", "Cancel.", "Cancel that."] {
        assert!(!has_cancel_word(heard, "potato"), "{heard:?} cancelled the reply");
        assert_eq!(before_cancel(heard, "potato"), heard);
    }
    assert!(has_cancel_word("Some reply. Potato.", "potato"));
    assert_eq!(before_cancel("Some reply. Potato.", "potato"), "Some reply.");
}
