//! Human messages through the configured Zulip bot; Gmail remains external-mail intake.

use crate::shared::{GatherExt as _, AddAll as _, SortShared as _};
use crate::{mail, settings};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path, time::Duration};

type Settings = BTreeMap<String, String>;

// The human is messaged over Zulip instead of email.
pub fn enabled(settings: &Settings) -> bool {
    settings::get(settings, "human.transport") == "zulip"
}

pub(crate) fn credentials(settings: &Settings) -> Result<Settings, String> {
    let path = settings::get(settings, "zulip.env_file");
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read Zulip credentials: {error}"))?;
    let mut values = Settings::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        if let Some((key, value)) = line.strip_prefix("export ").unwrap_or(line).split_once('=') {
            values.insert(
                key.trim().to_owned(),
                value.trim().trim_matches(['\'', '"']).to_owned(),
            );
        }
    }
    if let Some(key) = values.get_mut("ZULIP_BOT_API_KEY") {
        *key = crate::secrets::value(settings, key)?;
    }
    for key in ["ZULIP_BOT_EMAIL", "ZULIP_BOT_API_KEY", "ZULIP_SITE"] {
        if settings::get(&values, key).is_empty() {
            return Err(format!("Zulip credentials are missing {key}"));
        }
    }
    Ok(values)
}

/// The guests' private channels (`guest.zulip_streams`, comma-separated): what guests post there goes to the guest agent, and `amh tell guest` answers there.
// Guests have their own Zulip accounts, set up through their email.
pub fn guest_streams(settings: &Settings) -> Vec<String> {
    settings::get(settings, "guest.zulip_streams")
        .split(',')
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .gather()
}

/// Posts in `stream` after `cursor` by anyone but this bot, oldest first.
pub fn guest_posts(settings: &Settings, stream: &str, cursor: u64) -> Result<Vec<Value>, String> {
    let bot = bot_id(settings)?;
    let narrow = json!([{"operator":"stream","operand":stream}]);
    let result = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", cursor.to_string()),
            ("num_before", "0".to_owned()),
            ("num_after", "100".to_owned()),
            ("include_anchor", "false".to_owned()),
            ("apply_markdown", "false".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?;
    Ok(result["messages"]
        .as_array()
        .ok_or("Zulip response has no messages")?
        .iter()
        // The human's own posts there are not the guest's.
        .filter(|message| {
            let sender = message["sender_id"].as_u64();
            sender != Some(bot) && sender.map(|id| id.to_string()).as_deref() != Some(settings::get(settings, "zulip.human_id"))
        })
        .cloned()
        .gather())
}

/// Upload one file as this machine's bot; returns (file name, `/user_uploads/...` link).
pub fn upload(settings: &Settings, path: &Path) -> Result<(String, String), String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("attachment filename is not UTF-8")?;
    upload_bytes(settings, name, &fs::read(path).map_err(|error| format!("cannot read attachment: {error}"))?)
}

/// As `upload`, for a file named `name` that holds `data`.
pub fn upload_bytes(settings: &Settings, name: &str, data: &[u8]) -> Result<(String, String), String> {
    let filename = name.replace(['"', '\r', '\n', '\\'], "_");
    let boundary = format!(
        "amh-upload-{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let mut bytes = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n").into_bytes();
    bytes.add_all(data);
    bytes.add_all(format!("\r\n--{boundary}--\r\n").as_bytes());
    let uploaded = request(settings, "UPLOAD", "user_uploads", &[], Some((&boundary, bytes)))?;
    let url = uploaded["uri"].as_str().ok_or("Zulip upload has no URI")?;
    Ok((filename, url.to_owned()))
}

/// One upload (`REALM/RANDOM/NAME`, already validated) as bytes, at most `limit`.
/// The bot's credentials go only to this site's `/user_uploads/` path, with redirects off; a redirect (e.g. to cloud storage) is followed without credentials.
pub fn fetch_upload(settings: &Settings, path: &str, limit: u64) -> Result<Vec<u8>, String> {
    let values = credentials(settings)?;
    let site = settings::get(&values, "ZULIP_SITE").trim_end_matches('/').to_owned();
    let auth = STANDARD.encode(format!(
        "{}:{}",
        settings::get(&values, "ZULIP_BOT_EMAIL"),
        settings::get(&values, "ZULIP_BOT_API_KEY")
    ));
    static NO_REDIRECT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    let authed = NO_REDIRECT.get_or_init(|| {
        crate::http::builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(120)))
            .build()
            .into()
    });
    let read = |mut response: ureq::http::Response<ureq::Body>| -> Result<Vec<u8>, String> {
        let status = response.status().as_u16();
        if status != 200 {
            return Err(format!("download failed: HTTP {status}"));
        }
        let bytes = response.body_mut().with_config().limit(limit + 1).read_to_vec().map_err(|e| format!("download failed: {e}"))?;
        if bytes.len() as u64 > limit {
            return Err(format!("download is over the {limit}-byte limit"));
        }
        Ok(bytes)
    };
    let first = authed
        .get(&format!("{site}/user_uploads/{path}"))
        .header("Authorization", &format!("Basic {auth}"))
        .call()
        .map_err(|e| format!("download failed: {e}"))?;
    if !first.status().is_redirection() {
        return read(first);
    }
    let location = first
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .ok_or("download redirect has no location")?;
    let next = match location.starts_with('/') {
        true => format!("{site}{location}"),
        false => location.to_owned(),
    };
    if !next.starts_with("https://") {
        return Err("download redirect is not https".to_owned());
    }
    // A plain agent: no credentials, redirects allowed.
    read(http().get(&next).call().map_err(|e| format!("download failed: {e}"))?)
}

pub fn post_in(settings: &Settings, stream: &str, topic: &str, content: &str) -> Result<String, String> {
    let sent = api(
        settings,
        "POST",
        "messages",
        &[
            ("type", "stream".to_owned()),
            ("to", stream.to_owned()),
            ("topic", topic.to_owned()),
            ("content", content.to_owned()),
        ],
    )?;
    Ok(format!("zulip:{}", sent["id"].as_u64().ok_or("Zulip send has no ID")?))
}

/// The uploads a Zulip message links to (`/user_uploads/...`), as (file name, bytes); one that cannot be fetched is skipped.
pub fn uploads(settings: &Settings, content: &str) -> Vec<(String, Vec<u8>)> {
    let Ok(values) = credentials(settings) else { return Vec::new() };
    let site = settings::get(&values, "ZULIP_SITE").trim_end_matches('/').to_owned();
    let auth = STANDARD.encode(format!(
        "{}:{}",
        settings::get(&values, "ZULIP_BOT_EMAIL"),
        settings::get(&values, "ZULIP_BOT_API_KEY")
    ));
    let mut found = Vec::new();
    for piece in content.split("](/user_uploads/").skip(1) {
        let Some(path) = piece.split(')').next() else { continue };
        let name = path.rsplit('/').next().unwrap_or_default().to_owned();
        let fetched = http()
            .get(&format!("{site}/user_uploads/{path}"))
            .header("Authorization", &format!("Basic {auth}"))
            .call()
            .ok()
            .and_then(|mut response| response.body_mut().with_config().limit(10 << 20).read_to_vec().ok());
        if let Some(bytes) = fetched {
            found.push((name, bytes));
        }
    }
    found
}

/// One HTTP client for every Zulip call, so its TLS connections are reused instead of set up anew for each request.
// Full idle must cost little CPU and memory.
fn http() -> &'static ureq::Agent {
    crate::store::outside_lock("a Zulip call");
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
        crate::http::builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into()
    })
}

/// Zulip calls this process made in the current minute, to tell who burns the rate limit.
/// A minute with more than 60 calls is logged with its callers (method, path, the thread that called), most first.
fn count_call(method: &str, path: &str) -> u64 {
    static MINUTE: std::sync::Mutex<(u64, BTreeMap<String, u64>)> = std::sync::Mutex::new((0, BTreeMap::new()));
    let minute = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs() / 60);
    let Ok(mut state) = MINUTE.lock() else { return 0 };
    if state.0 != minute {
        let total: u64 = state.1.values().sum();
        if total > 60 {
            let mut top: Vec<_> = state.1.iter().gather();
            top.shared_sort_by(|a, b| b.1.cmp(a.1));
            let listed: Vec<String> = top.iter().take(8).map(|(key, n)| format!("{n} {key}")).gather();
            eprintln!("amh: {total} Zulip calls last minute: {}", listed.join(", "));
        }
        *state = (minute, BTreeMap::new());
    }
    let resource = path.split('/').take(2).map(|part| if part.bytes().all(|b| b.is_ascii_digit()) { "N" } else { part }).gather::<Vec<_>>().join("/");
    let key = format!("{method} {resource} [{}]", std::thread::current().name().unwrap_or("main"));
    *state.1.entry(key).or_default() += 1;
    state.1.values().sum()
}

/// A client whose timeout outlasts Zulip's long poll for events.
fn long_poll_http() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
        crate::http::builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(120)))
            .build()
            .into()
    })
}

/// Whether the last wait on Zulip's event push succeeded, so the human's messages arrive without polling.
pub static PUSH_LIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Zulip's own push of new messages: `wake` gets a unit for each batch of events with a message from the human (other posts, such as the bot's own, would make intake run constantly), so intake need not wait for its next poll.
///
/// Never returns; a lost queue is registered anew, and any other failure waits a few seconds, since the periodic poll still finds every message.
// Messages arrive with a short response time.
pub fn push_wakeups(settings_now: fn() -> Result<Settings, String>, wake: std::sync::mpsc::Sender<()>, log: fn(&str)) -> ! {
    let mut queue: Option<(String, i64)> = None;
    let mut told_off = false;
    // After a panic it still says so of the run before.
    PUSH_LIVE.store(false, std::sync::atomic::Ordering::Relaxed);
    loop {
        // Looked at again and again, so that Zulip works soon after it is set up; said once, as many people never use it.
        if settings_now().is_ok_and(|settings| !enabled(&settings)) {
            PUSH_LIVE.store(false, std::sync::atomic::Ordering::Relaxed);
            if !told_off {
                log("Zulip push: Zulip is not set up; waiting quietly until it is");
                told_off = true;
            }
            std::thread::sleep(Duration::from_secs(5));
            continue;
        }
        told_off = false;
        let step = settings_now().and_then(|settings| {
            let human = settings::get(&settings, "zulip.human_id").parse::<u64>().map_err(|_| "invalid zulip.human_id")?;
            let (id, last) = match queue.clone() {
                Some(known) => known,
                None => {
                    let made = api(&settings, "POST", "register", &[("event_types", "[\"message\"]".to_owned()), ("apply_markdown", "false".to_owned())])?;
                    (made["queue_id"].as_str().ok_or("Zulip gave no queue ID")?.to_owned(), made["last_event_id"].as_i64().unwrap_or(-1))
                }
            };
            let polled = request(&settings, "GET", "events", &[("queue_id", id.clone()), ("last_event_id", last.to_string())], None);
            if polled.as_ref().is_err_and(|error| error.contains("Bad event queue")) {
                queue = None;
            }
            let got = polled?;
            let events = got["events"].as_array().ok_or("Zulip gave no events")?;
            let last = events.iter().filter_map(|event| event["id"].as_i64()).fold(last, i64::max);
            if events.iter().any(|event| event["type"] == "message" && event["message"]["sender_id"].as_u64() == Some(human)) {
                log("Zulip push: message event from the human; waking intake");
                let _ = wake.send(());
            }
            queue = Some((id, last));
            Ok(())
        });
        PUSH_LIVE.store(step.is_ok(), std::sync::atomic::Ordering::Relaxed);
        if let Err(error) = step {
            log(&format!("Zulip push: {error}; retrying in 5 s"));
            std::thread::sleep(Duration::from_secs(5));
        }
    }
}

