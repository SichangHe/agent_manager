//! Agents run by Meta Harness (`mh serve`) instead of Omnigent, answered in the shape Omnigent answers in.
//!
//! Both run side by side while agents move over; when none is left on Omnigent, this translation goes and amh reads Meta Harness's own shape.

use crate::shared::{GatherExt as _};
use crate::tasks::Task;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How the runner IDs of its agents begin; the count of runners lost with their background commands follows.
pub const RUNNER: &str = "meta_harness:";

type Settings = BTreeMap<String, String>;

/// Where Meta Harness keeps its agents: `meta_harness.dir` in the settings, else its own default.
pub fn dir(settings: &Settings) -> PathBuf {
    if let Some(dir) = settings.get("meta_harness.dir").filter(|dir| !dir.is_empty()) {
        return dir.into();
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    std::env::var_os("XDG_STATE_HOME").map_or_else(|| home.join(".local/state"), PathBuf::from).join("meta_harness")
}

/// Whether a new `tool` agent of a task whose manager runs the tasks `managers` starts on Meta Harness: `launch.harness = "meta_harness"`,
/// and each of the lists `launch.harness_tools` and `launch.harness_managers` that is set names it. An empty list names nobody. So the rollout can be gradual.
pub fn launches(settings: &Settings, tool: &str, managers: &[Task]) -> bool {
    let listed = |key: &str, is: &dyn Fn(&str) -> bool| settings.get(key).is_none_or(|list| list.split(',').any(|name| is(name.trim())));
    settings.get("launch.harness").is_some_and(|harness| harness == "meta_harness")
        && ["claude", "codex"].contains(&tool)
        && listed("launch.harness_tools", &|name| name == tool)
        && listed("launch.harness_managers", &|name| managers.iter().any(|task| task.tag() == name.trim_end_matches(".md")))
}

/// The agent an Omnigent path is about, if Meta Harness runs it. An agent stays known while its service is down.
fn agent_in<'a>(settings: &Settings, path: &'a str) -> Option<(&'a str, &'a str)> {
    let rest = path.strip_prefix("/v1/sessions/")?;
    let (rest, _) = rest.split_once('?').unwrap_or((rest, ""));
    let (id, what) = rest.split_once('/').unwrap_or((rest, ""));
    let known = !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()) && dir(settings).join("agents").join(id).is_dir();
    known.then_some((id, what))
}

/// The answer to an Omnigent call about an agent of Meta Harness; `None` when Omnigent has to answer.
pub fn api(settings: &Settings, method: &str, path: &str, body: Option<&Value>) -> Option<Result<Value, String>> {
    let (id, what) = agent_in(settings, path)?;
    Some(match (method, what) {
        ("GET", "") => ask(settings, &json!({"op": "status", "id": id})).map(|agent| session(&agent)),
        ("GET", "items") => items(settings, id, path),
        ("PATCH", "") if body.is_some_and(|body| body["archived"] == true) => ask(settings, &json!({"op": "archive", "id": id})),
        ("POST", "events") => event(settings, id, body.unwrap_or(&Value::Null)),
        _ => Err(format!("Meta Harness has no answer to {method} {path}")),
    })
}

/// Whether Meta Harness runs the agent `id`.
pub fn runs(settings: &Settings, id: &str) -> bool {
    agent_in(settings, &format!("/v1/sessions/{id}")).is_some()
}

/// Create an agent; its program starts with the first message. It goes on with the conversation `native` of the tool unless that is empty.
pub fn start(settings: &Settings, tool: &str, model: &str, effort: &str, dir: &str, title: &str, native: &str) -> Result<String, String> {
    let agent = repeat(settings, &json!({
        "op": "start", "tool": tool, "dir": dir, "title": title, "model": model,
        "effort": effort, "native": native, "key": new_key()
    }))?;
    agent["id"].as_str().map(str::to_owned).ok_or_else(|| format!("Meta Harness created no agent: {agent}"))
}

