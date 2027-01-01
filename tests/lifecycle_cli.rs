//! Exercise the installed command paths against isolated real markdown records, without connectors.
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Workspace(PathBuf);

#[test]
fn task_start_resolves_parent_before_launch_without_native_identity()
-> Result<(), Box<dyn std::error::Error>> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let workspace =
        Workspace(std::env::temp_dir().join(format!("amh-parent-{}-{now}", std::process::id())));
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(workspace.0.join("state"))?;
    fs::write(
        workspace.0.join("state/env.toml"),
        format!(
            "work_logs = {}\n",
            serde_json::to_string(&root.to_string_lossy())?
        ),
    )?;
    fs::write(
        root.join("TODO.md"),
        "current:\nparent.md\nempty.md\n\nprevious:\n",
    )?;
    fs::write(
        root.join("parent.md"),
        "---\nstatus: long_running\nrunat: omnigent://parent\nis_manager: true\npending_task_items: []\n---\n",
    )?;
    fs::write(
        root.join("empty.md"),
        "---\nstatus: long_running\nrunat: \npending_task_items: []\n---\n",
    )?;
    let prompt = workspace.0.join("prompt.md");
    fs::write(&prompt, "Preserve the existing human goal.\n")?;
    let args = [
        "task",
        "start",
        "child.md",
        "--tool",
        "codex",
        "--dir",
        root.to_str().ok_or("invalid path")?,
        "--prompt",
        prompt.to_str().ok_or("invalid path")?,
    ];
    for (flags, native, launch_env) in [
        (vec!["--task-file", "parent.md"], None, None),
        (vec![], None, Some("parent.md")),
        (
            vec!["--task-file", "missing.md"],
            Some("native-parent"),
            None,
        ),
        (
            vec![
                "--task-file",
                "missing.md",
                "--manager",
                "omnigent://explicit",
            ],
            None,
            None,
        ),
    ] {
        let mut command = workspace.command(&args);
        command.args(flags).env("PATH", "/usr/bin:/bin").env("HOME", &root);
        if let Some(native) = native {
            command.env("OMNIGENT_RUNNER_PRIMARY_SESSION_ID", native);
        }
        if let Some(task) = launch_env {
            command.env("OMO_AGENT_TASK_FILE", task);
        }
        let output = command.output()?;
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("`instructions.worker` is not set"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!root.join("child.md").exists());
    }
    let output = workspace
        .command(&args)
        .args(["--task-file", "empty.md"])
        .output()?;
    assert!(String::from_utf8_lossy(&output.stderr).contains("has no runat address"));
    Ok(())
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Workspace {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_amh"));
        command
            .args(args)
            .env("AMH_STATE_DIR", self.0.join("state"))
            .env("AMH_CFG_DIR", self.0.join("config"))
            .env_remove("OMO_AGENT_TASK_FILE")
            .env_remove("OMNIGENT_RUNNER_PRIMARY_SESSION_ID");
        command
    }
    fn run(&self, args: &[&str]) -> Result<Output, std::io::Error> {
        self.command(args).output()
    }
    fn ok(&self, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
        let output = self.run(args)?;
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }
}

#[test]
fn tell_agent_resolves_task_sender_without_native_identity()
-> Result<(), Box<dyn std::error::Error>> {
    use std::io::{BufRead, Read, Write};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let workspace =
        Workspace(std::env::temp_dir().join(format!("amh-sender-{}-{now}", std::process::id())));
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(workspace.0.join("state"))?;
    fs::write(
        workspace.0.join("state/env.toml"),
        format!(
            "work_logs = {}\n",
            serde_json::to_string(&root.to_string_lossy())?
        ),
    )?;
    fs::write(
        root.join("TODO.md"),
        "current:\ncaller.md omnigent://caller\nempty.md\n\nhuman pending:\n\nlow priority:\n\nprevious:\n",
    )?;
    fs::write(
        root.join("caller.md"),
        "---\nstatus: running\nrunat: omnigent://caller\npending_task_items: []\n---\n",
    )?;
    fs::write(
        root.join("empty.md"),
        "---\nstatus: running\nrunat: \npending_task_items: []\n---\n",
    )?;
    let args = ["tell", "agent", "omnigent://recipient", "hello"];
    for (task_args, native, script, expected) in [
        (
            vec!["--task-file", "caller.md"],
            None,
            None,
            "omnigent://caller",
        ),
        (vec![], None, None, "omnigent://caller"),
        (
            vec!["--task-file", "missing.md"],
            None,
            Some("cron"),
            "script cron",
        ),
        (
            vec!["--task-file", "missing.md"],
            Some("native"),
            Some("cron"),
            "omnigent://native",
        ),
    ] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        fs::write(
            workspace.0.join("state/env.toml"),
            format!(
                "work_logs = {}\n[omnigent]\nurl = {}\n",
                serde_json::to_string(&root.to_string_lossy())?,
                serde_json::to_string(&url)?
            ),
        )?;
        let server = std::thread::spawn(move || -> Result<String, std::io::Error> {
            let mut message = String::new();
            for response in [
                "{\"status\":\"idle\",\"runner_online\":true}",
                "{\"queued\":true}",
            ] {
                let (mut stream, _) = listener.accept()?;
                stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
                let mut reader = std::io::BufReader::new(stream.try_clone()?);
                let mut size = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        size = value.trim().parse().map_err(std::io::Error::other)?;
                    }
                }
                let mut body = vec![0; size];
                reader.read_exact(&mut body)?;
                if !body.is_empty() {
                    message = String::from_utf8(body).map_err(std::io::Error::other)?;
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                )?;
            }
            Ok(message)
        });
        let mut command = workspace.command(&args);
        if task_args.is_empty() {
            command.env("OMO_AGENT_TASK_FILE", "caller.md");
        } else {
            command.args(task_args);
        }
        if let Some(native) = native {
            command.env("OMNIGENT_RUNNER_PRIMARY_SESSION_ID", native);
        }
        if let Some(script) = script {
            command.args(["--from", script]);
        }
        let output = command.output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let message = server.join().map_err(|_| "test server panicked")??;
        assert!(message.contains(expected), "{message}");
        assert!(message.contains("hello"), "{message}");
    }
    let empty = workspace.run(&[
        "tell",
        "agent",
        "omnigent://recipient",
        "hello",
        "--task-file",
        "empty.md",
    ])?;
    assert!(!empty.status.success());
    let error = String::from_utf8_lossy(&empty.stderr);
    assert!(
        error.contains("caller task empty") && error.contains("has no runat address"),
        "{error}"
    );
    let missing = workspace.run(&args)?;
    assert!(!missing.status.success());
    let error = String::from_utf8_lossy(&missing.stderr);
    assert!(error.contains("--task-file NAME.md"));
    assert!(error.contains("--from NAME"));
    Ok(())
}

