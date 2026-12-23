//! The main watcher's human-only Zulip session commands.
use crate::{agents, mail, omnigent, replies, settings, store::Store, work, zulip};
use serde_json::{Value, json};
use std::{
    cell::RefCell, collections::BTreeMap, fs, os::unix::fs::DirBuilderExt, process::Command, thread,
};

type Settings = BTreeMap<String, String>;
const PENDING: &str = "zulip-session-jobs";

thread_local! {
    static ACTIVE: RefCell<BTreeMap<u64, thread::JoinHandle<()>>> = const { RefCell::new(BTreeMap::new()) };
}

// 🧑 “Maybe we should be able. To both spawn both agent and chat section sessions through messaging. And we need some sort of keyword to trigger that.”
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
// 🧑 "When I use the new chat command, how do I choose which? Chatbot and thinking effort."
#[derive(Clone, Debug, Default, PartialEq)]
struct Choice {
    tool: String,
    model: String,
    effort: String,
}

const EFFORTS: [&str; 5] = ["Instant", "Medium", "High", "Extra High", "Pro"];
const MODELS: [&str; 4] = ["Astra", "Sol", "Terra", "Luna"];
const HOW_TO_CHOOSE: &str = "To change it, write or say one of these, alone or before a question and a colon: `use pro`, `use sol, high`, `use gemini`, `use perplexity`. Efforts (ChatGPT): instant, medium, high, extra high, pro. Models: astra, sol, terra, luna.";

impl Choice {
    /// The words of `text` as a choice, or `None` when any word is something else (then the text is a question).
    fn parse(text: &str) -> Option<Self> {
        let text = text.to_lowercase();
        let words: Vec<&str> = text
            .split(|c: char| c.is_whitespace() || c == '-')
            .filter(|w| !w.is_empty())
            .collect();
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
                    if let Some(effort) = EFFORTS.iter().find(|e| e.eq_ignore_ascii_case(w)) {
                        found.effort = (*effort).into();
                    } else {
                        found.model = (*MODELS.iter().find(|m| m.eq_ignore_ascii_case(w))?).into();
                    }
                }
            }
            i += 1;
        }
        (found != Self::default()).then_some(found)
    }

    /// Split a choice off the start of `text`: every leading part, up to a `:`, `,`, full stop or line end, that holds only choice words.
    fn split(text: &str) -> (Option<Self>, &str) {
        let (mut rest, mut choice) = (text.trim(), None::<Self>);
        while !rest.is_empty() {
            // The dot in "6.3" ends nothing.
            let end = rest.char_indices().find(|&(i, c)| {
                ":,，。：\n".contains(c) || (c == '.' && rest[i + 1..].chars().next().is_none_or(char::is_whitespace))
            });
            let (head, tail) = end.map_or((rest, ""), |(i, c)| (&rest[..i], &rest[i + c.len_utf8()..]));
            let Some(found) = Self::parse(head) else { break };
            choice = Some(choice.unwrap_or_default().with(&found));
            rest = tail.trim_start();
        }
        (choice, rest)
    }

    /// This choice with what `new` names changed; naming another chatbot drops the model and effort of the old one.
    fn with(&self, new: &Self) -> Self {
        let mut out = if new.tool.is_empty() || new.tool == self.tool {
            self.clone()
        } else {
            Self { tool: new.tool.clone(), ..Self::default() }
        };
        if !new.model.is_empty() {
            out.model.clone_from(&new.model);
        }
        if !new.effort.is_empty() {
            out.effort.clone_from(&new.effort);
        }
        out
    }

    /// The choice as asked: ChatGPT unless named, at Instant unless named; Perplexity has no model or effort.
    fn settled(mut self) -> Self {
        if self.tool.is_empty() {
            self.tool = "chatgpt".into();
        }
        if self.tool == "perplexity" {
            self.model.clear();
            self.effort.clear();
        }
        if self.tool == "chatgpt" && self.effort.is_empty() {
            self.effort = "Instant".into();
        }
        self
    }

    fn name(&self) -> &'static str {
        match self.tool.as_str() {
            "gemini" => "Gemini",
            "perplexity" => "Perplexity",
            _ => "ChatGPT",
        }
    }

    /// "ChatGPT (Sol, High)".
    fn label(&self) -> String {
        let parts: Vec<&str> = [self.model.as_str(), self.effort.as_str()].into_iter().filter(|p| !p.is_empty()).collect();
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
        Ok(Self::from_json(&serde_json::from_str(&store.record(&format!("choice-{topic}"))?).unwrap_or_default()).settled())
    }
}

