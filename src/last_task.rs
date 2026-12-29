//! An idle agent without any open item gets a last one from amh: to reflect. Once that is resolved too, amh closes the agent's task and stops the agent.
//!
//! A lasting duty is an item too (`amh todo add --long-running`): it keeps its agent and brings no reminders: what runs long is the item, not the agent.

use crate::shared::{GatherExt as _};
use std::collections::{BTreeMap, BTreeSet};

use crate::store::Store;
use crate::tasks::Task;
use crate::{omnigent, requests, settings, work};

type Settings = BTreeMap<String, String>;

const ITEM: &str = "Last task, given by amh because you had no open task left: reflect. A task is an open item, a piece of work you still owe (`amh todo list`); your agent lives as long as it has one. \
(1) Write what you learned that will help others into the project's documentation, briefly, with what still matters of the notes in your task file; nothing if nothing is new. (2) Commit your finished changes. \
(3) If you started or promised something that is not done, add it with `amh todo add`. If you have a lasting duty, e.g. a service or a topic you must stay reachable for, add it with `amh todo add --long-running`: it keeps you, without reminders. \
(4) Resolve this item with `amh todo done`. If no task is left then, amh closes you; a new message of the human in your thread opens you again. Message nobody about this.";

/// The record that holds the ID of the last task amh gave to the task `name`.
pub(crate) fn key(name: &str) -> String {
    format!("last_task:{name}")
}

#[derive(Debug, PartialEq)]
enum Next {
    Nothing,
    Give,
    Close,
    /// Other work came: the last task given earlier no longer counts.
    Forget,
}

/// What becomes of an idle agent with the open item IDs `open`, given the last task `given` (empty: none), silent for `silent_s`. Pure.
fn next(open: &[String], given: &str, silent_s: i64, idle_min: i64) -> Next {
    match (open, given) {
        ([], "") if (idle_min * 60..CACHE_S).contains(&silent_s) => Next::Give,
        ([], "") => Next::Nothing,
        ([], _) => Next::Close,
        (open, given) if !given.is_empty() && !open.iter().any(|id| id == given) => Next::Forget,
        _ => Next::Nothing,
    }
}

/// Later than this the provider has forgotten the context, and the turn would cost all of it: an agent idle since before gets its last task after its next turn.
const CACHE_S: i64 = 58 * 60;

/// Whether amh may end the agent of `task` for want of work: not the main manager, a guest's agent, one that waits, or one others report to or owe something.
fn may_end(settings: &Settings, task: &Task, active: &[Task], guests: &BTreeSet<String>) -> bool {
    let main = settings::get(settings, "main_manager");
    work::expects_agent(task)
        && task.name != crate::tasks::HUMAN_TASK
        && ![task.address(), task.name.as_str()].contains(&main)
        && task.name != settings::get(settings, "main_manager_task")
        && !guests.contains(&task.name)
        && !task.name.starts_with("guest_")
        && !active.iter().any(|other| other.name != task.name && other.field("managerat") == Some(task.address()))
}