#[test]
fn task_give_uses_explicit_caller_and_preserves_parked_task()
-> Result<(), Box<dyn std::error::Error>> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let workspace =
        Workspace(std::env::temp_dir().join(format!("amh-give-{}-{now}", std::process::id())));
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(workspace.0.join("state"))?;
    fs::write(
        workspace.0.join("state/env.toml"),
        format!(
            "work_logs = {}\n",
            serde_json::to_string(&root.to_string_lossy())?
        ),
    )?;
    fs::write(
        root.join("TODO.md"),
        "current:\nmanager.md omnigent://manager\n\nhuman pending:\n\nlow priority:\nparked.md omnigent://parked\n\nprevious:\n",
    )?;
    fs::write(
        root.join("manager.md"),
        "---\nstatus: long_running\nrunat: omnigent://manager\nis_manager: true\npending_task_items: []\n---\n",
    )?;
    fs::write(
        root.join("parked.md"),
        "---\nstatus: blocked\nrunat: omnigent://parked\nblocked_on: spare quota\nlisted_under: low priority\nagent_stopped: true\npending_task_items: []\n---\n",
    )?;
    workspace.ok(&[
        "task",
        "give",
        "parked.md",
        "first requirement",
        "--task-file",
        "manager.md",
    ])?;
    workspace.ok(&[
        "--task-file",
        "manager.md",
        "task",
        "give",
        "parked.md",
        "second requirement",
    ])?;
    let saved = fs::read_to_string(root.join("parked.md"))?;
    for expected in [
        "status: blocked",
        "blocked_on: spare quota",
        "listed_under: low priority",
        "agent_stopped: true",
        "first requirement",
        "second requirement",
        "\"creator\":\"manager.md\"",
    ] {
        assert!(saved.contains(expected), "missing {expected}: {saved}");
    }
    assert!(
        fs::read_to_string(root.join("TODO.md"))?
            .contains("low priority:\nparked.md omnigent://parked")
    );
    Ok(())
}

#[test]
fn plain_list_entries_survive_exports_and_task_placement() -> Result<(), Box<dyn std::error::Error>>
{
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let workspace =
        Workspace(std::env::temp_dir().join(format!("amh-list-{}-{now}", std::process::id())));
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(workspace.0.join("state"))?;
    fs::write(
        workspace.0.join("state/env.toml"),
        format!(
            "work_logs = {}\n",
            serde_json::to_string(&root.to_string_lossy())?
        ),
    )?;
    fs::write(
        root.join("TODO.md"),
        "current:\na.md omnigent://a\n\nhuman pending:\n\nlow priority:\n\nprevious:\n",
    )?;
    fs::write(
        root.join("a.md"),
        "---\nstatus: running\nrunat: omnigent://a\npending_task_items: []\n---\n",
    )?;
    // The task list as amh keeps it: in its database (it no longer writes TODO.md).
    let state = workspace.0.join("state");
    let task_list = || -> Result<String, Box<dyn std::error::Error>> {
        let db = rusqlite::Connection::open(state.join("amh.sqlite3"))?;
        Ok(db.query_row("SELECT text FROM tasks WHERE name = 'TODO.md'", [], |row| row.get(0))?)
    };
    let entry = "Move the backups to the new disk";
    let add = ["task", "list-add", entry, "--under", "low priority"];
    workspace.ok(&add)?;
    let expected = task_list()?;
    assert!(expected.contains(&format!("low priority:\n- {entry}\n")));
    assert_eq!(
        fs::read_dir(&root)?
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "md"))
            .count(),
        2
    );
    // amh no longer writes TODO.md: a stray file is left alone and the list stays in the database.
    fs::write(root.join("TODO.md"), "stale export")?;
    workspace.ok(&add)?;
    assert_eq!(task_list()?, expected);
    assert_eq!(fs::read_to_string(root.join("TODO.md"))?, "stale export");
    workspace.ok(&["task", "role", "a", "manager"])?;
    let promoted = fs::read_to_string(root.join("a.md"))?;
    assert!(
        promoted.contains("is_manager: 'true'")
            || promoted.contains("is_manager: \"true\"")
            || promoted.contains("is_manager: true"),
        "{promoted}"
    );
    assert!(promoted.contains("status: running") && promoted.contains("runat: omnigent://a"));
    workspace.ok(&["task", "role", "a", "worker"])?;
    assert!(fs::read_to_string(root.join("a.md"))?.contains("false"));
    workspace.ok(&["task", "place", "a", "--under", "low priority"])?;
    let placed = task_list()?;
    assert!(placed.contains(&format!("- {entry}")));
    workspace.ok(&["task", "list-add", entry, "--under", "human pending"])?;
    let moved = task_list()?;
    assert_eq!(moved.matches(entry).count(), 1);
    assert!(moved.contains(&format!("human pending:\n- {entry}\n")));
    workspace.ok(&["task", "check"])?;
    for invalid in ["", "one\ntwo", "one\rtwo"] {
        assert!(
            !workspace
                .run(&["task", "list-add", invalid, "--under", "low priority"])?
                .status
                .success()
        );
        assert_eq!(task_list()?, moved);
    }
    Ok(())
}

