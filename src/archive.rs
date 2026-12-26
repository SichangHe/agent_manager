//! Persist old events to dated Markdown before removing their database rows.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use crate::database::Database;
use crate::{requests, store::Store};

// 🧑 "Yes, do rolling 30 day archival. Keep everything displayed in markdown tho, so agents can grep them"
pub fn archive_events(
    database: &mut Database,
    archive_dir: &Path,
    now: DateTime<Utc>,
) -> Result<usize, String> {
    let cutoff = now - Duration::days(30);
    let mut days: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for event in database.events_before(cutoff)? {
        let Some(time) = event["time"].as_str() else {
            continue;
        };
        let Ok(time) = DateTime::parse_from_rfc3339(time) else {
            continue;
        };
        days.entry(time.with_timezone(&Utc).format("%Y-%m-%d").to_string())
            .or_default()
            .push(event);
    }
    let mut ids = Vec::new();
    for (day, events) in days {
        persist_batch(archive_dir, &day, "events", &events)?;
        for event in events {
            ids.push(event_id(&event)?);
        }
    }
    database.prune_events(&ids)?;
    Ok(ids.len())
}

/// Move requests resolved over 30 days ago from `resolved_items` (where they go when resolved) to the dated archive files.
fn archive_resolved_items(
    store: &Store,
    now: DateTime<Utc>,
    referenced: &BTreeSet<String>,
) -> Result<usize, String> {
    let Some(database) = store.database()? else {
        return Ok(0);
    };
    let cutoff = (now - Duration::days(30)).to_rfc3339();
    let rows: Vec<(String, String, String, String)> = {
        let mut query = database
            .sql()
            .prepare("SELECT id, owner, resolved_at, record FROM resolved_items WHERE resolved_at IS NOT NULL AND resolved_at < ?1")
            .map_err(|e| format!("amh: SQLite: {e}"))?;
        query
            .query_map([&cutoff], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .and_then(|rows| rows.collect())
            .map_err(|e| format!("amh: SQLite: {e}"))?
    };
    let mut days: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut moved = Vec::new();
    for (id, owner, resolved_at, record) in &rows {
        // Still named as a blocker by an open request: kept, as before. A date that does not parse: kept.
        let Ok(time) = DateTime::parse_from_rfc3339(resolved_at) else {
            continue;
        };
        if referenced.contains(id) || time >= now - Duration::days(30) {
            continue;
        }
        moved.push(id.clone());
        let mut record: Value = serde_json::from_str(record).unwrap_or_default();
        record["owner"] = Value::from(owner.clone());
        days.entry(time.with_timezone(&Utc).format("%Y-%m-%d").to_string())
            .or_default()
            .push(record);
    }
    let mut count = 0;
    for (day, records) in days {
        persist_batch(&store.archive_dir(), &day, "requests", &records)?;
        count += records.len();
    }
    for id in &moved {
        database.delete_resolved(id)?;
    }
    Ok(count)
}

/// Archive old resolved requests only after their dated records are durably stored.
pub fn archive_requests(store: &Store, now: DateTime<Utc>) -> Result<usize, String> {
    let cutoff = now - Duration::days(30);
    let old = |request: &requests::Request| {
        request.stage == requests::Stage::Resolved
            && request.resolved_at.as_deref().and_then(|time| DateTime::parse_from_rfc3339(time).ok()).is_some_and(|time| time < cutoff)
    };
    let mut referenced = BTreeSet::new();
    let mut owners = Vec::new();
    store.for_each(|task| {
        let records = requests::read(&task)?;
        referenced.extend(records.iter().flat_map(|request| request.blockers.iter().cloned()));
        // Another machine's requests are archived there.
        if records.iter().any(old) && !crate::store::elsewhere(&task) {
            owners.push((task.name, records));
        }
        Ok(())
    })?;
    let mut count = archive_resolved_items(store, now, &referenced)?;
    for (name, records) in owners {
        let ids: Vec<String> = records.iter().map(|request| request.id.clone()).collect();
        let mut keep = Vec::new();
        let mut days: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for request in records {
            let time = request
                .resolved_at
                .as_deref()
                .and_then(|time| DateTime::parse_from_rfc3339(time).ok());
            if request.stage != requests::Stage::Resolved
                || referenced.contains(&request.id)
                || time.is_none_or(|time| time >= cutoff)
            {
                keep.push(request);
                continue;
            }
            let Some(time) = time else {
                continue;
            };
            days.entry(time.with_timezone(&Utc).format("%Y-%m-%d").to_string()).or_default().push(serde_json::json!({
                "id": request.id, "owner": name, "text": request.text,
                "creator": request.creator, "source": request.source, "stage": request.stage.text(),
                "blockers": request.blockers, "evidence": request.evidence, "resolved_at": request.resolved_at
            }));
        }
        if days.is_empty() {
            continue;
        }
        for (day, records) in days {
            persist_batch(&store.archive_dir(), &day, "requests", &records)?;
            count += records.len();
        }
        // Each owner is changed under its own short lock, read fresh: the pass itself runs without the store lock.
        let archived: BTreeSet<String> = ids
            .into_iter()
            .filter(|id| !keep.iter().any(|k| &k.id == id))
            .collect();
        let _lock = store.lock()?;
        let mut fresh = store.load(&name)?;
        let left: Vec<_> = requests::read(&fresh)?
            .into_iter()
            // Removed only if still resolved as when it was archived (a request reopened since stays).
            .filter(|r| !(archived.contains(&r.id) && r.stage == requests::Stage::Resolved))
            .collect();
        requests::write(&mut fresh, &left);
        store.save(&fresh)?;
    }
    Ok(count)
}

fn persist_batch(
    archive_dir: &Path,
    day: &str,
    kind: &str,
    incoming: &[Value],
) -> Result<(), String> {
    let directory = archive_dir.join(day);
    fs::create_dir_all(&directory).map_err(error)?;
    File::open(archive_dir)
        .and_then(|file| file.sync_all())
        .map_err(error)?;
    if let Some(parent) = archive_dir.parent() {
        File::open(parent)
            .and_then(|file| file.sync_all())
            .map_err(error)?;
    }
    let path = directory.join(format!("{kind}.md"));
    let key = |record: &Value| -> Result<String, String> {
        match &record["id"] {
            Value::String(id) => Ok(id.clone()),
            Value::Number(id) => id
                .as_i64()
                .map(|id| format!("{id:020}"))
                .ok_or_else(|| "amh: invalid archive ID".to_owned()),
            _ => Err("amh: archive record lacks ID".to_owned()),
        }
    };
    let mut records = BTreeMap::new();
    match fs::read_to_string(&path) {
        Ok(text) => {
            for line in text.lines().filter(|line| line.starts_with('{')) {
                let record: Value = serde_json::from_str(line)
                    .map_err(|e| format!("amh: invalid archived record: {e}"))?;
                records.insert(key(&record)?, record);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(error(e)),
    }
    for record in incoming {
        let id = key(record)?;
        if records.get(&id).is_some_and(|old| old != record) {
            return Err(format!(
                "amh: archived ID {id} conflicts with current record"
            ));
        }
        records.insert(id, record.clone());
    }
    let mut text =
        format!("# Archived AMH {kind}\n\n(authored by agents unless marked 🧑)\n\n```json\n");
    for record in records.values() {
        text.push_str(&record.to_string());
        text.push('\n');
    }
    text.push_str("```\n");
    let temporary = directory.join(format!(".{kind}.md.amh-tmp"));
    let mut file = File::create(&temporary).map_err(error)?;
    file.write_all(text.as_bytes()).map_err(error)?;
    file.sync_all().map_err(error)?;
    fs::rename(&temporary, &path).map_err(error)?;
    File::open(&directory)
        .and_then(|file| file.sync_all())
        .map_err(error)
}

fn event_id(event: &Value) -> Result<i64, String> {
    event["id"]
        .as_i64()
        .ok_or_else(|| "amh: archived event has no integer ID".to_owned())
}

fn error(error: std::io::Error) -> String {
    format!("amh: archival: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_keep_dependencies_and_legacy_resolution() -> Result<(), String> {
        let root =
            std::env::temp_dir().join(format!("amh-archive-requests-{}", std::process::id()));
        fs::create_dir_all(&root).map_err(error)?;
        let store = Store {
            root: root.clone(),
            state_dir: root.join("state"),
        };
        let _lock = store.lock()?;
        let now = Utc::now();
        let mut task = crate::tasks::Task {
            name: "a.md".to_owned(),
            fields: vec![
                ("status".to_owned(), "running".to_owned()),
                ("runat".to_owned(), "omnigent:test".to_owned()),
                ("request_next".to_owned(), "5".to_owned()),
            ],
            items: vec!["a:4".to_owned()],
            body: "history\n".to_owned(),
        };
        let record = |id: &str, stage, blockers: Vec<String>, resolved_at| requests::Request {
            id: id.to_owned(),
            text: id.to_owned(),
            creator: "human".to_owned(),
            source: "test".to_owned(),
            stage,
            blockers,
            evidence: String::new(),
            resolved_at,
            added_at: None,
        };
        let old = Some((now - Duration::days(31)).to_rfc3339());
        requests::write(
            &mut task,
            &[
                record("a:1", requests::Stage::Resolved, Vec::new(), old.clone()),
                record("a:2", requests::Stage::Resolved, Vec::new(), old),
                record("a:3", requests::Stage::Resolved, Vec::new(), None),
                record("a:4", requests::Stage::Added, vec!["a:2".to_owned()], None),
            ],
        );
        store.save(&task)?;
        // Resolved requests leave the task text when it is saved (to `resolved_items`); those resolved over 30 days ago and named by no open request go on to the archive.
        assert_eq!(archive_requests(&store, now)?, 1);
        let stored = store.load("a.md")?;
        assert_eq!(
            requests::read(&stored)?
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a:4"]
        );
        let database = store.database()?.ok_or("no database")?;
        assert!(!database.resolved_item("a:1")?);
        assert!(database.resolved_item("a:2")? && database.resolved_item("a:3")?);
        assert_eq!(stored.body, "history\n");
        assert_eq!(stored.field("request_next"), Some("5"));
        assert_eq!(archive_requests(&store, now)?, 0);
        fs::remove_dir_all(root).map_err(error)
    }

    #[test]
    fn archive_preserves_recent_events_and_retries() -> Result<(), String> {
        let root = std::env::temp_dir().join(format!("amh-archive-{}", std::process::id()));
        fs::create_dir_all(&root).map_err(error)?;
        let mut db = Database::open(&root.join("state.db"))?;
        let now = Utc::now();
        let event = |time: DateTime<Utc>| serde_json::json!({"time": time.to_rfc3339(), "actor": "human", "kind": "resolved", "subject": "r1", "data": {"text": "complete"}});
        db.commit(&[], &[event(now - Duration::days(31)), event(now)])?;
        assert_eq!(archive_events(&mut db, &root.join("archive"), now)?, 1);
        assert_eq!(db.events()?.len(), 1);
        assert_eq!(archive_events(&mut db, &root.join("archive"), now)?, 0);
        let path = root
            .join("archive")
            .join((now - Duration::days(31)).format("%Y-%m-%d").to_string())
            .join("events.md");
        assert!(
            fs::read_to_string(path)
                .map_err(error)?
                .contains("complete")
        );
        fs::remove_dir_all(root).map_err(error)
    }
}
