//! `amh settings check`: read the settings files and name what amh would misread or ignore.
use crate::shared::{GatherExt as _, AddAll as _};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::settings;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    /// `true` or `false`.
    Switch,
    /// Not negative; fractions allowed.
    Number,
    /// Not negative, no fraction.
    Whole,
    /// A span such as `15m`.
    Span,
    /// A clock time such as `08:30`.
    Clock,
    /// A file that must exist.
    File,
    /// A file that must exist and holds a key, or `secret:NAME`.
    KeyFile,
    /// A folder that must exist.
    Folder,
    OneOf(&'static [&'static str]),
}
use Kind::{Clock, File, Folder, KeyFile, Number, OneOf, Span, Switch, Text, Whole};

/// Every setting amh reads; `*` stands for one name chosen by the user. `tests::every_setting_read_is_listed` compares this with the source.
const KNOWN: &[(&str, Kind)] = &[
    ("archive.commit", Switch),
    ("consolidate.every_h", Number),
    ("fallback.codex_to_claude", Switch),
    ("fallback.proxy_key_file", KeyFile),
    ("fallback.proxy_url", Text),
    ("guest.address", Text),
    ("guest.agent", Text),
    ("guest.agent_name", Text),
    ("guest.attest_bots", Text),
    ("guest.fetch_env_file", File),
    ("guest.key", Text),
    ("guest.language", Text),
    ("guest.lobby_topics", Text),
    ("guest.name", Text),
    ("guest.paused", Switch),
    ("guest.replace", Switch),
    ("guest.stored_prefix", Text),
    ("guest.workdir", Text),
    ("guest.zulip_senders", Text),
    ("guest.zulip_streams", Text),
    ("hold.never", Text),
    ("human.transport", OneOf(&["zulip", "email"])),
    ("human.writer_sessions.*", Text),
    ("human.writer_tasks.*", Text),
    ("human.writers", Text),
    ("instructions.main_manager", Text),
    ("instructions.manager", Text),
    ("instructions.worker", Text),
    ("job.*.at", Clock),
    ("job.*.dir", Folder),
    ("job.*.every", Span),
    ("job.*.run", Text),
    ("job.*.tell", Text),
    ("job.*.text", Text),
    ("keep.*.dir", Folder),
    ("keep.*.prompt", File),
    ("keep.*.tool", Text),
    ("last_task.agents", Text),
    ("last_task.idle_min", Whole),
    ("launch.*.effort", Text),
    ("launch.*.manager_effort", Text),
    ("launch.*.manager_model", Text),
    ("launch.*.model", Text),
    ("launch.claude_only", Text),
    ("launch.harness", Text),
    ("launch.harness_except", Text),
    ("launch.harness_managers", Text),
    ("launch.harness_tools", Text),
    ("launch.manager_tool", OneOf(crate::work::TOOLS)),
    ("launch.min_available_mib", Whole),
    ("launch.outage_codex", Text),
    ("launch.priority_tasks", Text),
    ("launch.starts_per_minute", Whole),
    ("launch.tool", OneOf(crate::work::TOOLS)),
    ("limits.background", Switch),
    ("limits.cpu_cores", Number),
    ("limits.end_paused_s", Number),
    ("limits.exempt", Text),
    ("limits.for_s", Number),
    ("limits.memory_gib", Number),
    ("limits.mode", OneOf(&["off", "log", "enforce"])),
    ("log.max_mb", Whole),
    ("mail.agent_address", Text),
    ("mail.agent_password", Text),
    ("mail.human_address", Text),
    ("mail.human_mailbox_config", File),
    ("mail.stored_prefix", Text),
    ("main_manager", Text),
    ("main_managers", Text),
    ("manager.keep_codex", Text),
    ("manager.outage_tools", Text),
    ("manager.tools", Text),
    ("meta_harness.dir", Text),
    ("meta_harness.view", Text),
    ("omnigent.database", File),
    ("omnigent.token", Text),
    ("omnigent.host_unit", Text),
    ("omnigent.url", Text),
    ("quota.apikey.*.monthly_tokens", Number),
    ("quota.apikey.*.monthly_usd", Number),
    ("quota.apikeys", Text),
    ("quota.deny", Text),
    ("quota.notify_task", Text),
    ("quota.priority_pause", Switch),
    ("quota.proxy_key_file", KeyFile),
    ("quota.proxy_url", Text),
    ("quota.redeem", Switch),
    ("quota.usage_db", File),
    ("remind.*_idle_s", Whole),
    ("remind.finished_days", Whole),
    ("remind.idle_s", Whole),
    ("remind.reading_chars", Whole),
    ("remind.reading_models", Text),
    ("remind.repeat_report_s", Whole),
    ("remind.stall_reminders", Whole),
    ("renew.agents", Text),
    ("renew.idle_min", Whole),
    ("renew.tokens", Whole),
    ("report_sink.*", Text),
    ("resources.cpu_cores", Number),
    ("resources.disks", Text),
    ("resources.memory_gib", Number),
    ("resources.slice", Text),
    ("role.*.instructions", Text),
    ("role.*.tasks", Text),
    ("search.command", Text),
    ("secrets.command", Text),
    ("stats.usage_db", File),
    ("watch.launchd_label", Text),
    ("work_logs", Folder),
    ("zulip.agent_stream", Text),
    ("zulip.cleanup_days", Whole),
    ("zulip.consolidation_reminder", Switch),
    ("zulip.env_file", File),
    ("zulip.forwarded_machines", Text),
    ("zulip.human_id", Whole),
    ("zulip.main_bot", Text),
    ("zulip.report_owners.*", Text),
    ("zulip.report_streams.*", Text),
    ("zulip.moved_threads", Text),
    ("zulip.retired_machines", Text),
    ("zulip.closed_more", Switch),
    ("zulip.state_stream", Text),
    ("zulip.stream_id", Whole),
    ("zulip.task_streams.*", Text),
    ("zulip.urgent_stream", Text),
];

