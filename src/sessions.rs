//! The main watcher's human-only Zulip session commands.
use crate::shared::{GatherExt as _};
use crate::{agents, mail, omnigent, replies, settings, store::Store, work, zulip};
use serde_json::{Value, json};
use std::{
    cell::RefCell, collections::BTreeMap, fs, os::unix::fs::DirBuilderExt, thread,
};

type Settings = BTreeMap<String, String>;
const PENDING: &str = "zulip-session-jobs";

thread_local! {
    static ACTIVE: RefCell<BTreeMap<u64, thread::JoinHandle<()>>> = const { RefCell::new(BTreeMap::new()) };
}

// A message starting with a keyword opens an agent session or a chat session.
fn opening(text: &str) -> Option<(&'static str, &str)> {
    let text = text.trim_start();
    let rest = text
        .split_once(char::is_whitespace)
        .filter(|(w, _)| w.eq_ignore_ascii_case("new"))?
        .1
        .trim_start();
    let delimiter = |c: char| c.is_whitespace() || ":,.!?，。：".contains(c);
    let (kind, prompt) = rest.split_at(rest.find(delimiter).unwrap_or(rest.len()));
    let kind = ["chat", "agent"]
        .into_iter()
        .find(|k| kind.eq_ignore_ascii_case(k))?;
    Some((kind, prompt.trim_start_matches(delimiter).trim_end()))
}

/// Which chatbot, model and thinking effort a `new chat` topic uses; empty `model` or `effort`: the site's default.
// The human can choose the chatbot and the thinking effort of a new chat.
#[derive(Clone, Debug, Default, PartialEq)]
struct Choice {
    tool: String,
    model: String,
    effort: String,
}

const OFFERS: &str = "chat-offers";

/// What the chatbots offer now, as the chat program's `models` command lists it: names of models and efforts come from there, none is built in.
// The choices shown must be what each chatbot really offers.
#[derive(Default)]
struct Offers(Vec<Offer>);

struct Offer {
    tool: String,
    /// One word each, as `ask --model` takes them; a model that has only a number has none.
    models: Vec<String>,
    efforts: Vec<String>,
}

impl Offers {
    /// The list of now; when the search program fails, the last one it gave.
    fn load(settings: &Settings, store: &Store) -> Self {
        let said = settings::command(settings, "search.command").and_then(|mut search| search.arg("models").output().map_err(|e| e.to_string()));
        let now = said.ok().filter(|out| out.status.success()).map(|out| String::from_utf8_lossy(&out.stdout).into_owned()).unwrap_or_default();
        let found = Self::parse(&now);
        let last = store.record(OFFERS).unwrap_or_default();
        if found.0.is_empty() {
            return Self::parse(&last);
        }
        if now != last {
            let _ = store.set_record(OFFERS, &now);
        }
        found
    }

    fn parse(json: &str) -> Self {
        let Ok(Value::Object(all)) = serde_json::from_str(json) else {
            return Self::default();
        };
        let mut offers = Vec::new();
        for (tool, its) in &all {
            let texts = |key: &str| -> Vec<&str> { its[key].as_array().into_iter().flatten().filter_map(Value::as_str).gather() };
            let efforts: Vec<String> = texts("efforts").into_iter().map(str::to_owned).gather();
            let mut models: Vec<String> = Vec::new();
            // A chatbot without efforts (Perplexity) lets nobody choose its model either.
            if !efforts.is_empty() {
                let aliases = its["aliases"].as_object().into_iter().flat_map(|names| names.keys().map(String::as_str));
                for word in texts("models").into_iter().chain(aliases).flat_map(|name| name.split([' ', '-'])) {
                    let known = word.eq_ignore_ascii_case("gpt") || models.iter().any(|m| m.eq_ignore_ascii_case(word));
                    if !known && word.starts_with(char::is_alphabetic) {
                        models.push(word[..1].to_uppercase() + &word[1..]);
                    }
                }
            }
            offers.push(Offer { tool: tool.clone(), models, efforts });
        }
        Self(offers)
    }

    fn of(&self, tool: &str) -> Option<&Offer> {
        self.0.iter().find(|offer| offer.tool == tool)
    }

    /// The offered name that `word` is, of a model or an effort.
    fn named<'a>(&'a self, word: &str, names: impl Fn(&'a Offer) -> &'a [String]) -> Option<String> {
        self.0.iter().flat_map(names).find(|name| name.eq_ignore_ascii_case(word)).cloned()
    }

