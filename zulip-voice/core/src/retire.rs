//! Which threads are recent. 🧑 2026-12-25 "some old sessions are not retired. I think, we should have two separate lists": the recent list is what a shell shows and what the voice commands
//! switch among; the full list is one tap (or a name) away. A thread is old when its newest message is older than `RECENT_DAYS`; an unread thread and the one shown are never left out (`rank_threads`).
//! Zulip lists threads with the id of their newest message, not its time. Ids grow with time, so one id parts old from recent: it is found by asking for the time of a few messages (a binary search).

pub const RECENT_DAYS: u64 = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// Ask the server when message `id` was sent (or the first one after it), then call again with the answer.
    Ask(u64),
    /// Threads whose newest message id is below this are old.
    Before(u64),
}

/// `ids`: the newest message id of each thread; `known`: the answers so far (`None`: no time to be had for that id); `now_s`: seconds, as the messages' times.
pub fn next(ids: &[u64], known: &[(u64, Option<u64>)], now_s: u64) -> Next {
    let old = |t: u64| t < now_s.saturating_sub(RECENT_DAYS * 86_400);
    let lo = known.iter().filter(|k| k.1.is_some_and(old)).map(|k| k.0).max().unwrap_or(0);
    let hi = known.iter().filter(|k| k.0 > lo && k.1.is_some_and(|t| !old(t))).map(|k| k.0).min().unwrap_or(u64::MAX);
    let mut left: Vec<u64> = ids.iter().copied().filter(|i| *i > lo && *i < hi && !known.iter().any(|k| k.0 == *i)).collect();
    left.sort_unstable(); left.dedup();
    if left.is_empty() { Next::Before(if lo == 0 { 0 } else { lo + 1 }) } else { Next::Ask(left[left.len() / 2]) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_the_border_in_few_questions() {
        let now = 100 * 86_400;
        for n_old in [0usize, 1, 7, 150, 299, 300] {
            let ids: Vec<u64> = (1..=300).map(|i| i * 10).collect();
            let time = |id: u64| if id <= n_old as u64 * 10 { now - 4 * 86_400 } else { now - 2 * 86_400 };
            let mut known = vec![];
            let before = loop { match next(&ids, &known, now) { Next::Ask(id) => { assert!(ids.contains(&id)); known.push((id, Some(time(id)))); } Next::Before(b) => break b } };
            assert!(known.len() <= 9, "{} questions", known.len());
            assert_eq!(ids.iter().filter(|i| **i < before).count(), n_old);
        }
        assert_eq!(next(&[], &[], now), Next::Before(0));
        // no answer for any id: nothing is old, and it ends
        assert_eq!(next(&[5], &[(5, None)], now), Next::Before(0));
    }
}
