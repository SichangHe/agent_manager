//! A navigation command with a count keeps its number: "skip backward N", "skip back N times", N as a digit or a word, in English and Chinese
//! (🧑 2026-12-02 log 20:34: the on-device spotter finished "skip backward" and the number never reached the grammar).
use voice_core::grammar::{nav_command, zh_to_en, Nav};

fn nav(dir: i32, count: u32) -> Option<Nav> { Some(Nav { dir, whole: false, count, unread: false, restart: false, end: false }) }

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

fn whole(dir: i32, count: u32) -> Option<Nav> { Some(Nav { dir, whole: true, count, unread: false, restart: false, end: false }) }

#[test]
fn big_counts() {
    for (said, dir, n) in [
        ("skip forward 15", 1, 15), ("skip forward 23", 1, 23), ("skip forward fifteen", 1, 15), ("skip forward twenty", 1, 20), ("skip forward thirty", 1, 30),
        ("skip forward twenty three", 1, 23), ("skip forward twenty-three", 1, 23), ("skip back ninety nine", -1, 99), ("next twelve", 1, 12), ("back 12", -1, 12),
    ] {
        assert_eq!(nav_command(said), nav(dir, n), "{said}");
    }
}

#[test]
fn message_counts() {
    for (said, dir, n) in [
        ("next 3 messages", 1, 3), ("next three messages", 1, 3), ("next message 3", 1, 3), ("next message three", 1, 3), ("skip 3 messages", 1, 3),
        ("skip forward 15 messages", 1, 15), ("back 12 messages", -1, 12), ("previous 2 messages", -1, 2), ("go back 3 messages", -1, 3),
        ("next message twenty three", 1, 23), ("next 23 messages", 1, 23), ("previous message", -1, 1), ("next message", 1, 1),
    ] {
        assert_eq!(nav_command(said), whole(dir, n), "{said}");
    }
}

#[test]
fn go_back_alone_still_switches_back() {
    use voice_core::grammar::{parse_commands, Cmd};
    assert_eq!(parse_commands("go back", "tomato", "cancel"), vec![Cmd::SwitchBack]);
    assert!(matches!(parse_commands("go back 3 messages", "tomato", "cancel").as_slice(), [Cmd::Nav(_)]));
    assert!(matches!(parse_commands("next message 15", "tomato", "cancel").as_slice(), [Cmd::Nav(n)] if n.count == 15 && n.whole));
}

#[test]
fn newest_message() {
    let end = Some(Nav { dir: 1, whole: true, count: 1, unread: false, restart: false, end: true });
    for said in ["latest message", "last message", "final message", "newest message", "bottom", "go to the bottom", "go to the last message", "jump to latest message"] {
        assert_eq!(nav_command(said), end, "{said}");
    }
    assert_eq!(nav_command("back"), nav(-1, 1));
    assert_eq!(nav_command("previous"), nav(-1, 1));
    assert_eq!(nav_command("last"), nav(-1, 1));
    assert_eq!(nav_command(&zh_to_en("最新消息")), end);
    assert_eq!(nav_command(&zh_to_en("最后一条消息")), end);
}

#[test]
fn chinese_big_counts() {
    for (said, dir, n) in [("后退十五条", -1, 15), ("快进二十三", 1, 23), ("后退十", -1, 10), ("快进三十次", 1, 30), ("快进20", 1, 20), ("后退两次", -1, 2), ("快进二十", 1, 20)] {
        assert_eq!(nav_command(&zh_to_en(said)), nav(dir, n), "{said} -> {}", zh_to_en(said));
    }
    assert_eq!(nav_command(&zh_to_en("下十五条消息")), whole(1, 15));
    assert_eq!(nav_command(&zh_to_en("上二十三条消息")), whole(-1, 23));
}
