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
    // playtest 2026-12-23: the name took every word after it ("No agent called beta back one message")
    assert!(matches!(parse_commands("Potato, switch to beta. Potato, back one message.", "potato", "tornado").as_slice(), [Cmd::SwitchTo(n), Cmd::Nav(_)] if n == "beta"));
    assert_eq!(parse_commands("switch to potato beta two potato", "potato", "tornado"), vec![Cmd::SwitchTo("beta two".into())]);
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

#[test]
fn every_documented_command_parses() {
    use voice_core::grammar::{parse_commands, zh_to_en, Cmd, COMMANDS};
    for d in COMMANDS.iter() {
        for (zh, p) in [(false, d.en), (true, d.zh)] {
            let t = zh_to_en(&p.replace("NAME", "x"));
            let t = if zh { t } else { p.replace("NAME", "x") };
            let cmds = parse_commands(&t, "potato", "tornado");
            assert!(!cmds.is_empty() && !cmds.iter().any(|c| matches!(c, Cmd::Unknown(_))), "{p:?} ({t:?}) parses as {cmds:?}");
        }
    }
}

#[test]
fn help_commands() {
    use voice_core::grammar::{parse_commands, Cmd, Group};
    let p = |t: &str| parse_commands(t, "potato", "tornado");
    for t in ["help", "commands", "what can I say", "帮助"] { assert_eq!(p(&voice_core::grammar::zh_to_en(t)), vec![Cmd::Help(None)], "{t}"); }
    assert_eq!(p("help reading"), vec![Cmd::Help(Some(Group::Reading))]);
    assert_eq!(p("help agents"), vec![Cmd::Help(Some(Group::Agents))]);
    assert_eq!(p("help replies"), vec![Cmd::Help(Some(Group::Replies))]);
    assert_eq!(p(&voice_core::grammar::zh_to_en("帮助回复")), vec![Cmd::Help(Some(Group::Replies))]);
}

#[test]
fn help_text_summary_and_group() {
    use voice_core::grammar::{help_text, Group};
    let w = ["attention", "tomato", "tornado"];
    assert_eq!(help_text(None, false, w), "Reading: play, stop, next, back, latest message. Agents: next agent, switch to a name, switch back. Replies: say attention to dictate, tomato to send, tornado to cancel. The command restore brings a cancelled reply back. Say help reading, help agents or help replies for more.");
    let r = help_text(Some(Group::Reading), false, w);
    assert!(r.starts_with("Reading: play, stop, pause, next, back, latest message, next message, previous message, first unread, restart, again."), "{r}");
    assert!(help_text(None, true, w).starts_with("阅读：继续、暂停、下一个、上一个、最新消息。"));
}

#[test]
fn closest_command_is_close_or_none() {
    use voice_core::grammar::closest_command;
    let c = |h: &str| closest_command(h).map(|d| d.en);
    assert_eq!(c("nest"), Some("next"));
    assert_eq!(c("latest massage"), Some("latest message"));
    assert_eq!(c("previus message"), Some("previous message"));
    assert_eq!(c("下一各"), Some("next"));
    assert_eq!(c("banana smoothie"), None);
    assert_eq!(c("x"), None);
}

#[test]
fn yes_in_both_languages() {
    use voice_core::grammar::positive;
    for w in ["yes", "yeah", "do it", "对", "是"] { assert!(positive(w), "{w}"); }
    assert!(!positive("no"));
}

#[test]
fn lone_latest_or_newest_is_the_newest_message() {
    use voice_core::grammar::{parse_commands, Cmd};
    for w in ["latest", "newest"] { assert!(matches!(parse_commands(w, "potato", "tornado").as_slice(), [Cmd::Nav(n)] if n.end), "{w}"); }
}