    /// The chatbot meant by a model or effort alone: `current` when it offers that, else one that does.
    fn owner(&self, choice: &Choice, current: &str) -> String {
        let has = |offer: &Offer, effort_too: bool| {
            (choice.model.is_empty() || offer.models.contains(&choice.model)) && (!effort_too || choice.effort.is_empty() || offer.efforts.contains(&choice.effort))
        };
        let current_first = || self.of(current).into_iter().chain(&self.0);
        let found = current_first().find(|offer| has(offer, true)).or_else(|| current_first().find(|offer| has(offer, false)));
        found.map_or("chatgpt", |offer| &offer.tool).to_owned()
    }

    /// How to change `choice`, its own chatbot's options first.
    fn how_to_choose(&self, choice: &Choice) -> String {
        let mut lines = String::new();
        for offer in self.of(&choice.tool).into_iter().chain(self.0.iter().filter(|offer| offer.tool != choice.tool)) {
            let options: Vec<String> = [("model", &offer.models), ("effort", &offer.efforts)]
                .into_iter()
                .filter(|(_, names)| !names.is_empty())
                .map(|(kind, names)| format!("{kind} {}", names.join(", ").to_lowercase()))
                .gather();
            let its = if options.is_empty() { "nothing to choose".to_owned() } else { options.join("; ") };
            lines += &format!("\n- {}: {its}", name_of(&offer.tool));
        }
        let example = self.of(&choice.tool).and_then(|offer| Some(format!("{}, {}", offer.models.last()?, offer.efforts.last()?).to_lowercase()));
        let example = example.map(|words| format!("`use {words}`, or ")).unwrap_or_default();
        let other = if choice.tool == "chatgpt" { "gemini" } else { "chatgpt" };
        let list = if lines.is_empty() { String::new() } else { format!(" You can name:\n{lines}") };
        format!("To change it, write or say {example}`use {other}`, alone or before a question and a colon.{list}")
    }
}

fn name_of(tool: &str) -> &'static str {
    match tool {
        "gemini" => "Gemini",
        "perplexity" => "Perplexity",
        _ => "ChatGPT",
    }
}

/// The chatbot of a new chat that names none: the user's setting, which the search program keeps.
// The default chatbot is a user setting of the chat program.
fn default_tool(settings: &Settings) -> String {
    let said = settings::command(settings, "search.command").and_then(|mut search| search.arg("default-tool").output().map_err(|e| e.to_string()));
    known_tool(&said.map(|out| String::from_utf8_lossy(&out.stdout).into_owned()).unwrap_or_default())
}

fn known_tool(said: &str) -> String {
    let said = said.trim();
    if ["chatgpt", "gemini", "perplexity"].contains(&said) { said.to_owned() } else { "gemini".to_owned() }
}

impl Choice {
    /// The words of `text` as a choice, or `None` when any word is something else (then the text is a question).
    fn parse(text: &str, offers: &Offers) -> Option<Self> {
        let text = text.to_lowercase();
        let words: Vec<&str> = text
            .split(|c: char| c.is_whitespace() || c == '-')
            .filter(|w| !w.is_empty())
            .gather();
        let mut found = Self::default();
        let mut i = 0;
        while i < words.len() {
            match words[i] {
                "extra" | "very" if words.get(i + 1) == Some(&"high") => {
                    found.effort = "Extra High".into();
                    i += 1;
                }
                "chat" if words.get(i + 1) == Some(&"gpt") => {
                    found.tool = "chatgpt".into();
                    i += 1;
                }
                w @ ("chatgpt" | "gemini" | "perplexity") => found.tool = w.into(),
                "soul" | "sole" => found.model = "Sol".into(),
                "with" | "use" | "using" | "on" | "and" | "gpt" | "effort" | "thinking" | "model" => {}
                w if w.starts_with(|c: char| c.is_ascii_digit()) && w.chars().all(|c| c.is_ascii_digit() || c == '.') => {}
                w => {
                    if let Some(effort) = offers.named(w, |offer| &offer.efforts) {
                        found.effort = effort;
                    } else {
                        found.model = offers.named(w, |offer| &offer.models)?;
                    }
                }
            }
            i += 1;
        }
        (found != Self::default()).then_some(found)
    }