#[test]
fn commands_preserve_items_ids_creator_and_cycle_checks() -> Result<(), Box<dyn std::error::Error>>
{
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let workspace =
        Workspace(std::env::temp_dir().join(format!("amh-lifecycle-{}-{now}", std::process::id())));
    fs::create_dir_all(workspace.0.join("state"))?;
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::write(
        workspace.0.join("state/env.toml"),
        format!(
            "work_logs = {}\n",
            serde_json::to_string(&root.to_string_lossy())?
        ),
    )?;
    fs::write(
        root.join("TODO.md"),
        "current:\na.md omnigent://a\nb.md omnigent://b\nh.md omnigent://h\n\nhuman pending:\n\nlow priority:\n\nprevious:\n",
    )?;
    for name in ["a", "b", "h"] {
        fs::write(
            root.join(format!("{name}.md")),
            format!(
                "---\nstatus: running\nrunat: omnigent://{name}\nmanagerat: omnigent://manager\nis_manager: false\npending_task_items: []\n---\n"
            ),
        )?;
    }
    fs::write(
        root.join("h.md"),
        "---\nstatus: running\nrunat: omnigent://h\npending_task_items:\n  - 🧑 human request\n---\n",
    )?;
    workspace.ok(&["todo", "add", "change A", "--task-file", "a"])?;
    workspace.ok(&["todo", "add", "change B", "--task-file", "b"])?;
    assert!(
        workspace
            .ok(&["todo", "list", "--task-file", "a"])?
            .contains("a.md#1 [added] change A")
    );
    workspace.ok(&[
        "todo",
        "wait",
        "a.md#1",
        "--for",
        "b.md#1",
        "--task-file",
        "a",
    ])?;
    let cycle = workspace.run(&[
        "todo",
        "wait",
        "b.md#1",
        "--for",
        "a.md#1",
        "--task-file",
        "b",
    ])?;
    assert!(!cycle.status.success());
    assert!(String::from_utf8_lossy(&cycle.stderr).contains("cycle"));
    workspace.ok(&["todo", "take", "a.md#1", "--task-file", "b"])?;
    let b = fs::read_to_string(root.join("b.md"))?;
    assert!(b.contains("a.md#1"));
    assert!(b.contains("change A"));
    assert!(b.contains("creator\":\"a.md"));
    workspace.ok(&["todo", "add", "next A", "--task-file", "a"])?;
    assert!(
        workspace
            .ok(&["todo", "list", "--task-file", "a"])?
            .contains("a.md#2")
    );
    let close = workspace.run(&["task", "close", "a"])?;
    assert!(!close.status.success());
    assert!(String::from_utf8_lossy(&close.stderr).contains("stay alive"));
    workspace.ok(&[
        "todo",
        "done",
        "human request",
        "--task-file",
        "h",
        "--evidence",
        "requested behavior delivered",
        "--quiet-because",
        "do not email this completion",
    ])?;
    let h = fs::read_to_string(root.join("h.md"))?;
    assert!(h.contains("pending_task_items: []"));
    // A resolved request leaves the rendered file; it stays found by its ID in `resolved_items`.
    assert!(!h.contains("stage\":\"resolved"));
    let database = rusqlite::Connection::open(workspace.0.join("state/amh.sqlite3"))?;
    let resolved: i64 = database.query_row(
        "SELECT COUNT(*) FROM resolved_items WHERE owner = 'h.md' AND json_extract(record, '$.stage') = 'resolved'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(resolved, 1);
    let mut query = database.prepare("SELECT kind || ' ' || actor FROM events ORDER BY id")?;
    let events = query
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?
        .join("\n");
    assert!(events.contains("request blocked"));
    assert!(events.contains("request moved"));
    assert!(events.contains("request resolved"));
    assert!(events.contains("request archived"));
    assert!(events.contains("omnigent://h"));
    Ok(())
}

#[test]
fn waits_need_an_item_or_date_and_the_human_owns_items() -> Result<(), Box<dyn std::error::Error>> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let workspace =
        Workspace(std::env::temp_dir().join(format!("amh-waits-{}-{now}", std::process::id())));
    fs::create_dir_all(workspace.0.join("state"))?;
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::write(
        workspace.0.join("state/env.toml"),
        format!(
            "work_logs = {}\n",
            serde_json::to_string(&root.to_string_lossy())?
        ),
    )?;
    fs::write(
        root.join("TODO.md"),
        "current:\na.md omnigent://a\n\nhuman pending:\n\nlow priority:\n\nprevious:\n",
    )?;
    let old_wait = r#"[{"added_at":null,"blockers":["on: human deciding on the draft"],"creator":"human","evidence":"","id":"a.md#2","resolved_at":null,"source":"test","stage":"added","text":"🧑 Post the draft"}]"#;
    fs::write(
        root.join("a.md"),
        format!(
            "---\nstatus: running\nrunat: omnigent://a\nmanagerat: omnigent://manager\nis_manager: false\npending_task_items:\n  - 🧑 Add tests\n  - 🧑 Post the draft\nrequest_records: '{old_wait}'\nrequest_next: 2\n---\n"
        ),
    )?;
    fs::write(root.join("b.md"), "---\nstatus: running\nrunat: omnigent://b\nmanagerat: omnigent://manager\npending_task_items: []\n---\n")?;
    // Exact duplicates, up to quotes, are skipped.
    let duplicate = workspace.run(&[
        "todo",
        "add",
        "“Add tests”",
        "--from-human",
        "--task-file",
        "a",
    ])?;
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("already open"));
    assert_eq!(
        fs::read_to_string(root.join("a.md"))?
            .matches("Add tests")
            .count(),
        1
    );
    let listed = workspace.ok(&["todo", "list", "--task-file", "a"])?;
    let id = listed
        .lines()
        .find(|line| line.contains("Add tests"))
        .and_then(|line| line.split_whitespace().next())
        .ok_or("no item")?
        .to_owned();
    // Waiting on someone in words is refused.
    let refused = workspace.run(&[
        "todo",
        "wait",
        &id,
        "--on",
        "human review",
        "--task-file",
        "a",
    ])?;
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("amh todo ask-human"));
    let refused = workspace.run(&["task", "status", "a", "blocked", "--on", "human review"])?;
    assert!(!refused.status.success());
    // The human owns an item; the agent waits for it; the human resolves it.
    let asked = workspace.ok(&["todo", "ask-human", "Review the plan", "--task-file", "a"])?;
    let human_item = asked.lines().next().ok_or("no ID")?.to_owned();
    assert_eq!(human_item, "human.md#1");
    workspace.ok(&[
        "todo",
        "wait",
        &id,
        "--for",
        &human_item,
        "--task-file",
        "a",
    ])?;
    assert!(
        workspace
            .ok(&["human"])?
            .contains("human.md#1 [added] Review the plan (asked by a.md)")
    );
    workspace.ok(&["task", "status", "a", "blocked", "--on", &human_item])?;
    workspace.ok(&["human", "--done", &human_item])?;
    assert!(
        !workspace
            .ok(&["todo", "list", "--task-file", "a"])?
            .contains("waits for human.md#1")
    );
    // An old wait in words on the human becomes the human's item and a dependency.
    let converted = workspace.ok(&["todo", "wait", "a.md#2", "--ask-human", "--task-file", "a"])?;
    assert!(converted.contains("human.md#2: human deciding on the draft"));
    assert!(
        workspace
            .ok(&["todo", "list", "--task-file", "a"])?
            .contains("🧑 Post the draft (waits for human.md#2)")
    );
    // Dates.
    workspace.ok(&[
        "todo",
        "wait",
        "a.md#2",
        "--until",
        "2099-01-01",
        "--task-file",
        "a",
    ])?;
    assert!(
        workspace
            .ok(&["todo", "list", "--task-file", "a"])?
            .contains("until: 2099-01-0")
    );
    workspace.ok(&[
        "task",
        "status",
        "a",
        "blocked",
        "--until",
        "2099-01-01 09:00",
    ])?;
    assert!(fs::read_to_string(root.join("a.md"))?.contains("blocked_on: until 2099-01-01"));
    // A task whose only open item is the human's cannot be done.
    let asked = workspace.ok(&["todo", "ask-human", "Pick a name", "--task-file", "b"])?;
    let item = asked.lines().next().ok_or("no ID")?;
    let closed = workspace.run(&["task", "close", "b", "--no-email"])?;
    let error = String::from_utf8_lossy(&closed.stderr);
    assert!(!closed.status.success() && error.contains(&format!("{item}: Pick a name")), "{error}");
    // The human may name it by the text the agent gave, but not when two tasks asked for the same.
    workspace.ok(&["todo", "ask-human", "Pick a name", "--task-file", "a"])?;
    let unclear = workspace.run(&["human", "--done", "Pick a name"])?;
    assert!(!unclear.status.success() && String::from_utf8_lossy(&unclear.stderr).contains(item));
    workspace.ok(&["human", "--done", "Pick a name (asked by a.md)"])?;
    workspace.ok(&["human", "--done", "Pick a name"])?;
    assert!(!workspace.ok(&["human"])?.contains("Pick a name"));
    // One question of task a is open since above. No third, except an urgent one; asking one again is no new question.
    for what in ["Pick a color", "Pick a color"] {
        workspace.ok(&["todo", "ask-human", what, "--task-file", "a"])?;
    }
    let third = workspace.run(&["todo", "ask-human", "Pick a day", "--task-file", "a"])?;
    let error = String::from_utf8_lossy(&third.stderr);
    assert!(!third.status.success() && error.contains("Pick a color") && error.contains("--urgent"), "{error}");
    workspace.ok(&["todo", "ask-human", "Pick a day", "--task-file", "b"])?;
    workspace.ok(&["todo", "ask-human", "Pick a day", "--urgent", "--task-file", "a"])?;
    // Many requests closed at once say what is given up.
    let many = ["one", "two", "three", "four", "five"];
    let with = |start: &[&'static str], end: &[&'static str]| [start, &many, end, &["--task-file", "a"]].concat();
    workspace.ok(&with(&["todo", "add"], &[]))?;
    let silent = workspace.run(&with(&["todo", "done"], &["--evidence", "tried each"]))?;
    assert!(!silent.status.success() && String::from_utf8_lossy(&silent.stderr).contains("--given-up"));
    workspace.ok(&with(&["todo", "done"], &["--evidence", "tried each", "--given-up", "two: not built"]))?;
    assert!(fs::read_to_string(root.join("a.md"))?.contains("tried each; given up: two: not built"));
    // A request closes only with a line on what was tried.
    let bare = workspace.run(&["tell", "human", "Done.", "--done", "one", "--task-file", "a"])?;
    assert!(!bare.status.success() && String::from_utf8_lossy(&bare.stderr).contains("--evidence"));
    // An edit of an existing line, with nobody to answer the question, ends and keeps the copy.
    let mut edit = workspace.command(&["edit", "a"]);
    edit.env("EDITOR", "perl -pi -e s/status/walking/").env_remove("VISUAL").stdin(std::process::Stdio::null());
    let edited = edit.output()?;
    let error = String::from_utf8_lossy(&edited.stderr);
    let copy = error.split("your edited copy is ").nth(1).ok_or_else(|| format!("no copy: {error}"))?.trim();
    assert!(!edited.status.success() && fs::read_to_string(copy)?.contains("walking"));
    fs::remove_file(copy)?;
    // A block on an item would silence items that wait for nothing.
    workspace.ok(&["task", "status", "a", "running"])?;
    workspace.ok(&["todo", "add", "independent work", "--task-file", "a"])?;
    let silenced = workspace.run(&["task", "status", "a", "blocked", "--on", "human.md#2"])?;
    assert!(!silenced.status.success() && String::from_utf8_lossy(&silenced.stderr).contains("amh todo wait ID --for human.md#2"));
    Ok(())
}

