//! Roles an agent has besides being a worker or a manager, made up in the settings alone:
//! `[role.NAME]` with `tasks` (task files, `prefix*`, or `main_manager`, comma-separated) and `instructions` (a command that prints them).
//! In env.toml a role exists on that machine only, in config.toml on all.
// 🧑 "we should also be able to introduce roles just through configuration and give those roles. The corresponding instructions. This way, and for example, the agent on Oak would get the Instructions to have the main manager be a human manager, and have some PB agents or whatnot, but agents on other machines won't get these."

use std::collections::BTreeMap;

use crate::settings::get;
use crate::work::task_name;

type Settings = BTreeMap<String, String>;

/// The one role amh itself does something for: it gets the changes of the human's items, and now and then a reminder to reorder the human's threads.
pub const HUMAN_MANAGER: &str = "human_manager";
/// In `tasks`: this machine's main manager, whichever task that is.
pub const MAIN: &str = "main_manager";

/// The entries of a role's `tasks`, with `main_manager` as the task it stands for (left out while none is known).
fn tasks(settings: &Settings, role: &str) -> Vec<String> {
    get(settings, &format!("role.{role}.tasks"))
        .split(',')
        .map(str::trim)
        .map(|entry| if entry == MAIN { get(settings, "main_manager_task") } else { entry })
        .filter(|entry| !entry.is_empty())
        .map(|entry| if entry.ends_with('*') { entry.to_owned() } else { task_name(entry) })
        .collect()
}

/// The roles of the agent of task `name`, by name.
pub fn of(settings: &Settings, name: &str) -> Vec<String> {
    crate::decide::table_names(settings, "role").into_iter().filter(|role| tasks(settings, role).iter().any(|entry| fits(entry, name))).collect()
}

/// Whether `entry`, a task's name or the start of names and `*`, covers task `name`.
pub fn fits(entry: &str, name: &str) -> bool {
    entry.strip_suffix('*').map_or(entry == name, |prefix| name.starts_with(prefix))
}

/// The first task named for `role`; a `prefix*` names none.
pub fn holder(settings: &Settings, role: &str) -> Option<String> {
    tasks(settings, role).into_iter().find(|entry| !entry.ends_with('*'))
}

/// What the agent of task `name` reads about its roles when it starts; `run` runs a command and returns it with its output.
/// A failing command does not stop the start: without its instructions a role waits, but without its agent the whole task does.
pub fn instructions(settings: &Settings, name: &str, run: impl Fn(&str) -> Result<(String, String), String>) -> String {
    of(settings, name)
        .iter()
        .map(|role| {
            let command = get(settings, &format!("role.{role}.instructions"));
            let text = match command {
                "" => "(no instructions are set for it)".to_owned(),
                command => match run(command) {
                    Ok((command, output)) => format!("$ {command}\n{}", output.trim()),
                    Err(error) => format!("$ {command}\n({error}. Run it yourself before you act in this role.)"),
                },
            };
            format!("\n\nYou also have the role `{role}`:\n{text}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        let text = "main_manager_task = \"main.md\"\n[role.human_manager]\ntasks = \"main_manager\"\ninstructions = \"page human\"\n[role.pb]\ntasks = \"pb_*, inbox\"\ninstructions = \"page pb\"\n[role.empty]\ntasks = \"\"";
        crate::settings::parse(text).unwrap()
    }

    #[test]
    fn roles_come_from_the_settings_alone() {
        let settings = settings();
        assert_eq!(of(&settings, "main.md"), ["human_manager"]);
        assert_eq!(of(&settings, "pb_news.md"), ["pb"]);
        assert_eq!(of(&settings, "inbox.md"), ["pb"]);
        assert!(of(&settings, "other.md").is_empty());
        assert_eq!(holder(&settings, HUMAN_MANAGER).as_deref(), Some("main.md"));
        assert_eq!(holder(&settings, "pb").as_deref(), Some("inbox.md"));
        assert_eq!(holder(&Settings::new(), HUMAN_MANAGER), None);
    }

    #[test]
    fn a_role_adds_its_instructions_and_a_failing_command_stops_nothing() {
        let run = |command: &str| match command {
            "page human" => Ok((command.to_owned(), "Order the threads.\n".to_owned())),
            other => Err(format!("amh: `{other}` failed: no such page")),
        };
        assert_eq!(instructions(&settings(), "other.md", run), "");
        assert!(instructions(&settings(), "main.md", run).ends_with("role `human_manager`:\n$ page human\nOrder the threads."));
        assert!(instructions(&settings(), "pb_news.md", run).contains("no such page. Run it yourself"));
    }
}