    /// Split a choice off the start of `text`: every leading part, up to a `:`, `,`, full stop or line end, that holds only choice words.
    fn split<'a>(text: &'a str, offers: &Offers) -> (Option<Self>, &'a str) {
        let (mut rest, mut choice) = (text.trim(), None::<Self>);
        while !rest.is_empty() {
            // The dot in "6.3" ends nothing.
            let end = rest.char_indices().find(|&(i, c)| {
                ":,，。：\n".contains(c) || (c == '.' && rest[i + 1..].chars().next().is_none_or(char::is_whitespace))
            });
            let (head, tail) = end.map_or((rest, ""), |(i, c)| (&rest[..i], &rest[i + c.len_utf8()..]));
            let Some(found) = Self::parse(head, offers) else { break };
            choice = Some(choice.unwrap_or_default().merged(found));
            rest = tail.trim_start();
        }
        (choice, rest)
    }

    /// Two parts of one choice; the later wins.
    fn merged(self, later: Self) -> Self {
        let pick = |a: String, b: String| if b.is_empty() { a } else { b };
        Self { tool: pick(self.tool, later.tool), model: pick(self.model, later.model), effort: pick(self.effort, later.effort) }
    }

    /// What a new chat uses: the chatbot `default`, unless another is named, or a model or effort that only another has.
    fn opened(self, default: impl FnOnce() -> String, offers: &Offers) -> Self {
        let tool = if self.tool.is_empty() { default() } else { self.tool.clone() };
        Self { tool, ..Self::default() }.with(&self, offers)
    }

    /// This choice with what `new` names changed; another chatbot drops the model and effort of the old one.
    fn with(&self, new: &Self, offers: &Offers) -> Self {
        let tool = if !new.tool.is_empty() {
            new.tool.clone()
        } else if *new == Self::default() {
            self.tool.clone()
        } else {
            offers.owner(new, &self.tool)
        };
        let mut out = if tool == self.tool { self.clone() } else { Self { tool, ..Self::default() } };
        if !new.model.is_empty() {
            out.model.clone_from(&new.model);
        }
        if !new.effort.is_empty() {
            out.effort.clone_from(&new.effort);
        }
        out.settled(offers)
    }

    /// Without what its chatbot does not offer; an effort of another chatbot becomes the nearest one. ChatGPT is at Instant unless named.
    fn settled(mut self, offers: &Offers) -> Self {
        if let Some(offer) = offers.of(&self.tool) {
            if !offer.models.contains(&self.model) {
                self.model.clear();
            }
            if !self.effort.is_empty() && !offer.efforts.contains(&self.effort) {
                let nearest = if ["Instant", "Low"].contains(&self.effort.as_str()) { offer.efforts.first() } else { offer.efforts.last() };
                self.effort = nearest.cloned().unwrap_or_default();
            }
        }
        if self.tool == "chatgpt" && self.effort.is_empty() {
            self.effort = "Instant".into();
        }
        self
    }

    /// ChatGPT at Instant: when Gemini is paused, and for chats that stored no choice.
    fn chatgpt() -> Self {
        Self { tool: "chatgpt".into(), effort: "Instant".into(), ..Self::default() }
    }

    fn name(&self) -> &'static str {
        name_of(&self.tool)
    }

    /// "ChatGPT (Sol, High)".
    fn label(&self) -> String {
        let parts: Vec<&str> = [self.model.as_str(), self.effort.as_str()].into_iter().filter(|p| !p.is_empty()).gather();
        if parts.is_empty() { self.name().to_owned() } else { format!("{} ({})", self.name(), parts.join(", ")) }
    }

    fn json(&self) -> Value {
        json!({"tool": self.tool, "model": self.model, "effort": self.effort})
    }

    fn from_json(value: &Value) -> Self {
        let text = |key: &str| value[key].as_str().unwrap_or("").to_owned();
        Self { tool: text("tool"), model: text("model"), effort: text("effort") }
    }

    /// The choice stored for `topic`.
    fn load(store: &Store, topic: &str) -> Result<Self, String> {
        let stored = Self::from_json(&serde_json::from_str(&store.record(&format!("choice-{topic}"))?).unwrap_or_default());
        Ok(if stored.tool.is_empty() { Self::chatgpt() } else { stored })
    }
}

/// In an open chat, a message that starts with "use" or "switch to" and names a choice changes it.
fn change(text: &str, offers: impl FnOnce() -> Offers) -> (Option<Choice>, &str) {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    match ["use ", "switch to "].iter().find(|p| lower.starts_with(**p)) {
        Some(prefix) => match Choice::split(&text[prefix.len()..], &offers()) {
            (None, _) => (None, text),
            found => found,
        },
        None => (None, text),
    }
}

fn jobs(store: &Store) -> Result<BTreeMap<u64, Value>, String> {
    let raw = store.record(PENDING)?;
    if raw.is_empty() {
        return Ok(BTreeMap::new());
    }
    serde_json::from_str(&raw).map_err(|e| e.to_string())
}

fn save(store: &Store, pending: &BTreeMap<u64, Value>) -> Result<(), String> {
    store.set_record(
        PENDING,
        &serde_json::to_string(pending).map_err(|e| e.to_string())?,
    )
}