/// A fresh install: only the empty work-log folder and env.toml.
#[test]
fn a_fresh_install_keeps_a_list_and_says_what_is_missing() -> Result<(), Box<dyn std::error::Error>> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let workspace = Workspace(std::env::temp_dir().join(format!("amh-fresh-{}-{now}", std::process::id())));
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(workspace.0.join("state"))?;
    // Nothing listens on port 9, so no agent can start.
    fs::write(
        workspace.0.join("state/env.toml"),
        format!("work_logs = {}\nomnigent.url = \"http://127.0.0.1:9\"\n", serde_json::to_string(&root.to_string_lossy())?),
    )?;
    workspace.ok(&["human"])?;
    workspace.ok(&["human", "order paper"])?;
    assert!(workspace.ok(&["human"])?.contains("- order paper"));
    workspace.ok(&["human", "--done", "order paper"])?;
    assert!(!workspace.ok(&["human"])?.contains("order paper"));
    workspace.ok(&["task", "check"])?;
    let started = workspace
        .command(&["new", "first", "Say hello"])
        .env("HOME", &workspace.0)
        .env("PATH", "/usr/bin:/bin")
        .output()?;
    let error = String::from_utf8_lossy(&started.stderr);
    assert!(!started.status.success());
    assert!(error.contains("`instructions.worker` is not set") && error.contains("amh runs agents through Omnigent"), "{error}");
    Ok(())
}

