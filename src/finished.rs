//! Tell a manager once a week which of its tasks seem finished and still open, so that it closes them.
// 🧑 "One thing managers have been doing poorly is closing agents. I think agents just sit around forever."
// 🧑 "When tasks finish, ask their workers or their agents to reflect, then close it."

use std::collections::BTreeMap;

use crate::store::Store;
use crate::tasks::Task;
use crate::{omnigent, requests, settings, work};

type Settings = BTreeMap<String, String>;

/// By manager's address: when it is looked at again, in seconds since the epoch.
const RECORD: &str = "amh-finished-told.json";
const DAY_S: i64 = 24 * 3600;
const AGAIN_S: i64 = 7 * DAY_S;
/// Idle for this many days, unless `remind.finished_days` says otherwise; 0 turns the reminder off.
const IDLE_DAYS: i64 = 3;

/// The names of `tasks` by the address of the manager to tell: an active task's agent, else the main manager. Pure.
fn by_manager(tasks: &[Task], active: &[Task], main_manager: &str) -> BTreeMap<String, Vec<String>> {
    let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for task in tasks {
        let manager = task.field("managerat").filter(|at| active.iter().any(|other| other.address() == *at)).unwrap_or(main_manager);
        if manager.starts_with(omnigent::PREFIX) && manager != task.address() {
            found.entry(manager.to_owned()).or_default().push(task.name.clone());
        }
    }
    found
}

/// Whether `task` could be a finished one: a worker's, not a standing role's.
fn worker(task: &Task) -> bool {
    task.status() == "running" && task.field("is_manager") != Some("true") && !task.name.starts_with("guest_")
}

fn text(names: &[String], days: i64) -> String {
    let list: String = names.iter().map(|name| format!("- {name}\n")).collect();
    format!(
        "These tasks of yours have no open item, and their agents did nothing for over {days} days:\n{list}\
         For each that is finished: ask its agent to reflect on what it learned, then close it; `amh task close A.md B.md ...` closes several with one message to the human. \
         For one that must stay open, add what it waits for (`amh todo add WHAT --task-file TASK.md`), or set it to `long_running` if it is a standing role. \
         Do this when it suits your work; you are told at most once a week."
    )
}

/// One pass of the watcher's scan, whose agent states are at hand: the lines to log. A manager is told only while it is in a turn, so that nobody is woken for this.
pub fn pass(settings: &Settings, store: &Store, now_s: i64) -> Result<Vec<String>, String> {
    let days = settings::get(settings, "remind.finished_days").parse().unwrap_or(IDLE_DAYS);
    if days == 0 {
        return Ok(Vec::new());
    }
    let before = store.record(RECORD)?;
    let mut next: BTreeMap<String, i64> = serde_json::from_str(&before).unwrap_or_default();
    let active = store.active()?;
    let idle: Vec<Task> = active
        .iter()
        .filter(|task| worker(task) && !crate::remote::task_elsewhere(settings, task) && omnigent::status(settings, task.address()).0 == "ready")
        .filter(|task| omnigent::live(task.address()).and_then(|live| live.acted_s).is_some_and(|acted_s| now_s - acted_s >= days * DAY_S))
        .cloned()
        .collect();
    let mut due = by_manager(&idle, &active, settings::get(settings, "main_manager"));
    due.retain(|manager, _| next.get(manager).is_none_or(|at| *at <= now_s) && omnigent::status(settings, manager).0 == "running");
    if due.is_empty() {
        return Ok(Vec::new());
    }
    // Reading every task takes long: only now, for a manager that can be told.
    let all = store.all()?;
    let open = requests::unresolved(&all)?;
    let guests = crate::guest::guest_tasks(settings, &all);
    let mut log = Vec::new();
    for (manager, mut names) in due {
        names.retain(|name| !guests.contains(name) && idle.iter().any(|task| task.name == *name && requests::can_close_among(task, &open).is_ok()));
        if names.is_empty() {
            next.insert(manager, now_s + DAY_S);
            continue;
        }
        match omnigent::send(settings, &manager, &work::envelope("amh", &text(&names, days))) {
            Ok(()) => {
                log.push(format!("told {manager} of {} tasks that seem finished: {}", names.len(), names.join(", ")));
                next.insert(manager, now_s + AGAIN_S);
            }
            Err(error) => log.push(format!("cannot tell {manager} of its finished tasks: {error}")),
        }
    }
    next.retain(|_, at| *at > now_s);
    let new = serde_json::to_string(&next).map_err(|error| error.to_string())?;
    if new != before {
        store.set_record(RECORD, &new)?;
    }
    Ok(log)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(name: &str, fields: &str) -> Task {
        Task::parse(name, &format!("---\nstatus: running\n{fields}\npending_task_items: []\n---\n")).unwrap()
    }

    #[test]
    fn finished_tasks_go_to_a_living_manager_else_to_the_main_manager() {
        let boss = task("boss.md", "runat: omnigent://boss\nmanagerat: omnigent://main\nis_manager: true");
        let kept = task("a.md", "runat: omnigent://a\nmanagerat: omnigent://boss");
        let orphan = task("b.md", "runat: omnigent://b\nmanagerat: omnigent://gone");
        let main = task("main.md", "runat: omnigent://main\nmanagerat: omnigent://gone");
        let active = [boss.clone(), kept.clone(), orphan.clone(), main.clone()];
        let found = by_manager(&[kept, orphan, main], &active, "omnigent://main");
        let expected = [("omnigent://boss".to_owned(), vec!["a.md".to_owned()]), ("omnigent://main".to_owned(), vec!["b.md".to_owned()])];
        assert_eq!(found, expected.into(), "nobody is told of its own task");
        assert!(!worker(&boss) && !worker(&task("guest_x.md", "runat: omnigent://g")));
        let standing = Task::parse("s.md", "---\nstatus: long_running\nrunat: omnigent://s\npending_task_items: []\n---\n").unwrap();
        assert!(!worker(&standing));
    }
}