pub fn accept(
    settings: &Settings,
    store: &Store,
    message: &Value,
    main: bool,
) -> Result<bool, String> {
    let matches_id = |field: &str, key: &str| {
        message[field]
            .as_u64()
            .is_some_and(|id| Some(id) == settings::get(settings, key).parse().ok())
    };
    if !matches_id("sender_id", "zulip.human_id") || !matches_id("stream_id", "zulip.stream_id") {
        return Ok(false);
    }
    let id = message["id"].as_u64().ok_or("missing message ID")?;
    let source = message["subject"].as_str().ok_or("missing topic")?;
    let text = zulip::own_text(message["content"].as_str().ok_or("missing content")?);
    if !main {
        return Ok(opening(&text).is_some());
    }
    let (topic, (choice, prompt), new) = if let Some((kind, prompt)) = opening(&text) {
        let split = if kind == "chat" { Choice::split(prompt, &Offers::load(settings, store)) } else { (None, prompt) };
        (format!("{kind}_{id}"), split, true)
    } else if source
        .strip_prefix("chat_")
        .is_some_and(|s| s.parse::<u64>().is_ok())
        && store.record(&format!("open-{source}"))? == "yes"
    {
        // The user can ask whether the session is working.
        if crate::decide::status_order(&text) {
            send(settings, store, source, &chat_status(store, source, replies::now_s())?)?;
            return Ok(true);
        }
        (source.to_owned(), change(&text, || Offers::load(settings, store)), false)
    } else {
        return Ok(false);
    };
    let mut pending = jobs(store)?;
    pending
        .entry(id)
        .or_insert_with(|| json!({"source":source,"topic":topic,"prompt":prompt,"new":new,"choice":choice.map(|c| c.json())}));
    save(store, &pending)?;
    Ok(true)
}

/// Only the intake thread writes the queue. Run independent topics concurrently, each in message order.
pub fn dispatch(settings: &Settings, store: &Store) -> Result<(), String> {
    let mut pending = jobs(store)?;
    let mut changed = false;
    for (&id, job) in &mut pending {
        if ACTIVE.with_borrow(|active| active.get(&id).is_some_and(|h| !h.is_finished())) {
            continue;
        }
        if job["started"] == true {
            if ACTIVE
                .with_borrow_mut(|active| active.remove(&id))
                .is_none_or(|h| h.join().is_err())
            {
                send(
                    settings,
                    store,
                    job["source"].as_str().ok_or("missing source")?,
                    "Session interrupted. Check the topic before trying again.",
                )?;
            }
            *job = Value::Null;
            changed = true;
        }
    }
    if changed {
        pending.retain(|_, v| !v.is_null());
        save(store, &pending)?;
    }
    let mut seen = std::collections::BTreeSet::new();
    for (&id, job) in &pending {
        let topic = job["topic"].as_str().ok_or("missing topic")?;
        if !seen.insert(topic.to_owned()) || job["started"] == true {
            continue;
        }
        let settings = settings.clone();
        let job = job.clone();
        pending.get_mut(&id).ok_or("missing job")?["started"] = true.into();
        save(store, &pending)?;
        let handle = thread::spawn(move || {
            let store = Store::new(&settings);
            if let Err(e) = run(&settings, &store, id, &job) {
                eprintln!("Zulip session {id}: {e}");
                if let Some(source) = job["source"].as_str() {
                    let _ = send(
                        &settings,
                        &store,
                        source,
                        "The session request failed. No automatic resubmission. Please check the topic.",
                    );
                }
            }
        });
        ACTIVE.with_borrow_mut(|active| active.insert(id, handle));
        break;
    }
    Ok(())
}

fn set_state(store: &Store, topic: &str, state: &str) -> Result<(), String> {
    store.set_record(&format!("state-{topic}"), state)
}

/// The first failure code the chat program printed before falling back to Codex.
fn failed_code(stderr: &str) -> String {
    stderr
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|event| {
            (event["ok"] == false && event["condition"]["category"] != "fallback").then(|| event["condition"]["code"].as_str().map(str::to_owned)).flatten()
        })
        .unwrap_or_else(|| "unknown failure".to_owned())
}

/// What the chat in `topic` is doing, for the status keyword. Pure apart from reading its record.
fn chat_status(store: &Store, topic: &str, now: i64) -> Result<String, String> {
    Ok(status_line(&store.record(&format!("state-{topic}"))?, now))
}

fn status_line(state: &str, now: i64) -> String {
    let mut parts = state.splitn(3, ' ');
    let (kind, at, rest) = (parts.next().unwrap_or(""), parts.next().and_then(|at| at.parse::<i64>().ok()), parts.next().unwrap_or(""));
    let ago = at.map(|at| crate::decide::ago(at, now, false)).unwrap_or_default();
    match kind {
        "running" => format!("Running: asking {} in this machine's browser, started {ago} ago.", if rest.is_empty() { "ChatGPT" } else { rest }),
        "answered" => format!("Idle: the last answer was posted {ago} ago."),
        "failed" => format!("Failed {ago} ago: {rest}"),
        _ => "Idle: no question asked yet.".to_owned(),
    }
}