/// Whether `key` is `pattern`, whose one `*` stands for any name (names may contain dots and spaces).
fn matches(pattern: &str, key: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == key,
        Some((before, after)) => key
            .strip_prefix(before)
            .and_then(|rest| rest.strip_suffix(after))
            .is_some_and(|name| !name.is_empty()),
    }
}

/// The kind of a setting; a guest's own table (`guest.NAME.field`) holds the same fields as `guest`.
fn kind_of(key: &str) -> Option<Kind> {
    let find = |key: &str| KNOWN.iter().find(|(pattern, _)| matches(pattern, key)).map(|(_, kind)| *kind);
    find(key).or_else(|| {
        let (name, field) = key.strip_prefix("guest.")?.rsplit_once('.')?;
        (!name.contains('.')).then(|| find(&format!("guest.{field}")))?
    })
}

/// Steps of one letter between two words.
pub fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().gather();
    let mut row: Vec<usize> = (0..=b.len()).gather();
    for (i, x) in a.chars().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let next = (corner + usize::from(x != *y)).min(row[j] + 1).min(row[j + 1] + 1);
            corner = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

/// What is wrong with a value, without the value itself: it may be private.
fn wrong(kind: Kind, value: &str) -> Option<String> {
    let number = value.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0);
    match kind {
        // An empty value means "not set" everywhere.
        _ if value.is_empty() => None,
        Text => None,
        Switch => (!matches!(value, "true" | "false")).then(|| "must be true or false".to_owned()),
        Number => number.is_none().then(|| "must be a number, 0 or more".to_owned()),
        Whole => value.parse::<u64>().is_err().then(|| "must be a whole number, 0 or more".to_owned()),
        Span => crate::decide::span_s(value).is_none().then(|| "must be a time span such as 30s, 15m, 2h or 1d".to_owned()),
        Clock => crate::jobs::at_today_s(value).is_none().then(|| "must be a clock time such as 08:30".to_owned()),
        KeyFile if value.starts_with(crate::secrets::PREFIX) => None,
        File | KeyFile => (!Path::new(value).is_file()).then(|| "names a file that does not exist here".to_owned()),
        Folder => (!Path::new(value).is_dir()).then(|| "names a folder that does not exist here".to_owned()),
        OneOf(words) => (!words.contains(&value)).then(|| format!("must be one of {}", words.join(", "))),
    }
}

