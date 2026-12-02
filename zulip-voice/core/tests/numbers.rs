//! A navigation command with a count keeps its number: "skip backward N", "skip back N times", N as a digit or a word, in English and Chinese
//! (🧑 2026-12-02 log 20:34: the on-device spotter finished "skip backward" and the number never reached the grammar).
use voice_core::grammar::{nav_command, zh_to_en, Nav};

fn nav(dir: i32, count: u32) -> Option<Nav> { Some(Nav { dir, whole: false, count, unread: false, restart: false }) }

#[test]
fn english_counts() {
    for (said, dir, n) in [
        ("skip backward", -1, 1), ("skip backward three", -1, 3), ("skip backward 3", -1, 3), ("skip backward three times", -1, 3), ("skip back 3 times", -1, 3),
        ("skip back two", -1, 2), ("skip back to", -1, 2), ("skip backwards five steps", -1, 5), ("skip forward ten", 1, 10), ("skip forward 4", 1, 4), ("skip forward four times", 1, 4),
    ] {
        assert_eq!(nav_command(said), nav(dir, n), "{said}");
    }
}

#[test]
fn chinese_counts() {
    for (said, dir, n) in [
        ("后退两次", -1, 2), ("后退三条", -1, 3), ("后退3", -1, 3), ("后退 3 次", -1, 3), ("跳回三", -1, 3), ("跳回三次", -1, 3), ("快退五", -1, 5), ("回退二", -1, 2),
        ("快进两次", 1, 2), ("快进3", 1, 3), ("快进", 1, 1), ("后退", -1, 1),
    ] {
        assert_eq!(nav_command(&zh_to_en(said)), nav(dir, n), "{said} -> {}", zh_to_en(said));
    }
}
