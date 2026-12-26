//! Settings: the committed `config.toml` and the machine-local `env.toml`.
// 🧑 "Separate config file, which should live in .config or something and get committed, and env, which should be in local state or something and include things like where the work_logs is"
// 🧑 "The config file can use `$AMH_CFG_DIR` for paths" ... "Also respect XDG etc."

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::{env, fs};

/// Resolve one of the program's folders: the explicit variable, else `amh` under the XDG base, else under the home default.
fn folder(explicit: &str, xdg: &str, home_default: &str) -> PathBuf {
    let set = |name: &str| env::var_os(name).filter(|value| !value.is_empty());
    if let Some(folder) = set(explicit) {
        return folder.into();
    }
    let base = set(xdg)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(set("HOME").unwrap_or_default()).join(home_default));
    base.join("amh")
}

/// The folder of `config.toml`, which is committed and holds no machine-specific value.
fn config_dir() -> PathBuf {
    folder("AMH_CFG_DIR", "XDG_CONFIG_HOME", ".config")
}

/// The folder of `env.toml` and of everything the program records while running.
pub fn state_dir() -> PathBuf {
    folder("AMH_STATE_DIR", "XDG_STATE_HOME", ".local/state")
}

/// Add every leaf of a TOML value under dotted keys, e.g. `mail.agent_address`.
fn flatten(key: String, value: &toml::Value, values: &mut BTreeMap<String, String>) {
    match value {
        toml::Value::Table(table) => {
            if table.is_empty() && key.starts_with("mail_route.") {
                values.insert(key.clone(), String::new());
            }
            for (name, inner) in table {
                let dotted = if key.is_empty() {
                    name.clone()
                } else {
                    format!("{key}.{name}")
                };
                flatten(dotted, inner, values);
            }
        }
        toml::Value::String(text) => {
            values.insert(key, text.clone());
        }
        other => {
            values.insert(key, other.to_string());
        }
    }
}

/// The settings of one TOML text, under dotted keys.
pub fn parse(text: &str) -> Result<BTreeMap<String, String>, String> {
    let table: toml::Table = text.parse().map_err(|error| format!("{error}"))?;
    let mut values = BTreeMap::new();
    flatten(String::new(), &toml::Value::Table(table), &mut values);
    Ok(values)
}

/// The settings of one file; `None` when there is no such file.
pub fn read_file(path: &std::path::Path) -> Result<Option<BTreeMap<String, String>>, String> {
    match fs::read_to_string(path) {
        Ok(text) => parse(&text).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// The two settings files and whether each must exist; the later one's values win.
pub fn files() -> [(PathBuf, bool); 2] {
    [(config_dir().join("config.toml"), false), (state_dir().join("env.toml"), true)]
}

/// Read both files; `env.toml` must exist, and its values win over `config.toml`.
pub fn load() -> Result<BTreeMap<String, String>, String> {
    let mut values = BTreeMap::new();
    for (path, required) in files() {
        match fs::read_to_string(&path) {
            Ok(text) => values.extend(parse(&text).map_err(|error| format!("{}: {error}", path.display()))?),
            Err(error) if required => {
                return Err(format!("cannot read {}: {error}", path.display()));
            }
            Err(_) => {}
        }
    }
    resolve_main_manager(&mut values);
    Ok(values)
}

/// `main_manager` may name a task file (`x_manager.md`), which survives restarts; every user of the setting needs the agent's address, read from that task's `runat`.
/// The name stays in `main_manager_task`. An unreadable task leaves the name, so callers report it as before.
fn resolve_main_manager(values: &mut BTreeMap<String, String>) {
    let named = get(values, "main_manager").to_owned();
    if !named.ends_with(".md") {
        return;
    }
    let path = work_logs(values).join(&named);
    let address = fs::read_to_string(&path).ok().and_then(|text| {
        text.lines()
            .take_while(|line| !line.is_empty())
            .find_map(|line| line.strip_prefix("runat:").map(|at| at.trim().to_owned()))
    });
    if let Some(address) = address.filter(|at| at.starts_with("omnigent://")) {
        values.insert("main_manager_task".to_owned(), named);
        values.insert("main_manager".to_owned(), address);
    }
}

/// Every machine's main manager, by task file: `main_managers` (comma-separated, in the shared config.toml) and this machine's own `main_manager`.
// 🧑 "AMH should allow each machine to have its own main manager ... Simply just allow multiple main managers ... the local machine data would show which manager is the main manager"
pub fn main_managers(values: &BTreeMap<String, String>) -> Vec<String> {
    let own = match get(values, "main_manager_task") {
        "" => get(values, "main_manager"),
        named => named,
    };
    let mut names: Vec<String> = Vec::new();
    for name in std::iter::once(own).chain(get(values, "main_managers").split(',')) {
        let name = name.trim();
        if name.ends_with(".md") && !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names
}

/// One setting by its dotted key, e.g. `mail.agent_address`; empty when it is not set.
pub fn get<'a>(values: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    values.get(key).map(String::as_str).unwrap_or_default()
}

/// The user's own command in setting `key`, to which the caller adds arguments; a shell reads it, so `~` and arguments of its own work.
pub fn command(values: &BTreeMap<String, String>, key: &str) -> Result<std::process::Command, String> {
    let line = get(values, key);
    if line.is_empty() {
        return Err(format!("`{key}` is not set in config.toml"));
    }
    let mut command = std::process::Command::new("sh");
    command.args(["-c", &format!("{line} \"$@\""), "sh"]);
    Ok(command)
}

// 🧑 "The dw rebuttal is now the highest priority. Other tasks must not knock it off"
pub fn priority_tasks(values: &BTreeMap<String, String>) -> impl Iterator<Item = &str> {
    get(values, "launch.priority_tasks")
        .split(',')
        .map(|name| name.trim().trim_end_matches(".md"))
        .filter(|tag| !tag.is_empty())
}

/// The work-log root holding task files, `TODO.md`, and stored human mail.
pub fn work_logs(values: &BTreeMap<String, String>) -> PathBuf {
    match values.get("work_logs") {
        Some(root) if !root.is_empty() => PathBuf::from(root),
        _ => PathBuf::from(env::var_os("HOME").unwrap_or_default()).join("work_logs"),
    }
}

/// Whether `tool` is in the comma-separated list under `key`; an unset or empty list allows every tool.
// 🧑 "I want a setup where I only talk to Claude agents and only Claude writes and make top level decisions."
pub fn allows(settings: &BTreeMap<String, String>, key: &str, tool: &str) -> bool {
    let listed = get(settings, key);
    listed.is_empty() || listed.split(',').any(|allowed| allowed.trim() == tool)
}