/// Omnigent gives each Codex agent a Codex folder of its own; let the common one have the conversation too.
/// A second name of the same file costs no space.
pub fn bring_codex_history(native: &str) -> Result<(), String> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let common = std::env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
    if history_file(&common, native).is_some() {
        return Ok(());
    }
    let homes = home.join(".omnigent/codex-native");
    let homes = std::fs::read_dir(&homes).map_err(|error| format!("cannot read {}: {error}", homes.display()))?;
    let (from, file) = homes
        .flatten()
        .map(|entry| entry.path().join("codex-home"))
        .find_map(|own| history_file(&own, native).map(|file| (own, file)))
        .ok_or_else(|| format!("no file of the Codex conversation {native} was found"))?;
    let to = common.join(file.strip_prefix(&from).map_err(|error| error.to_string())?);
    let linked = to.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::hard_link(&file, &to));
    linked.map_err(|error| format!("cannot link {} to {}: {error}", file.display(), to.display()))
}

/// The file of a conversation in a Codex folder: `sessions/YEAR/MONTH/DAY/rollout-TIME-ID.jsonl`.
fn history_file(codex_home: &std::path::Path, native: &str) -> Option<PathBuf> {
    let inside = |dir: PathBuf| std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path());
    let end = format!("-{native}.jsonl");
    inside(codex_home.join("sessions"))
        .flat_map(inside)
        .flat_map(inside)
        .flat_map(inside)
        .find(|file| file.file_name().is_some_and(|name| name.to_string_lossy().ends_with(&end)))
}

/// The last `limit` items of an agent's conversation; `None` when Meta Harness does not run it.
pub fn history(settings: &Settings, id: &str, limit: u64) -> Option<Result<Value, String>> {
    agent_in(settings, &format!("/v1/sessions/{id}"))?;
    Some(ask(settings, &json!({"op": "history", "id": id, "limit": limit})))
}

/// Give `show` each batch of new items of an agent's conversation from the offset `from` on, until the service ends.
pub fn follow(settings: &Settings, id: &str, from: Option<u64>, mut show: impl FnMut(&Value)) -> Result<(), String> {
    let path = dir(settings).join("sock");
    let failed = |error: std::io::Error| format!("Meta Harness does not answer at {} ({:?})", path.display(), error.kind());
    crate::store::outside_lock("a Meta Harness call");
    let mut stream = UnixStream::connect(&path).map_err(failed)?;
    stream.write_all(format!("{}\n", json!({"op": "watch", "id": id, "from": from})).as_bytes()).map_err(failed)?;
    for line in BufReader::new(stream).lines() {
        let line: Value = serde_json::from_str(&line.map_err(failed)?).map_err(|error| format!("Meta Harness gave a bad answer: {error}"))?;
        if let Some(error) = line["error"].as_str() {
            return Err(format!("Meta Harness: {error}"));
        }
        if line["id"] == id {
            show(&line);
        }
    }
    Err("Meta Harness ended the connection".to_owned())
}

/// How long to retry a keyed request whose answer was lost, e.g. while the service restarts.
const REPEAT: Duration = Duration::from_secs(5);