/// This bot's Zulip user ID, asked once per process (each machine's bot is fixed by its `zulip.env`).
pub(crate) fn bot_id(settings: &Settings) -> Result<u64, String> {
    static ID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    if let Some(id) = ID.get() {
        return Ok(*id);
    }
    let id = api(settings, "GET", "users/me", &[])?["user_id"].as_u64().ok_or("Zulip profile has no user ID")?;
    Ok(*ID.get_or_init(|| id))
}

pub(crate) fn api(
    settings: &Settings,
    method: &str,
    path: &str,
    fields: &[(&str, String)],
) -> Result<Value, String> {
    request(settings, method, path, fields, None)
}

/// Whether the human has not read bot message `id`, from its Zulip read receipts.
pub(crate) fn unread_by_human(settings: &Settings, id: u64) -> Result<bool, String> {
    let human = settings::get(settings, "zulip.human_id").parse::<u64>();
    let human = human.map_err(|_| "invalid zulip.human_id")?;
    let path = format!("messages/{id}/read_receipts");
    let receipts = match api(settings, "GET", &path, &[]) {
        // A message deleted since it was listed is no longer waiting to be read.
        Err(error) if error.contains("Invalid message") => return Ok(false),
        receipts => receipts?,
    };
    let readers = receipts["user_ids"]
        .as_array()
        .ok_or("Zulip gave no read receipts")?;
    Ok(!readers.iter().any(|reader| reader.as_u64() == Some(human)))
}

/// Each bot message in the human's channel that the human has not read, among the newest `CHECKED`, oldest first: its ID, topic, and text.
///
/// A message once read stays read, so read IDs are remembered in SQLite record `amh-zulip-read.txt` and not asked about again.
// Every unread message is counted, so that none escapes the request to compress them.
pub fn unread(
    settings: &Settings,
    state_dir: &Path,
) -> Result<Vec<(u64, String, String, i64)>, String> {
    const CHECKED: usize = 150;
    let bot = bot_id(settings)?;
    let stream = settings::get(settings, "zulip.stream_id").parse::<u64>();
    let stream = stream.map_err(|_| "counting unread Zulip messages needs zulip.stream_id")?;
    let narrow =
        json!([{"operator":"sender","operand":bot},{"operator":"stream","operand":stream}]);
    let result = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", "newest".to_owned()),
            ("num_before", CHECKED.to_string()),
            ("num_after", "0".to_owned()),
            ("apply_markdown", "false".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?;
    let messages = result["messages"]
        .as_array()
        .ok_or("Zulip response has no messages")?;
    let store = crate::store::Store {
        root: settings::work_logs(settings),
        state_dir: state_dir.to_owned(),
    };
    let known = store.record("amh-zulip-read.txt")?;
    let known: Vec<u64> = known.lines().filter_map(|id| id.parse().ok()).gather();
    let (mut read, mut waiting) = (Vec::new(), Vec::new());
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    for message in messages {
        let Some(id) = message["id"].as_u64() else {
            continue;
        };
        if known.contains(&id) || !unread_by_human(settings, id)? {
            read.push(id);
        } else {
            waiting.push((
                id,
                text(&message["subject"]),
                text(&message["content"]),
                message["timestamp"].as_i64().unwrap_or_default(),
            ));
        }
    }
    let read = crate::database::Database::open(&state_dir.join("amh.sqlite3"))?.remember_ids(
        "amh-zulip-read.txt",
        &read,
        CHECKED,
    )?;
    waiting.retain(|(id, _, _, _)| !read.contains(id));
    Ok(waiting)
}

/// Tell an agent that just sent an update which of its task's earlier updates the human has not read, to merge them.
pub fn consolidation_reminder(
    settings: &Settings,
    tag: &str,
    current: &str,
) -> Result<String, String> {
    if settings::get(settings, "zulip.consolidation_reminder") == "false" {
        return Ok(String::new());
    }
    // Report topics stay separate updates, so nothing in them is merged, as in the `mail::replace_reminder` exemption.
    if report_topic(settings, tag) {
        return Ok(String::new());
    }
    let bot = bot_id(settings)?;
    let stream = settings::get(settings, "zulip.stream_id");
    let mut narrow = vec![json!({"operator":"sender","operand":bot})];
    if stream.is_empty() {
        let human: u64 = settings::get(settings, "zulip.human_id")
            .parse()
            .map_err(|_| "invalid zulip.human_id")?;
        narrow.push(json!({"operator":"dm","operand":human}));
    } else {
        let stream: u64 = stream.parse().map_err(|_| "invalid zulip.stream_id")?;
        narrow.push(json!({"operator":"stream","operand":stream}));
        narrow.push(json!({"operator":"topic","operand":tag}));
    }
    let result = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", "newest".to_owned()),
            ("num_before", "100".to_owned()),
            ("num_after", "0".to_owned()),
            ("apply_markdown", "false".to_owned()),
            ("narrow", Value::Array(narrow).to_string()),
        ],
    )?;
    let messages = result["messages"]
        .as_array()
        .ok_or("Zulip response has no messages")?;
    // Every agent with more than one unread message is told to merge them.
    const NEWEST: usize = 20;
    let mut ids = Vec::new();
    match stream.parse::<u64>() {
        // One call per unread update: see `mergeable`.
        Ok(stream) => ids.add_all(
            mergeable(settings, stream, tag, messages, bot, &[current.to_owned()])?
                .into_iter()
                .map(|(id, text)| format!("{id} {}", preview(&text)))
                .take(NEWEST),
        ),
        Err(_) => {
            let prior = retained_updates(messages, bot, tag, current);
            for id in prior
                .iter()
                .rev()
                .take(NEWEST)
                .filter_map(|message| message["id"].as_u64())
            {
                // A message the human replied after cannot be replaced, so asking to merge it only repeats.
                if unread_by_human(settings, id)? && !answered(settings, id)? {
                    let text = without_header(prior.iter().find(|m| m["id"].as_u64() == Some(id)).and_then(|m| m["content"].as_str()).unwrap_or_default(), tag);
                    ids.push(format!("zulip:{id} {}", preview(&text)));
                }
            }
        }
    }
    // The previous turn's message and the newest one may stay unread.
    // An empty `current` means no message was just sent (the turn told the human with amh earlier): the newest unread one is among `ids`.
    if ids.len() + usize::from(!current.is_empty()) <= UNREAD_MAX {
        return Ok(String::new());
    }
    if current.is_empty() {
        return Ok(format!(
            "The human has not read {} of your updates of this task:\n{}\nAt most {UNREAD_MAX} may stay unread. Merge now: read them with `amh mail unread`, send ONE update that holds everything still worth reading from the oldest ones, with --replaces for each of those IDs (the zulip:N part); the newest may stay as it is when it is about something else. Human messages, and yours that the human replied after, are never replaced.",
            ids.len(),
            ids.iter().map(|id| format!("- {id}")).gather::<Vec<_>>().join("\n")
        ));
    }
    Ok(format!(
        "The human has not read {} earlier update(s) of this task:\n{}\nWith the message you just sent that is too many: at most {UNREAD_MAX} may stay unread. Merge now: read them with `amh mail unread`, send ONE update that holds everything still worth reading from these earlier ones, with --replaces for each of these IDs (the zulip:N part); the message you just sent may stay as it is when it is about something else. Human messages, and yours that the human replied after, are never replaced.",
        ids.len(),
        ids.iter().map(|id| format!("- {id}")).gather::<Vec<_>>().join("\n")
    ))
}

/// How many updates of one task the human may have unread. Questions, and updates before the human's last message in the topic, do not count (`mergeable`).
// Two unread messages let the human answer the first while the agent's second waits, like a sliding window.
pub const UNREAD_MAX: usize = 2;

/// An update as the agent sees it in a merge reminder: its first 20 characters and how many more there are.
// A preview, not a bare ID, tells the agent which message it replaces.
pub fn preview(text: &str) -> String {
    let flat = text.split_whitespace().gather::<Vec<_>>().join(" ");
    let total = flat.chars().count();
    let head: String = flat.chars().take(20).gather();
    match total.saturating_sub(20) {
        0 => format!("\"{head}\""),
        more => format!("\"{head}…\" (+{more} chars)"),
    }
}

/// The task's earlier updates the human has not read and did not reply after, newest first; reports and IDs in `skip` are left out.
// Of several messages the human has not read, one replacement holds only what is still current and worth reading.
pub fn unread_earlier(settings: &Settings, tag: &str, skip: &[String]) -> Result<Vec<String>, String> {
    if report_topic(settings, tag) || settings::get(settings, "zulip.stream_id").is_empty() {
        return Ok(Vec::new());
    }
    let bot = bot_id(settings)?;
    let stream: u64 = settings::get(settings, "zulip.stream_id")
        .parse()
        .map_err(|_| "invalid zulip.stream_id")?;
    let narrow = json!([
        {"operator":"sender","operand":bot},
        {"operator":"stream","operand":stream},
        {"operator":"topic","operand":tag}
    ]);
    let result = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", "newest".to_owned()),
            ("num_before", "20".to_owned()),
            ("num_after", "0".to_owned()),
            ("apply_markdown", "false".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?;
    let messages = result["messages"]
        .as_array()
        .ok_or("Zulip response has no messages")?;
    // The start of each message shows which is which.
    Ok(mergeable(settings, stream, tag, messages, bot, skip)?
        .into_iter()
        .map(|(id, text)| format!("{id}:\n{}", text.lines().map(|line| format!("> {line}")).gather::<Vec<_>>().join("\n")))
        .gather())
}

/// Whether an update asks the human something: a question mark (ASCII or full-width) outside quoted lines.
pub fn asks_the_human(body: &str) -> bool {
    body.lines()
        .filter(|line| !line.trim_start().starts_with('>'))
        .any(|line| line.contains('?') || line.contains('？'))
}

/// The words that tell one question from another: longer than 3 letters, or numbers, in lower case.
fn telling_words(text: &str) -> std::collections::BTreeSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() > 3 || (!word.is_empty() && word.chars().all(|c| c.is_ascii_digit())))
        .map(str::to_owned)
        .gather()
}