/// Several tasks in one call: the finished ones close, each other one is named with what keeps it.
#[test]
fn many_tasks_close_in_one_call() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = Workspace(std::env::temp_dir().join(format!("amh-close-many-{}", std::process::id())));
    fs::create_dir_all(workspace.0.join("state"))?;
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::write(workspace.0.join("state/env.toml"), format!("work_logs = {}\n", serde_json::to_string(&root.to_string_lossy())?))?;
    for (name, extra) in [("m", "is_manager: true\n"), ("boss", "is_manager: true\n"), ("one", ""), ("two", ""), ("busy", ""), ("asks", ""), ("over", "")] {
        let status = if name == "over" { "done" } else { "running" };
        fs::write(root.join(format!("{name}.md")), format!("---\nstatus: {status}\nrunat: script:{name}\n{extra}pending_task_items: []\n---\n"))?;
    }
    workspace.ok(&["todo", "add", "work", "--task-file", "busy"])?;
    workspace.ok(&["todo", "ask-human", "Pick a name", "--task-file", "asks"])?;
    let closed = workspace.run(&["task", "close", "one", "busy", "asks", "m", "boss", "over", "two.md", "one.md", "none", "--no-email", "--task-file", "m"])?;
    let (out, error) = (String::from_utf8_lossy(&closed.stdout), String::from_utf8_lossy(&closed.stderr));
    assert!(!closed.status.success(), "not all were closed");
    assert!(out.contains("closed 2: one.md, two.md"), "{out}\n{error}");
    for why in ["busy.md must stay alive", "asks.md still waits on the human", "m.md is your own task", "boss.md is a standing role", "over.md is closed already", "none.md"] {
        assert!(error.contains(why), "{why}: {error}");
    }
    let shown = workspace.ok(&["task", "show", "one", "two", "busy", "asks", "m", "boss"])?;
    assert_eq!((shown.matches("done").count(), shown.matches("running").count()), (2, 4), "{shown}");
    Ok(())
}

