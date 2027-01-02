use crate::shared::{GatherExt as _, AddAll as _};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rusqlite::Connection;

use super::commit::{Outcome, Precondition, Queue, Write};
use super::{edits, migrate};
use crate::database::{Database, Statement};
use crate::store::Store;

type Result = std::result::Result<(), Box<dyn std::error::Error>>;

fn folder(label: &str) -> std::io::Result<PathBuf> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let path = std::env::temp_dir().join(format!("amhd-{label}-{}-{now}", std::process::id()));
    std::fs::create_dir_all(&path)?;
    Ok(path)
}

fn statement(sql: &str, id: i64) -> Statement {
    Statement {
        sql: sql.into(),
        params: vec![id.into()],
    }
}

/// Two inserts that must land together.
fn pair(id: i64) -> Write {
    Write {
        preconditions: vec![],
        statements: vec![
            statement("INSERT INTO a (id) VALUES (?1)", id),
            statement("INSERT INTO b (id) VALUES (?1)", id),
        ],
    }
}

fn pairs_db(path: &Path) -> std::result::Result<(), rusqlite::Error> {
    Connection::open(path)?.execute_batch(
        "PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS a (id INTEGER PRIMARY KEY); CREATE TABLE IF NOT EXISTS b (id INTEGER PRIMARY KEY);",
    )
}

#[test]
fn commit_queue_batches_and_isolates_refused_writes() -> Result {
    let dir = folder("queue")?;
    let path = dir.join("db.sqlite3");
    pairs_db(&path)?;
    let (committed, commits) = mpsc::channel();
    let (queue, _thread) = Queue::start(&path, committed)?;
    let threads: Vec<_> = (0..8)
        .map(|t| {
            let queue = queue.clone();
            std::thread::spawn(move || {
                (0..50)
                    .map(|i| queue.submit(pair(t * 1000 + i)))
                    .gather::<Vec<_>>()
            })
        })
        .gather();
    for thread in threads {
        for outcome in thread.join().map_err(|_| "thread panicked")? {
            assert_eq!(outcome?, Outcome::Committed);
        }
    }
    assert!(commits.try_recv().is_ok());
    let conflict = Write {
        preconditions: vec![Precondition {
            sql: "SELECT COUNT(*) = 0 FROM a".into(),
            params: vec![],
        }],
        ..pair(1)
    };
    assert_eq!(queue.submit(conflict)?, Outcome::Conflict);
    // A duplicate id fails its second statement; the first must roll back with it.
    let failing = Write {
        preconditions: vec![],
        statements: vec![
            statement("INSERT INTO a (id) VALUES (?1)", 9999),
            statement("INSERT INTO b (id) VALUES (?1)", 0),
        ],
    };
    assert!(queue.submit(failing).is_err());
    let oversize = Write {
        preconditions: vec![],
        statements: (0..65)
            .map(|i| statement("INSERT INTO a (id) VALUES (?1)", 20_000 + i))
            .gather(),
    };
    // An over-size write is taken whole, as one job: every write goes through the one writer.
    assert_eq!(queue.submit(oversize)?, Outcome::Committed);
    let connection = Connection::open(&path)?;
    let count = |table: &str| {
        connection.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
            r.get::<_, i64>(0)
        })
    };
    assert_eq!((count("a")?, count("b")?), (465, 400));
    assert!(queue.wait_p99_us() < 1_000_000);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// Child of `commit_queue_keeps_every_acknowledged_write_across_kill_9`: submit pairs forever, printing each id once acknowledged.
#[test]
#[ignore = "run only as the child of the crash test"]
fn crash_child() -> Result {
    let path = PathBuf::from(std::env::var("AMHD_CRASH_DB")?);
    let start: i64 = std::env::var("AMHD_CRASH_START")?.parse()?;
    let (committed, _commits) = mpsc::channel();
    let (queue, _thread) = Queue::start(&path, committed)?;
    let threads: Vec<_> = (0..4)
        .map(|t| {
            let queue = queue.clone();
            std::thread::spawn(move || {
                for i in 0.. {
                    let id = start + t * 10_000_000 + i;
                    if queue.submit(pair(id)) == Ok(Outcome::Committed) {
                        println!("acked {id}");
                    }
                }
            })
        })
        .gather();
    for thread in threads {
        let _ = thread.join();
    }
    Ok(())
}

