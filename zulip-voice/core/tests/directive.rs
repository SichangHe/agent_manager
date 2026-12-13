//! `[switch: TASK]` lines in agent messages (DESIGN migration step 5, item 9): a trace of the web's `pendingSwitch`/`runSwitch` (app.mjs before 2026-12-13), now the core's.
use voice_core::directive::*;

fn sw(o: &Out) -> Option<(&str, u64)> { o.switch.as_ref().map(|(t, id)| (t.as_str(), *id)) }

#[test]
fn a_directive_fires_when_its_message_was_heard_to_the_end() {
    let mut d = Directives::default();
    assert_eq!(sw(&d.step(Ev::Arrived { id: 5, to: "beta", items: true, read: false, idle: false })), None);
    assert_eq!(d.waits(), Some(5));
    assert_eq!(sw(&d.step(Ev::Ended { id: 4, to: "", was_unread: true })), None);
    let o = d.step(Ev::Ended { id: 5, to: "beta", was_unread: true });
    assert_eq!(sw(&o), Some(("beta", 5)));
    assert_eq!(o.persist, Some(vec![5]));
    assert_eq!(sw(&d.step(Ev::Ended { id: 5, to: "beta", was_unread: true })), None, "at most once ever");
}

#[test]
fn an_unplayed_directive_does_not_fire_at_the_end_of_the_queue() {
    let mut d = Directives::default();
    d.step(Ev::Arrived { id: 5, to: "beta", items: true, read: false, idle: false });
    assert_eq!(sw(&d.step(Ev::Idle { read: false })), None);
    assert_eq!(d.waits(), None, "dropped");
    d.step(Ev::Arrived { id: 6, to: "beta", items: true, read: false, idle: false });
    assert_eq!(sw(&d.step(Ev::Idle { read: true })), Some(("beta", 6)), "heard or read elsewhere: fires");
}

#[test]
fn a_directive_with_nothing_to_hear_fires_at_once_when_idle_else_at_the_end() {
    let mut d = Directives::default();
    assert_eq!(sw(&d.step(Ev::Arrived { id: 7, to: "gamma", items: false, read: false, idle: true })), Some(("gamma", 7)));
    d.step(Ev::Arrived { id: 8, to: "gamma", items: false, read: false, idle: false });
    assert_eq!(sw(&d.step(Ev::Idle { read: false })), Some(("gamma", 8)));
}

#[test]
fn read_acted_or_switched_away_directives_never_fire() {
    let mut d = Directives::default();
    d.step(Ev::Restore(vec![9]));
    d.step(Ev::Arrived { id: 9, to: "beta", items: false, read: false, idle: false });
    assert_eq!(d.waits(), None, "acted before a reload");
    assert_eq!(sw(&d.step(Ev::Arrived { id: 10, to: "beta", items: false, read: true, idle: true })), None, "already read");
    d.step(Ev::Arrived { id: 11, to: "beta", items: true, read: false, idle: false });
    d.step(Ev::Switched);
    assert_eq!(d.waits(), None, "a switch drops it");
    assert_eq!(sw(&d.step(Ev::Ended { id: 11, to: "beta", was_unread: true })), Some(("beta", 11)), "heard later from the backlog: the end of an unread message with a directive fires it");
    assert_eq!(sw(&d.step(Ev::Ended { id: 12, to: "beta", was_unread: false })), None, "a message heard again never fires");
}

#[test]
fn acted_ids_keep_the_newest_400() {
    let mut d = Directives::default();
    let mut last = None;
    for id in 0..450u64 { last = d.step(Ev::Arrived { id, to: "b", items: false, read: false, idle: true }).persist; }
    let p = last.unwrap();
    assert_eq!(p.len(), 400);
    assert_eq!(p[0], 50);
}