fn new_key() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("once:{}:{}:{}", std::process::id(), chrono::Utc::now().timestamp_micros(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Give the agent `id` a message, once; `None` when Meta Harness does not run it.
///
/// Meta Harness drops a message with the `key` of an earlier one. So a caller that tries again later passes the same key for the same message;
/// without one, only the repeats made here are safe.
pub fn send(settings: &Settings, id: &str, text: &str, key: Option<&str>) -> Option<Result<(), String>> {
    if !runs(settings, id) {
        return None;
    }
    let request = json!({"op": "send", "id": id, "text": text, "key": key.map_or_else(new_key, str::to_owned)});
    Some(repeat(settings, &request).map(drop))
}

fn repeat(settings: &Settings, request: &Value) -> Result<Value, String> {
    let mut lost_at: Option<Instant> = None;
    loop {
        let stream = match connect(settings) {
            Ok(stream) => stream,
            Err(error) if lost_at.is_none_or(|at| at.elapsed() >= REPEAT) => return Err(error),
            Err(_) => {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        match exchange(settings, stream, request) {
            Ok(answer) => return taken(answer),
            Err(error) if lost_at.get_or_insert_with(Instant::now).elapsed() >= REPEAT => return Err(error),
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn ask(settings: &Settings, request: &Value) -> Result<Value, String> {
    taken(exchange(settings, connect(settings)?, request)?)
}

/// Worded as for Omnigent, so callers wait. No system error in it: "connection refused" would mean that the agent lives on another machine.
fn unreachable(settings: &Settings, error: &std::io::Error) -> String {
    format!("Omnigent is unreachable: Meta Harness does not answer at {} ({:?})", dir(settings).join("sock").display(), error.kind())
}

fn connect(settings: &Settings) -> Result<UnixStream, String> {
    crate::store::outside_lock("a Meta Harness call");
    UnixStream::connect(dir(settings).join("sock")).map_err(|error| unreachable(settings, &error))
}

/// An error means that the request may or may not have been carried out.
fn exchange(settings: &Settings, mut stream: UnixStream, request: &Value) -> Result<Value, String> {
    let failed = |error: std::io::Error| unreachable(settings, &error);
    let wait = Some(Duration::from_secs(30));
    stream.set_read_timeout(wait).and_then(|()| stream.set_write_timeout(wait)).map_err(failed)?;
    stream.write_all(format!("{request}\n").as_bytes()).map_err(failed)?;
    let mut line = String::new();
    if BufReader::new(stream).read_line(&mut line).map_err(failed)? == 0 {
        return Err(failed(std::io::ErrorKind::UnexpectedEof.into()));
    }
    serde_json::from_str(&line).map_err(|error| format!("Meta Harness gave a bad answer: {error}"))
}

fn taken(mut answer: Value) -> Result<Value, String> {
    match answer["error"].as_str() {
        Some(error) => Err(format!("Meta Harness: {error}")),
        None => Ok(answer["ok"].take()),
    }
}

fn event(settings: &Settings, id: &str, event: &Value) -> Result<Value, String> {
    let data = &event["data"];
    match event["type"].as_str().unwrap_or_default() {
        // Only for Codex, which takes `/compact` in a message for words to the model.
        "compact" => compact_codex(settings, id),
        "interrupt" => ask(settings, &json!({"op": "interrupt", "id": id})),
        "stop_session" => ask(settings, &json!({"op": "stop", "id": id})),
        "approval" => ask(settings, &json!({"op": "answer", "id": id, "answers": data["content"]})),
        other => Err(format!("Meta Harness has no event {other}")),
    }
}

fn compact_codex(settings: &Settings, id: &str) -> Result<Value, String> {
    let request = json!({"method": "thread/compact/start", "params": {}});
    let answer = ask(settings, &json!({"op": "control", "id": id, "request": request}))?;
    match answer.get("error") {
        Some(error) => Err(format!("Meta Harness: Codex did not compact: {error}")),
        None => Ok(json!({"queued": true})),
    }
}

/// An agent as Omnigent shows a session. Pure.
fn session(agent: &Value) -> Value {
    let running = agent["status"] == "running";
    let jobs: Vec<Value> = agent["background"].as_array().into_iter().flatten().map(|job| json!({"description": job["what"]})).gather();
    let questions: Vec<Value> = agent["question"]
        .as_object()
        .map(|question| {
            let first = &question["questions"][0]["question"];
            json!({"elicitation_id": question["id"], "params": {"message": "Question", "content_preview": first,
                "ask_user_question": {"questions": question["questions"]}}})
        })
        .into_iter()
        .gather();
    json!({
        "id": agent["id"],
        "title": agent["title"],
        "harness": format!("{}-native", agent["tool"].as_str().unwrap_or_default()),
        // Omnigent keeps a session `running` while its background commands run.
        "status": if agent["status"] == "idle" && !jobs.is_empty() { json!("running") } else { agent["status"].clone() },
        "active_response_id": if running { json!("turn") } else { Value::Null },
        // An idle agent's program stops; waking it needs a start slot.
        "runner_online": running || !agent["process"].is_null() || agent["loaded"] == true,
        // Another runner means that the background commands are gone.
        "runner_id": format!("{RUNNER}{}", agent["n_lost"]),
        "last_task_error": agent["error"],
        "pending_elicitations": questions,
        "background_task_count": jobs.len(),
        "background_tasks": jobs,
        "archived": agent["archived"],
        "created_at": agent["created_ms"],
        "updated_at": agent["updated_ms"],
        "last_total_tokens": agent["last_total_tokens"],
        "external_session_id": agent["native"],
        "model_override": agent["model"],
        "reasoning_effort": agent["effort"],
        "workspace": agent["dir"],
        "labels": {},
    })
}

fn items(settings: &Settings, id: &str, path: &str) -> Result<Value, String> {
    let limit: u64 = path.split(['?', '&']).find_map(|part| part.strip_prefix("limit=")?.parse().ok()).unwrap_or(100);
    let agent = ask(settings, &json!({"op": "status", "id": id}))?;
    let page = ask(settings, &json!({"op": "history", "id": id, "limit": limit}))?;
    Ok(json!({"data": newest_first(&agent, &page)}))
}

/// A page of history as Omnigent's items, newest first; messages not taken up yet count, so a retry does not send them again. Pure.
fn newest_first(agent: &Value, page: &Value) -> Vec<Value> {
    let message = |role: &str, kind: &str, text: &Value, at_s: &Value| {
        json!({"type": "message", "role": role, "created_at": at_s, "content": [{"type": kind, "text": text}]})
    };
    let waiting = agent["queue"].as_array().into_iter().flatten().rev();
    let waiting = waiting.map(|text| {
        let mut waiting = message("user", "input_text", text, &json!(agent["updated_ms"].as_u64().unwrap_or(0) / 1000));
        waiting["waiting"] = json!(true);
        waiting
    });
    let said = page["items"].as_array().into_iter().flatten().rev().map(|item| {
        let (text, at_s) = (&item["text"], json!(item["ms"].as_u64().unwrap_or(0) / 1000));
        match item["kind"].as_str().unwrap_or_default() {
            "human" => message("user", "input_text", text, &at_s),
            // The end of a background command starts a turn, as a message does.
            "note" if text.as_str().is_some_and(|text| text.starts_with("<task-notification>")) => message("user", "input_text", text, &at_s),
            "agent" => message("assistant", "output_text", text, &at_s),
            "tool" => {
                // Only a shell command can be an `amh` call; other tools' text may merely mention one.
                let arguments = if item["name"] == "Bash" { json!({"command": text}) } else { json!({}) };
                json!({"type": "function_call", "name": item["name"], "created_at": at_s, "arguments": arguments.to_string()})
            }
            "result" => json!({"type": "function_call_output", "created_at": at_s, "output": text}),
            _ => json!({"type": "resource_event", "created_at": at_s}),
        }
    });
    waiting.chain(said).gather()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(change: Value) -> Value {
        let mut agent = json!({"id": "a1", "tool": "claude", "title": "t.md", "dir": "/w", "model": "claude-opus-5-6", "effort": "low",
            "native": "a-1", "status": "idle", "error": null, "created_ms": 1_798_000_000_000_u64, "updated_ms": 1_798_000_100_000_u64,
            "archived": false, "queue": [], "background": [], "n_lost": 0, "question": null, "process": null, "loaded": false});
        for (name, value) in change.as_object().unwrap() {
            agent[name] = value.clone();
        }
        agent
    }

    #[test]
    fn context_size_reaches_the_idle_scan() {
        let current = session(&agent(json!({"last_total_tokens":120320})));
        assert_eq!(crate::omnigent::live_of(&current).tokens, Some(120320));
        assert_eq!(crate::omnigent::live_of(&session(&agent(json!({})))).tokens, None);
    }

    #[test]
    fn agents_are_classified_like_omnigents() {
        let class = |change| crate::omnigent::classify(&session(&agent(change))).0;
        assert_eq!(class(json!({})), "ready");
        assert_eq!(class(json!({"status": "running"})), "running");
        assert_eq!(class(json!({"process": {"pid": 7}, "background": [{"id": "b", "what": "make"}]})), "running");
        assert_eq!(class(json!({"status": "failed", "error": "no quota"})), "error");
        assert_eq!(class(json!({"status": "running", "question": {"id": "q", "questions": [{"question": "Tea?"}]}})), "stuck");
        let online = |change| session(&agent(change))["runner_online"].clone();
        assert_eq!((online(json!({})), online(json!({"process": {"pid": 7}})), online(json!({"loaded": true}))), (json!(false), json!(true), json!(true)));
        let shown = session(&agent(json!({})));
        assert_eq!(crate::omnigent::session_model(&shown), Some("claude-opus-5-6"));
        assert_eq!(crate::work::relaunch(&shown, None, None, None).unwrap(), ["claude", "claude-opus-5-6", "low", "/w"]);
        assert_eq!(crate::omnigent::updated_at(&shown).unwrap().timestamp(), 1_798_000_100);
    }

    #[test]
    fn a_codex_conversation_is_found_in_the_folder_of_its_agent() {
        let home = std::env::temp_dir().join(format!("amh-codex-history-{}", std::process::id()));
        let day = home.join("sessions/2026/01/02");
        std::fs::create_dir_all(&day).unwrap();
        let file = day.join("rollout-2026-01-02T03-04-05-01a2-b.jsonl");
        std::fs::write(&file, "").unwrap();
        assert_eq!(history_file(&home, "01a2-b"), Some(file));
        assert_eq!(history_file(&home, "1a2-b"), None);
        assert_eq!(history_file(&home.join("none"), "01a2-b"), None);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_stop_that_cannot_reach_the_service_is_not_taken_for_done() {
        let home = std::env::temp_dir().join(format!("amh-mh-down-{}", std::process::id()));
        std::fs::create_dir_all(home.join("agents/a1")).unwrap();
        let settings = Settings::from([("meta_harness.dir".to_owned(), home.display().to_string())]);
        let error = crate::omnigent::stop(&settings, "omnigent://a1").unwrap_err();
        assert!(error.contains("Meta Harness does not answer"), "{error}");
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_reply_is_found_and_a_turn_that_told_the_human_owes_none() {
        let item = |ms: u64, kind: &str, name: &str, text: &str| json!({"at": 0, "ms": ms, "kind": kind, "name": name, "text": text});
        let page = |command: &str| json!({"items": [
            item(1_000, "human", "", "how is it?"), item(3_000, "tool", "Bash", command), item(4_000, "result", "", "ok"), item(5_000, "agent", "", "It is done.")]});
        let reply = |command: &str| crate::replies::reply(&newest_first(&agent(json!({})), &page(command)), &[1], true);
        assert_eq!(reply("make test"), Some(("It is done.".to_owned(), vec![1])));
        assert_eq!(reply("amh tell human < note.txt"), Some((String::new(), vec![1])));
        // Only what follows the question is its answer, within the same second and while the question waits.
        let quick = json!({"items": [item(500, "human", "", "before"), item(1_100, "agent", "", "Earlier."),
            item(1_200, "human", "", "how is it?"), item(1_900, "agent", "", "Fine.")]});
        assert_eq!(crate::replies::reply(&newest_first(&agent(json!({})), &quick), &[1], true), Some(("Fine.".to_owned(), vec![1])));
        let unanswered = json!({"items": [item(500, "human", "", "before"), item(1_100, "agent", "", "Earlier.")]});
        assert_eq!(crate::replies::reply(&newest_first(&agent(json!({})), &unanswered), &[1], true), None);
        let busy = json!({"items": [item(500, "human", "", "before"), item(2_100, "agent", "", "Earlier.")]});
        assert_eq!(crate::replies::reply(&newest_first(&agent(json!({"queue": ["how is it?"]})), &busy), &[1], true), None);
        // A message that waits during a turn does not end it: the text may be followed by a tool call.
        let middle = json!({"items": [item(1_100, "human", "", "how is it?"), item(2_100, "agent", "", "Let me look.")]});
        let queued = newest_first(&agent(json!({"status": "running", "queue": ["and now?"]})), &middle);
        assert_eq!(crate::replies::reply(&queued, &[1], false), None);
        assert_eq!(crate::replies::reply(&queued, &[1], true), Some(("Let me look.".to_owned(), vec![1])));
        let waiting = newest_first(&agent(json!({"queue": ["first", "second"]})), &page("ls"));
        assert_eq!((&waiting[0]["content"][0]["text"], waiting.len()), (&json!("second"), 6));
    }

    #[test]
    fn a_start_retries_with_its_own_key() -> Result<(), Box<dyn std::error::Error>> {
        let home = std::env::temp_dir().join(format!("amh-mh-start-{}", std::process::id()));
        std::fs::create_dir_all(&home)?;
        let listener = std::os::unix::net::UnixListener::bind(home.join("sock"))?;
        let settings = Settings::from([("meta_harness.dir".to_owned(), home.display().to_string())]);
        let service = std::thread::spawn(move || -> std::io::Result<()> {
            let mut first = None;
            for n in 0..3 {
                let (mut stream, _) = listener.accept()?;
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line)?;
                let request = serde_json::from_str::<Value>(&line)?;
                assert_eq!(request["op"], "start");
                let key = request["key"].as_str().filter(|s| !s.is_empty());
                if n == 0 {
                    first = key.map(str::to_owned);
                    continue;
                }
                assert!(key.is_some() && (key == first.as_deref()) == (n == 1));
                stream.write_all(b"{\"ok\":{\"id\":\"a1\"}}\n")?;
            }
            Ok(())
        });
        let launch = || start(&settings, "codex", "", "", "/tmp", "test", "");
        assert_eq!(launch()?, "a1");
        assert_eq!(launch()?, "a1");
        service.join().map_err(|_| "test service failed")??;
        std::fs::remove_dir_all(home)?;
        Ok(())
    }

    #[test]
    fn a_message_whose_answer_is_lost_is_repeated_with_its_key() {
        let home = std::env::temp_dir().join(format!("amh-mh-lost-{}", std::process::id()));
        std::fs::create_dir_all(home.join("agents/a1")).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(home.join("sock")).unwrap();
        let settings = Settings::from([("meta_harness.dir".to_owned(), home.display().to_string())]);
        let service = std::thread::spawn(move || {
            // The first answer of each message is lost.
            (0..4).map(|n| {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                if n % 2 == 1 {
                    stream.write_all(b"{\"ok\":null}\n").unwrap();
                }
                serde_json::from_str::<Value>(&line).unwrap()["key"].as_str().unwrap().to_owned()
            }).gather::<Vec<_>>()
        });
        assert_eq!(send(&settings, "a1", "hi", Some("outbox:7")), Some(Ok(())));
        assert_eq!(send(&settings, "a1", "hi", None), Some(Ok(())));
        assert_eq!(send(&settings, "b2", "hi", None), None);
        let keys = service.join().unwrap();
        assert_eq!((&*keys[0], &*keys[1]), ("outbox:7", "outbox:7"));
        assert!(keys[2] == keys[3] && keys[2] != keys[0], "{keys:?}");
        std::fs::remove_dir_all(&home).unwrap();
    }
}