/// Whether message `body` already asks the question `what`: it asks something, and holds at least 6 in 10 of the telling words of `what`.
pub fn asks_same(body: &str, what: &str) -> bool {
    let wanted = telling_words(what);
    let found = telling_words(body);
    wanted.len() >= 3 && asks_the_human(body) && wanted.intersection(&found).count() * 10 >= wanted.len() * 6
}

/// Whether a message to the human among `messages` (oldest first) asks `what` and the human wrote nothing after it.
fn asked_since_reply(messages: &[Value], bot: u64, human: u64, what: &str) -> bool {
    messages
        .iter()
        .rev()
        .take_while(|message| message["sender_id"].as_u64() != Some(human))
        .any(|message| message["sender_id"].as_u64() == Some(bot) && asks_same(message["content"].as_str().unwrap_or_default(), what))
}

/// Whether the task's thread already shows the human the question `what`, unanswered.
// The same question must not reach the human again.
pub fn already_asked(settings: &Settings, tag: &str, what: &str) -> Result<bool, String> {
    let stream = match task_stream(settings, tag) {
        Some(name) => json!(name),
        None => match settings::get(settings, "zulip.stream_id") {
            "" => return Ok(false),
            id => json!(id.parse::<u64>().map_err(|_| "invalid zulip.stream_id")?),
        },
    };
    let human: u64 = settings::get(settings, "zulip.human_id").parse().map_err(|_| "invalid zulip.human_id")?;
    let narrow = json!([{"operator":"stream","operand":stream}, {"operator":"topic","operand":tag}]);
    let result = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", "newest".to_owned()),
            ("num_before", "20".to_owned()),
            ("num_after", "0".to_owned()),
            ("apply_markdown", "false".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?;
    let messages = result["messages"].as_array().ok_or("Zulip response has no messages")?;
    Ok(asked_since_reply(messages, bot_id(settings)?, human, what))
}

#[cfg(test)]
mod same_question_tests {
    use serde_json::json;

    const REPORT: &str = "[t]\n\nThe pages load faster now.\n- Which color should the search button have, green or blue?\n- The footer still shows an outdated year.";
    const ITEM: &str = "Should the search button have a green or a blue color?";

    #[test]
    fn a_reworded_question_is_the_same_and_another_one_is_not() {
        assert!(super::asks_same(REPORT, ITEM));
        assert!(!super::asks_same(REPORT, "May I post the crash report as a public issue on GitHub?"));
        assert!(!super::asks_same("The search button has a blue color now, not a green one.", ITEM), "a message that asks nothing");
        assert!(!super::asks_same("Pick a name?", "Pick a name"), "too short to tell");
    }

    #[test]
    #[ignore = "reads the configured live Zulip account without sending messages"]
    fn live_already_asked() -> Result<(), String> {
        let settings = crate::settings::load()?;
        let of = |name: &str| std::env::var(name).map_err(|_| format!("set {name}"));
        println!("already asked: {}", super::already_asked(&settings, &of("AMH_TEST_TOPIC")?, &of("AMH_TEST_QUESTION")?)?);
        Ok(())
    }

    #[test]
    fn a_question_counts_as_shown_only_until_the_human_writes() {
        let (bot, human) = (1, 2);
        let from = |sender: u64, content: &str| json!({"sender_id": sender, "content": content});
        assert!(super::asked_since_reply(&[from(human, "hi"), from(bot, REPORT), from(bot, "[t]\n\nMore news.")], bot, human, ITEM));
        assert!(!super::asked_since_reply(&[from(bot, REPORT), from(human, "what?")], bot, human, ITEM));
        assert!(!super::asked_since_reply(&[from(3, REPORT)], bot, human, ITEM), "another agent's message is not one to the human");
    }
}

/// Whether an earlier update may be merged away and listed in the merge reminder: never a question.
fn mergeable_content(content: &str) -> bool {
    !asks_the_human(content)
}

/// Whether bot message `id` is one `--replaces` must keep: the human replied after it, or it asks a question.
fn protected(settings: &Settings, id: u64) -> Result<bool, String> {
    let message = match api(settings, "GET", &format!("messages/{id}"), &[("apply_markdown", "false".to_owned())]) {
        Err(error) if error.contains("Invalid message") => return Ok(false),
        message => message?,
    };
    let message = &message["message"];
    // A report channel's daily roll-up replaces the day's reports, but headlines with a "?" counted as questions and reports before the human's last reply as answered, so none were deleted.
    // In a report topic only the report the human replied to directly (the topic's next message is theirs) is kept.
    if report_topic(settings, message["subject"].as_str().unwrap_or_default()) {
        return replied_directly(settings, message, id);
    }
    if answered(settings, id)? {
        return Ok(true);
    }
    Ok(!mergeable_content(message["content"].as_str().unwrap_or_default()))
}

/// A report topic (`weather`, `weekly digest`, ...), whose messages are automated reports, not agents' questions.
pub fn report_topic(settings: &Settings, topic: &str) -> bool {
    let topic = topic.trim();
    !settings::get(settings, &format!("zulip.report_streams.{topic}")).is_empty()
}

/// Whether the message right after `id` in its topic is the human's, i.e. the human replied to this one.
fn replied_directly(settings: &Settings, message: &Value, id: u64) -> Result<bool, String> {
    let human: u64 = settings::get(settings, "zulip.human_id")
        .parse()
        .map_err(|_| "invalid zulip.human_id")?;
    let Some(stream) = message["stream_id"].as_u64() else {
        return Ok(false);
    };
    let narrow = json!([
        {"operator":"stream","operand":stream},
        {"operator":"topic","operand":message["subject"].as_str().unwrap_or_default()}
    ]);
    let after = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", id.to_string()),
            ("num_before", "0".to_owned()),
            ("num_after", "1".to_owned()),
            ("include_anchor", "false".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?;
    Ok(next_is_human(&after, human))
}

/// Pure: whether the first message of a `GET messages` answer is from `human`.
fn next_is_human(after: &Value, human: u64) -> bool {
    after["messages"]
        .as_array()
        .and_then(|list| list.first())
        .is_some_and(|next| next["sender_id"].as_u64() == Some(human))
}

/// The task's updates newer than the human's last message in the topic and not yet read, newest first.
///
/// Updates before the human's last message were answered and are never merged; the first read update ends the search, since reading a topic reads what came before.
/// That keeps Zulip calls to one per unread update plus one, under the rate limit.
fn mergeable(
    settings: &Settings,
    stream: u64,
    tag: &str,
    messages: &[Value],
    bot: u64,
    skip: &[String],
) -> Result<Vec<(String, String)>, String> {
    let human: u64 = settings::get(settings, "zulip.human_id")
        .parse()
        .map_err(|_| "invalid zulip.human_id")?;
    let narrow = json!([
        {"operator":"sender","operand":human},
        {"operator":"stream","operand":stream},
        {"operator":"topic","operand":tag}
    ]);
    let last_human = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", "newest".to_owned()),
            ("num_before", "1".to_owned()),
            ("num_after", "0".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?["messages"]
        .as_array()
        .and_then(|found| found.last())
        .and_then(|message| message["id"].as_u64())
        .unwrap_or(0);
    let mut earlier = Vec::new();
    for message in retained_updates(messages, bot, tag, "").iter().rev() {
        let Some(id) = message["id"].as_u64() else { continue };
        if id < last_human {
            break;
        }
        let key = format!("zulip:{id}");
        if skip.contains(&key) {
            continue;
        }
        if !unread_by_human(settings, id)? {
            break;
        }
        if !mergeable_content(message["content"].as_str().unwrap_or_default()) {
            continue;
        }
        earlier.push((key, without_header(message["content"].as_str().unwrap_or_default(), tag)));
    }
    Ok(earlier)
}

/// An update's text without its `[tag]` header line.
fn without_header(content: &str, tag: &str) -> String {
    match content.split_once('\n') {
        Some((first, rest)) if is_header(first, tag) => rest.trim().to_owned(),
        _ => content.trim().to_owned(),
    }
}

/// Whether `line` is the header amh puts on the task's updates: `[tag]` alone (no subject) or `[tag] title`.
// Matching only `[tag] ` misses a bare `[tag]` header, so nothing would be merged.
fn is_header(line: &str, tag: &str) -> bool {
    let line = line.trim_end();
    line == format!("[{tag}]") || line.starts_with(&format!("[{tag}] "))
}

/// The bot's earlier updates of the task.
fn retained_updates(messages: &[Value], bot: u64, tag: &str, current: &str) -> Vec<Value> {
    messages
        .iter()
        .filter(|message| {
            message["sender_id"].as_u64() == Some(bot)
                && message["id"]
                    .as_u64()
                    .is_some_and(|id| format!("zulip:{id}") != current)
                && message["content"]
                    .as_str()
                    .is_some_and(|body| is_header(body.lines().next().unwrap_or_default(), tag))
        })
        .cloned()
        .gather()
}

fn request(
    settings: &Settings,
    method: &str,
    path: &str,
    fields: &[(&str, String)],
    upload: Option<(&str, Vec<u8>)>,
) -> Result<Value, String> {
    let values = credentials(settings)?;
    let site = settings::get(&values, "ZULIP_SITE").trim_end_matches('/');
    if !site.starts_with("https://") {
        return Err("Zulip site must use HTTPS".to_owned());
    }
    let auth = STANDARD.encode(format!(
        "{}:{}",
        settings::get(&values, "ZULIP_BOT_EMAIL"),
        settings::get(&values, "ZULIP_BOT_API_KEY")
    ));
    let calls = count_call(method, path);
    let agent = if path == "events" { long_poll_http() } else { http() };
    let url = format!("{site}/api/v1/{path}");
    let response = match method {
        "UPLOAD" => {
            let (boundary, bytes) = upload.ok_or("missing Zulip upload")?;
            agent
                .post(&url)
                .header("Authorization", &format!("Basic {auth}"))
                .header(
                    "Content-Type",
                    &format!("multipart/form-data; boundary={boundary}"),
                )
                .send(bytes)
        }
        "GET" => agent
            .get(&url)
            .header("Authorization", &format!("Basic {auth}"))
            .query_pairs(fields.iter().map(|(key, value)| (*key, value.as_str())))
            .call(),
        "DELETE" => agent
            .delete(&url)
            .header("Authorization", &format!("Basic {auth}"))
            .call(),
        "PATCH" => agent
            .patch(&url)
            .header("Authorization", &format!("Basic {auth}"))
            .send_form(fields.iter().map(|(key, value)| (*key, value.as_str()))),
        _ => agent
            .post(&url)
            .header("Authorization", &format!("Basic {auth}"))
            .send_form(fields.iter().map(|(key, value)| (*key, value.as_str()))),
    };
    let mut response =
        response.map_err(|error| format!("Zulip {method} {path} failed: {error}"))?;
    let result: Value = response
        .body_mut()
        .read_json()
        .map_err(|error| format!("invalid Zulip response: {error}"))?;
    if result["result"] != "success" {
        return Err(format!("Zulip request failed: {} ({method} {path}; this process made {calls} Zulip calls in the last minute)", result["msg"]));
    }
    Ok(result)
}

/// `body` with each `[switch: TASK]` line naming the bare task tag: trimmed, without `.md`.
pub fn switch_lines(body: &str) -> String {
    body.lines()
        .map(|line| match line.trim().strip_prefix("[switch:").and_then(|rest| rest.strip_suffix(']')) {
            Some(task) => format!("[switch: {}]", task.trim().trim_end_matches(".md")),
            None => line.to_owned(),
        })
        .gather::<Vec<_>>()
        .join("\n")
}

/// The task the last `[switch: TASK]` line names.
fn switch_target(body: &str) -> Option<String> {
    body.lines().rev().find_map(|line| {
        let task = line.trim().strip_prefix("[switch:")?.strip_suffix(']')?.trim();
        (!task.is_empty()).then(|| task.to_owned())
    })
}

/// Whether the bot has posted in topic `tag` of the main channel.
fn topic_exists(settings: &Settings, tag: &str) -> Result<bool, String> {
    let stream: u64 = settings::get(settings, "zulip.stream_id")
        .parse()
        .map_err(|_| "invalid zulip.stream_id")?;
    let narrow = json!([{"operator":"stream","operand":stream},{"operator":"topic","operand":tag}]);
    let found = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", "newest".to_owned()),
            ("num_before", "1".to_owned()),
            ("num_after", "0".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?;
    Ok(found["messages"].as_array().is_some_and(|m| !m.is_empty()))
}

pub fn send(
    settings: &Settings,
    state: &Path,
    tag: &str,
    subject: &str,
    body: &str,
    sender: &str,
    attachments: &[std::path::PathBuf],
) -> Result<String, String> {
    let said_s: Option<i64> = settings::get(settings, REPLY_SAID_S).parse().ok();
    if let Some(path) = pending_match(&state.join("amh-zulip-pending"), tag, subject, body, said_s)? {
        return Err(format!(
            "the same Zulip send has uncertain delivery, retained at {}; verify delivery and resolve that payload before retrying",
            path.display()
        ));
    }
    // A duplicate message from one task within a short window is refused; `replies` itself knows which replies it sent.
    if sender != mail::WATCHER && said_s.is_none() {
        recent_duplicate(state, tag, subject, body)?;
    }
    let written = body;
    // A `[switch: TASK]` line also works without `.md`: it names the task's topic, which must exist before the client follows it.
    let body = &switch_lines(body);
    if let Some(target) = switch_target(body).filter(|target| target != tag)
        && !settings::get(settings, "zulip.stream_id").is_empty()
        && !topic_exists(settings, &target)?
    {
        crate::topics::open(settings, &target)?;
    }
    let recipient = settings::get(settings, "zulip.human_id");
    let id: u64 = recipient
        .parse()
        .map_err(|_| "zulip.human_id must be the human's numeric user ID")?;
    let header = format!("[{tag}] {}", mail::bare(subject));
    let mut content = format!("{}\n\n{body}", header.trim_end());
    let mut total_bytes = 0u64;
    for path in attachments {
        let size = fs::metadata(path)
            .map_err(|error| format!("cannot inspect attachment: {error}"))?
            .len();
        total_bytes = total_bytes
            .checked_add(size)
            .ok_or("attachment size overflow")?;
        if total_bytes > 20 << 20 {
            return Err("attachments exceed 20 MB".to_owned());
        }
    }
    for path in attachments {
        let (name, url) = upload(settings, path)?;
        content.push_str(&format!("\n\n[{}]({url})", name.replace(['[', ']'], "_")));
    }
    let stream = settings::get(settings, "zulip.stream_id");
    let mut fields = vec![("content", content)];
    // Reports and urgent reports have their own channels.
    let report_stream = settings::get(
        settings,
        &format!("zulip.report_streams.{}", mail::bare(subject).trim()),
    );
    // The urgent channel stays on top while it has anything and gives push notifications.
    let urgent = urgent_stream(settings).filter(|_| settings::get(settings, URGENT_NOW) == "true");
    // A report keeps its own channel even when called urgent.
    if let Some(channel) = urgent.filter(|_| report_stream.is_empty()) {
        fields.add_all([
            ("type", "stream".to_owned()),
            ("to", channel.to_owned()),
            ("topic", tag.to_owned()),
        ]);
    } else if !report_stream.is_empty() {
        fields.add_all([
            ("type", "stream".to_owned()),
            ("to", report_stream.to_owned()),
            ("topic", mail::bare(subject).trim().to_owned()),
        ]);
    } else if let Some(channel) = task_stream(settings, tag) {
        fields.add_all([
            ("type", "stream".to_owned()),
            ("to", channel.to_owned()),
            ("topic", tag.to_owned()),
        ]);
    } else if stream.is_empty() {
        fields.add_all([
            ("type", "direct".to_owned()),
            ("to", json!([id]).to_string()),
        ]);
    } else {
        let stream: u64 = stream.parse().map_err(|_| "invalid zulip.stream_id")?;
        fields.add_all([
            ("type", "stream".to_owned()),
            ("to", stream.to_string()),
            ("topic", tag.to_owned()),
        ]);
    }
    // A reply from Zulip that is not JSON is handled by checking delivery and retrying.
    let content = fields
        .iter()
        .find(|(name, _)| *name == "content")
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    let narrow = narrow_for(&fields);
    // Kept before it is posted, so a kill at any moment loses no message; the lock tells `drain_pending` that it is being sent.
    let (path, _sending) = {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let folder = state.join("amh-zulip-pending");
        let keep = || {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
            let path = folder.join(format!("{}.json", chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()));
            // Under another name until it is whole and locked.
            let new = path.with_extension("new");
            let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
            file.lock()?;
            let pending = json!({"tag":tag,"subject":subject,"body":written,"sender":sender,"said":said_s,"fields":fields,"status":"delivery_unknown_or_refused"});
            file.write_all(pending.to_string().as_bytes())?;
            fs::rename(&new, &path)?;
            Ok::<_, std::io::Error>((path, file))
        };
        keep().map_err(|error| format!("cannot keep the Zulip message before sending it: {error}"))?
    };
    // Only now: a send that ends before this leaves no mark, so it can be repeated.
    if sender != mail::WATCHER {
        mark_sent(state, tag, subject, written, said_s, &path)?;
    }
    // Older queued messages go first, so a new one never overtakes them.
    for line in drain_pending(settings, state) {
        eprintln!("amh: {line}");
    }
    let mut sent = api(settings, "POST", "messages", &fields);
    // A rate limit passes within a minute: wait it out here rather than queue the message and deliver it minutes later, after newer ones.
    for wait_s in [5, 20, 40] {
        let Err(error) = &sent else { break };
        let limited = is_rate_limited(error);
        if !(limited || uncertain(error)) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(wait_s));
        // A POST can fail with 503 after the server saved it: post again only once the channel shows the message is missing; when the channel cannot be read, queue it.
        sent = match delivered(settings, state, &path, &narrow, &content) {
            Ok(Some(id)) => Ok(json!({"id": id})),
            Ok(None) => api(settings, "POST", "messages", &fields),
            Err(_) => Err(error.clone()),
        };
        // A send must not hang for minutes: only a rate limit is waited out here; anything else is queued after one check, and the watcher retries it.
        if !limited {
            break;
        }
    }
    let result = match sent {
        Ok(result) => result,
        Err(error) => {
            return Err(format!(
                "{error}; payload retained at {}. The watcher will retry it automatically (and drop it after 24 h); do not resend it yourself",
                path.display()
            ));
        }
    };
    let id = result["id"]
        .as_u64()
        .ok_or("Zulip response has no message ID")?;
    if let Err(error) = mark_posted(state, &path, id) {
        eprintln!("amh: Zulip message {id} sent, but {error}");
    }
    if let Err(error) = forget(&path) {
        eprintln!("amh: Zulip message {id} sent, but {} could not be removed: {error}", path.display());
    }
    if sender != mail::WATCHER
        && let Err(error) = mail::record_sent(settings, state, tag)
    {
        eprintln!("amh: Zulip message {id} sent, but recording it failed: {error}");
    }
    Ok(format!("zulip:{id}"))
}

/// The search narrow matching where a send's `fields` post to.
fn narrow_for(fields: &[(&str, String)]) -> Value {
    let value = |key: &str| {
        fields
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    };
    if value("type") == "stream" {
        let to = value("to");
        let stream = to
            .parse::<u64>()
            .map(Value::from)
            .unwrap_or(Value::from(to));
        json!([{"operator":"stream","operand":stream},{"operator":"topic","operand":value("topic")}])
    } else {
        json!([{"operator":"dm","operand":value("to")}])
    }
}

const PENDING_MAX_AGE_S: u64 = 24 * 3600;

/// Whether a failed send may still have arrived: Zulip's answer was lost or unreadable, not a refusal.
fn uncertain(error: &str) -> bool {
    // `request` words a transport failure (timeout, lost connection) "Zulip METHOD PATH failed: ..." and Zulip's own refusal "Zulip request failed: ...".
    error.contains("invalid Zulip response")
        || error.contains("error sending request")
        || (error.contains(" failed: ") && !error.contains("Zulip request failed"))
        // Zulip can answer "Server temporarily unavailable" yet save the message.
        || error.contains("temporarily unavailable")
}

fn is_rate_limited(error: &str) -> bool {
    let error = error.to_lowercase();
    error.contains("rate limit") || error.contains("rate-limit") || error.contains("429")
}

/// Age of a `<nanos>.json` payload from its name.
fn pending_age_s(path: &Path, now_ns: i64) -> Option<u64> {
    let stamp: i64 = path.file_stem()?.to_str()?.parse().ok()?;
    Some((now_ns.saturating_sub(stamp) / 1_000_000_000).max(0) as u64)
}

/// What the agents of the task `tag` said to the human and `send` still retains, oldest first.
pub fn unsent(state: &Path, tag: &str) -> Vec<String> {
    let mut paths: Vec<_> = fs::read_dir(state.join("amh-zulip-pending")).into_iter().flatten().flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|extension| extension == "json")).gather();
    paths.shared_sort();
    let kept = paths.iter().filter_map(|path| serde_json::from_slice::<Value>(&fs::read(path).ok()?).ok());
    kept.filter(|send| send["tag"] == tag && send["sender"] != mail::WATCHER).filter_map(|send| send["body"].as_str().map(str::to_owned)).gather()
}

/// Retry payloads that `send` retained. Returns log lines; stops the pass at the first rate limit.
pub fn drain_pending(settings: &Settings, state: &Path) -> Vec<String> {
    let folder = state.join("amh-zulip-pending");
    let mut paths: Vec<_> = match fs::read_dir(&folder) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_file() && path.extension().is_some_and(|e| e == "json"))
            .gather(),
        Err(_) => return Vec::new(),
    };
    paths.shared_sort();
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let mut log = Vec::new();
    for path in paths {
        let name = path.display().to_string();
        // `send` holds the lock while it works on the message.
        let Ok(file) = fs::File::open(&path) else { continue };
        if file.try_lock().is_err() {
            continue;
        }
        if pending_age_s(&path, now_ns).is_some_and(|age| age > PENDING_MAX_AGE_S) {
            let stale = folder.join("stale");
            let moved = fs::create_dir_all(&stale)
                .and_then(|()| fs::rename(&path, stale.join(path.file_name().unwrap_or_default())));
            log.push(match moved {
                Ok(()) => format!("Zulip pending {name} older than 24 h; moved to stale/"),
                Err(error) => format!("Zulip pending {name}: cannot move to stale/: {error}"),
            });
            continue;
        }
        let Ok(pending) = fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).map_err(|e| e.to_string()))
        else {
            log.push(format!("Zulip pending {name}: unreadable; left in place"));
            continue;
        };
        let owned: Vec<(String, String)> = pending["fields"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|pair| {
                        Some((pair[0].as_str()?.to_owned(), pair[1].as_str()?.to_owned()))
                    })
                    .gather()
            })
            .unwrap_or_default();
        let fields: Vec<(&str, String)> = owned
            .iter()
            .map(|(key, value)| (key.as_str(), value.clone()))
            .gather();
        let Some(content) = fields
            .iter()
            .find(|(k, _)| *k == "content")
            .map(|(_, v)| v.clone())
        else {
            log.push(format!("Zulip pending {name}: no content; left in place"));
            continue;
        };
        let word = |key: &str| pending[key].as_str().unwrap_or_default();
        // The sender may have been killed before it did this.
        if word("sender") != mail::WATCHER
            && !recent(state).iter().any(|entry| entry["send"] == send_id(&path) && entry["digest"].is_string())
            && let Err(error) = mark_sent(state, word("tag"), word("subject"), word("body"), pending["said"].as_i64(), &path)
        {
            log.push(format!("Zulip pending {name}: {error}"));
        }
        // During an outage a retry can be answered 503 yet saved, so blind retries post copies; post again only when the channel shows the message missing.
        match delivered(settings, state, &path, &narrow_for(&fields), &content) {
            Ok(Some(id)) => {
                if let Err(error) = mark_posted(state, &path, id) {
                    log.push(format!("Zulip pending {name}: {error}"));
                }
                let _ = forget(&path);
                log.push(format!("Zulip pending {name}: already delivered; removed"));
                continue;
            }
            // Its sender may have been killed just now, with the post still on its way.
            Ok(None) if pending_age_s(&path, now_ns).is_some_and(|age| age < 10) => continue,
            Ok(None) => {}
            Err(error) => {
                log.push(format!("Zulip pending {name}: cannot tell whether it arrived ({error}); left for the next pass"));
                break;
            }
        }
        match api(settings, "POST", "messages", &fields) {
            Ok(result) => {
                if let Some(id) = result["id"].as_u64()
                    && let Err(error) = mark_posted(state, &path, id)
                {
                    log.push(format!("Zulip pending {name}: {error}"));
                }
                let _ = forget(&path);
                let tag = pending["tag"].as_str().unwrap_or_default();
                let sender = pending["sender"].as_str().unwrap_or_default();
                if sender != mail::WATCHER
                    && let Err(error) = mail::record_sent(settings, state, tag)
                {
                    log.push(format!(
                        "Zulip pending {name}: sent, but recording failed: {error}"
                    ));
                }
                log.push(format!("Zulip pending {name}: resent as {}", result["id"]));
                // The agent was told its send failed and was queued; tell it the message has now arrived, so it neither resends nor tells the human it is lost.
                if sender.starts_with(crate::omnigent::PREFIX) {
                    let note = format!(
                        "amh: your queued message to the human (topic {tag}) was delivered late as zulip:{}. Do not resend it.",
                        result["id"]
                    );
                    if let Err(error) = crate::omnigent::send(settings, sender, &note) {
                        log.push(format!("Zulip pending {name}: telling {sender} failed: {error}"));
                    }
                }
            }
            Err(error) if is_rate_limited(&error) => {
                log.push(format!("Zulip pending: rate limited, backing off: {error}"));
                break;
            }
            Err(error) => log.push(format!("Zulip pending {name}: retry failed: {error}")),
        }
    }
    log
}