/// In an open chat, a message that starts with "use" or "switch to" and names a choice changes it.
fn change(text: &str) -> (Option<Choice>, &str) {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    match ["use ", "switch to "].iter().find(|p| lower.starts_with(**p)) {
        Some(prefix) => match Choice::split(&text[prefix.len()..]) {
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
        let split = if kind == "chat" { Choice::split(prompt) } else { (None, prompt) };
        (format!("{kind}_{id}"), split, true)
    } else if source
        .strip_prefix("chat_")
        .is_some_and(|s| s.parse::<u64>().is_ok())
        && store.record(&format!("open-{source}"))? == "yes"
    {
        // 🧑 "Provide some sort of status regarding whether it's working or not ... report that it is running if the user requests the agent's status"
        if crate::decide::status_order(&text) {
            send(settings, store, source, &chat_status(store, source, replies::now_s())?)?;
            return Ok(true);
        }
        (source.to_owned(), change(&text), false)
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

/// The first failure code pb-ai-search printed before falling back to Codex.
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
        "running" => format!("Running: asking {} in Oak's browser, started {ago} ago.", if rest.is_empty() { "ChatGPT" } else { rest }),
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
                work::default_tool(false)
            };
        let (model, effort) = omnigent::launch_default(settings, tool, false)?;
        let start = agents::Start {
            name: &name,
            workdir: &home,
            fields: &work::start_fields(manager, false),
            tool,
            model: &model,
            effort: &effort,
            guides: &work::guides(false),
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
    if !job["choice"].is_null() {
        let choice = Choice::load(store, topic)?.with(&Choice::from_json(&job["choice"])).settled();
        store.set_record(&format!("choice-{topic}"), &choice.json().to_string())?;
        if job["new"] != true {
            send(settings, store, topic, &format!("Now using {}.", choice.label()))?;
        }
    }
    let choice = Choice::load(store, topic)?;
    if job["new"] == true {
        store.set_record(&format!("open-{topic}"), "yes")?;
        send(settings, store, topic, &format!("Reply here to chat with {}. {HOW_TO_CHOOSE}", choice.label()))?;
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
    let (answer, failure) = match ask(store, id, &choice, &store.record(&history)?, prompt) {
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
    // 🧑 "After I send things through, I also don't see it in the browser window": ChatGPT failed in the browser and Codex answered; say so first.
    let answer = match failure {
        Some(code) => format!("ChatGPT failed in Oak's browser ({code}); this answer is from Codex instead.\n\n{answer}"),
        None => answer,
    };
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

/// Ask the chosen chatbot through the personal browser; returns the answer and, when Codex gave it because ChatGPT failed in the browser, ChatGPT's failure code.
fn ask(store: &Store, id: u64, choice: &Choice, history: &str, prompt: &str) -> Result<(String, Option<String>), String> {
    let dir = store.state_dir.join(format!("pb-turn-{id}"));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| e.to_string())?;
    let input = dir.join("prompt.txt");
    let output = dir.join("answer.md");
    let text = if history.is_empty() {
        prompt.to_owned()
    } else {
        format!(
            "Continue this conversation. Prior turns as JSON lines:\n{history}\nCurrent user message:\n{prompt}"
        )
    };
    fs::write(&input, text).map_err(|e| e.to_string())?;
    let mut resume = None;
    let mut failure = None;
    loop {
        let mut command = Command::new("pb-ai-search");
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
            failure = Some(failed_code(&stderr));
        }
        if result.status.success() {
            break;
        }
        // Still running: ChatGPT exits 75 and gives a handle.
        if result.status.code() != Some(75) {
            return Err(format!("pb-ai-search {} for turn {id}", result.status));
        }
        resume = Some(
            String::from_utf8_lossy(&result.stderr)
                .lines()
                .find_map(|line| {
                    let event = serde_json::from_str::<Value>(line).ok()?;
                    event["resume_handle"].as_str().map(str::to_owned)
                })
                .ok_or("pending browser job without resume handle")?,
        );
        thread::sleep(std::time::Duration::from_secs(5));
    }
    let answer = fs::read_to_string(output).map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(dir);
    if answer.trim().is_empty() {
        return Err("empty answer".into());
    }
    Ok((answer, failure))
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
        assert!(status_line("failed 40 pb-ai-search exit status: 1 for turn 7", 100).ends_with("pb-ai-search exit status: 1 for turn 7"));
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
            json!({"sender_id":1,"stream_id":2,"id":31,"content":"new chat: test","subject":"oak"});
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

    #[test]
    fn a_new_chat_names_its_chatbot_model_and_effort() {
        let label = |text: &str| {
            let (choice, rest) = Choice::split(text);
            (choice.map(|c| c.settled().label()), rest.to_owned())
        };
        let is = |text: &str, want: &str, rest: &str| assert_eq!(label(text), (Some(want.to_owned()), rest.to_owned()), "{text}");
        is("with pro: What is TCP?", "ChatGPT (Pro)", "What is TCP?");
        is("Sol, extra high. What is TCP?", "ChatGPT (Sol, Extra High)", "What is TCP?");
        is("GPT-6.3 Astra high: hi", "ChatGPT (Astra, High)", "hi");
        is("Gemini", "Gemini", "");
        is("perplexity high: news?", "Perplexity", "news?");
        for text in ["High blood pressure, what causes it?", "What is TCP?", "Pro tips: how do I cook rice?", "Gemini?", "with", "6.5: what is that", ""] {
            assert_eq!(Choice::split(text), (None, text), "{text}");
        }
        assert_eq!(change("Use pro"), (Choice::parse("pro"), ""));
        assert_eq!(change("switch to gemini: why?"), (Choice::parse("gemini"), "why?"));
        for text in ["use the pro version of what?", "pro", "why use pro?"] {
            assert_eq!(change(text), (None, text));
        }
        let sol = Choice::parse("sol high").unwrap().settled();
        assert_eq!(sol.with(&Choice::parse("pro").unwrap()).label(), "ChatGPT (Sol, Pro)");
        assert_eq!(sol.with(&Choice::parse("gemini").unwrap()).settled().label(), "Gemini");
        assert_eq!(Choice::from_json(&sol.json()), sol);
    }

    #[test]
    #[ignore = "uses the configured personal browser for one question per named choice (AMH_CHOICES, `;` between)"]
    fn live_choices() -> Result<(), String> {
        let store = isolated()?;
        for (id, text) in (10..).zip(std::env::var("AMH_CHOICES").unwrap_or_default().split(';')) {
            let choice = Choice::split(text).0.ok_or("no choice")?.settled();
            let began = std::time::Instant::now();
            println!("{}: {:?} in {:?}", choice.label(), ask(&store, id, &choice, "", "What is 17 * 23? Answer with the number only."), began.elapsed());
        }
        fs::remove_dir_all(store.root).map_err(|e| e.to_string())
    }

    #[test]
    #[ignore = "uses the configured personal browser for three synthetic ChatGPT turns"]
    fn live_chat_context() -> Result<(), String> {
        let store = isolated()?;
        let prompt = "My test marker is cobalt-78193. Answer only OK.";
        let answer = ask(&store, 1, &Choice::default().settled(), "", prompt)?.0;
        let history = json!({"user":prompt,"assistant":answer}).to_string();
        let follow = "What is my test marker? If not given, answer only unknown.";
        assert!(ask(&store, 2, &Choice::default().settled(), &history, follow)?.0.contains("cobalt-78193"));
        assert!(!ask(&store, 3, &Choice::default().settled(), "", follow)?.0.contains("cobalt-78193"));
        fs::remove_dir_all(store.root).map_err(|e| e.to_string())
    }
}