/// One pass of the watcher's scan, whose agent states are at hand: the lines to log.
///
/// Off unless `last_task.idle_min` is set; `last_task.agents` names the tasks (`*`, the default: all).
pub fn pass(settings: &Settings, store: &Store, now_s: i64) -> Result<Vec<String>, String> {
    let Some(idle_min) = settings::get(settings, "last_task.idle_min").parse::<i64>().ok().filter(|n| *n > 0) else {
        return Ok(Vec::new());
    };
    let entries = Some(settings::get(settings, "last_task.agents")).filter(|named| !named.is_empty()).unwrap_or("*");
    let mut due = Vec::new();
    let active = store.active()?;
    for task in &active {
        let address = task.address();
        if !entries.split(',').any(|entry| crate::roles::fits(entry.trim(), &task.name)) || crate::remote::task_elsewhere(settings, task) || omnigent::status(settings, address).0 != "ready" {
            continue;
        }
        let Some((live, acted_s)) = omnigent::live(address).filter(|live| live.quiet()).and_then(|live| live.acted_s.map(|acted_s| (live, acted_s))) else {
            continue;
        };
        let given = store.record(&key(&task.name))?;
        let open: Vec<String> = requests::sync(&mut task.clone())?.into_iter().filter(|r| r.stage != requests::Stage::Resolved).map(|r| r.id).gather();
        match next(&open, &given, now_s - acted_s, idle_min) {
            Next::Nothing => {}
            Next::Forget => store.set_record(&key(&task.name), "")?,
            step => due.push((task, step, acted_s, live)),
        }
    }
    if due.is_empty() {
        return Ok(Vec::new());
    }
    // Reading every task takes long: only now.
    let all = store.all()?;
    let owed = requests::unresolved(&all)?;
    let guests = crate::guest::guest_tasks(settings, &all);
    let awaited = store.awaited()?;
    let mut log = Vec::new();
    for (task, step, acted_s, _) in due {
        let name = &task.name;
        if !may_end(settings, task, &active, &guests) || awaited.contains(task.address()) || awaited.contains(name) || requests::can_close_among(task, &owed).is_err() {
            continue;
        }
        let said = match step {
            Next::Close => close(settings, store, task, acted_s).map(|()| "resolved its last task; closed"),
            _ => give(settings, store, task, acted_s).map(|()| "no open item left; got its last task"),
        };
        log.push(match said {
            Ok(said) => format!("{name}: {said}"),
            Err(error) => format!("{name}: last task: {error}"),
        });
    }
    Ok(log)
}

fn give(settings: &Settings, store: &Store, task: &Task, acted_s: i64) -> Result<(), String> {
    let id = {
        let lock = store.lock()?;
        let mut task = recheck(settings, store, task, &lock)?.into_task();
        let Some(item) = crate::tasks::add_item(&mut task, ITEM, false)? else {
            return Ok(());
        };
        let own = task.name.clone();
        requests::register(&mut task, &item, &own, "amh: last task")?;
        let id = requests::read(&task)?.into_iter().find(|r| r.text == item && r.stage != requests::Stage::Resolved).map(|r| r.id).ok_or("the item has no ID")?;
        store.save(&task)?;
        store.set_record(&key(&task.name), &id)?;
        id
    };
    // If this fails, the reminder for open items brings it.
    omnigent::send_if_idle(settings, task.address(), &work::envelope("amh", &format!("{id}: {ITEM}")), acted_s)
}

/// Recheck the scan under the writer lock, before giving or closing.
fn recheck<'lock>(settings: &Settings, store: &Store, scanned: &Task, lock: &'lock crate::store::Held) -> Result<crate::meant::Confirmed<'lock>, String> {
    let task = crate::meant::Meant::of(scanned).confirm(store, lock)?;
    let active = store.active()?;
    let awaited = store.awaited()?;
    if !task.is_active() || !task.items.is_empty()
        || crate::remote::task_elsewhere(settings, &task)
        || !may_end(settings, &task, &active, &crate::guest::guest_tasks(settings, &active))
        || awaited.contains(task.address()) || awaited.contains(&task.name)
    {
        return Err(format!("{} changed since the last task scan", task.name));
    }
    Ok(task)
}

