//! A simulated Zulip: 1 main channel, the human and amh's bot, and the calls amh makes.
use crate::{Amh, Event};
use serde_json::{Value, json};
use simrun::*;

pub const HUMAN: u64 = 7;
pub const BOT: u64 = 8;

pub struct Post {
    pub id: u64,
    pub sender: u64,
    pub topic: String,
    pub content: String,
    pub at: u64,
}

#[derive(Default)]
pub struct Zulip {
    pub posts: Vec<Post>,
    n_ids: u64,
    /// IDs go on after those of the run that made the tasks.
    pub first: u64,
    n_queues: u64,
    /// Connections that wait for events after the given post, until the given time.
    polls: Vec<(ConnId, u64)>,
}

fn decode(text: &str) -> String {
    let (mut out, bytes, mut i) = (vec![], text.as_bytes(), 0);
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap_or(b'?'));
                i += 2;
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn shown(post: &Post) -> Value {
    json!({"id": post.id, "sender_id": post.sender, "content": post.content, "display_recipient": "main", "stream_id": 1, "subject": post.topic, "type": "stream",
        "timestamp": EPOCH_S + post.at / S, "sender_email": if post.sender == BOT { "bot@sim.invalid" } else { "human@sim.invalid" }, "sender_full_name": "x", "flags": [], "reactions": []})
}

impl Amh {
    pub fn post(&mut self, sim: &mut Sim, sender: u64, topic: String, content: String) -> u64 {
        self.zulip.n_ids += 1;
        let id = self.zulip.first + self.zulip.n_ids;
        sim.note(&format!("zulip {} posts {id} in {topic}: {:?}", if sender == HUMAN { "human" } else { "bot" }, content.chars().take(150).collect::<String>()));
        self.zulip.posts.push(Post { id, sender, topic, content, at: sim.now() });
        for (conn, after) in std::mem::take(&mut self.zulip.polls) {
            let events = self.events_after(after);
            self.answer(sim, conn, 200, &events, MS);
        }
        id
    }

    fn events_after(&self, after: u64) -> Value {
        let events: Vec<Value> = self.zulip.posts.iter().filter(|post| post.id > after).map(|post| json!({"id": post.id, "type": "message", "message": shown(post)})).collect();
        json!({"result": "success", "msg": "", "events": events})
    }

    pub fn end_poll(&mut self, sim: &mut Sim, conn: ConnId) {
        if let Some(at) = self.zulip.polls.iter().position(|(waiting, _)| *waiting == conn) {
            self.zulip.polls.remove(at);
            self.answer(sim, conn, 200, &json!({"result": "success", "msg": "", "events": [{"id": 1, "type": "heartbeat"}]}), 0);
        }
    }

    /// The answer to a call; `None` when it comes later.
    pub fn zulip_answer(&mut self, sim: &mut Sim, conn: ConnId, method: &str, path: &str, body: &[u8]) -> Option<Value> {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let path = path.strip_prefix("/api/v1/").unwrap_or(path);
        let sent = if method == "GET" { query.to_owned() } else { String::from_utf8_lossy(body).into_owned() };
        let value = |key: &str| sent.split('&').find_map(|pair| pair.split_once('=').filter(|(name, _)| *name == key).map(|(_, value)| decode(value))).unwrap_or_default();
        let ok = |mut value: Value| {
            value["result"] = "success".into();
            value["msg"] = "".into();
            Some(value)
        };
        let parts: Vec<&str> = path.split('/').collect();
        match (method, parts.as_slice()) {
            ("POST", ["messages"]) => {
                let id = self.post(sim, BOT, value("topic"), value("content"));
                ok(json!({"id": id}))
            }
            ("GET", ["messages"]) => {
                let narrow: Value = serde_json::from_str(&value("narrow")).unwrap_or(Value::Null);
                let fits = |post: &Post| narrow.as_array().into_iter().flatten().all(|rule| {
                    let operand = &rule["operand"];
                    let is = |id: u64, name: &str| operand.as_u64() == Some(id) || operand.as_str().is_some_and(|text| text == id.to_string() || text == name);
                    let hit = match rule["operator"].as_str().unwrap_or_default() {
                        "sender" => is(post.sender, if post.sender == BOT { "bot@sim.invalid" } else { "human@sim.invalid" }),
                        "stream" | "channel" => is(1, "main"),
                        "topic" => operand.as_str().is_some_and(|topic| topic.eq_ignore_ascii_case(&post.topic)),
                        "search" => operand.as_str().is_some_and(|words| post.content.contains(words.trim_matches('"'))),
                        _ => true,
                    };
                    hit != (rule["negated"] == true)
                });
                let found: Vec<&Post> = self.zulip.posts.iter().filter(|post| fits(post)).collect();
                let anchor = match value("anchor").as_str() {
                    "newest" => u64::MAX,
                    "oldest" => 0,
                    id => id.parse().unwrap_or(u64::MAX),
                };
                let number = |key: &str| value(key).parse::<usize>().unwrap_or(0);
                let include = value("include_anchor") != "false";
                let split = found.partition_point(|post| post.id < anchor);
                let here = found.get(split).is_some_and(|post| post.id == anchor);
                let mut picked: Vec<Value> = found[split.saturating_sub(number("num_before"))..split].iter().map(|post| shown(post)).collect();
                if here && include {
                    picked.push(shown(found[split]));
                }
                picked.extend(found[split + usize::from(here)..].iter().take(number("num_after")).map(|post| shown(post)));
                ok(json!({"messages": picked, "found_newest": true, "found_oldest": true}))
            }
            (_, ["messages", id]) if id.parse::<u64>().is_ok() => {
                let id: u64 = id.parse().unwrap_or(0);
                let Some(at) = self.zulip.posts.iter().position(|post| post.id == id) else { return Some(json!({"result": "error", "msg": "Invalid message(s)"})) };
                match method {
                    "PATCH" => {
                        if !value("content").is_empty() {
                            self.zulip.posts[at].content = value("content");
                        }
                        ok(json!({}))
                    }
                    "DELETE" => {
                        self.zulip.posts.remove(at);
                        ok(json!({}))
                    }
                    _ => ok(json!({"message": shown(&self.zulip.posts[at]), "raw_content": self.zulip.posts[at].content})),
                }
            }
            ("GET", ["users", "me"]) => ok(json!({"user_id": BOT, "email": "bot@sim.invalid", "full_name": "x"})),
            ("GET", ["users", "me", _, "topics"]) => {
                let mut topics: Vec<(&str, u64)> = vec![];
                for post in self.zulip.posts.iter().rev() {
                    if !topics.iter().any(|(topic, _)| *topic == post.topic) {
                        topics.push((&post.topic, post.id));
                    }
                }
                ok(json!({"topics": topics.iter().map(|(name, id)| json!({"name": name, "max_id": id})).collect::<Vec<_>>()}))
            }
            ("GET", ["streams", _]) => ok(json!({"stream": {"name": "main", "stream_id": 1}})),
            ("POST", ["register"]) => {
                self.zulip.n_queues += 1;
                ok(json!({"queue_id": format!("q{}", self.zulip.n_queues), "last_event_id": self.zulip.first + self.zulip.n_ids}))
            }
            ("GET", ["events"]) => {
                let after = value("last_event_id").parse().unwrap_or(0);
                if self.zulip.posts.iter().any(|post| post.id > after) {
                    return Some(self.events_after(after));
                }
                self.zulip.polls.push((conn, after));
                let at = sim.now() + 50 * S;
                self.plan(sim, at, Event::EndPoll { conn });
                None
            }
            _ => ok(json!({})),
        }
    }
}