/// The problems of one file's settings, one line each.
fn problems(values: &BTreeMap<String, String>) -> Vec<String> {
    let mut found = Vec::new();
    for (key, value) in values.iter().filter(|(key, _)| !key.starts_with("mail_route")) {
        match kind_of(key) {
            Some(kind) => found.add_all(wrong(kind, value).map(|why| format!("{key}: {why}"))),
            None => {
                let near = KNOWN
                    .iter()
                    .filter(|(known, _)| !known.contains('*'))
                    .map(|(known, _)| (distance(key, known), *known))
                    .min()
                    .filter(|(steps, _)| *steps <= 3)
                    .map(|(_, known)| format!("; did you mean {known}?"))
                    .unwrap_or_default();
                found.push(format!("{key}: amh does not read this setting{near}"));
            }
        }
    }
    found
}

/// The problems that show only when both files are read together.
fn joint(values: &BTreeMap<String, String>) -> Vec<String> {
    let mut found: Vec<String> = crate::mail_routes::rules(values).err().into_iter().gather();
    for name in crate::decide::table_names(values, "job") {
        let set = |field: &str| !settings::get(values, &format!("job.{name}.{field}")).is_empty();
        if !set("every") && !set("at") {
            found.push(format!("job.{name}: never runs: it has neither `every` nor `at`"));
        }
        if !set("run") && !set("tell") {
            found.push(format!("job.{name}: does nothing: it has neither `run` nor `tell`"));
        }
    }
    if values.keys().any(|key| key.starts_with("guest.")) {
        for view in crate::guest::profiles(values) {
            let set = |field: &str| !settings::get(&view, &format!("guest.{field}")).is_empty();
            let name = match settings::get(&view, "guest.key") {
                "" => "guest".to_owned(),
                key => format!("guest.{key}"),
            };
            if !set("address") && !set("zulip_streams") {
                found.push(format!("{name}: never gets a message: it has neither `zulip_streams` nor `address`"));
            }
            if !set("workdir") {
                found.push(format!("{name}: its agent has no folder: `workdir` is not set"));
            }
        }
    }
    for role in crate::decide::table_names(values, "role") {
        let tasks = settings::get(values, &format!("role.{role}.tasks"));
        if tasks.is_empty() {
            found.push(format!("role.{role}: nobody has it: `tasks` is not set"));
        }
        if tasks.split(',').any(|entry| entry.trim() == crate::roles::MAIN) && !settings::get(values, "main_manager").ends_with(".md") {
            found.push(format!("role.{role}: `{}` stands for nobody here: `main_manager` must name a task file", crate::roles::MAIN));
        }
    }
    found
}