#[test]
fn batch_close_spares_its_explicit_caller() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = Workspace(std::env::temp_dir().join(format!("amh-close-own-{}", std::process::id())));
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(workspace.0.join("state"))?;
    fs::write(workspace.0.join("state/env.toml"), format!("work_logs = {}\n", serde_json::to_string(&root)?))?;
    for name in ["caller", "other"] {
        fs::write(root.join(format!("{name}.md")), format!("---\nstatus: running\nrunat: script:{name}\npending_task_items: []\n---\n"))?;
    }
    let result = workspace.run(&["task", "close", "caller", "other", "--task-file", "caller", "--no-email"])?;
    assert!(String::from_utf8_lossy(&result.stderr).contains("is your own task"), "{result:?}");
    assert!(workspace.ok(&["task", "show", "caller"])?.contains("running"));
    assert!(workspace.ok(&["task", "show", "other"])?.contains("done"));
    Ok(())
}

#[test]
fn an_agent_that_closes_itself_by_name_is_told_and_its_status_says_closed() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = Workspace(std::env::temp_dir().join(format!("amh-close-named-{}", std::process::id())));
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(workspace.0.join("state"))?;
    fs::write(workspace.0.join("state/env.toml"), format!("work_logs = {}\nomnigent.url = \"http://127.0.0.1:1\"\n", serde_json::to_string(&root)?))?;
    fs::write(root.join("me.md"), "---\nstatus: running\nrunat: omnigent://me\npending_task_items: []\n---\n")?;
    assert!(!workspace.ok(&["agent", "status", "me.md"])?.contains("closed"));
    let result = workspace.command(&["task", "close", "me", "--no-email"]).env("OMNIGENT_RUNNER_PRIMARY_SESSION_ID", "me").output()?;
    assert!(String::from_utf8_lossy(&result.stdout).contains("stopping your own session now"), "{result:?}");
    let status = workspace.ok(&["agent", "status", "me.md"])?;
    assert!(status.contains(": the task is closed; its agent: "), "{status}");
    Ok(())
}

#[test]
fn batch_close_rechecks_a_task_promoted_during_the_status_scan() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{BufRead, Write};
    let workspace = Workspace(std::env::temp_dir().join(format!("amh-close-race-{}", std::process::id())));
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(workspace.0.join("state"))?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    fs::write(workspace.0.join("state/env.toml"), format!("work_logs = {}\nomnigent.url = \"http://{}\"\n", serde_json::to_string(&root)?, listener.local_addr()?))?;
    fs::write(root.join("first.md"), "---\nstatus: running\nrunat: script:first\npending_task_items: []\n---\n")?;
    fs::write(root.join("second.md"), "---\nstatus: running\nrunat: omnigent://second\npending_task_items: []\n---\n")?;
    workspace.ok(&["task", "show", "first"])?;
    let result = std::thread::scope(|scope| -> Result<_, Box<dyn std::error::Error>> {
        let close = scope.spawn(|| workspace.run(&["task", "close", "first", "second", "--no-email"]));
        let (mut stream, _) = listener.accept()?;
        let mut request = String::new();
        std::io::BufReader::new(&stream).read_line(&mut request)?;
        assert!(request.starts_with("GET /v1/sessions/second"), "{request}");
        workspace.ok(&["task", "role", "first", "manager"])?;
        write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{{\"status\":\"running\",\"runner_online\":true}}")?;
        drop(stream);
        drop(listener);
        Ok(close.join().map_err(|_| "close panicked")??)
    })?;
    assert!(workspace.ok(&["task", "show", "first"])?.contains("running"), "{result:?}");
    Ok(())
}