fn send(settings: &Settings, store: &Store, topic: &str, text: &str) -> Result<(), String> {
    zulip::send(
        settings,
        &store.state_dir,
        topic,
        "",
        text,
        mail::WATCHER,
        &[],
    )
    .map(|_| ())
}

fn run(settings: &Settings, store: &Store, id: u64, job: &Value) -> Result<(), String> {
    let topic = job["topic"].as_str().ok_or("missing topic")?;
    let source = job["source"].as_str().ok_or("missing source")?;
    let prompt = job["prompt"].as_str().ok_or("missing prompt")?;
    if topic.starts_with("agent_") {
        let name = format!("{topic}.md");
        agents::check_name(&name)?;
        if store.contains(&name)? {
            return Err("task name in use".into());
        }
        let since = replies::now_s();
        let home = std::env::var("HOME").map_err(|e| e.to_string())?;
        let goal = if prompt.is_empty() {
            "Tell me you are ready and wait for my request."
        } else {
            prompt
        };
        let request =
            format!("<human_instruction source=\"zulip:{id}\">\n{goal}\n</human_instruction>");
        let manager = settings::get(settings, "main_manager");
        let tool =
            if crate::claude_first::allowed(settings, &store.state_dir, "codex", false, false) {
                crate::fallback::default_tool(settings, "codex")
            } else {
                work::default_tool(settings, false)?
            };
        let (model, effort) = omnigent::launch_default(settings, tool, false)?;
        let start = agents::Start {
            name: &name,
            over: None,
            workdir: &home,
            fields: &work::start_fields(manager, false),
            tool,
            model: &model,
            effort: &effort,
            guide: work::guide(false, false),
            request: &request,
            record: &request,
        };
        let address = loop {
            match agents::start_agent(settings, store, &start) {
                Err(e) if e.ends_with(omnigent::NO_SLOT) && replies::now_s() - since < 1800 => {
                    thread::sleep(std::time::Duration::from_secs(10))
                }
                result => break result?,
            }
        };
        replies::expect(&store.state_dir, &address, since)?;
        return send(
            settings,
            store,
            source,
            &format!("Agent started.\n\n[switch: {topic}]"),
        );
    }
    let offers = if job["new"] == true || !job["choice"].is_null() { Offers::load(settings, store) } else { Offers::default() };
    if job["new"] == true {
        // Stored, so that an open chat keeps its chatbot when the setting changes.
        let choice = Choice::from_json(&job["choice"]).opened(|| default_tool(settings), &offers);
        store.set_record(&format!("choice-{topic}"), &choice.json().to_string())?;
    } else if !job["choice"].is_null() {
        let choice = Choice::load(store, topic)?.with(&Choice::from_json(&job["choice"]), &offers);
        store.set_record(&format!("choice-{topic}"), &choice.json().to_string())?;
        send(settings, store, topic, &format!("Now using {}.", choice.label()))?;
    }
    let choice = Choice::load(store, topic)?;
    if job["new"] == true {
        store.set_record(&format!("open-{topic}"), "yes")?;
        send(settings, store, topic, &format!("Reply here to chat with {}. {}", choice.label(), offers.how_to_choose(&choice)))?;
        send(
            settings,
            store,
            source,
            &format!("Chat opened.\n\n[switch: {topic}]"),
        )?;
    }
    if prompt.is_empty() {
        return Ok(());
    }
    let history = format!("history-{topic}");
    set_state(store, topic, &format!("running {} {}", replies::now_s(), choice.label()))?;
    let (answer, notice) = match ask(settings, store, id, &choice, &store.record(&history)?, prompt) {
        Ok(found) => found,
        Err(error) => {
            set_state(store, topic, &format!("failed {} {error}", replies::now_s()))?;
            return Err(error);
        }
    };
    set_state(store, topic, &format!("answered {}", replies::now_s()))?;
    store.append_record(
        &history,
        &format!("{}\n", json!({"user":prompt,"assistant":answer})),
    )?;
    let answer = answer.replace("[switch:", "[switch :");
    // Another chatbot than the chosen one answered: say so first.
    let answer = if notice.is_empty() { answer } else { format!("{notice}\n\n{answer}") };
    let mut rest = answer.as_str();
    while !rest.is_empty() {
        let limit = rest.floor_char_boundary(9500.min(rest.len()));
        let end = if limit == rest.len() {
            limit
        } else {
            rest[..limit]
                .rfind(char::is_whitespace)
                .filter(|&i| i > 0)
                .unwrap_or(limit)
        };
        send(settings, store, topic, &rest[..end])?;
        rest = rest[end..].trim_start();
    }
    Ok(())
}

/// What to do after the chat program's `ask` ended without an answer.
#[derive(Debug, PartialEq)]
enum Next {
    /// Still running: collect the answer with this handle.
    Resume(String),
    /// Google blocks Gemini, or its queue is full; asking again makes it worse.
    AskChatGpt,
    Fail,
}

