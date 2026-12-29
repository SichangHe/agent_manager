//! `amh hook`: Claude Code runs it after each step (`PostToolBatch`), Codex after each tool call (`PostToolUse`), with what the tools returned. An expensive agent that has read much in one turn is told once to hand a search over.
// Reading little is harmless, and a search sometimes finds the answer at once: only much reading is worth a reminder, right after the tool output.

use crate::shared::{GatherExt as _};
use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use crate::settings;

/// Characters read in one turn above which the agent is told.
const LIMIT: usize = 20_000;
const MODELS: &str = "opus, fable, astra";
const READERS: [&str; 16] = ["rg", "grep", "egrep", "fgrep", "cat", "bat", "sed", "awk", "head", "tail", "less", "find", "fd", "ls", "tree", "jq"];
const KEEP_S: u64 = 7 * 86400;

/// What to answer Claude Code for the event `text`: nothing in most cases. A fault says nothing either, as it must not disturb the agent.
pub fn hook(text: &str) -> Option<String> {
    let event: Value = serde_json::from_str(text).ok()?;
    let values = settings::load().unwrap_or_default();
    answer(&event, &values, &settings::state_dir().join("reading"))
}

fn answer(event: &Value, values: &BTreeMap<String, String>, folder: &Path) -> Option<String> {
    let limit = settings::get(values, "remind.reading_chars").parse().unwrap_or(LIMIT);
    let models = Some(settings::get(values, "remind.reading_models")).filter(|models| !models.is_empty()).unwrap_or(MODELS);
    let model = event["model"].as_str()?;
    if limit == 0 || !models.split(',').map(str::trim).any(|name| !name.is_empty() && model.contains(name)) {
        return None;
    }
    let kind = event["hook_event_name"].as_str().unwrap_or("PostToolBatch");
    let calls = match kind {
        "PostToolUse" => std::slice::from_ref(event),
        _ => event["tool_calls"].as_array()?,
    };
    // A subagent already is the one a search was handed to.
    if event["agent_id"].is_string() {
        return None;
    }
    let read: usize = calls.iter().filter(|call| reads(call)).map(|call| size(&call["tool_response"])).sum();
    if read == 0 {
        return None;
    }
    let name: String = format!("{}-main", event["session_id"].as_str()?).chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').gather();
    let path = folder.join(name);
    let turn = event["prompt_id"].as_str().or(event["turn_id"].as_str()).unwrap_or_default();
    std::fs::create_dir_all(folder).ok()?;
    let lock = std::fs::File::create(folder.join(".lock")).ok()?;
    lock.lock().ok()?;
    let known = std::fs::read_to_string(&path).ok();
    if known.is_none() {
        forget_old(folder);
    }
    // TURN, a space and the characters read in it.
    let before = known.as_deref().and_then(|text| text.split_once(' ')).filter(|(of, _)| *of == turn).and_then(|(_, n)| n.trim().parse::<usize>().ok()).unwrap_or(0);
    let now = before + read;
    crate::taskfile::write(&path, &format!("{turn} {now}")).ok()?;
    drop(lock);
    (before < limit && now >= limit).then(|| {
        let line = format!("You read {}k characters. Consider delegating", now / 1000);
        json!({"hookSpecificOutput": {"hookEventName": kind, "additionalContext": line}}).to_string()
    })
}

/// Whether a tool call reads or searches, other than what amh and the instruction pages print.
fn reads(call: &Value) -> bool {
    match call["tool_name"].as_str() {
        Some("Read" | "Grep" | "Glob") => true,
        Some("Bash") => call["tool_input"]["command"].as_str().is_some_and(command_reads),
        _ => false,
    }
}

/// Whether a shell command has a part whose first program reads files; what comes after a pipe only shortens the output before it. Pure.
fn command_reads(command: &str) -> bool {
    // The limits on commands (`~/.config/bin/command-limits`) wrap what a Codex agent runs.
    let command = command.split_once("command-limits run ").map_or(command, |(_, inner)| inner.trim_matches('\''));
    command.split("||").flat_map(|part| part.split(['\n', ';', '&', '('])).any(|part| {
        let part = part.split('|').next().unwrap_or_default();
        let mut words = part.split_whitespace().skip_while(|word| word.contains('=') || ["then", "do", "else", "time", "command"].contains(word));
        let mut program = words.next().unwrap_or_default().trim_start_matches('\\');
        if matches!(program, "timeout" | "timeout_tee_head") {
            words.next();
            program = words.next().unwrap_or_default();
        }
        // `cat > FILE` writes.
        let writes = program == "cat" && part.contains('>') || program == "sed" && part.contains(" -i");
        !writes && READERS.contains(&program.rsplit('/').next().unwrap_or_default())
            || program == "git" && words.next().is_some_and(|what| ["log", "show", "diff", "grep", "blame"].contains(&what))
    })
}

