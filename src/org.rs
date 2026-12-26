//! The organization as a company: the human is CEO, managers are departments, workers report to them.

use std::collections::BTreeMap;

use crate::decide::Stall;
use crate::tasks::Task;

/// What is known of a task's agent.
pub enum Agent {
    /// `running`, `ready` and so on, from the watcher's last scan.
    Here(&'static str),
    Held(String),
    /// On this machine, whose Omnigent knows nothing of it.
    Elsewhere(String),
    Unknown,
}

/// What one task looks like in the organization view.
fn line(task: &Task, agent: &Agent, stall: Option<&Stall>) -> String {
    let role = if task.field("is_manager") == Some("true") {
        "manager"
    } else {
        "worker"
    };
    // The task's status `running` only says that the task is not over: 143 rows said so while 22 agents worked (workflow_study.md, Dec 23 2026).
    let status = if task.status() == "running" { "" } else { task.status() };
    let mut state = match agent {
        Agent::Here("running") => "working".to_owned(),
        Agent::Here("ready") => "idle".to_owned(),
        Agent::Here(other) => format!("agent {other}"),
        Agent::Elsewhere(machine) => format!("on {machine}"),
        Agent::Held(_) | Agent::Unknown => String::new(),
    };
    if !status.is_empty() {
        state = if state.is_empty() { status.to_owned() } else { format!("{status}, {state}") };
    }
    if state.is_empty() {
        state = "state unknown".to_owned();
    }
    let held = matches!(agent, Agent::Held(_));
    if let Agent::Held(why) = agent {
        state = format!("held: {why}");
    } else if let Some(on) = task.field("blocked_on").filter(|on| !on.is_empty()) {
        state = format!(
            "{state}, waits on: {}",
            on.chars().take(80).collect::<String>()
        );
    }
    let waits = held || task.field("blocked_on").is_some_and(|on| !on.is_empty());
    let unchanged = |stall: &Stall| {
        stall.task_text
            == crate::decide::progress_mark(
                &task.items,
                task.field("request_records").unwrap_or_default(),
            )
    };
    if !waits
        && !task.items.is_empty()
        && stall.is_some_and(|stall| stall.reported && unchanged(stall))
    {
        state.push_str(", suspected stall (advisory)");
    }
    format!("{} [{role}] {} open; {state}", task.name, task.items.len())
}

/// Draw the organization from the main managers (one per machine) down, then list structural problems.
///
/// `agent` tells what is known of a task's agent; `stalls` holds the watcher's stall records.
// 🧑 "Organize everything and improve amh to give a company-like structure where human is CEO."
pub fn chart(
    tasks: &[Task],
    roots: &[&str],
    agent: impl Fn(&Task) -> Agent,
    stalls: &BTreeMap<String, Stall>,
) -> String {
    let by_address: BTreeMap<&str, &Task> =
        tasks.iter().map(|task| (task.address(), task)).collect();
    let mut lines = vec!["human (CEO)".to_owned()];
    let mut drawn: Vec<&str> = Vec::new();
    let mut stack: Vec<(&Task, usize)> = tasks
        .iter()
        .filter(|task| roots.contains(&task.address()))
        .map(|task| (task, 1))
        .collect();
    while let Some((task, depth)) = stack.pop() {
        if drawn.contains(&task.name.as_str()) {
            continue;
        }
        drawn.push(&task.name);
        let state = agent(task);
        lines.push(format!(
            "{}{}",
            "  ".repeat(depth),
            line(task, &state, stalls.get(&task.name))
        ));
        let mut reports: Vec<&Task> = tasks
            .iter()
            .filter(|other| {
                other.field("managerat") == Some(task.address())
                    && other.address() != task.address()
            })
            .collect();
        reports.sort_by(|a, b| b.name.cmp(&a.name));
        stack.extend(reports.into_iter().map(|report| (report, depth + 1)));
    }
    let mut problems = Vec::new();
    for task in tasks {
        // Its own machine knows better, and the human's list has no agent.
        if task.name == crate::tasks::HUMAN_TASK || matches!(agent(task), Agent::Elsewhere(_)) {
            continue;
        }
        let manager = task.field("managerat").unwrap_or_default();
        let reports = tasks
            .iter()
            .filter(|other| {
                other.field("managerat") == Some(task.address()) && other.name != task.name
            })
            .count();
        if !roots.contains(&task.address()) && !by_address.contains_key(manager) {
            problems.push(format!(
                "{}: its manager {manager} is not an active task",
                task.name
            ));
        }
        if reports > 0 && task.field("is_manager") != Some("true") {
            problems.push(format!(
                "{}: recorded as a worker but {reports} tasks report to it",
                task.name
            ));
        }
        if !drawn.contains(&task.name.as_str()) && by_address.contains_key(manager) {
            let mut seen = vec![task.address()];
            let mut at = manager;
            let cycle = loop {
                if seen.contains(&at) {
                    break true;
                }
                let Some(up) = by_address.get(at) else {
                    break false;
                };
                seen.push(at);
                at = up.field("managerat").unwrap_or_default();
            };
            let why = if cycle {
                "a reporting cycle"
            } else {
                "a manager above it is not an active task"
            };
            problems.push(format!(
                "{}: not reachable from the main manager ({why})",
                task.name
            ));
        }
    }
    lines.push(String::new());
    if problems.is_empty() {
        lines.push("no structural problems".to_owned());
    } else {
        lines.push(format!("{} structural problems:", problems.len()));
        lines.extend(problems.into_iter().map(|problem| format!("  {problem}")));
    }
    lines.join("\n") + "\n"
}

/// Name the roles of each agent in a finished chart; `roles` gives those of a task file.
pub fn with_roles(chart: &str, roles: impl Fn(&str) -> Vec<String>) -> String {
    let mark = |line: &str| match line.trim_start().split_once(" [") {
        Some((name, rest)) if name.ends_with(".md") => {
            let roles: String = roles(name).iter().map(|role| format!("{role}, ")).collect();
            format!("{}{name} [{roles}{rest}\n", &line[..line.len() - line.trim_start().len()])
        }
        _ => format!("{line}\n"),
    };
    chart.lines().map(mark).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(name: &str, at: &str, manager: &str, is_manager: bool) -> Task {
        let text = format!(
            "---\nstatus: running\nrunat: {at}\nmanagerat: {manager}\nis_manager: '{is_manager}'\npending_task_items:\n  - one\n---\n"
        );
        crate::tasks::Task::parse(name, &text).unwrap()
    }

    #[test]
    fn chart_shows_ceo_departments_and_problems() {
        let tasks = [
            task("main.md", "omnigent://m", "", true),
            task("dept.md", "omnigent://d", "omnigent://m", true),
            task("w.md", "omnigent://w", "omnigent://d", false),
            task("boss.md", "omnigent://b", "omnigent://m", false),
            task("sub.md", "omnigent://s", "omnigent://b", false),
            task("lost.md", "omnigent://l", "omnigent://gone", false),
            task("a.md", "omnigent://a", "omnigent://c", false),
            task("c.md", "omnigent://c", "omnigent://a", false),
            task("under_lost.md", "omnigent://u", "omnigent://l", false),
            task("far.md", "omnigent://f", "omnigent://gone_too", false),
            task("near.md", "omnigent://n", "omnigent://m", false),
        ];
        let held = |task: &Task| match task.name.as_str() {
            "w.md" => Agent::Held("quota".to_owned()),
            "main.md" => Agent::Here("running"),
            "dept.md" => Agent::Here("ready"),
            "far.md" => Agent::Elsewhere("mac".to_owned()),
            _ => Agent::Unknown,
        };
        let dept = &tasks[1];
        let mark = crate::decide::progress_mark(
            &dept.items,
            dept.field("request_records").unwrap_or_default(),
        );
        let stalls = |mark: &str| {
            BTreeMap::from([(
                "dept.md".to_owned(),
                Stall {
                    task_text: mark.to_owned(),
                    reminders: 4,
                    reported: true,
                },
            )])
        };
        let flagged = chart(&tasks, &["omnigent://m"], held, &stalls(&mark));
        assert!(
            flagged.contains("dept.md [manager] 1 open; idle, suspected stall (advisory)"),
            "{flagged}"
        );
        let moved = chart(&tasks, &["omnigent://m"], held, &stalls("stale"));
        assert!(
            !moved.contains("suspected stall"),
            "progress since the notice clears it: {moved}"
        );
        let out = chart(&tasks, &["omnigent://m"], held, &BTreeMap::new());
        assert!(
            out.starts_with("human (CEO)\n  main.md [manager] 1 open; working\n"),
            "{out}"
        );
        let named = with_roles(&out, |name| if name == "main.md" { vec!["human_manager".to_owned()] } else { Vec::new() });
        assert_eq!(named, out.replacen("main.md [manager]", "main.md [human_manager, manager]", 1));
        assert!(out.contains("near.md [worker] 1 open; state unknown\n") && !out.contains("far.md"), "{out}");
        assert!(
            out.contains("      w.md [worker] 1 open; held: quota"),
            "{out}"
        );
        assert!(
            out.contains("lost.md: its manager omnigent://gone is not an active task"),
            "{out}"
        );
        assert!(
            out.contains("boss.md: recorded as a worker but 1 tasks report to it"),
            "{out}"
        );
        assert!(
            out.contains("a.md: not reachable from the main manager (a reporting cycle)"),
            "{out}"
        );
        assert!(
            out.contains("under_lost.md: not reachable from the main manager (a manager above it is not an active task)"),
            "{out}"
        );
    }
}
