//! Hand-offs of the human's Zulip posts to the machine that reads its own threads, checked so none is lost.
// 🧑 "find out why the machine main managers' threads lose their messages, and stop it"
// Cause: the main machine left a post in another machine's thread to that machine and moved on; when that machine's watcher was down, nobody took it in.
// Now the taking machine reacts to the post with `PICKED`, and the main machine passes on any post left over `WAIT_S` without one to its own main manager.

use crate::settings;
type Settings = std::collections::BTreeMap<String, String>;
use crate::store::Store;

/// The reaction a machine adds to the human's post it took in from its own thread.
pub const PICKED: &str = "check";
/// How long the main machine waits for the reaction before taking the post itself.
pub const WAIT_S: i64 = 15 * 60;
/// Hand-offs older than this are dropped unchecked (the post is too old to pass on usefully).
const GIVE_UP_S: i64 = 24 * 3600;
const RECORD: &str = "amh-handoffs.txt";

/// One hand-off: the post's ID, its thread's tag, and when it was left (Unix seconds).
#[derive(Debug, Clone, PartialEq)]
pub struct Handoff {
    pub id: u64,
    pub tag: String,
    pub at: i64,
}

pub fn parse(text: &str) -> Vec<Handoff> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            Some(Handoff {
                id: parts.next()?.parse().ok()?,
                at: parts.next()?.parse().ok()?,
                tag: parts.next()?.to_owned(),
            })
        })
        .collect()
}

pub fn render(handoffs: &[Handoff]) -> String {
    handoffs.iter().map(|h| format!("{} {} {}\n", h.id, h.at, h.tag)).collect()
}

/// Remember that post `id` in thread `tag` was left to its machine at `now`.
pub fn left(store: &Store, id: u64, tag: &str, now: i64) -> Result<(), String> {
    let mut all = parse(&store.record(RECORD)?);
    if !all.iter().any(|h| h.id == id) {
        all.push(Handoff { id, tag: tag.to_owned(), at: now });
    }
    store.set_record(RECORD, &render(&all))
}

/// What to do with a hand-off at `now`, given whether its post carries a machine's `PICKED` reaction (`picked`, None when not yet asked).
#[derive(Debug, PartialEq)]
pub enum Verdict {
    Wait,
    Done,
    TakeOver,
    GiveUp,
}

pub fn verdict(handoff: &Handoff, now: i64, picked: Option<bool>) -> Verdict {
    let age = now - handoff.at;
    match picked {
        Some(true) => Verdict::Done,
        _ if age >= GIVE_UP_S => Verdict::GiveUp,
        _ if age < WAIT_S => Verdict::Wait,
        None => Verdict::Wait,
        Some(false) => Verdict::TakeOver,
    }
}

/// Whether Zulip message `message` (with `reactions`) has a `PICKED` reaction from someone other than the human.
pub fn picked(message: &serde_json::Value, human_id: &str) -> bool {
    message["reactions"].as_array().is_some_and(|all| {
        all.iter().any(|r| r["emoji_name"] == PICKED && r["user_id"].to_string() != human_id)
    })
}

/// Mark the human's post `id` as taken in by this machine (best effort).
pub fn mark_picked(settings: &Settings, id: u64) {
    if let Err(error) = crate::zulip::api(
        settings,
        "POST",
        &format!("messages/{id}/reactions"),
        &[("emoji_name", PICKED.to_owned())],
    ) && !error.contains("already")
    {
        crate::watch::log_line(&format!("Zulip {id}: marking it taken in failed: {error}"));
    }
}

/// On the main machine: pass on to this machine's main manager every post left to another machine that nobody took in within `WAIT_S`.
pub fn check(settings: &Settings, store: &Store, now: i64) -> Result<(), String> {
    let all = parse(&store.record(RECORD)?);
    if all.is_empty() {
        return Ok(());
    }
    let human = settings::get(settings, "zulip.human_id").to_owned();
    let mut keep = Vec::new();
    for handoff in all {
        let message = match verdict(&handoff, now, None) {
            Verdict::Wait => {
                keep.push(handoff);
                continue;
            }
            Verdict::GiveUp => {
                crate::watch::log_line(&format!("Zulip {} -> {}: hand-off unconfirmed after 24 h; dropped", handoff.id, handoff.tag));
                continue;
            }
            _ => match crate::zulip::api(settings, "GET", &format!("messages/{}", handoff.id), &[]) {
                Ok(found) => found["message"].clone(),
                Err(error) => {
                    crate::watch::log_line(&format!("Zulip {}: hand-off check failed, retried: {error}", handoff.id));
                    keep.push(handoff);
                    continue;
                }
            },
        };
        match verdict(&handoff, now, Some(picked(&message, &human))) {
            Verdict::Done => {}
            Verdict::TakeOver => {
                let manager = settings::get(settings, "main_manager");
                let body = message["content"].as_str().unwrap_or_default();
                let text = crate::work::envelope(
                    "amh",
                    &format!(
                        "The human's post {} in thread {} was left to the machine that runs it, which did not take it in within 15 min (its watcher may be down). Please handle it or pass it on; it may arrive twice if that machine comes back. The post (verbatim):\n{body}",
                        handoff.id, handoff.tag
                    ),
                );
                match crate::omnigent::send(settings, manager, &text) {
                    Ok(()) => crate::watch::log_line(&format!("Zulip {} -> {}: not taken in within 15 min; passed to this machine's main manager", handoff.id, handoff.tag)),
                    Err(error) => {
                        crate::watch::log_line(&format!("Zulip {}: passing the unclaimed post on failed, retried: {error}", handoff.id));
                        keep.push(handoff);
                    }
                }
            }
            _ => keep.push(handoff),
        }
    }
    store.set_record(RECORD, &render(&keep))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_post_nobody_took_in_is_taken_over_after_the_wait() {
        let h = Handoff { id: 7, tag: "mac_main_manager".into(), at: 1000 };
        assert_eq!(parse(&render(std::slice::from_ref(&h))), vec![h.clone()]);
        assert_eq!(verdict(&h, 1000 + WAIT_S - 1, None), Verdict::Wait);
        assert_eq!(verdict(&h, 1000 + WAIT_S, None), Verdict::Wait);
        assert_eq!(verdict(&h, 1000 + WAIT_S, Some(false)), Verdict::TakeOver);
        assert_eq!(verdict(&h, 1000 + WAIT_S, Some(true)), Verdict::Done);
        assert_eq!(verdict(&h, 1000 + GIVE_UP_S, Some(false)), Verdict::GiveUp);
        let human = "1212497";
        let by = |user: u64| serde_json::json!({"reactions": [{"emoji_name": PICKED, "user_id": user}]});
        assert!(picked(&by(1248144), human));
        assert!(!picked(&by(1212497), human), "the human's own check mark is not a machine's");
        assert!(!picked(&serde_json::json!({"reactions": []}), human));
    }
}
