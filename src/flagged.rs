//! Claude Code sessions stopped by the model's safety classifier: Omnigent still reports them running, so amh reads the transcript.
// 🧑 "oak_browser has this and amh did not detect it. Perhaps an Omnigent problem?" (the terminal showed "Opus 5.5's safeguards flagged this session")

use std::path::PathBuf;
use std::sync::Mutex;

/// How long a flagged session may show no transcript progress before amh calls it stalled.
pub const QUIET_S: i64 = 3 * 60;

/// Where Claude Code keeps session `id`'s transcript, found once per session.
fn transcript(id: &str) -> Option<PathBuf> {
    static FOUND: Mutex<Vec<(String, PathBuf)>> = Mutex::new(Vec::new());
    if let Some(path) = FOUND.lock().ok()?.iter().find(|(known, _)| known == id).map(|(_, p)| p.clone()) {
        return Some(path);
    }
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return None;
    }
    let projects = PathBuf::from(std::env::var_os("HOME")?).join(".claude/projects");
    let path = std::fs::read_dir(projects).ok()?.flatten()
        // A link may lead to a network share that does not answer.
        .filter(|dir| dir.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|dir| dir.path().join(format!("{id}.jsonl"))).find(|p| p.is_file())?;
    FOUND.lock().ok()?.push((id.to_owned(), path.clone()));
    Some(path)
}

/// Why session `id` (Claude Code's own ID) is stalled after a safety stop, or None.
pub fn stalled(id: &str, now: i64) -> Option<String> {
    let path = transcript(id)?;
    let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
    let modified = modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    if now - modified < QUIET_S {
        return None;
    }
    // Only the tail matters: the last lines say whether the latest turn ended in a safety stop.
    let text = std::fs::read(&path).ok()?;
    let tail = String::from_utf8_lossy(&text[text.len().saturating_sub(64 * 1024)..]).into_owned();
    verdict(&tail, now - modified)
}

/// Whether the transcript's tail ends in a safety stop with no reply after it; `quiet_s` is how long it has not changed.
pub fn verdict(tail: &str, quiet_s: i64) -> Option<String> {
    let mut flagged = false;
    for line in tail.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if entry["refusalRetry"] == true
            || entry["refusedMessageId"].is_string()
            || (entry["type"] == "system" && entry["content"].as_str().is_some_and(|c| c.contains("safeguards")))
        {
            flagged = true;
        } else if entry["type"] == "assistant" {
            flagged = false;
        }
    }
    flagged.then(|| format!("stopped by the model's safety classifier; no progress for {} min (Omnigent still shows it running)", quiet_s / 60))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_safety_stop_with_no_reply_after_it_is_stalled() {
        let notice = r#"{"type":"system","subtype":"informational","content":"Opus 5.5's safeguards stopped the response above · continuing once with that noted"}"#;
        let retry = r#"{"type":"user","refusalRetry":true,"refusedMessageId":"msg_1"}"#;
        let request = r#"{"type":"api-request"}"#;
        let reply = r#"{"type":"assistant","message":{"content":[]}}"#;
        let stopped = [reply, notice, retry, request].join("\n");
        assert!(super::verdict(&stopped, 240).is_some_and(|why| why.contains("4 min")));
        let recovered = [notice, retry, request, reply].join("\n");
        assert_eq!(super::verdict(&recovered, 240), None);
        assert_eq!(super::verdict(reply, 240), None);
    }
}
