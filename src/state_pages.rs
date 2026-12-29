//! The closed threads that do not fit in the amh-state message (`zulip::publish_state`), in further messages. See docs/internals/zulip.md.
// A page is never edited, since the apps read each once; the relay adds up to 500 characters to the main message.

use crate::shared::GatherExt as _;
use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub const RECORD: &str = "zulip-state-pages";
/// Characters of the main message while `zulip.closed_more` is off, and of a page; Zulip takes 10000.
pub const LIMIT: usize = 9000;
/// Characters of the main message with `zulip.closed_more`: past it, a page is made.
const MAIN_LIMIT: usize = 7000;
/// Room for one more message ID in `more`.
const ID_ROOM: usize = 12;

#[derive(Default)]
pub struct Pages {
    pages: Vec<(u64, Vec<String>)>,
    /// Pages no longer listed, to be deleted once the main message says so.
    pub old: Vec<u64>,
}

pub fn main_text(priorities: &Map<String, Value>, closed: &[String], more: &[u64]) -> String {
    let mut state = json!({"priorities": priorities, "closed": closed});
    if !more.is_empty() {
        state["more"] = json!(more);
    }
    state.to_string()
}

fn size(name: &str) -> usize {
    Value::from(name).to_string().chars().count() + 1
}

impl Pages {
    pub fn load(record: &str) -> Self {
        let state: Value = serde_json::from_str(record).unwrap_or_default();
        let list = |name: &str| state[name].as_array().cloned().unwrap_or_default();
        Self {
            pages: list("pages").iter().filter_map(|page| serde_json::from_value(page.clone()).ok()).gather(),
            old: list("old").iter().filter_map(Value::as_u64).gather(),
        }
    }

    /// Empty while there is nothing to remember.
    pub fn save(&self) -> String {
        if self.pages.is_empty() && self.old.is_empty() {
            return String::new();
        }
        json!({"pages": self.pages, "old": self.old}).to_string()
    }

    pub fn ids(&self) -> Vec<u64> {
        self.pages.iter().map(|page| page.0).gather()
    }

    pub fn add(&mut self, id: u64, names: Vec<String>) {
        self.pages.push((id, names));
    }

    pub fn retire_all(&mut self) {
        let ids = self.ids();
        self.old.extend_from_slice(&ids);
        self.pages.clear();
    }

    /// Leave in `closed` what the main message lists itself; returns the pages to post. A page with a name that is open again is retired.
    pub fn plan(&mut self, priorities: &Map<String, Value>, closed: &mut Vec<String>) -> Vec<Vec<String>> {
        let all: HashSet<&str> = closed.iter().map(String::as_str).gather();
        let (kept, stale): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pages).into_iter().partition(|page| page.1.iter().all(|name| all.contains(name.as_str())));
        self.pages = kept;
        let stale: Vec<u64> = stale.into_iter().map(|page| page.0).gather();
        self.old.extend_from_slice(&stale);
        let paged: HashSet<&str> = self.pages.iter().flat_map(|page| page.1.iter().map(String::as_str)).gather();
        closed.retain(|name| !paged.contains(name.as_str()));
        let mut new: Vec<Vec<String>> = Vec::new();
        let ids = self.ids();
        while !closed.is_empty() && main_text(priorities, closed, &ids).chars().count() + 10 + ID_ROOM * new.len() > MAIN_LIMIT {
            let mut room = LIMIT - json!({"closed_more": []}).to_string().len();
            let mut page = Vec::new();
            while let Some(name) = closed.pop_if(|name| size(name) <= room) {
                room -= size(&name);
                page.push(name);
            }
            if page.is_empty() {
                break;
            }
            new.push(page);
        }
        new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(range: std::ops::Range<usize>) -> Vec<String> {
        range.map(|n| format!("some_closed_task_{n:04}")).gather()
    }

    /// One pass as `publish_state` makes it: the main message, and all closed names a reader finds.
    fn pass(pages: &mut Pages, next: &mut u64, closed: &[String]) -> (String, usize) {
        let mut stay = closed.to_vec();
        let new = pages.plan(&Map::new(), &mut stay);
        let posted = new.len();
        for page in new {
            assert!(json!({"closed_more": page}).to_string().chars().count() <= LIMIT);
            *next += 1;
            pages.add(*next, page);
        }
        let text = main_text(&Map::new(), &stay, &pages.ids());
        assert!(text.chars().count() <= MAIN_LIMIT, "{}", text.len());
        let mut read: Vec<String> = pages.pages.iter().flat_map(|page| page.1.clone()).chain(stay).gather();
        read.sort();
        assert_eq!(read, closed);
        (text, posted)
    }

    #[test]
    fn closed_names_overflow_into_pages_that_stay_until_a_name_opens_again() {
        let (mut pages, mut next) = (Pages::default(), 0);
        let (text, posted) = pass(&mut pages, &mut next, &names(0..100));
        assert_eq!((posted, text.contains("more")), (0, false));
        assert_eq!(pages.save(), "");
        assert_eq!(pass(&mut pages, &mut next, &names(0..1500)).1, 4);
        // The next pass, also after a restart, posts nothing.
        let mut pages = Pages::load(&pages.save());
        assert_eq!(pass(&mut pages, &mut next, &names(0..1501)).1, 0);
        assert_eq!(pages.old, [0; 0]);
        // One name open again: only its page is retired.
        let first = pages.ids()[0];
        let opened = pages.pages[0].1[5].clone();
        let mut closed = names(0..1501);
        closed.retain(|name| *name != opened);
        assert!(pass(&mut pages, &mut next, &closed).1 <= 1);
        assert_eq!(pages.old, [first]);
        assert!(!pages.ids().contains(&first));
        pages.retire_all();
        assert_eq!((pages.ids().len(), pages.old.len()), (0, 5));
    }
}