fn close(settings: &Settings, store: &Store, task: &Task, acted_s: i64) -> Result<(), String> {
    let session = omnigent::session_value(settings, task.address())?;
    if !omnigent::still_idle(&session, acted_s) {
        return Err(format!("{} changed since the idle scan", task.name));
    }
    let done = {
        let lock = store.lock()?;
        let current = recheck(settings, store, task, &lock)?;
        if store.record(&key(&task.name))?.is_empty() {
            return Err(format!("{} no longer has a last task", task.name));
        }
        crate::agents::mark_done(store, current, &requests::unresolved(&store.all()?)?)?
    };
    crate::agents::finish_close(settings, store, done, false, true, false).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reopened_task_does_not_inherit_a_close_order() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-reopen-last-{}", std::process::id()));
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        std::fs::create_dir_all(&store.state_dir)?;
        drop(store.lock()?);
        let mut task = Task::parse("job.md", "---\nstatus: running\nrunat: omnigent://old\npending_task_items: []\n---\n")?;
        store.save(&task)?;
        store.set_record(&key(&task.name), "job.md#1")?;
        for status in ["done", "running"] {
            crate::tasks::set_status(&mut task, status, None)?;
            store.save(&task)?;
        }
        assert_eq!(next(&[], &store.record(&key(&task.name))?, 1, 50), Next::Nothing);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn a_last_task_cannot_close_a_replacement() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-last-{}", std::process::id()));
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        std::fs::create_dir_all(&store.state_dir)?;
        drop(store.lock()?);
        let old = Task::parse("job.md", "---\nstatus: running\nrunat: script:old\npending_task_items: []\n---\n")?;
        let new = Task::parse("job.md", "---\nstatus: running\nrunat: script:new\npending_task_items: []\n---\n")?;
        store.save(&new)?;
        store.set_record(&key(&old.name), "job.md#1")?;
        assert!(recheck(&Settings::new(), &store, &old, &store.lock()?).is_err());
        assert!(store.load("job.md")?.is_active());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn the_last_task_is_given_once_and_its_end_closes_the_agent() {
        let ids = |ids: &[&str]| -> Vec<String> { ids.iter().map(|id| (*id).to_owned()).gather() };
        let at = |open: &[&str], given: &str, minute: i64| next(&ids(open), given, minute * 60, 50);
        assert_eq!(at(&[], "", 49), Next::Nothing);
        assert_eq!(at(&[], "", 50), Next::Give);
        assert_eq!(at(&[], "", 58), Next::Nothing, "its context would be paid for in full");
        assert_eq!(at(&["a.md#1"], "a.md#1", 55), Next::Nothing, "still at it");
        assert_eq!(at(&[], "a.md#1", 1), Next::Close);
        assert_eq!(at(&["a.md#2"], "a.md#1", 1), Next::Forget, "it found more work, or has a lasting duty");
        assert_eq!(at(&["a.md#2"], "", 55), Next::Nothing);
    }

    #[test]
    fn an_agent_with_a_team_a_guest_or_the_main_role_is_not_ended() {
        let task = |name: &str, fields: &str| Task::parse(name, &format!("---\nstatus: long_running\nrunat: omnigent://{name}\n{fields}\npending_task_items: []\n---\n")).unwrap();
        let settings: Settings = [("main_manager".to_owned(), "omnigent://main.md".to_owned())].into();
        let active = [task("main.md", "tool: claude"), task("boss.md", "tool: claude"), task("a.md", "managerat: omnigent://boss.md"), task("g.md", "tool: claude")];
        let ended: Vec<&str> = active.iter().filter(|task| may_end(&settings, task, &active, &["g.md".to_owned()].into())).map(|task| task.name.as_str()).gather();
        assert_eq!(ended, ["a.md"]);
        let stale = [("main_manager_task".to_owned(), "main.md".to_owned()), ("main_manager".to_owned(), "omnigent://old".to_owned())].into();
        assert!(!may_end(&stale, &active[0], &active, &BTreeSet::new()));
        assert!(may_end(&settings, &active[1], &active[..2], &BTreeSet::new()), "its team is gone");
    }

    #[test]
    fn a_long_running_item_keeps_its_agent_without_reminders_and_can_be_resolved() {
        let mut task = Task::parse("a.md", "---\nstatus: running\nrunat: omnigent://a\npending_task_items: []\n---\n").unwrap();
        let item = crate::tasks::add_item(&mut task, "Keep the site up", false).unwrap().unwrap();
        requests::register(&mut task, &item, "a.md", "t").unwrap();
        requests::set_long_running(&mut task, "a.md#1").unwrap();
        assert!(requests::ready_items(&task).is_empty() && requests::listed(&mut task).unwrap().contains("(long-running)"));
        assert!(!requests::remind_waits(&mut task, chrono::Utc::now() + chrono::Duration::days(99), |_| None).unwrap());
        requests::finish(&mut task, "a.md#1", "the site is gone").unwrap();
        assert!(task.items.is_empty());
    }
}