fn next(tool: &str, code: Option<i32>, stderr: &str) -> Next {
    let handle = |key: &str| {
        stderr
            .lines()
            .find_map(|line| serde_json::from_str::<Value>(line).ok()?[key].as_str().map(str::to_owned))
            .map_or(Next::Fail, Next::Resume)
    };
    match (tool, code) {
        ("chatgpt", Some(75)) => handle("resume_handle"),
        ("gemini" | "perplexity", Some(4)) => handle("handle"),
        ("gemini", Some(5)) => Next::AskChatGpt,
        _ => Next::Fail,
    }
}

/// Stands before each question of a chat. The chat program puts instructions of its own first, which may ask for notes in the form that agents read.
const SPOKEN: &str = "Your answer is read aloud to a person as well as shown. Write complete, plain sentences in short paragraphs, as you would explain it when talking; no note fragments. Use a list, a table or code only where the person asks for it. This wins over any format named above, and over the format of earlier answers.";

/// Ask the chosen chatbot through the personal browser; returns the answer and, when another one gave it, a sentence saying so.
fn ask(settings: &Settings, store: &Store, id: u64, choice: &Choice, history: &str, prompt: &str) -> Result<(String, String), String> {
    let dir = store.state_dir.join(format!("chat-turn-{id}"));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| e.to_string())?;
    let input = dir.join("prompt.txt");
    let output = dir.join("answer.md");
    let text = if history.is_empty() {
        format!("{SPOKEN}\n\nCurrent user message:\n{prompt}")
    } else {
        format!(
            "{SPOKEN}\n\nContinue this conversation. Prior turns as JSON lines:\n{history}\nCurrent user message:\n{prompt}"
        )
    };
    fs::write(&input, text).map_err(|e| e.to_string())?;
    let mut choice = choice.clone();
    let mut resume = None;
    let mut notice = String::new();
    loop {
        let mut command = settings::command(settings, "search.command")?;
        command
            .args(["ask", "--tool", &choice.tool, "--output"])
            .arg(&output);
        if let Some(handle) = &resume {
            command.arg("--resume").arg(handle);
        } else {
            for (flag, value) in [("--model", &choice.model), ("--effort", &choice.effort)] {
                if !value.is_empty() {
                    command.arg(flag).arg(value);
                }
            }
            command.arg(&input);
        }
        let result = command.output().map_err(|e| e.to_string())?;
        let stderr = String::from_utf8_lossy(&result.stderr);
        if stderr.contains("answered_by_codex") {
            notice = format!("{} failed in this machine's browser ({}); this answer is from Codex instead.", choice.name(), failed_code(&stderr));
        }
        if result.status.success() {
            break;
        }
        match next(&choice.tool, result.status.code(), &stderr) {
            Next::Resume(handle) => resume = Some(handle),
            Next::AskChatGpt => {
                choice = Choice::chatgpt();
                resume = None;
                notice = format!("Gemini takes no questions right now; this answer is from {} instead.", choice.label());
                continue;
            }
            Next::Fail => return Err(format!("chat program {} for turn {id}", result.status)),
        }
        thread::sleep(std::time::Duration::from_secs(5));
    }
    let answer = fs::read_to_string(output).map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(dir);
    if answer.trim().is_empty() {
        return Err("empty answer".into());
    }
    Ok((answer, notice))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn isolated() -> Result<Store, String> {
        let root = std::env::temp_dir().join(format!(
            "amh-sessions-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .map_err(|e| e.to_string())?;
        Ok(Store {
            root: root.clone(),
            state_dir: root,
        })
    }

    #[test]
    fn chat_status_says_running_answered_or_failed() {
        assert_eq!(status_line("", 100), "Idle: no question asked yet.");
        assert!(status_line("running 40", 100).starts_with("Running: asking ChatGPT"));
        assert!(status_line("answered 40", 100).starts_with("Idle: the last answer"));
        assert!(status_line("failed 40 chat program exit status: 1 for turn 7", 100).ends_with("chat program exit status: 1 for turn 7"));
        let stderr = "{\"condition\":{\"category\":\"terminal\",\"code\":\"terminal_internal_failure\"},\"ok\":false}\n{\"condition\":{\"category\":\"fallback\",\"code\":\"answered_by_codex\"},\"ok\":true}";
        assert_eq!(failed_code(stderr), "terminal_internal_failure");
        assert_eq!(failed_code(&stderr.replace("\"terminal\"", "\"picker\"").replace("terminal_internal_failure", "picker_model_not_verified")), "picker_model_not_verified");
    }

    #[test]
    fn voice_commands_and_routing() -> Result<(), String> {
        assert_eq!(
            opening(" New chat. What is TCP?"),
            Some(("chat", "What is TCP?"))
        );
        assert_eq!(
            opening("NEW   AGENT, Verify this"),
            Some(("agent", "Verify this"))
        );
        assert_eq!(opening("new agent"), Some(("agent", "")));
        for text in [
            "new agents arrived",
            "renew chat",
            "please open a new chat",
            "> new agent run this",
            "new chatbot",
        ] {
            assert_eq!(opening(text), None);
        }
        let store = isolated()?;
        let settings = Settings::from([
            ("zulip.human_id".into(), "1".into()),
            ("zulip.stream_id".into(), "2".into()),
        ]);
        let mut m =
            json!({"sender_id":1,"stream_id":2,"id":31,"content":"new chat: test","subject":"alpha"});
        assert!(accept(&settings, &store, &m, false)?);
        assert!(jobs(&store)?.is_empty());
        for key in ["sender_id", "stream_id"] {
            let mut other = m.clone();
            other[key] = 99.into();
            assert!(!accept(&settings, &store, &other, true)?);
        }
        for _ in 0..2 {
            assert!(accept(&settings, &store, &m, true)?);
        }
        m["id"] = 32.into();
        m["content"] = "new agent: do this".into();
        assert!(accept(&settings, &store, &m, true)?);
        m["id"] = 33.into();
        m["subject"] = "chat_31".into();
        m["content"] = "what happened?".into();
        assert!(!accept(&settings, &store, &m, true)?);
        store.set_record("open-chat_31", "yes")?;
        assert!(accept(&settings, &store, &m, true)?);
        let pending = jobs(&store)?;
        assert_eq!(pending.len(), 3);
        assert_eq!(pending[&31]["topic"], "chat_31");
        assert_eq!(pending[&32]["topic"], "agent_32");
        assert_eq!(pending[&33]["topic"], "chat_31");
        assert_eq!(pending[&33]["prompt"], "what happened?");
        fs::remove_dir_all(store.root).map_err(|e| e.to_string())
    }

    fn offers() -> Offers {
        Offers::parse(
            r#"{"chatgpt": {"aliases": {"gpt-6.2 sol": "GPT-6.2", "luna": "GPT-6", "sol": "GPT-6.2"}, "models": ["Latest", "GPT-6.2", "GPT-5.6 Luna"],
                "efforts": ["Instant", "Medium", "High", "Extra High", "Pro"]},
                "gemini": {"models": ["Auto", "Helium", "Neon"], "efforts": ["Low", "Medium", "High"]},
                "perplexity": {"models": ["Perplexity default"], "efforts": []}}"#,
        )
    }

    #[test]
    fn a_new_chat_names_its_chatbot_model_and_effort() {
        let offers = offers();
        let is = |text: &str, want: &str, rest: &str| {
            let (choice, left) = Choice::split(text, &offers);
            assert_eq!((choice.map(|c| c.opened(|| "gemini".into(), &offers).label()), left), (Some(want.to_owned()), rest), "{text}");
        };
        is("with pro: What is TCP?", "ChatGPT (Pro)", "What is TCP?");
        is("Sol, extra high. What is TCP?", "ChatGPT (Sol, Extra High)", "What is TCP?");
        is("GPT-6.2 Sol high: hi", "ChatGPT (Sol, High)", "hi");
        is("Gemini", "Gemini", "");
        is("neon: hi", "Gemini (Neon)", "hi");
        is("Neon, low: hi", "Gemini (Neon, Low)", "hi");
        is("high: hi", "Gemini (High)", "hi");
        is("chatgpt high: hi", "ChatGPT (High)", "hi");
        is("perplexity high: news?", "Perplexity", "news?");
        is("Gemini, pro: hi", "Gemini (High)", "hi");
        is("sol gemini: hi", "Gemini", "hi");
        for text in ["High CPU use, what causes it?", "What is TCP?", "Pro tips: how do I write tests?", "Gemini?", "with", "6.5: what is that", "terra: gone", ""] {
            assert_eq!(Choice::split(text, &offers), (None, text), "{text}");
        }
    }

    #[test]
    fn a_change_stays_with_the_open_chatbot_when_it_offers_that() {
        let offers = offers();
        let after = |from: &str, text: &str| {
            let old = Choice::parse(from, &offers).unwrap().opened(|| "gemini".into(), &offers);
            assert_eq!(Choice::from_json(&old.json()), old);
            let (new, rest) = change(text, self::offers);
            (old.with(&new.unwrap_or_default(), &offers).label(), rest.to_owned())
        };
        let is = |from: &str, text: &str, want: &str, rest: &str| assert_eq!(after(from, text), (want.to_owned(), rest.to_owned()), "{from}, {text}");
        is("gemini", "Use neon", "Gemini (Neon)", "");
        is("neon", "use low", "Gemini (Neon, Low)", "");
        is("gemini", "use high: why?", "Gemini (High)", "why?");
        is("gemini", "use pro", "ChatGPT (Pro)", "");
        is("sol high", "use pro", "ChatGPT (Sol, Pro)", "");
        is("sol high", "use medium", "ChatGPT (Sol, Medium)", "");
        is("sol high", "switch to gemini: why?", "Gemini", "why?");
        is("sol high", "use helium", "Gemini (Helium)", "");
        for text in ["use the pro version of what?", "pro", "why use pro?"] {
            is("neon", text, "Gemini (Neon)", text);
        }
    }

    #[test]
    fn the_help_of_a_new_chat_lists_what_each_chatbot_offers_its_own_first() {
        let help = |tool: &str| offers().how_to_choose(&Choice { tool: tool.into(), ..Choice::default() });
        assert_eq!(
            help("gemini"),
            "To change it, write or say `use neon, high`, or `use chatgpt`, alone or before a question and a colon. You can name:\n\n\
             - Gemini: model auto, helium, neon; effort low, medium, high\n\
             - ChatGPT: model latest, luna, sol; effort instant, medium, high, extra high, pro\n\
             - Perplexity: nothing to choose"
        );
        assert!(help("chatgpt").contains("`use sol, pro`, or `use gemini`"));
        assert_eq!(Offers::parse("").how_to_choose(&Choice::chatgpt()), "To change it, write or say `use gemini`, alone or before a question and a colon.");
    }

    #[test]
    fn a_new_chat_that_names_nothing_uses_the_setting() {
        let offers = offers();
        let opened = |text: &str, set: &str| Choice::split(text, &offers).0.unwrap_or_default().opened(|| known_tool(set), &offers).label();
        assert_eq!(opened("What is TCP?", "gemini\n"), "Gemini");
        assert_eq!(opened("What is TCP?", "chatgpt\n"), "ChatGPT (Instant)");
        assert_eq!(opened("What is TCP?", ""), "Gemini");
        assert_eq!(opened("pro: What is TCP?", "gemini"), "ChatGPT (Pro)");
        assert_eq!(opened("with Sol: What is TCP?", "gemini"), "ChatGPT (Sol, Instant)");
    }

    #[test]
    fn a_question_without_an_answer_yet_is_resumed_or_goes_to_chatgpt() {
        let pending = "note\n{\"handle\": \"g1\", \"status\": \"pending\"}";
        assert_eq!(next("gemini", Some(4), pending), Next::Resume("g1".into()));
        assert_eq!(next("chatgpt", Some(75), "{\"resume_handle\": \"c1\"}"), Next::Resume("c1".into()));
        assert_eq!(next("gemini", Some(5), ""), Next::AskChatGpt);
        assert_eq!(next("gemini", Some(4), "no handle"), Next::Fail);
        assert_eq!(next("chatgpt", Some(5), ""), Next::Fail);
        assert_eq!(next("gemini", Some(1), pending), Next::Fail);
    }

    #[test]
    #[ignore = "uses the configured personal browser for one question per named choice (AMH_CHOICES, `;` between)"]
    fn live_choices() -> Result<(), String> {
        let store = isolated()?;
        for (id, text) in (10..).zip(std::env::var("AMH_CHOICES").unwrap_or_default().split(';')) {
            let settings = settings::load()?;
            let offers = Offers::load(&settings, &store);
            println!("{}", offers.how_to_choose(&Choice::chatgpt()));
            let choice = Choice::split(text, &offers).0.ok_or("no choice")?.opened(|| default_tool(&settings), &offers);
            let began = std::time::Instant::now();
            println!("{}: {:?} in {:?}", choice.label(), ask(&settings::load()?, &store, id, &choice, "", "What is 17 * 23? Answer with the number only."), began.elapsed());
        }
        fs::remove_dir_all(store.root).map_err(|e| e.to_string())
    }

    #[test]
    #[ignore = "uses the configured personal browser for three synthetic ChatGPT turns"]
    fn live_chat_context() -> Result<(), String> {
        let store = isolated()?;
        let prompt = "My test marker is cobalt-78193. Answer only OK.";
        let answer = ask(&settings::load()?, &store, 1, &Choice::chatgpt(), "", prompt)?.0;
        let history = json!({"user":prompt,"assistant":answer}).to_string();
        let follow = "What is my test marker? If not given, answer only unknown.";
        assert!(ask(&settings::load()?, &store, 2, &Choice::chatgpt(), &history, follow)?.0.contains("cobalt-78193"));
        assert!(!ask(&settings::load()?, &store, 3, &Choice::chatgpt(), "", follow)?.0.contains("cobalt-78193"));
        fs::remove_dir_all(store.root).map_err(|e| e.to_string())
    }
}