/// Drop a queued deletion; another amh process (or the watcher) draining the same queue may have dropped it first.
fn forget(path: &std::path::Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
        _ => Ok(()),
    }
}

pub fn replace(settings: &Settings, ids: &[String]) -> Result<(), String> {
    let folder = settings::state_dir().join("amh-zulip-deletions");
    fs::create_dir_all(&folder)
        .map_err(|error| format!("cannot queue Zulip deletions: {error}"))?;
    let aliases: BTreeMap<String, String> =
        fs::read(settings::state_dir().join("amh-zulip-aliases.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default();
    let mut kept = Vec::new();
    for id in ids {
        let id = aliases.get(id).unwrap_or(id);
        if let Some(id) = id.strip_prefix("zulip:") {
            let id: u64 = id.parse().map_err(|_| "invalid Zulip replacement ID")?;
            if protected(settings, id)? {
                kept.push(format!("zulip:{id}"));
                continue;
            }
            fs::write(folder.join(id.to_string()), "")
                .map_err(|error| format!("cannot queue Zulip deletion: {error}"))?;
        }
    }
    let mut failures = Vec::new();
    for entry in
        fs::read_dir(&folder).map_err(|error| format!("cannot read Zulip deletions: {error}"))?
    {
        let path = entry.map_err(|error| error.to_string())?.path();
        let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.parse::<u64>().ok())
        else {
            continue;
        };
        match protected(settings, id) {
            Ok(true) => {
                forget(&path)?;
                kept.push(format!("zulip:{id}"));
                continue;
            }
            Err(error) => {
                failures.push(error);
                continue;
            }
            Ok(false) => {}
        }
        let deleted = api(settings, "DELETE", &format!("messages/{id}"), &[]);
        match deleted {
            Ok(_) => {
                forget(&path)?;
            }
            Err(error) if error.contains("Invalid message(s)") => {
                forget(&path)?;
            }
            Err(error) => failures.push(error),
        }
    }
    if !kept.is_empty() {
        failures.push(format!(
            "kept {} because the human replied after it or it asks a question; replacement cannot delete these messages",
            kept.join(", ")
        ));
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

// An agent cannot replace an old message the human replied to after.
/// Whether the human sent a message in bot message `id`'s topic after it.
fn answered(settings: &Settings, id: u64) -> Result<bool, String> {
    let message = match api(settings, "GET", &format!("messages/{id}"), &[]) {
        Err(error) if error.contains("Invalid message") => return Ok(false),
        message => message?,
    };
    let message = &message["message"];
    let human: u64 = settings::get(settings, "zulip.human_id")
        .parse()
        .map_err(|_| "invalid zulip.human_id")?;
    let narrow = match message["stream_id"].as_u64() {
        Some(stream) => json!([
            {"operator":"stream","operand":stream},
            {"operator":"topic","operand":message["subject"].as_str().unwrap_or_default()},
            {"operator":"sender","operand":human}
        ]),
        None => json!([{"operator":"dm","operand":human},{"operator":"sender","operand":human}]),
    };
    let after = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", id.to_string()),
            ("num_before", "0".to_owned()),
            ("num_after", "1".to_owned()),
            ("include_anchor", "false".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?;
    Ok(after["messages"]
        .as_array()
        .is_some_and(|found| !found.is_empty()))
}

/// The report channels from `[zulip.report_streams]`: (label, channel name).
/// Posts in channel `stream` after message `cursor`, oldest first, up to 100; with no cursor, only the newest post, so a first run starts there.
pub fn channel_posts(settings: &Settings, stream: &str, cursor: Option<u64>) -> Result<Vec<Value>, String> {
    let narrow = json!([{"operator":"channel","operand":stream}]);
    let (anchor, before, after) = match cursor {
        Some(cursor) => (cursor.to_string(), "0", "100"),
        None => ("newest".to_owned(), "1", "0"),
    };
    let result = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", anchor),
            ("num_before", before.to_owned()),
            ("num_after", after.to_owned()),
            ("include_anchor", cursor.is_none().to_string()),
            ("apply_markdown", "false".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?;
    Ok(result["messages"]
        .as_array()
        .ok_or("Zulip response has no messages")?
        .clone())
}

/// The newest ownership attestation for guest `guest`'s post `message` that one of the bots `attesters` posted in the agents'
/// channel, with the bot's Zulip user ID (from Zulip, not the text). Only the newest counts: an older one never stands in for it.
pub fn latest_attestation(
    settings: &Settings,
    attesters: &[u64],
    guest: &str,
    message: u64,
) -> Result<Option<(u64, crate::guest_files::Attestation)>, String> {
    let stream = settings::get(settings, "zulip.agent_stream");
    if stream.is_empty() {
        return Err("zulip.agent_stream is not set".to_owned());
    }
    // Parts by (attesting bot, run); the run of the newest part wins.
    let mut runs: BTreeMap<(u64, u64), Vec<(crate::guest_files::Attestation, usize, usize)>> = BTreeMap::new();
    let mut newest: Option<(u64, (u64, u64))> = None;
    for attester in attesters {
        let narrow = json!([
            {"operator": "channel", "operand": stream},
            {"operator": "topic", "operand": crate::guest_files::ATTEST_TOPIC},
            {"operator": "sender", "operand": attester},
        ]);
        let result = api(
            settings,
            "GET",
            "messages",
            &[
                ("anchor", "newest".to_owned()),
                ("num_before", "1000".to_owned()),
                ("num_after", "0".to_owned()),
                ("apply_markdown", "false".to_owned()),
                ("narrow", narrow.to_string()),
            ],
        )?;
        for post in result["messages"].as_array().into_iter().flatten() {
            let (Some(id), Some(sender)) = (post["id"].as_u64(), post["sender_id"].as_u64()) else { continue };
            let Some((part, run, from, total)) = crate::guest_files::Attestation::parse(post["content"].as_str().unwrap_or_default()) else { continue };
            if part.guest != guest || part.message != message {
                continue;
            }
            if newest.is_none_or(|(at, _)| id > at) {
                newest = Some((id, (sender, run)));
            }
            runs.entry((sender, run)).or_default().push((part, from, total));
        }
    }
    let Some((_, key)) = newest else { return Ok(None) };
    let whole = crate::guest_files::Attestation::assemble(&runs[&key])
        .ok_or("the newest attestation's parts are incomplete or disagree")?;
    Ok(Some((key.0, whole)))
}

/// Post `content` in channel `stream` under `topic`; returns the message ID.
pub fn post(settings: &Settings, stream: &str, topic: &str, content: &str) -> Result<u64, String> {
    let fields = [
        ("type", "stream".to_owned()),
        ("to", stream.to_owned()),
        ("topic", topic.to_owned()),
        ("content", content.to_owned()),
    ];
    api(settings, "POST", "messages", &fields)?["id"]
        .as_u64()
        .ok_or_else(|| "Zulip gave no message ID".to_owned())
}

/// The bot's own login email, to tell its posts from others'.
pub fn bot_email(settings: &Settings) -> Result<String, String> {
    Ok(settings::get(&credentials(settings)?, "ZULIP_BOT_EMAIL").to_owned())
}

/// The urgent channel (`zulip.urgent_stream`), where `amh tell human --urgent` posts under the task's topic, if set.
pub fn urgent_stream(settings: &Settings) -> Option<&str> {
    Some(settings::get(settings, "zulip.urgent_stream")).filter(|name| !name.is_empty())
}

/// Set to "true" in the settings of one send to post it in the urgent channel.
pub const URGENT_NOW: &str = "zulip.urgent_now";
/// Set while `replies` sends an end-of-turn reply: when the agent said it. The same words said at another time are another reply.
pub const REPLY_SAID_S: &str = "zulip.reply_said_s";

/// The channels besides the main one whose topics name the task that gets the human's replies: report channels and the urgent channel.
pub fn side_streams(settings: &Settings) -> Vec<String> {
    let mut names: Vec<String> = report_streams(settings).into_iter().map(|(_, name)| name).gather();
    names.add_all(urgent_stream(settings).map(str::to_owned));
    names.add_all(
        settings
            .iter()
            .filter(|(key, value)| key.starts_with("zulip.task_streams.") && !value.is_empty())
            .map(|(_, name)| name.clone()),
    );
    names.shared_sort();
    names.dedup();
    names
}

/// The channel `[zulip.task_streams]` gives task `tag`: its messages to the human go there under topic `tag`, and the human's replies in that topic come back to it.
// A task can have a dedicated channel, e.g. for quiz questions.
pub fn task_stream<'a>(settings: &'a Settings, tag: &str) -> Option<&'a str> {
    Some(settings::get(settings, &format!("zulip.task_streams.{tag}"))).filter(|name| !name.is_empty())
}

pub fn report_streams(settings: &Settings) -> Vec<(String, String)> {
    settings
        .iter()
        .filter_map(|(key, value)| {
            let label = key.strip_prefix("zulip.report_streams.")?;
            (!value.is_empty()).then(|| (label.to_owned(), value.clone()))
        })
        .gather()
}

/// The task tag that gets the human's replies in a report topic: `[zulip.report_owners]` names it, else the topic itself.
// The human replies in report threads to ask for work, so they are watched.
pub fn report_owner<'a>(settings: &'a Settings, topic: &'a str) -> &'a str {
    match settings::get(settings, &format!("zulip.report_owners.{topic}")) {
        "" => topic,
        owner => owner.trim_end_matches(".md"),
    }
}

/// The human's messages after `cursor` in the main conversation and in every side channel, oldest first, and the newest message ID the query saw (the cursor may move past it: the human's posts elsewhere are skipped).
///
/// One query by sender over all channels, filtered here: a query per channel cost 6+ calls a poll and kept Zulip's rate limit hit.
// Idle must stay cheap, and many fetches per minute hit the rate limit, which blocks message deletions.
pub fn incoming(settings: &Settings, cursor: u64) -> Result<(Vec<Value>, u64), String> {
    let human: u64 = settings::get(settings, "zulip.human_id")
        .parse()
        .map_err(|_| "invalid zulip.human_id")?;
    let main: Option<u64> = match settings::get(settings, "zulip.stream_id") {
        "" => None,
        id => Some(id.parse().map_err(|_| "invalid zulip.stream_id")?),
    };
    let sides = side_streams(settings);
    // A query by sender sees only channels the bot is in: join every side channel once per process, or the human's replies there are dropped.
    static JOINED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if JOINED.get().is_none() && !sides.is_empty() {
        let channels: Vec<Value> = sides.iter().map(|name| json!({"name": name})).gather();
        api(settings, "POST", "users/me/subscriptions", &[("subscriptions", Value::Array(channels).to_string())])?;
        let _ = JOINED.set(());
    }
    // A bot's query by sender sees only channels it is subscribed to, and posting in one does not subscribe it.
    // A machine other than the main one reads only the main channel, so it narrows to it, which also finds posts from before it joined.
    let main_only = !crate::remote::is_main(settings) && main.is_some();
    static JOINED_MAIN: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if let Some(id) = main.filter(|_| JOINED_MAIN.get().is_none()) {
        let name = api(settings, "GET", &format!("streams/{id}"), &[])
            .ok()
            .and_then(|found| found["stream"]["name"].as_str().map(str::to_owned));
        if let Some(name) = name {
            let channels = json!([{"name": name}]);
            if api(settings, "POST", "users/me/subscriptions", &[("subscriptions", channels.to_string())]).is_ok() {
                let _ = JOINED_MAIN.set(());
            }
        }
    }
    let narrow = match main.filter(|_| main_only) {
        Some(id) => json!([{"operator":"stream","operand":id},{"operator":"sender","operand":human}]),
        None => json!([{"operator":"sender","operand":human}]),
    };
    let result = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", cursor.to_string()),
            ("num_before", "0".to_owned()),
            ("num_after", "100".to_owned()),
            ("include_anchor", "false".to_owned()),
            ("apply_markdown", "false".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?;
    let found = result["messages"].as_array().ok_or("Zulip response has no messages")?;
    let seen = found.iter().filter_map(|m| m["id"].as_u64()).fold(cursor, u64::max);
    let wanted = |message: &&Value| match message["type"].as_str() {
        Some("stream") => {
            message["stream_id"].as_u64().is_some_and(|id| Some(id) == main)
                || message["display_recipient"].as_str().is_some_and(|name| sides.iter().any(|side| side == name))
        }
        // Direct messages count only when amh talks to the human that way (no main channel).
        _ => main.is_none(),
    };
    Ok((found.iter().filter(wanted).cloned().gather(), seen))
}

/// The ID of the human's newest message the bot can see; 0 when there is none.
pub fn newest_human_id(settings: &Settings) -> Result<u64, String> {
    let human: u64 = settings::get(settings, "zulip.human_id").parse().map_err(|_| "invalid zulip.human_id")?;
    let result = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", "newest".to_owned()),
            ("num_before", "1".to_owned()),
            ("num_after", "0".to_owned()),
            ("apply_markdown", "false".to_owned()),
            ("narrow", match settings::get(settings, "zulip.stream_id").parse::<u64>() {
                Ok(id) => json!([{"operator":"stream","operand":id},{"operator":"sender","operand":human}]),
                Err(_) => json!([{"operator":"sender","operand":human}]),
            }.to_string()),
        ],
    )?;
    Ok(result["messages"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_u64()).max().unwrap_or(0))
}

/// The bot's latest message before `id` in the same report channel and topic: what the human replies to.
pub fn replied_to(settings: &Settings, message: &Value) -> Option<String> {
    let id = message["id"].as_u64()?;
    let channel = message["display_recipient"].as_str()?;
    let bot = bot_id(settings).ok()?;
    let narrow = json!([
        {"operator":"stream","operand":channel},
        {"operator":"topic","operand":message["subject"].as_str().unwrap_or_default()},
        {"operator":"sender","operand":bot}
    ]);
    let found = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", id.to_string()),
            ("num_before", "1".to_owned()),
            ("num_after", "0".to_owned()),
            ("include_anchor", "false".to_owned()),
            ("apply_markdown", "false".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )
    .ok()?;
    found["messages"].as_array()?.last()?["content"]
        .as_str()
        .map(str::to_owned)
}

/// Find a task header in a direct message or quoted reply; otherwise route to the main manager.
pub fn subject(body: &str) -> String {
    for line in body.lines() {
        let mut line = line.trim_start_matches(['>', ' ', '\t']);
        while let Some(rest) = mail::after_prefix(line) {
            line = rest.trim_start();
        }
        if let Some(tag) = mail::tag_of(line) {
            return format!("[{}] Zulip message", tag);
        }
    }
    "Zulip message".to_owned()
}

pub fn own_text(body: &str) -> String {
    let mut quoted = false;
    body.lines()
        .filter(|line| {
            let line = line.trim();
            if line.starts_with("```quote") {
                quoted = true;
                return false;
            }
            if quoted && line.starts_with("```") {
                quoted = false;
                return false;
            }
            !quoted
                && !(line.starts_with('@') && (line.ends_with("said:") || line.contains("[said](")))
        })
        .gather::<Vec<_>>()
        .join("\n")
}

const DUPLICATE_WINDOW_S: i64 = 30 * 60;
/// How long a send stays recorded: longer than an owed reply is retried (`replies`).
const SENDS_KEPT_S: i64 = 24 * 3600;

fn recent_sends(state: &Path) -> std::path::PathBuf {
    state.join("amh-zulip-recent.jsonl")
}

fn digest(tag: &str, subject: &str, body: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (tag, mail::bare(subject).trim(), body.trim()).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Whether amh sent, or is still sending, exactly this as the reply the agent said at `said_s`, or
/// the agent sent it with `amh tell human` at `since_s` or later, so in the same turn.
pub fn already_sent(state: &Path, tag: &str, subject: &str, body: &str, said_s: i64, since_s: i64) -> bool {
    let digest = digest(tag, subject, body);
    recent(state).iter().filter(|entry| entry["digest"] == digest).any(|entry| match entry["said"].as_i64() {
        Some(known_s) => known_s == said_s,
        None => entry["at"].as_i64().is_some_and(|at_s| at_s >= since_s),
    })
}

/// The sends of the last `SENDS_KEPT_S`: one entry from `mark_sent` before the post, one from `mark_posted` after it.
fn recent(state: &Path) -> Vec<Value> {
    let recent = fs::read_to_string(recent_sends(state)).unwrap_or_default();
    recent.lines().filter_map(|line| serde_json::from_str(line).ok()).gather()
}

/// What tells a send from another of the same words: the name of its file in `amh-zulip-pending`.
fn send_id(path: &Path) -> &str {
    path.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default()
}

/// Refuse an identical send from the same task within the window.
fn recent_duplicate(state: &Path, tag: &str, subject: &str, body: &str) -> Result<(), String> {
    let now = chrono::Utc::now().timestamp();
    let digest = digest(tag, subject, body);
    let sent = recent(state).iter().filter(|entry| entry["digest"] == digest).map(|entry| now - entry["at"].as_i64().unwrap_or(0)).find(|age_s| *age_s < DUPLICATE_WINDOW_S);
    match sent {
        None => Ok(()),
        Some(age_s) => Err(format!(
            // A failed send is not reported as sent: it is queued and delivered by amh itself, so a resend would only add a copy.
            "refused: this task already sent this exact message {} min ago, or it failed and amh queued it, delivering it by itself once Zulip is back (`amh mail unread` shows it once arrived); do not resend it",
            age_s / 60
        )),
    }
}

/// Record the send kept at `path`, before it is posted, so the guard holds even when a retained payload is moved away.
fn mark_sent(state: &Path, tag: &str, subject: &str, body: &str, said_s: Option<i64>, path: &Path) -> Result<(), String> {
    let now_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let at_s = now_ns / 1_000_000_000 - pending_age_s(path, now_ns).unwrap_or(0) as i64;
    record(state, &json!({"digest": digest(tag, subject, body), "at": at_s, "said": said_s, "send": send_id(path)}))
}

/// Record which message the send kept at `path` became, so another send of the same words never takes it for its own.
fn mark_posted(state: &Path, path: &Path, id: u64) -> Result<(), String> {
    record(state, &json!({"posted": id, "at": chrono::Utc::now().timestamp(), "send": send_id(path)}))
}

fn record(state: &Path, entry: &Value) -> Result<(), String> {
    let file = recent_sends(state);
    let write = || {
        // amhd and commands of agents write here at the same time.
        let lock = fs::File::create(file.with_extension("lock"))?;
        lock.lock()?;
        let now = chrono::Utc::now().timestamp();
        let mut kept = recent(state);
        kept.retain(|known| now - known["at"].as_i64().unwrap_or(0) < SENDS_KEPT_S);
        kept.push(entry.clone());
        let new = file.with_extension("new");
        fs::write(&new, kept.iter().map(|known| format!("{known}\n")).gather::<String>())?;
        fs::rename(&new, &file)
    };
    // Again after a passing disk error: without the note of a post, the next one with the same words is taken for it and never sent.
    let mut written = write();
    for _ in 0..5 {
        if written.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        written = write();
    }
    written.map_err(|error| format!("cannot record Zulip send attempt: {error}"))
}

/// The retained payload of an uncertain send with the same tag, subject and body, if any; of a reply, only when it was said at the same time, or when an older amh kept it without that time.
fn pending_match(
    folder: &Path,
    tag: &str,
    subject: &str,
    body: &str,
    said_s: Option<i64>,
) -> Result<Option<std::path::PathBuf>, String> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot check pending Zulip sends: {error}")),
    };
    for entry in entries {
        let path = entry.map_err(|error| error.to_string())?.path();
        // Only payload files count; a folder or note someone put there must not block every send.
        if !path.is_file() || path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let pending: Value =
            serde_json::from_slice(&fs::read(&path).map_err(|error| error.to_string())?)
                .map_err(|error| format!("invalid pending Zulip send: {error}"))?;
        if pending["tag"] == tag && pending["body"] == body && pending["subject"] == subject && (said_s.is_none() || pending.get("said").is_none_or(|known| known.as_i64() == said_s)) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// The ID of the message that the send kept at `path` became, among the recent ones in `narrow` with exactly `content`:
/// `Ok(None)` when the channel shows it is missing, `Err` when the channel cannot be read. Messages of other sends do not count.
fn delivered(settings: &Settings, state: &Path, path: &Path, narrow: &Value, content: &str) -> Result<Option<u64>, String> {
    let posted: Vec<(u64, bool)> = recent(state)
        .iter()
        .filter_map(|entry| Some((entry["posted"].as_u64()?, entry["send"] == send_id(path))))
        .gather();
    if let Some((id, _)) = posted.iter().find(|(_, own)| *own) {
        return Ok(Some(*id));
    }
    // An older message of the same words is not this one; Zulip's clock may be a little off.
    let kept_s = send_id(path).parse::<i64>().ok().map(|kept_ns| kept_ns / 1_000_000_000);
    let recent = api(
        settings,
        "GET",
        "messages",
        &[
            ("anchor", "newest".to_owned()),
            ("num_before", "10".to_owned()),
            ("num_after", "0".to_owned()),
            ("apply_markdown", "false".to_owned()),
            ("narrow", narrow.to_string()),
        ],
    )?;
    Ok(recent["messages"]
        .as_array()
        .ok_or("Zulip gave no messages")?
        .iter()
        .rev()
        .filter(|message| message["content"].as_str().map(str::trim) == Some(content.trim()))
        .filter(|message| message["timestamp"].as_i64().zip(kept_s).is_none_or(|(at_s, kept_s)| at_s >= kept_s - 60))
        .filter_map(|message| message["id"].as_u64())
        .find(|id| posted.iter().all(|(known, _)| known != id)))
}

#[cfg(test)]
mod uncertain_tests {
    #[test]
    fn a_reply_sent_an_hour_ago_is_known_but_the_same_words_said_later_are_new() {
        let dir = std::env::temp_dir().join(format!("amh-sent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sent_s = chrono::Utc::now().timestamp() - 3600;
        std::fs::write(super::recent_sends(&dir), format!("{}\n", serde_json::json!({"digest": super::digest("a", "", "Yes."), "at": sent_s}))).unwrap();
        super::mark_sent(&dir, "a", "", "other", None, "first.json".as_ref()).unwrap();
        assert!(super::already_sent(&dir, "a", "", "Yes.", sent_s, sent_s - 5));
        assert!(!super::already_sent(&dir, "a", "", "Yes.", sent_s + 9, sent_s + 5));
        super::mark_sent(&dir, "a", "", "Yes.", Some(sent_s + 9), "second.json".as_ref()).unwrap();
        assert!(super::already_sent(&dir, "a", "", "Yes.", sent_s + 9, sent_s + 5));
        assert!(!super::already_sent(&dir, "a", "", "Yes.", sent_s + 20, sent_s + 5), "said again before the first went out");
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn a_report_is_kept_only_when_the_human_replied_right_after_it() {
        let mut settings = std::collections::BTreeMap::<String, String>::new();
        settings.insert("zulip.report_streams.weekly digest".into(), "weekly-digest".into());
        assert!(super::report_topic(&settings, "weekly digest") && !super::report_topic(&settings, "docs_mgr"));
        assert!(super::next_is_human(&serde_json::json!({"messages":[{"sender_id":7}]}), 7));
        assert!(!super::next_is_human(&serde_json::json!({"messages":[{"sender_id":9}]}), 7));
        assert!(!super::next_is_human(&serde_json::json!({"messages":[]}), 7));
    }

    #[test]
    fn a_refusal_is_certain_and_a_lost_answer_is_not() {
        assert!(super::uncertain("Zulip request failed: \"Server temporarily unavailable\" (POST messages; this process made 8 Zulip calls in the last minute)"));
        assert!(!super::uncertain("Zulip request failed: \"Invalid stream ID\""));
        assert!(super::uncertain("Zulip POST messages failed: timeout: global"));
        assert!(super::uncertain("invalid Zulip response: expected value"));
        assert!(super::is_rate_limited("Zulip request failed: \"API usage exceeded rate limit\""));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_merge_preview_shows_20_characters_and_the_rest_counted() {
        assert_eq!(super::preview("short"), "\"short\"");
        assert_eq!(super::preview("The build restarted and both\nchecks pass"), "\"The build restarted …\" (+20 chars)");
    }

    #[test]
    fn replaces_and_the_merge_reminder_never_take_a_question() {
        assert!(!super::mergeable_content("[t]\nShould agents push them now?"));
        assert!(super::mergeable_content("[t]\nPushed 3 repos."));
    }

    #[test]
    fn questions_are_detected_outside_quotes() {
        assert!(super::asks_the_human("Push them now?"));
        assert!(super::asks_the_human("要不要推？"));
        assert!(!super::asks_the_human("> was it sent?\nDone."));
    }

    #[test]
    fn identical_send_within_window_is_refused() -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!("amh-dup-{}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        recent_duplicate(&dir, "a", "s", "body")?;
        recent_duplicate(&dir, "a", "s", "body")?;
        super::mark_sent(&dir, "a", "s", "body", None, "first.json".as_ref())?;
        assert!(recent_duplicate(&dir, "a", "s", "body").is_err());
        recent_duplicate(&dir, "b", "s", "body")?;
        recent_duplicate(&dir, "a", "s", "other")?;
        fs::remove_dir_all(&dir).map_err(|e| e.to_string())
    }

    #[test]
    fn pending_check_skips_folders_and_other_files() -> Result<(), Box<dyn std::error::Error>> {
        let folder = std::env::temp_dir().join(format!("amh-pending-{}", std::process::id()));
        fs::create_dir_all(folder.join("done"))?;
        fs::write(folder.join("note.txt"), "x")?;
        assert_eq!(super::pending_match(&folder, "t", "s", "b", None)?, None);
        fs::write(
            folder.join("1.json"),
            json!({"tag":"t","subject":"s","body":"b"}).to_string(),
        )?;
        assert_eq!(
            super::pending_match(&folder, "t", "s", "b", None)?,
            Some(folder.join("1.json"))
        );
        fs::remove_dir_all(&folder)?;
        Ok(())
    }

    #[test]
    fn pending_age_and_rate_limit_detection() {
        let p = Path::new("/x/1000000000.json");
        assert_eq!(pending_age_s(p, 3_000_000_000), Some(2));
        assert_eq!(pending_age_s(Path::new("/x/note.json"), 5), None);
        assert!(is_rate_limited(
            "Zulip request failed: \"API usage exceeded rate limit\""
        ));
        assert!(!is_rate_limited("Zulip request failed: bad stream"));
    }
    #[test]
    fn narrow_matches_destination() {
        let dm = vec![("type", "direct".to_owned()), ("to", "[7]".to_owned())];
        assert_eq!(narrow_for(&dm)[0]["operator"], "dm");
        let st = vec![
            ("type", "stream".to_owned()),
            ("to", "5".to_owned()),
            ("topic", "t".to_owned()),
        ];
        assert_eq!(narrow_for(&st)[0]["operand"], 5);
        assert_eq!(narrow_for(&st)[1]["operand"], "t");
    }
    #[test]
    fn stale_payloads_move_without_network() -> Result<(), Box<dyn std::error::Error>> {
        let state = std::env::temp_dir().join(format!("amh-drain-{}", std::process::id()));
        let folder = state.join("amh-zulip-pending");
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("1000.json"), "{}")?;
        let log = drain_pending(&Settings::new(), &state);
        assert!(log[0].contains("moved to stale/"), "{log:?}");
        assert!(folder.join("stale/1000.json").exists());
        assert!(!folder.join("1000.json").exists());
        // A message that `send` still works on is left alone.
        fs::write(folder.join("2000.json"), "{}")?;
        let sending = fs::File::open(folder.join("2000.json"))?;
        sending.lock()?;
        assert!(drain_pending(&Settings::new(), &state).is_empty() && folder.join("2000.json").exists());
        drop(sending);
        assert_eq!(drain_pending(&Settings::new(), &state).len(), 1);
        fs::remove_dir_all(&state)?;
        Ok(())
    }
    use super::*;

    #[test]
    fn a_header_without_a_title_is_the_task_s_update() {
        assert!(is_header("[t]", "t") && is_header("[t] Status", "t"));
        assert!(!is_header("[t2]", "t") && !is_header("[tt] x", "t"));
        let bot = 7;
        let messages = [
            json!({"id": 1, "sender_id": bot, "content": "[t]\n\nold"}),
            json!({"id": 3, "sender_id": 8, "content": "[t]\n\nhuman"}),
        ];
        let kept: Vec<u64> = retained_updates(&messages, bot, "t", "").iter().filter_map(|m| m["id"].as_u64()).gather();
        assert_eq!(kept, [1]);
    }

    #[test]
    fn switch_lines_name_the_bare_task() {
        assert_eq!(switch_lines("hi\n[switch: memo.md]"), "hi\n[switch: memo]");
        assert_eq!(switch_lines(" [switch:  memo ] "), "[switch: memo]");
        assert_eq!(switch_target("a\n[switch: x]\n[switch: memo]"), Some("memo".to_owned()));
        assert_eq!(switch_target("no switch"), None);
    }


    #[test]
    fn report_replies_go_to_the_configured_owner_else_the_topic_s_task() {
        let settings = Settings::from([
            ("zulip.report_streams.weekly digest".to_owned(), "weekly-digest".to_owned()),
            ("zulip.report_streams.weather".to_owned(), "weather-reports".to_owned()),
            ("zulip.report_owners.weekly digest".to_owned(), "digest_writer.md".to_owned()),
        ]);
        assert_eq!(report_owner(&settings, "weekly digest"), "digest_writer");
        assert_eq!(report_owner(&settings, "weather"), "weather");
        assert_eq!(report_owner(&settings, "t_sub"), "t_sub");
        assert_eq!(report_streams(&settings).len(), 2);
    }
    #[test]
    fn disabled_consolidation_needs_no_credentials() -> Result<(), String> {
        let settings = Settings::from([(
            "zulip.consolidation_reminder".to_owned(),
            "false".to_owned(),
        )]);
        assert_eq!(consolidation_reminder(&settings, "task", "zulip:1")?, "");
        Ok(())
    }
    #[test]
    #[ignore = "reads the configured live Zulip account without sending messages"]
    fn live_consolidation_reminder() -> Result<(), String> {
        let settings = settings::load()?;
        let reminder = consolidation_reminder(&settings, "docs_mgr", "zulip:0")?;
        assert!(reminder.contains("Read them in the task's Zulip topic"));
        Ok(())
    }
    #[test]
    fn consolidation_keeps_only_prior_bot_updates_for_exact_task() {
        let messages = vec![
            json!({"id":1,"sender_id":7,"content":"[task] pending decision"}),
            json!({"id":2,"sender_id":8,"content":"[task] human reply"}),
            json!({"id":3,"sender_id":7,"content":"[task_other] other task"}),
            json!({"id":4,"sender_id":7,"content":"[task] just sent"}),
            json!({"sender_id":7,"content":"[task] malformed"}),
        ];
        assert_eq!(
            retained_updates(&messages, 7, "task", "zulip:4"),
            vec![messages[0].clone()]
        );
    }
    #[test]
    fn report_topics_get_no_merge_reminder_offline() {
        // No credentials: any Zulip request would fail, so `Ok("")` proves none was made.
        let mut settings = Settings::new();
        settings.insert("zulip.report_streams.weather".into(), "weather-reports".into());
        assert_eq!(consolidation_reminder(&settings, "weather", "zulip:1"), Ok(String::new()));
        let error = consolidation_reminder(&settings, "task", "zulip:1").unwrap_err();
        assert!(error.contains("cannot read Zulip credentials"), "{error}");
    }
    #[test]
    fn direct_and_quoted_task_replies_route() {
        assert_eq!(subject("> [t] Daily report\nReply"), "[t] Zulip message");
        assert_eq!(subject("Re: Fwd: [t] Daily report"), "[t] Zulip message");
        assert_eq!(subject("[two words] Unknown"), "Zulip message");
        assert_eq!(
            subject("[docs_mgr] Set it up"),
            "[docs_mgr] Zulip message"
        );
        assert_eq!(
            subject("@**bot** said:\n```quote\n[task_name] status\n```\nImplement"),
            "[task_name] Zulip message"
        );
        assert_eq!(
            subject("@**bot** [said](https://example.org):\n> [task_name] status\nImplement"),
            "[task_name] Zulip message"
        );
        assert_eq!(subject("for manager\nImplement"), "Zulip message");
    }
    #[test]
    fn routing_ignores_zulip_quote_attribution_and_fences() {
        let text = "@**bot** [said](https://example.org):\n```quote\n[task_name] status\n```\nreplace this agent";
        assert_eq!(own_text(text), "replace this agent");
        assert!(crate::decide::for_manager(&own_text(text)));
    }
}

/// Keep one message current with the task list the voice clients need, so a relay with no amh nearby can read it.
/// Keep one message current with the task list the voice clients need, so a relay with no amh nearby can read it.
// The relay may run on a machine with no amh, and clients must not lose threads then.
/// `closed`: topics of the task channel whose task file was archived (`YYYYMM/NAME.md`) and that are not active, or whose task moved here from another machine (`remote::moved_here`). Returns the message ID.
pub fn publish_state(settings: &Settings, store: &crate::store::Store, known: Option<u64>, last: &str) -> Result<(Option<u64>, String), String> {
    let mut active = store.active()?;
    let hidden = crate::guest::guest_tasks(settings, &active);
    active.retain(|task| !hidden.contains(&task.name));
    let pinned: Vec<_> = settings::priority_tasks(settings).gather();
    let ranked = crate::tasks::by_priority(active.clone(), &crate::urgent::tags(store), &pinned);
    let priorities: serde_json::Map<String, Value> = ranked
        .iter()
        .filter_map(|(tag, priority)| priority.map(|n| (tag.clone(), Value::from(n))))
        .gather();
    let open: std::collections::HashSet<String> = active.iter().map(|task| task.tag().to_owned()).gather();
    let stream = settings::get(settings, "zulip.stream_id");
    let topics = api(settings, "GET", &format!("users/me/{stream}/topics"), &[])?;
    let months: Vec<std::path::PathBuf> = std::fs::read_dir(&store.root)
        .map_err(|e| format!("cannot read {}: {e}", store.root.display()))?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_str().is_some_and(|n| n.len() == 6 && n.starts_with("20") && n.bytes().all(|b| b.is_ascii_digit())))
        .map(|entry| entry.path())
        .gather();
    let mut closed: Vec<String> = topics["topics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|topic| topic["name"].as_str())
        .filter(|name| !open.contains(*name) && !name.contains('/') && months.iter().any(|month| month.join(format!("{name}.md")).exists()))
        .map(str::to_owned)
        .gather();
    // Moved to this machine: the old thread is over, though its task file still says it runs there.
    if let Some(me) = crate::remote::machine(settings) {
        let has_topic = |name: &str| topics["topics"].as_array().into_iter().flatten().any(|topic| topic["name"] == name);
        let machine_of = |tag: &str| {
            let name = format!("{tag}.md");
            store.contains(&name).ok().filter(|there| *there)?;
            store.load(&name).ok()?.field("machine").map(str::to_owned)
        };
        closed.add_all(active.iter().filter(|task| has_topic(task.tag())
            && crate::remote::moved_here(&me, task.tag(), task.field("machine").unwrap_or_default(), settings::get(settings, "zulip.moved_threads"), machine_of))
            .map(|task| task.tag().to_owned()));
    }
    closed.shared_sort();
    // The guest agent's topics are hidden like closed ones (first, so the size cut below never drops them); `amh task priorities --guests` lists them for audit.
    let guests: Vec<String> = hidden.iter().map(|name| name.strip_suffix(".md").unwrap_or(name).to_owned()).gather();
    closed.retain(|name| !guests.contains(name));
    closed.splice(0..0, guests);
    let state_stream = match settings::get(settings, "zulip.state_stream") {
        "" => "voice-relay",
        named => named,
    };
    let mut pages = crate::state_pages::Pages::load(&store.record(crate::state_pages::RECORD)?);
    if settings::get(settings, "zulip.closed_more") == "true" {
        for names in pages.plan(&priorities, &mut closed) {
            let id = post(settings, state_stream, "amh-state", &serde_json::json!({"closed_more": names}).to_string())?;
            // Kept at once: if the main message fails after this, the next pass lists this page instead of posting it again.
            pages.add(id, names);
            store.set_record(crate::state_pages::RECORD, &pages.save())?;
        }
    } else {
        pages.retire_all();
        // Closed topics that do not fit are left out (the clients then show them as open).
        while crate::state_pages::main_text(&priorities, &closed, &[]).chars().count() > crate::state_pages::LIMIT && !closed.is_empty() {
            closed.pop();
        }
    }
    let content = crate::state_pages::main_text(&priorities, &closed, &pages.ids());
    // The main message must be the newest, so after a new page it is posted anew.
    let newest = known.filter(|id| pages.ids().iter().all(|page| page < id));
    let id = if content == last && newest.is_some() {
        newest
    } else if let Some(id) = newest
        && api(settings, "PATCH", &format!("messages/{id}"), &[("content", content.clone())]).is_ok()
    {
        Some(id)
    } else {
        Some(post(settings, state_stream, "amh-state", &content)?)
    };
    // Only now does no main message list the old pages.
    if !pages.old.is_empty() {
        pages.old.retain(|page| api(settings, "DELETE", &format!("messages/{page}"), &[]).is_err_and(|error| !error.contains("Invalid message")));
    }
    let saved = pages.save();
    if store.record(crate::state_pages::RECORD)? != saved {
        store.set_record(crate::state_pages::RECORD, &saved)?;
    }
    Ok((id, content))
}