fn size(response: &Value) -> usize {
    match response {
        Value::String(text) => text.chars().count(),
        Value::Array(parts) => parts.iter().filter_map(|part| part["text"].as_str()).map(|text| text.chars().count()).sum(),
        _ => 0,
    }
}

fn forget_old(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let old = entry.metadata().and_then(|meta| meta.modified()).is_ok_and(|at| at.elapsed().is_ok_and(|age| age.as_secs() > KEEP_S));
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_with_timeout_still_count_as_reads() {
        for command in ["timeout_tee_head 30s rg needle src", "timeout 5s cat file", "timeout 2m git diff", "false || rg foo"] {
            assert!(command_reads(command), "{command}");
        }
        assert!(!command_reads("timeout 5s cargo test | tail"));
    }

    #[test]
    fn commands_that_read() {
        for command in ["rg x src", "cd a; \\grep -n x f | head", "FOO=1 timeout 5 cat f", "git log -3", "x=1; /usr/bin/find . -name y", "for f in *; do sed -n 1,9p $f; done"] {
            assert!(command_reads(command), "{command}");
        }
        for command in ["amh todo list | grep x", "getagentsmd manager | head -40", "cat > f <<E", "cargo test 2>&1 | tail", "sed -i s/a/b/ f", "git push", "echo cat"] {
            assert!(!command_reads(command), "{command}");
        }
    }

    #[test]
    fn a_codex_agent_is_told_too() {
        let folder = std::env::temp_dir().join(format!("amh-reading-codex-{}", std::process::id()));
        let step = |command: &str| {
            let event = json!({"hook_event_name": "PostToolUse", "session_id": "s", "turn_id": "t", "model": "gpt-6.3-astra",
                "tool_name": "Bash", "tool_input": {"command": command}, "tool_response": "x".repeat(12_000)});
            answer(&event, &BTreeMap::new(), &folder)
        };
        assert_eq!(step("/home/me/.config/bin/command-limits run 'rg needle src'"), None);
        assert_eq!(step("/home/me/.config/bin/command-limits run 'cargo test'"), None);
        let told = step("cat file");
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(told.is_some_and(|text| text.contains("read 24k characters") && text.contains(r#""PostToolUse""#)));
    }

    #[test]
    fn simultaneous_hook_batches_count_once_per_turn() -> std::io::Result<()> {
        let folder = std::env::temp_dir().join(format!("amh-reading-race-{}", std::process::id()));
        let event = json!({"session_id":"s", "model":"opus", "prompt_id":"p",
            "tool_calls":[{"tool_name":"Read", "tool_response":"x".repeat(2500)}]});
        let start = std::sync::Barrier::new(8);
        let reminders = std::thread::scope(|scope| {
            let calls: Vec<_> = (0..8).map(|_| scope.spawn(|| {
                start.wait();
                answer(&event, &BTreeMap::new(), &folder)
            })).gather();
            calls.into_iter().filter_map(|call| call.join().expect("hook worker")).gather::<Vec<_>>()
        });
        std::fs::remove_dir_all(folder)?;
        assert_eq!(reminders.len(), 1);
        assert!(reminders[0].contains("You read 20k characters. Consider delegating"));
        Ok(())
    }

    #[test]
    fn an_expensive_agent_is_told_once_a_turn() {
        let folder = std::env::temp_dir().join(format!("amh-reading-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let step = |model: &str, turn: &str, agent: Option<&str>, chars: usize, values: &BTreeMap<String, String>| {
            let call = json!({"tool_name": "Read", "tool_input": {}, "tool_response": "x".repeat(chars)});
            let other = json!({"tool_name": "Bash", "tool_input": {"command": "amh task list"}, "tool_response": "x".repeat(90_000)});
            let mut event = json!({"session_id": "s", "model": model, "prompt_id": turn, "tool_calls": [call, other]});
            if let Some(agent) = agent {
                event["agent_id"] = agent.into();
            }
            answer(&event, values, &folder)
        };
        let none = BTreeMap::new();
        let opus = |turn: &str, chars: usize| step("claude-opus-5-6", turn, None, chars, &none);
        assert_eq!(opus("1", 12_000), None);
        assert!(opus("1", 12_345).is_some_and(|text| text.contains("read 24k characters") && text.contains("PostToolBatch")));
        assert_eq!(opus("1", 50_000), None, "once a turn");
        assert_eq!(opus("2", 19_999), None, "a new turn counts anew");
        assert_eq!(step("claude-opus-5-6", "2", Some("a1"), 99_999, &none), None, "a subagent is not told, and does not count");
        assert!(opus("2", 1).is_some());
        assert_eq!(step("claude-haiku-5-5", "3", None, 99_999, &none), None, "a cheap model may search");
        let off = [("remind.reading_chars".to_owned(), "0".to_owned())].into();
        assert_eq!(step("claude-opus-5-6", "4", None, 99_999, &off), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