/// What the human types: no message is lost or silently redirected, and nothing is called closed that still runs.
#[test]
fn the_humans_messages_survive_and_a_stop_is_true() -> Result<(), Box<dyn std::error::Error>> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let workspace = Workspace(std::env::temp_dir().join(format!("amh-say-{}-{now}", std::process::id())));
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(workspace.0.join("state"))?;
    let env = |root: &std::path::Path| -> Result<(), Box<dyn std::error::Error>> {
        Ok(fs::write(
            workspace.0.join("state/env.toml"),
            format!("work_logs = {}\nomnigent.url = \"http://127.0.0.1:9\"\n", serde_json::to_string(&root.to_string_lossy())?),
        )?)
    };
    env(&root)?;
    fs::write(root.join("TODO.md"), "current:\nboss.md\nworker.md\n\nprevious:\nold.md\n")?;
    for (name, status) in [("boss", "long_running"), ("worker", "running"), ("old", "done")] {
        fs::write(
            root.join(format!("{name}.md")),
            format!("---\nstatus: {status}\nrunat: omnigent://{name}\nmanagerat: omnigent://boss\npending_task_items: []\n---\n"),
        )?;
    }
    workspace.run(&["task", "check"])?;
    let sent: Vec<_> = (0..12).map(|n| workspace.command(&["say", "worker", &format!("message {n}.")]).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn()).collect::<Result<_, _>>()?;
    for one in sent {
        let output = one.wait_with_output()?;
        assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("queued for the agent of worker.md"), "{output:?}");
    }
    let texts: Vec<String> = fs::read_dir(root.join("manager_mail"))?.map(|entry| fs::read_to_string(entry?.path())).collect::<Result<_, _>>()?;
    assert_eq!(texts.len(), 12);
    for n in 0..12 {
        assert!(texts.iter().any(|text| text.contains(&format!("message {n}."))), "message {n} is lost");
    }
    assert!(!workspace.run(&["say", "worker", "  "])?.status.success());
    let told = workspace.ok(&["say", "old", "one more thing"])?;
    assert!(told.contains("old.md is closed") && told.contains("its manager instead, boss.md"), "{told}");
    let unknown = workspace.run(&["say", "wroker", "hi"])?;
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("did you mean worker?"));
    let stopped = workspace.run(&["stop", "worker"])?;
    let error = String::from_utf8_lossy(&stopped.stderr);
    assert!(!stopped.status.success() && error.contains("nothing was closed"), "{error}");
    assert!(fs::read_to_string(root.join("worker.md"))?.contains("status: running"));
    // A mistyped folder takes nothing and is not made.
    let typo = workspace.0.join("recrods");
    env(&typo)?;
    let refused = workspace.run(&["say", "worker", "hi"])?;
    assert!(!refused.status.success() && !typo.exists(), "{}", String::from_utf8_lossy(&refused.stderr));
    Ok(())
}

#[test]
fn priorities_order_tasks_for_clients() -> Result<(), Box<dyn std::error::Error>> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let workspace =
        Workspace(std::env::temp_dir().join(format!("amh-priority-{}-{now}", std::process::id())));
    fs::create_dir_all(workspace.0.join("state"))?;
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::write(
        workspace.0.join("state/env.toml"),
        format!(
            "work_logs = {}\n",
            serde_json::to_string(&root.to_string_lossy())?
        ),
    )?;
    fs::write(
        root.join("TODO.md"),
        "current:\n\nhuman pending:\n\nlow priority:\n\nprevious:\n",
    )?;
    for name in ["a", "b", "c", "d"] {
        fs::write(
            root.join(format!("{name}.md")),
            format!(
                "---\nstatus: running\nrunat: omnigent://{name}\npending_task_items: []\n---\n"
            ),
        )?;
    }
    workspace.ok(&["task", "priority", "c", "1000"])?;
    workspace.ok(&["task", "priority", "a", "2000"])?;
    workspace.ok(&["task", "priority", "d", "1500"])?;
    workspace.ok(&["task", "priority", "d", "none"])?;
    workspace.ok(&["task", "priority", "d", "1500"])?;
    assert!(
        workspace
            .run(&["task", "priority", "d", "high"])?
            .status
            .code()
            != Some(0)
    );
    assert_eq!(
        workspace.ok(&["task", "priorities", "--json"])?,
        "{\"c\":1000,\"d\":1500,\"a\":2000,\"b\":null}\n"
    );
    assert_eq!(
        workspace.ok(&["task", "priorities"])?,
        "1000 c\n1500 d\n2000 a\n- b\n"
    );
    Ok(())
}

#[test]
fn an_agent_becomes_main_manager_only_when_the_human_asked()
-> Result<(), Box<dyn std::error::Error>> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let workspace =
        Workspace(std::env::temp_dir().join(format!("amh-become-{}-{now}", std::process::id())));
    fs::create_dir_all(workspace.0.join("state"))?;
    let root = workspace.0.join("records");
    fs::create_dir_all(root.join("manager_mail"))?;
    fs::write(
        workspace.0.join("state/env.toml"),
        format!(
            "work_logs = {}\nmain_manager = \"omnigent://old\"\n\n[omnigent]\nurl = \"http://127.0.0.1:9\"\n",
            serde_json::to_string(&root.to_string_lossy())?
        ),
    )?;
    fs::write(
        root.join("TODO.md"),
        "current:\n\nhuman pending:\n\nlow priority:\n\nprevious:\n",
    )?;
    fs::write(
        root.join("old.md"),
        "---\nstatus: long_running\nrunat: omnigent://old\nis_manager: true\npending_task_items: []\n---\n",
    )?;
    fs::write(
        root.join("new.md"),
        "---\nstatus: long_running\nrunat: omnigent://new\nmanagerat: omnigent://old\nis_manager: true\npending_task_items: []\n---\n",
    )?;
    fs::write(
        root.join("w.md"),
        "---\nstatus: running\nrunat: omnigent://w\nmanagerat: omnigent://old\npending_task_items: []\n---\n",
    )?;
    let become_ = |because: Option<&str>| {
        let mut command = workspace.command(&["manager", "become"]);
        if let Some(words) = because {
            command.args(["--because", words]);
        }
        command
            .env("OMNIGENT_RUNNER_PRIMARY_SESSION_ID", "new")
            .output()
    };
    let refused = become_(Some("please become the main manager now"))?;
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("nothing changed"));
    fs::write(
        root.join("manager_mail/zulip-1.txt"),
        "Subject: [new] Zulip message\n\nPlease become   the main manager now, thanks\n",
    )?;
    let done = become_(Some("please become the main manager now"))?;
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
    let env = fs::read_to_string(workspace.0.join("state/env.toml"))?;
    assert!(env.contains("main_manager = \"new.md\""));
    assert!(fs::read_dir(workspace.0.join("state"))?.flatten().any(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with("env.toml.pre-mainmgr-")
    }));
    assert!(
        workspace
            .ok(&["task", "show", "w"])?
            .contains("managerat: omnigent://new")
    );
    assert!(
        workspace
            .ok(&["task", "show", "old"])?
            .contains("managerat: omnigent://new")
    );
    assert!(
        !workspace
            .ok(&["task", "show", "new"])?
            .contains("managerat")
    );
    // An agent cannot name someone else's task to pass the check.
    let forged = workspace
        .command(&["manager", "become", "--task-file", "new"])
        .env("OMNIGENT_RUNNER_PRIMARY_SESSION_ID", "w")
        .output()?;
    assert!(!forged.status.success());
    Ok(())
}

