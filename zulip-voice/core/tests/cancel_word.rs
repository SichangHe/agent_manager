//! Two replies must not be thrown away
//! ("cancel: reply discarded") right after transcripts with the word "turned". Nobody said the cancel word: "turned" sounded like "tornado" (sound keys `tarnad` and `tarnada`, one edit apart).
use voice_core::grammar::{before_cancel, has_cancel_word, is_cancel_word};

#[test]
fn turned_is_not_the_cancel_word() {
    for heard in ["The garden lamp is turned to the wall.", "She turned the page twice.", "It turned out fine.", "I returned it."] {
        assert!(!has_cancel_word(heard, "tornado"), "{heard:?} cancelled the reply");
    }
}

/// Cancelling is strict and uses one cancel word, so it does not happen by chance: "pollute" must not count as the cancel word "potato".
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