#[test]
fn commit_queue_keeps_every_acknowledged_write_across_kill_9() -> Result {
    let dir = folder("crash")?;
    let path = dir.join("db.sqlite3");
    pairs_db(&path)?;
    let mut acked = Vec::new();
    for round in 0..5i64 {
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "daemon::tests::crash_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("AMHD_CRASH_DB", &path)
            .env("AMHD_CRASH_START", (round * 100_000_000).to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let (lines, received) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout)
                .lines()
                .map_while(std::io::Result::ok)
            {
                if let Some(id) = line
                    .strip_prefix("acked ")
                    .and_then(|id| id.parse::<i64>().ok())
                {
                    let _ = lines.send(id);
                }
            }
        });
        let kill_at = Instant::now() + Duration::from_millis(150 + 70 * round as u64);
        while Instant::now() < kill_at {
            if let Ok(id) = received.recv_timeout(Duration::from_millis(5)) {
                acked.push(id);
            }
        }
        child.kill()?;
        child.wait()?;
        acked.add_all(received.try_iter());
    }
    assert!(!acked.is_empty(), "the child acknowledged nothing");
    let connection = Connection::open(&path)?;
    for id in &acked {
        let present: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM a WHERE id = ?1) AND EXISTS(SELECT 1 FROM b WHERE id = ?1)",
            [id],
            |r| r.get(0),
        )?;
        assert!(present, "acknowledged write {id} was lost");
    }
    let torn: i64 = connection.query_row(
        "SELECT (SELECT COUNT(*) FROM a WHERE id NOT IN (SELECT id FROM b)) + (SELECT COUNT(*) FROM b WHERE id NOT IN (SELECT id FROM a))",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(torn, 0, "a write was half applied");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

fn versions(connection: &Connection) -> rusqlite::Result<Vec<i64>> {
    let mut query = connection.prepare("SELECT version FROM schema_version ORDER BY version")?;
    query.query_map([], |r| r.get(0))?.gather()
}

#[test]
fn the_watcher_creates_the_outbox_where_amhd_never_ran() -> Result {
    let dir = folder("migrate-watcher")?;
    migrate::migrate_store(&dir)?;
    assert!(!dir.join("amh.sqlite3").exists(), "no store is made");
    drop(Database::open(&dir.join("amh.sqlite3"))?);
    for _ in 0..2 {
        migrate::migrate_store(&dir)?;
    }
    let mut connection = Connection::open(dir.join("amh.sqlite3"))?;
    connection.prepare("SELECT 1 FROM outbox WHERE state = 'pending'")?;
    migrate::migrate(&mut connection)?;
    assert_eq!(versions(&connection)?, vec![1, 2, 3, 4, 5], "amhd later finds nothing left to do");
    drop(connection);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn migration_is_atomic_idempotent_and_keeps_old_tables() -> Result {
    let dir = folder("migrate")?;
    let path = dir.join("amh.sqlite3");
    let mut database = Database::open(&path)?;
    database.commit(
        &[("t.md".into(), "text".into())],
        &[serde_json::json!({"time": "now", "actor": "x", "kind": "message queued", "subject": "t.md", "data": {"to": "w", "text": "hi", "extra": 1}})],
    )?;
    drop(database);
    // A failing step must leave nothing applied: a clashing table makes V1 fail midway.
    let mut connection = Connection::open(&path)?;
    connection.execute_batch("CREATE TABLE leases (x)")?;
    assert!(migrate::migrate(&mut connection).is_err());
    assert!(connection.prepare("SELECT version FROM tasks").is_err());
    assert!(connection.prepare("SELECT 1 FROM outbox").is_err());
    connection.execute_batch("DROP TABLE leases")?;
    migrate::migrate(&mut connection)?;
    migrate::migrate(&mut connection)?;
    assert_eq!(versions(&connection)?, vec![1, 2, 3, 4, 5]);
    // A newer binary's version is tolerated.
    connection.execute("INSERT INTO schema_version (version) VALUES (99)", [])?;
    migrate::migrate(&mut connection)?;
    let outbox: (String, String, String) =
        connection.query_row("SELECT recipient, body, state FROM outbox", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    assert_eq!(outbox, ("w".into(), "hi".into(), "dead".into()));
    drop(connection);
    // The old in-process path still works on the migrated schema.
    let mut database = Database::open(&path)?;
    database.commit(&[("t.md".into(), "newer".into())], &[])?;
    assert_eq!(database.task("t.md")?.as_deref(), Some("newer"));
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn state_files_import_once_even_when_rename_is_lost() -> Result {
    let dir = folder("state-files")?;
    let path = dir.join("amh.sqlite3");
    drop(Database::open(&path)?);
    let mut connection = Connection::open(&path)?;
    migrate::migrate(&mut connection)?;
    let queue = r#"[{"agent": "a.md", "future_field": true}, {"task": "b.md"}]"#;
    std::fs::write(dir.join("amh-starts.queue.json"), queue)?;
    std::fs::write(dir.join("amh-holds.json"), r#"{"s1": "held"}"#)?;
    let imported = migrate::import_state_files(&mut connection, &dir)?;
    assert_eq!(imported, vec!["amh-starts.queue.json", "amh-holds.json"]);
    assert!(dir.join("amh-holds.json.migrated").is_file() && !dir.join("amh-holds.json").exists());
    // A crash after the import committed but before the rename: the file is still there next start.
    std::fs::copy(
        dir.join("amh-starts.queue.json.migrated"),
        dir.join("amh-starts.queue.json"),
    )?;
    migrate::import_state_files(&mut connection, &dir)?;
    let jobs: Vec<String> = connection
        .prepare("SELECT agent FROM spawn_jobs ORDER BY agent")?
        .query_map([], |r| r.get(0))?
        .gather::<rusqlite::Result<_>>()?;
    assert_eq!(jobs, vec!["a.md", "b.md"]);
    let held: String = connection.query_row(
        "SELECT text FROM state_files WHERE name = 'amh-holds.json'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(held, r#"{"s1": "held"}"#);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

const TASK: &str = "---\nstatus: long_running\nrunat: \npending_task_items: []\n---\nfirst line\n";

/// A store with one exported task `t.md`, migrated for the daemon.
fn store_with_task(
    label: &str,
) -> std::result::Result<(Store, PathBuf), Box<dyn std::error::Error>> {
    let dir = folder(label)?;
    let store = Store {
        root: dir.join("records"),
        state_dir: dir.join("state"),
    };
    std::fs::create_dir_all(&store.root)?;
    std::fs::create_dir_all(&store.state_dir)?;
    std::fs::write(store.root.join("TODO.md"), "current:\nt.md\n\nprevious:\n")?;
    std::fs::write(store.root.join("t.md"), TASK)?;
    drop(store.lock()?);
    // Exports are lazy: write the files (and their export records) once, as the watcher would.
    store.sync_files()?;
    migrate::migrate(&mut Connection::open(store.state_dir.join("amh.sqlite3"))?)?;
    Ok((store, dir))
}

#[test]
fn close_refuses_a_task_on_another_machine() -> Result {
    let (store, dir) = store_with_task("close-remote")?;
    let env = dir.join("zulip.env");
    std::fs::write(&env, "ZULIP_SITE=https://example.invalid\nZULIP_BOT_EMAIL=alpha-bot@example.invalid\nZULIP_BOT_API_KEY=x\n")?;
    let settings = [
        ("zulip.agent_stream".into(), "agents".into()),
        ("zulip.env_file".into(), env.to_string_lossy().into_owned()),
    ].into();
    let task = crate::tasks::Task::parse("far.md", "---\nstatus: long_running\nis_manager: true\nmachine: far\nrunat: script:worker\npending_task_items: []\n---\n")?;
    store.save(&task)?;
    let (closed, refused) = crate::agents::close_tasks(&settings, &store, &["far.md", "t.md"], None, None, false)?;
    assert!(closed.is_empty() && refused.iter().any(|why| why.contains("machine far")), "{closed:?} {refused:?}");
    let alone = crate::agents::close_task(&settings, &store, &crate::meant::Meant::of(&task), true, false, false);
    assert!(alone.is_err_and(|why| why.contains("machine far")));
    assert!(store.load("far.md")?.is_active());
    // Asked for by name, the record here is closed, also a standing role's, and the far machine is left alone.
    let (closed, refused) = crate::agents::close_tasks(&settings, &store, &["far.md"], None, None, true)?;
    assert!(closed == ["far.md"] && refused.is_empty(), "{closed:?} {refused:?}");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn close_refuses_an_unreachable_agent() -> Result {
    let (store, dir) = store_with_task("close-offline")?;
    let settings = [("omnigent.url".into(), "http://127.0.0.1:9".into())].into();
    let task = crate::tasks::Task::parse("worker.md", "---\nstatus: running\nrunat: omnigent://worker\npending_task_items: []\n---\n")?;
    store.save(&task)?;
    let (closed, refused) = crate::agents::close_tasks(&settings, &store, &["worker.md", "t.md"], None, None, false)?;
    assert!(closed.is_empty() && refused.iter().any(|why| why.contains("unreachable")), "{closed:?} {refused:?}");
    assert!(store.load("worker.md")?.is_active());
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn batch_close_waits_for_the_outbox() -> Result {
    let (store, dir) = store_with_task("close-outbox")?;
    let task = crate::tasks::Task::parse("worker.md", "---\nstatus: running\nrunat: script:worker\npending_task_items: []\n---\n")?;
    store.save(&task)?;
    let id = super::outbox::enqueue(&store.state_dir, task.address(), "still needed", "boss.md")?;
    let close = || crate::agents::close_tasks(&Default::default(), &store, &["worker.md", "t.md"], None, None, false);
    let (closed, refused) = close()?;
    assert!(closed.is_empty() && refused.iter().any(|why| why.contains("undelivered message")), "{closed:?} {refused:?}");
    super::outbox::finish(&store.state_dir, &id, task.address(), 1, Ok(()));
    store.set_record("amh-zulip-agents-waiting.json", r#"[[7,"script:worker","from another machine"]]"#)?;
    assert!(close()?.0.is_empty(), "a post waiting on this machine is undelivered too");
    store.set_record("amh-zulip-agents-waiting.json", "[]")?;
    assert_eq!(close()?.0, ["worker.md"]);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn waiting_posts_follow_replacements_before_the_next_poll() -> Result {
    let (store, dir) = store_with_task("waiting-replacement")?;
    store.set_record("amh-zulip-agents-waiting.json", r#"[[8,"omnigent://old","for the replacement"]]"#)?;
    for id in ["old", "new", "latest"] {
        let task = crate::tasks::Task::parse("worker.md", &format!("---\nstatus: running\nrunat: omnigent://{id}\npending_task_items: []\n---\n"))?;
        store.save(&task)?;
        assert_eq!(store.awaited()?, [task.address().to_owned()].into());
    }
    // Back to an earlier agent, then closed: a loop, which must not stop the posts of all others.
    for status in ["running", "done"] {
        store.save(&crate::tasks::Task::parse("worker.md", &format!("---\nstatus: {status}\nrunat: omnigent://new\npending_task_items: []\n---\n"))?)?;
        assert_eq!(store.awaited()?.len(), 1);
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn exporter_skips_a_task_while_its_edit_import_is_open() -> Result {
    let (store, dir) = store_with_task("export-skip")?;
    let file = store.root.join("t.md");
    let typed = format!("{TASK}typed by the human\n");
    std::fs::write(&file, &typed)?;
    let connection = Connection::open(store.state_dir.join("amh.sqlite3"))?;
    connection.execute(
        "INSERT INTO edit_import (task, base_version, chunks) VALUES ('t.md', 0, '[]')",
        [],
    )?;
    connection.execute(
        "UPDATE tasks SET text = ?1 WHERE name = 't.md'",
        [format!("{TASK}half imported\n")],
    )?;
    store.refresh_exports()?;
    assert_eq!(std::fs::read_to_string(&file)?, typed);
    connection.execute("UPDATE edit_import SET state = 'closed'", [])?;
    store.refresh_exports()?;
    // The typed line is still not in the committed text, so the exporter keeps the file for the import (revive's no-clobber rule).
    assert_eq!(std::fs::read_to_string(&file)?, typed);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn typed_edit_imports_through_the_queue_and_resumes_after_a_crash() -> Result {
    let (store, dir) = store_with_task("edit-import")?;
    let path = store.state_dir.join("amh.sqlite3");
    let (committed, _commits) = mpsc::channel();
    let (queue, _thread) = Queue::start(&path, committed)?;
    std::fs::write(store.root.join("t.md"), format!("{TASK}typed line\n"))?;
    let database = edits::initialized(&store)?;
    edits::import(&store, &database, &queue, "t.md", None)?;
    assert!(
        database
            .task("t.md")?
            .ok_or("no task")?
            .contains("typed line")
    );
    assert!(database.open_imports()?.is_empty());
    let version: i64 =
        database
            .sql()
            .query_row("SELECT version FROM tasks WHERE name = 't.md'", [], |r| {
                r.get(0)
            })?;
    assert_eq!(version, 1);
    // A crash after the row opened but before its chunk applied: the restart resumes it.
    let chunk = serde_json::json!([[{"sql": "UPDATE tasks SET text = text || ?1 WHERE name = 't.md'", "params": ["resumed\n"], "unknown": 1}]]);
    database.sql().execute(
        "INSERT INTO edit_import (task, base_version, chunks) VALUES ('t.md', 1, ?1)",
        [chunk.to_string()],
    )?;
    edits::resume_all(&database, &queue)?;
    assert!(
        database
            .task("t.md")?
            .ok_or("no task")?
            .ends_with("resumed\n")
    );
    assert!(database.open_imports()?.is_empty());
    // Resuming again applies nothing twice.
    edits::resume_all(&database, &queue)?;
    assert_eq!(
        database
            .task("t.md")?
            .ok_or("no task")?
            .matches("resumed")
            .count(),
        1
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn a_retried_request_gets_the_stored_outcome() -> Result {
    let (store, dir) = store_with_task("request-ids")?;
    assert_eq!(super::outbox::claim(&store.state_dir, "r1")?, None);
    super::outbox::record(&store.state_dir, "r1", 0, "done\n", "")?;
    assert_eq!(
        super::outbox::claim(&store.state_dir, "r1")?,
        Some((0, "done\n".to_owned(), String::new()))
    );
    assert_eq!(super::outbox::claim(&store.state_dir, "r2")?, None);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn a_request_claimed_by_an_earlier_daemon_run_is_run_again() -> Result {
    let (store, dir) = store_with_task("request-boot")?;
    let connection = Connection::open(store.state_dir.join("amh.sqlite3"))?;
    connection.execute(
        "INSERT INTO request_outcomes (id, boot) VALUES ('old', 'crashed-run')",
        [],
    )?;
    assert_eq!(super::outbox::claim(&store.state_dir, "old")?, None);
    let boot: String = connection.query_row(
        "SELECT boot FROM request_outcomes WHERE id = 'old'",
        [],
        |r| r.get(0),
    )?;
    assert_ne!(boot, "crashed-run");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn the_humans_words_go_through_a_quota_pause_with_what_waits_before_them() {
    let row = |id: &str, to: &str, body: &str, next_at: i64, error: &str| super::outbox::Row {
        id: id.into(),
        recipient: to.into(),
        body: body.into(),
        attempts: 1,
        next_at,
        state: "pending".into(),
        last_error: error.into(),
        created_at: String::new(),
    };
    let wait = format!("a {} (x); keep requests pending", crate::omnigent::QUOTA_WAIT);
    let quote = "Human (verbatim): \"fix it\"";
    let rows = vec![
        row("1", "a", "the log", 900, &wait),
        row("2", "a", quote, 0, ""),
        row("3", "b", "the log", 900, &wait),
        row("4", "c", quote, 900, "Omnigent answered 500"),
        row("5", "d", "hi", 0, ""),
    ];
    let due: Vec<(String, bool)> = super::outbox::due(rows, 100, |_| None).into_iter().map(|(row, through)| (row.id, through)).gather();
    assert_eq!(due, [("1".to_owned(), true), ("5".to_owned(), false)]);
}

#[test]
fn outbox_failures_back_off_then_dead_letter() -> Result {
    let (store, dir) = store_with_task("outbox-dead")?;
    let id = super::outbox::enqueue(&store.state_dir, "w", "hi", "t.md")?;
    let connection = Connection::open(store.state_dir.join("amh.sqlite3"))?;
    let state = |c: &Connection| -> rusqlite::Result<(String, String, i64)> {
        c.query_row(
            "SELECT state, last_error, next_at FROM outbox WHERE id = ?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
    };
    super::outbox::finish(&store.state_dir, &id, "w", 1, Err("down".into()));
    let (s, e, next) = state(&connection)?;
    assert_eq!((s.as_str(), e.as_str()), ("pending", "down"));
    assert!(next > chrono::Utc::now().timestamp());
    super::outbox::finish(&store.state_dir, &id, "w", 8, Err("still down".into()));
    assert_eq!(state(&connection)?.0, "dead");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// Before a further try: whether an earlier one reached the agent. "Cannot tell" is neither yes (a loss) nor no (a repeat).
#[test]
fn a_further_try_neither_loses_nor_repeats_a_message() -> Result {
    use std::io::{BufRead, Write};
    let (store, dir) = store_with_task("outbox-reached")?;
    let server = std::net::TcpListener::bind("127.0.0.1:0")?;
    let settings = std::collections::BTreeMap::from([("omnigent.url".to_owned(), format!("http://{}", server.local_addr()?))]);
    let history = std::thread::spawn(move || -> std::io::Result<()> {
        let body = r#"{"data": [{"role": "user", "created_at": 4000000000, "content": [{"text": "go on"}]}]}"#;
        for (status, body) in [("200 OK", body), ("503 Unavailable", body), ("200 OK", &body[..20]), ("200 OK", body)] {
            // First it is asked what waits for the agent (nothing), then for the history.
            let mut socket = loop {
                let (mut socket, _) = server.accept()?;
                let mut lines = std::io::BufReader::new(socket.try_clone()?).lines();
                let asked = lines.next().transpose()?.unwrap_or_default();
                while lines.next().transpose()?.is_some_and(|line| !line.is_empty()) {}
                if asked.contains("/items") {
                    break socket;
                }
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}")?;
            };
            write!(socket, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())?;
        }
        Ok(())
    });
    let connection = Connection::open(store.state_dir.join("amh.sqlite3"))?;
    let to = "omnigent://a";
    let queue = |text: &str| -> std::result::Result<(String, String), Box<dyn std::error::Error>> {
        let id = super::outbox::enqueue(&store.state_dir, to, text, "t.md")?;
        connection.execute("UPDATE outbox SET attempts = 1 WHERE id = ?1", [&id])?;
        let at = connection.query_row("SELECT created_at FROM outbox WHERE id = ?1", [&id], |row| row.get(0))?;
        Ok((id, at))
    };
    let reached = |(id, at): &(String, String), text: &str| super::outbox::reached(&settings, &store.state_dir, id, id, to, text, at);
    let first = queue("go on")?;
    assert_eq!(reached(&first, "go on"), Ok(Some(4_000_000_000)));
    for why in ["refused", "broke off"] {
        let unknown = reached(&first, "go on");
        assert!(unknown.as_ref().is_err_and(|error| super::outbox::transient(error)), "Omnigent could not say ({why}): {unknown:?}");
    }
    connection.execute("UPDATE outbox SET state = 'delivered' WHERE id = ?1", [&first.0])?;
    let second = queue("go on")?;
    assert_eq!(reached(&second, "go on"), Ok(None), "what the agent has may be the first message");
    history.join().map_err(|_| "server panicked")??;
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// The human's message after an unclear try: found where it went first, also when the agent was replaced since; a try that Omnigent refused leaves nothing to look for.
#[test]
fn an_unclear_try_of_the_humans_message_is_looked_up_where_it_went() -> Result {
    use super::outbox::{Tried, human_tried, human_try};
    use std::io::{BufRead, Write};
    let (store, dir) = store_with_task("human-tried")?;
    let server = std::net::TcpListener::bind("127.0.0.1:0")?;
    let settings = std::collections::BTreeMap::from([("omnigent.url".to_owned(), format!("http://{}", server.local_addr()?))]);
    let history = std::thread::spawn(move || -> std::io::Result<Vec<String>> {
        let mut asked = vec![];
        for body in [r#"{"data": []}"#, r#"{"data": [{"role": "user", "created_at": 4000000000, "content": [{"text": "buy milk"}]}]}"#] {
            // First it is asked what waits for the agent (nothing), then for the history.
            let mut socket = loop {
                let (mut socket, _) = server.accept()?;
                let mut lines = std::io::BufReader::new(socket.try_clone()?).lines();
                let line = lines.next().transpose()?.unwrap_or_default();
                while lines.next().transpose()?.is_some_and(|line| !line.is_empty()) {}
                if line.contains("/items") {
                    asked.push(line);
                    break socket;
                }
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}")?;
            };
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())?;
        }
        Ok(asked)
    });
    let (state, old) = (&store.state_dir, "omnigent://old");
    let refused = human_try(state, "message:0", old, "buy milk", |_, _| Err("Omnigent answered 400 for POST /x: no".to_owned()));
    assert!(matches!(refused, Tried::Not(_)));
    assert_eq!(human_tried(&settings, state, "message:0")?, None);
    let unclear = human_try(state, "message:1", old, "buy milk", |_, _| Err("Omnigent answered 503 for POST /x: busy".to_owned()));
    assert!(matches!(unclear, Tried::Unknown(_)));
    assert_eq!(human_tried(&settings, state, "message:1")?, None, "the agent does not have it");
    // The next try sends the words of the first, else the count would miss them.
    let mut sent = String::new();
    let again = human_try(state, "message:1", old, "buy milk (another reminder)", |text, _| {
        text.clone_into(&mut sent);
        Err("Omnigent is unreachable: timeout".to_owned())
    });
    assert!(matches!(again, Tried::Unknown(_)) && sent == "buy milk");
    for _ in 0..2 {
        let found = human_tried(&settings, state, "message:1")?;
        assert!(matches!(&found, Some((who, Tried::Got { at_s: 4_000_000_000 })) if who == old), "{found:?}");
    }
    // The checks before the post can take minutes; the turn of another message that ends meanwhile is no answer to this one.
    assert_eq!(super::outbox::human_words(state, "message:1", old).as_deref(), Some("buy milk"), "the words of the first try, not those of the last");
    let posted = human_try(state, "message:2", old, "buy bread", |_, posted_s| {
        posted_s.set(5_000_000_000);
        Ok(())
    });
    assert_eq!(posted, Tried::Got { at_s: 5_000_000_000 });
    let asked = history.join().map_err(|_| "server panicked")??;
    assert!(asked.iter().all(|line| line.contains("/sessions/old/items")), "{asked:?}");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// However Omnigent or Meta Harness fails to answer, the message waits; 2 messages were lost after 8 tries in an outage.
#[test]
fn no_message_dies_of_an_outage() {
    for error in [
        "Omnigent is unreachable at http://127.0.0.1:1/v1/x: timeout: global",
        "Omnigent is unreachable: Meta Harness does not answer at /x/sock (NotFound)",
        "Omnigent is unreachable: Meta Harness does not answer at /x/sock (WouldBlock)",
        "Omnigent answered 503 for GET /v1/x: {}",
    ] {
        assert!(super::outbox::transient(error), "{error}");
    }
    assert!(!super::outbox::transient("Omnigent answered 400 for POST /v1/x: {}"));
    for own in ["amh: SQLite: disk I/O error", "cannot create quota state folder: No space left on device (os error 28)"] {
        assert!(super::outbox::transient(own), "a fault of our own disk is no refusal of the agent: {own}");
    }
}

/// A task's agent replaced (its session changed) marks the old session superseded, durably; a queued message to it dies at
/// once with its reason only, a transient failure to the current agent still retries, and a session that is current again is not superseded.
#[test]
fn a_replaced_session_gets_nothing_and_is_not_restarted() -> Result {
    let (store, dir) = store_with_task("superseded")?;
    let (old, new) = ("omnigent://old0000", "omnigent://new1111");
    let set = |address: &str| -> Result {
        let _lock = store.lock()?;
        let mut task = store.load("t.md")?;
        task.fields.retain(|(key, _)| key != "runat");
        task.fields.push(("runat".to_owned(), address.to_owned()));
        store.save(&task)?;
        Ok(())
    };
    set(old)?;
    assert_eq!(crate::omnigent::superseded_in(&store, old), None, "the current agent is never superseded");
    // A message queued to the old agent before the replacement, still pending when it happens.
    let queued = super::outbox::enqueue(&store.state_dir, old, "secret body", "t.md")?;
    set(new)?;
    // A fresh Store is what a restarted watcher or daemon sees: the record is in the database.
    let restarted = Store { root: store.root.clone(), state_dir: store.state_dir.clone() };
    assert_eq!(crate::omnigent::superseded_in(&restarted, old).as_deref(), Some(new));
    assert_eq!(crate::omnigent::superseded_in(&restarted, new), None);
    // The old agent is still to be stopped, should the replacing command have failed at it.
    let owed = store.database()?.ok_or("no database")?.records_from("stop:")?;
    assert!(owed.len() == 1 && owed[0].0 == old, "{owed:?}");
    // The send refuses with the SUPERSEDED error; the outbox dead-letters it on the first attempt, recording no message text.
    let error = format!("{} {old} was replaced by {new}; not sent, and its runner is not started", crate::omnigent::SUPERSEDED);
    super::outbox::finish(&store.state_dir, &queued, old, 1, Err(error));
    let connection = Connection::open(store.state_dir.join("amh.sqlite3"))?;
    let (state, why): (String, String) =
        connection.query_row("SELECT state, last_error FROM outbox WHERE id = ?1", [&queued], |r| Ok((r.get(0)?, r.get(1)?)))?;
    assert_eq!(state, "dead");
    assert!(why.contains("replaced by") && !why.contains("secret body"));
    // A valid delivery to the current agent that fails for a passing reason still retries.
    let current = super::outbox::enqueue(&store.state_dir, new, "hi", "t.md")?;
    super::outbox::finish(&store.state_dir, &current, new, 1, Err("no agent start slot free this minute".into()));
    let state: String = connection.query_row("SELECT state FROM outbox WHERE id = ?1", [&current], |r| r.get(0))?;
    assert_eq!(state, "pending");
    // A race: the task goes back to the old session (e.g. a failed replacement rolled back); the old session is current again.
    set(old)?;
    assert_eq!(crate::omnigent::superseded_in(&restarted, old), None);
    assert_eq!(crate::omnigent::superseded_in(&restarted, new).as_deref(), Some(old));
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// Freed memory goes back also from the end of a thread's arena, after a large block was freed. In a process of its own: the settings are global.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn freed_memory_goes_back_from_every_arena() -> Result {
    if std::env::var_os("AMH_TEST_TRIM").is_none() {
        let name = "daemon::tests::freed_memory_goes_back_from_every_arena";
        let child = Command::new(std::env::current_exe()?).args(["--exact", name, "--nocapture"]).env("AMH_TEST_TRIM", "1").output()?;
        assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stderr));
        return Ok(());
    }
    let anonymous_kb = || -> std::result::Result<i64, Box<dyn std::error::Error>> {
        let status = std::fs::read_to_string("/proc/self/status")?;
        let line = status.lines().find_map(|line| line.strip_prefix("RssAnon:")).ok_or("no RssAnon")?;
        Ok(line.trim().trim_end_matches(" kB").parse()?)
    };
    super::limit_arenas();
    let before = anonymous_kb()?;
    // A test runs in a thread, so this is not the main arena.
    drop(std::hint::black_box(vec![1u8; 16 << 20]));
    drop(std::hint::black_box((0..300).map(|_| vec![1u8; 100_000]).gather::<Vec<_>>()));
    super::trim();
    let kept = anonymous_kb()? - before;
    assert!(kept < 4096, "{kept} KB kept");
    Ok(())
}

/// An agent that closes its own task would lose what waits for it: the harness forgets it.
#[test]
fn an_agent_does_not_close_its_task_over_an_unread_message() -> Result {
    use std::io::{BufRead, Write};
    let server = std::net::TcpListener::bind("127.0.0.1:0")?;
    let settings = std::collections::BTreeMap::from([("omnigent.url".to_owned(), format!("http://{}", server.local_addr()?))]);
    let answers = std::thread::spawn(move || -> std::io::Result<()> {
        for waiting in [serde_json::json!([{"pending_id": "p", "content": [{"type": "input_text", "text": "one more thing"}]}]), serde_json::json!([])] {
            let (mut socket, _) = server.accept()?;
            let mut lines = std::io::BufReader::new(socket.try_clone()?).lines();
            while lines.next().transpose()?.is_some_and(|line| !line.is_empty()) {}
            let body = serde_json::json!({"pending_inputs": waiting}).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())?;
        }
        Ok(())
    });
    let task = crate::tasks::Task { name: "t.md".to_owned(), fields: vec![("runat".to_owned(), "omnigent://a".to_owned())], items: vec![], body: String::new() };
    let refused = crate::agents::unread_by_closer(&settings, &task).unwrap_err();
    assert!(refused.contains("is not closed: 1 message(s)"), "{refused}");
    assert_eq!(crate::agents::unread_by_closer(&settings, &task), Ok(()));
    answers.join().map_err(|_| "server panicked")??;
    Ok(())
}