#[test]
fn the_client_copies_what_only_it_can_read() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{BufRead, Write};
    use std::process::Stdio;
    let workspace = Workspace(std::env::temp_dir().join(format!("amh-input-{}", std::process::id())));
    let state = workspace.0.join("state");
    fs::create_dir_all(&state)?;
    let kept = workspace.0.join("kept.txt");
    fs::write(&kept, "a file of its own")?;
    let kept = kept.to_string_lossy().into_owned();
    let listener = std::os::unix::net::UnixListener::bind(state.join("amhd.sock"))?;
    for (args, index, expected) in [
        (vec!["tell", "agent", "a.md", "--file", "/dev/stdin"], 5, "typed here"),
        (vec!["tell", "human", "--file=/dev/fd/0"], 3, "typed here"),
        (vec!["tell", "agent", "a.md", "hello", "--attach", if cfg!(target_os = "linux") { "/proc/self/fd/0" } else { "/dev/fd/0" }], 6, "typed here"),
        (vec!["tell", "agent", "a.md", "--file", &kept], 5, "a file of its own"),
    ] {
        let mut client = workspace
            .command(&args)
            .env("AMH_CLIENT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        client.stdin.take().ok_or("no input")?.write_all(b"typed here")?;
        let (mut stream, _) = listener.accept()?;
        let mut line = String::new();
        std::io::BufReader::new(stream.try_clone()?).read_line(&mut line)?;
        let request: serde_json::Value = serde_json::from_str(&line)?;
        let given = request["argv"][index].as_str().ok_or("no such argument")?;
        let path = given.trim_start_matches("--file=").to_owned();
        assert_eq!(fs::read_to_string(&path)?, expected, "{args:?}");
        stream.write_all(b"{\"code\":0,\"out\":\"\",\"err\":\"\"}\n")?;
        assert!(client.wait()?.success());
        assert_eq!(std::path::Path::new(&path).exists(), path == kept, "only copies are removed");
    }
    // Text after `--` is a message, whatever it looks like.
    let mut client = workspace
        .command(&["tell", "agent", "a.md", "--", "--file=/dev/stdin"])
        .env("AMH_CLIENT", "1")
        .stdin(Stdio::null())
        .spawn()?;
    let (mut stream, _) = listener.accept()?;
    let mut line = String::new();
    std::io::BufReader::new(stream.try_clone()?).read_line(&mut line)?;
    assert!(line.contains("\"--file=/dev/stdin\""), "{line}");
    stream.write_all(b"{\"code\":0,\"out\":\"\",\"err\":\"\"}\n")?;
    assert!(client.wait()?.success());
    Ok(())
}

#[test]
fn an_empty_message_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let workspace = Workspace(std::env::temp_dir().join(format!("amh-empty-{}", std::process::id())));
    let root = workspace.0.join("records");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(workspace.0.join("state"))?;
    fs::write(
        workspace.0.join("state/env.toml"),
        format!("work_logs = {}\n", serde_json::to_string(&root.to_string_lossy())?),
    )?;
    fs::write(root.join("TODO.md"), "current:\na.md omnigent://a\n\nhuman pending:\n\nlow priority:\n\nprevious:\n")?;
    fs::write(root.join("a.md"), "---\nstatus: running\nrunat: omnigent://a\nmanagerat: omnigent://m\npending_task_items: []\n---\n")?;
    for who in [vec!["agent", "omnigent://b"], vec!["human"], vec!["manager"]] {
        for text in [vec!["--file", "/dev/null"], vec![" \n"], vec![]] {
            let args: Vec<&str> = ["tell"].into_iter().chain(who.clone()).chain(text).chain(["--task-file", "a.md"]).collect();
            let output = workspace.command(&args).stdin(std::process::Stdio::null()).output()?;
            assert!(!output.status.success(), "{args:?}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains("nothing sent") && error.contains("is empty"), "{args:?}: {error}");
        }
    }
    Ok(())
}