/// Check the given files, or this machine's own two; returns the report and whether all is well.
pub fn run(files: &[String]) -> (String, bool) {
    let own = files.is_empty();
    let paths: Vec<(PathBuf, bool)> = if own {
        settings::files().into()
    } else {
        files.iter().map(|file| (file.into(), true)).gather()
    };
    let (mut report, mut count, mut all) = (String::new(), 0, BTreeMap::new());
    for (path, required) in paths {
        let found = match settings::read_file(&path) {
            Ok(None) if required => vec!["no such file".to_owned()],
            Ok(None) => Vec::new(),
            Ok(Some(values)) => {
                let found = problems(&values);
                all.add_all(values);
                found
            }
            Err(error) => vec![error],
        };
        count += found.len();
        report.push_str(&format!("{}: {}\n", path.display(), if found.is_empty() { "ok" } else { "problems" }));
        report.add_all(found.iter().map(|line| format!("  {line}\n")));
    }
    let mut together = joint(&all);
    if own {
        let kinds = [("worker", false, false), ("manager", true, false), ("main_manager", true, true)];
        let missing = kinds.iter().filter(|(_, manager, main)| settings::get(&all, crate::work::guide(*manager, *main)).is_empty());
        together.add_all(missing.map(|(kind, ..)| format!("instructions.{kind}: not set, so amh cannot start such an agent; it is the command that prints what the agent reads first")));
    }
    count += together.len();
    if !together.is_empty() {
        report.push_str("the files together: problems\n");
        report.add_all(together.iter().map(|line| format!("  {line}\n")));
    }
    (report, count == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<String> {
        let values = settings::parse(text).unwrap();
        problems(&values).into_iter().chain(joint(&values)).gather()
    }

    #[test]
    fn names_what_is_misspelled_or_misread() {
        assert_eq!(found("[launch]\nstarts_per_minute = 4\n[launch.codex]\nmodel = \"m\"\n[guest.a]\naddress = \"a@b.c\"\nworkdir = \"/x\"\n[zulip.report_owners]\n\"a b.c\" = \"x\""), Vec::<String>::new());
        assert_eq!(found("[guest.a]\nname = \"a\""), ["guest.a: never gets a message: it has neither `zulip_streams` nor `address`", "guest.a: its agent has no folder: `workdir` is not set"]);
        assert_eq!(found("[launch]\nstart_per_minute = 4"), ["launch.start_per_minute: amh does not read this setting; did you mean launch.starts_per_minute?"]);
        assert_eq!(found("[quota]\nredeem = \"yes\""), ["quota.redeem: must be true or false"]);
        assert_eq!(found("[limits]\nmode = \"on\"\ncpu_cores = -1").len(), 2);
        assert_eq!(found("[job.a]\nevery = \"soon\"\n[job.b]\nrun = \"true\"").len(), 3);
        assert_eq!(found("[mail_route.a]\nfrom = \"nobody\"\nto = \"x.md\"").len(), 1);
    }

    #[test]
    fn a_problem_never_shows_the_value() {
        for line in found("[mail]\nagent_pasword = \"s3cret\"\n[quota]\nredeem = \"s3cret\"\nproxy_key_file = \"/s3cret\"") {
            assert!(!line.contains("s3cret"), "{line}");
        }
    }

    /// Each `"group.key"` in the source, outside tests, whose group amh has settings in must be in `KNOWN`, and each `KNOWN` field must be in the source.
    #[test]
    fn every_setting_read_is_listed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let (mut quoted, mut all) = (std::collections::BTreeSet::new(), String::new());
        for entry in ["src", "base/src"].iter().flat_map(|dir| std::fs::read_dir(root.join(dir)).unwrap()) {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "rs") || path.ends_with("settings_check.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
            quoted.add_all(code.split('"').map(str::to_owned));
            all.push_str(&text);
        }
        let groups: Vec<&str> = KNOWN.iter().filter_map(|(key, _)| key.split_once('.')).map(|(group, _)| group).gather();
        // File names, event names and test text that look like settings.
        let other = ["zulip.env", "zulip.store_and_queue", "zulip.urgent_now", "zulip.reply_said_s", "watch.status_order", "omnigent.codex_native.bypass_sandbox", "human.md", "archive.md"];
        for word in &quoted {
            let Some((group, rest)) = word.split_once('.') else { continue };
            let like_a_key = !rest.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "._{}".contains(c));
            if !groups.contains(&group) || rest.starts_with("line") || !like_a_key || other.contains(&word.as_str()) || word.ends_with(".{field}") || word.ends_with(".{key}") || word.ends_with(".") || word.ends_with(".{unit}") {
                continue;
            }
            assert!(kind_of(word).is_some(), "{word} is read but not in KNOWN");
        }
        for (key, _) in KNOWN {
            let field = key.rsplit(['.', '*']).find(|part| !part.is_empty()).unwrap();
            let named = [format!("\"{field}"), format!(".{field}"), format!("}}{field}"), format!("{field}.")];
            assert!(named.iter().any(|name| all.contains(name)), "{key} is in KNOWN but not in the source");
        }
    }
}
