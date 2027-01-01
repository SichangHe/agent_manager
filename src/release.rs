//! `amh release`: install a tested build as a read-only versioned directory, switch to it by symlink, restart the watcher; or roll back.
// A release is one command with a one-command rollback; it refuses a build not on `origin/main` or older than the live one.

use crate::shared::{GatherExt as _};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// How many releases stay on disk besides the live one.
const KEEP: usize = 5;
/// The branch every release must be on.
const BRANCH: &str = "origin/main";

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

fn releases_dir() -> PathBuf {
    home().join(".local/lib/amh")
}

/// Every switch, oldest first, one release directory name per line; rollback pops the last line.
fn history_path() -> PathBuf {
    releases_dir().join("history")
}

/// The command path the watcher unit and callers run.
fn installed() -> PathBuf {
    home().join(".cargo/bin/amh")
}

/// Run a command in `dir`: `Ok(Some(stdout))` on success, `Ok(None)` when it exits 1 (a git "no"), else an error.
fn run_status(dir: &Path, program: &str, args: &[&str]) -> Result<Option<String>, String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|error| format!("amh: cannot run {program}: {error}"))?;
    match out.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())),
        Some(1) if program == "git" => Ok(None),
        _ => {
            // `cargo test` names the tests that failed on its standard output.
            let printed = String::from_utf8_lossy(&out.stdout);
            let lines = printed.trim().lines().gather::<Vec<_>>();
            Err(format!("amh: `{program} {}` failed: {}\n{}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim(), lines[lines.len().saturating_sub(60)..].join("\n")))
        }
    }
}

fn run(dir: &Path, program: &str, args: &[&str]) -> Result<String, String> {
    run_status(dir, program, args)?
        .ok_or_else(|| format!("amh: `{program} {}` said no", args.join(" ")))
}

fn history() -> Vec<String> {
    fs::read_to_string(history_path())
        .unwrap_or_default()
        .lines()
        .filter(|name| releases_dir().join(name).join("amh").is_file())
        .map(str::to_owned)
        .gather()
}

fn write_history(names: &[String]) -> Result<(), String> {
    let temp = releases_dir().join(".history.new");
    fs::write(
        &temp,
        names
            .iter()
            .map(|name| format!("{name}\n"))
            .gather::<String>(),
    )
    .and_then(|()| fs::rename(&temp, history_path()))
    .map_err(|error| format!("amh: cannot record the release history: {error}"))
}

/// The live release's directory name, when the installed command is a release symlink.
fn live() -> Option<String> {
    let target = fs::read_link(installed()).ok()?;
    let dir = target.parent()?;
    (dir.parent()? == releases_dir()).then(|| dir.file_name()?.to_str().map(str::to_owned))?
}

fn commit_of(release: &str) -> Option<&str> {
    release.rsplit_once('-').map(|(_, commit)| commit)
}

fn locked() -> Result<fs::File, String> {
    fs::create_dir_all(releases_dir()).map_err(|error| format!("amh: {error}"))?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(releases_dir().join("release.lock"))
        .map_err(|error| format!("amh: {error}"))?;
    lock.try_lock()
        .map_err(|_| "amh: another release or rollback is running".to_owned())?;
    Ok(lock)
}

/// Whether `path` is a symlink whose own target is `installed`, so it already follows every release.
///
/// A tracked link such as `~/.config/bin/amh` -> `../../.cargo/bin/amh` must stay as it is: repointing it would leave its repository modified after every release.
fn links_to(path: &Path, installed: &Path) -> bool {
    let (Ok(target), Some(dir), Some(name)) = (fs::read_link(path), path.parent(), installed.file_name()) else {
        return false;
    };
    let target = dir.join(target);
    // Compare the directories resolved, not the files: both files resolve to the release itself.
    target.file_name() == Some(name)
        && match (target.parent().map(fs::canonicalize), installed.parent().map(fs::canonicalize)) {
            (Some(Ok(a)), Some(Ok(b))) => a == b,
            _ => false,
        }
}

/// Point the installed command at release `name` atomically, then restart the watcher.
fn switch(name: &str) -> Result<String, String> {
    let link = installed();
    let temp = link.with_extension("new");
    let _ = fs::remove_file(&temp);
    let target = releases_dir().join(name).join("amh");
    std::os::unix::fs::symlink(&target, &temp)
        .and_then(|()| fs::rename(&temp, &link))
        .map_err(|error| {
            format!(
                "amh: cannot point {} at {}: {error}",
                link.display(),
                target.display()
            )
        })?;
    // Every other installed copy of the command points at the release too, so that none of them runs a stale build.
    for other in [home().join(".local/bin/amh"), home().join(".config/bin/amh")] {
        if other == link || fs::symlink_metadata(&other).is_err() || links_to(&other, &link) {
            continue;
        }
        let temp = other.with_extension("new");
        let _ = fs::remove_file(&temp);
        std::os::unix::fs::symlink(&target, &temp)
            .and_then(|()| fs::rename(&temp, &other))
            .map_err(|error| format!("amh: cannot point {} at {}: {error}", other.display(), target.display()))?;
    }
    // After the stage-2 cut-over the daemon runs the watcher; before it, amh-watch does.
    let unit = if crate::settings::state_dir()
        .join(crate::daemon::CLIENT_MARK)
        .exists()
    {
        "amhd.service"
    } else {
        "amh-watch.service"
    };
    // A Mac has no systemd: it runs amh under launchd (`watch.launchd_label`).
    if cfg!(target_os = "macos") {
        let label = launchd_label(&crate::settings::load().unwrap_or_default());
        let label = label.as_str();
        // SAFETY: getuid has no preconditions.
        let job = format!("gui/{}/{label}", unsafe { libc::getuid() });
        run(&home(), "launchctl", &["kickstart", "-k", &job])?;
        return Ok(format!("live: {} (restarted launchd job {label})\n", target.display()));
    }
    run(&home(), "systemctl", &["--user", "restart", unit])?;
    if unit == "amhd.service" {
        // A daemon that does not open its socket within 30 s leaves clients waiting: say so, with the way back.
        let socket = crate::daemon::socket_path(&crate::settings::state_dir());
        let up = (0..300).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            std::os::unix::net::UnixStream::connect(&socket).is_ok()
        });
        if !up {
            return Err(format!(
                "amh: amhd did not come up on {} after the switch; run `amh release --rollback` (clients wait for it meanwhile)",
                target.display()
            ));
        }
    }
    // The quota observer runs the same binary; restart it only if it runs.
    run(
        &home(),
        "systemctl",
        &["--user", "try-restart", "amh-quota.service"],
    )?;
    Ok(format!("live: {}\n", target.display()))
}

/// Whether HEAD's history was started anew after `commit`: the two share no commit. An older or parallel build of the same history always shares one.
fn started_anew(repo: &Path, commit: &str) -> Result<bool, String> {
    Ok(run_status(repo, "git", &["merge-base", commit, "HEAD"])?.is_none())
}

/// `cargo run` gives amh another state folder (`.cargo/config.toml`), where a release or rollback would take this machine's daemon for absent.
fn installed_only() -> Result<(), String> {
    match std::env::var_os("CARGO_MANIFEST_DIR") {
        Some(_) => Err("amh: run the program itself, not `cargo run`: target/release/amh release, or the installed amh".to_owned()),
        None => Ok(()),
    }
}

/// Build the clean commit checked out in `repo`, test it, install it read-only and switch to it.
///
/// Refused when the tree has changes, when the commit is not on `origin/main` (unless `hotfix`), or when the live release is not an ancestor of it.
pub fn release(repo: &Path, hotfix: bool) -> Result<String, String> {
    installed_only()?;
    let _lock = locked()?;
    let mut said = String::new();
    if installed().exists() && live().is_none() {
        said += "amh: note: the installed command was no release (e.g. from `cargo install`); the newer-build check had nothing to compare with\n";
    }
    if !run(
        repo,
        "git",
        &["status", "--porcelain", "--untracked-files=no"],
    )?
    .is_empty()
    {
        return Err("amh: the checkout has changes; commit them first".to_owned());
    }
    run(repo, "git", &["fetch", "--quiet", "origin"])?;
    let commit = run(repo, "git", &["rev-parse", "--short=12", "HEAD"])?;
    let on_branch = run_status(
        repo,
        "git",
        &["merge-base", "--is-ancestor", "HEAD", BRANCH],
    )?
    .is_some();
    if !on_branch && !hotfix {
        return Err(format!(
            "amh: {commit} is not on {BRANCH}; push it there first, or pass --hotfix"
        ));
    }
    if let Some(live) = live() {
        let live_commit = commit_of(&live).unwrap_or_default();
        if run_status(
            repo,
            "git",
            &["merge-base", "--is-ancestor", live_commit, "HEAD"],
        )?
        .is_none()
            && !started_anew(repo, live_commit)?
        {
            return Err(format!(
                "amh: the live build {live_commit} is not part of {commit}; rebase onto it first, never overwrite a newer build"
            ));
        }
    }
    run(repo, "cargo", &["test", "--locked", "--quiet"])?;
    run(
        repo,
        "cargo",
        &["build", "--locked", "--release", "--quiet"],
    )?;
    let version = run(repo, "cargo", &["pkgid"])?
        .rsplit(['#', '@'])
        .next()
        .unwrap_or("0")
        .to_owned();
    let name = format!("{version}-{commit}");
    let target = releases_dir().join(&name);
    // Staging left by a crashed release is removed first.
    for entry in fs::read_dir(releases_dir()).into_iter().flatten().flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(".amh-staging-")
        {
            let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o755));
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    if !target.join("amh").is_file() {
        let staging = releases_dir().join(format!(".amh-staging-{}", std::process::id()));
        let built = run(
            repo,
            "cargo",
            &["metadata", "--format-version=1", "--no-deps"],
        )
        .ok()
        .and_then(|meta| serde_json::from_str::<serde_json::Value>(&meta).ok())
        .and_then(|meta| meta["target_directory"].as_str().map(PathBuf::from))
        .unwrap_or_else(|| repo.join("target"))
        .join("release/amh");
        let copied = fs::create_dir_all(&staging)
            .and_then(|()| fs::copy(&built, staging.join("amh")).map(|_| ()))
            .and_then(|()| {
                fs::set_permissions(staging.join("amh"), fs::Permissions::from_mode(0o555))
            })
            // macOS refuses to rename a read-only directory, so seal it after the move.
            .and_then(|()| fs::rename(&staging, &target))
            .and_then(|()| fs::set_permissions(&target, fs::Permissions::from_mode(0o555)));
        copied.map_err(|error| format!("amh: cannot install {}: {error}", target.display()))?;
    }
    let new = target.join("amh");
    // An urgent fix goes out in spite of these two: the live build may itself be broken, or the settings faulty already.
    let mut check = |found: Result<(), String>| match found {
        Err(why) if hotfix => {
            said += &format!("amh: warning, switched all the same (--hotfix): {why}\n");
            Ok(())
        }
        Err(why) => Err(format!("amh: nothing was switched: {why}\nFor an urgent fix, --hotfix switches in spite of this")),
        Ok(()) => Ok(()),
    };
    check(settings_fit(&new).map_err(|why| format!("amh: nothing was switched: {why}"))?)?;
    if let Some(old) = live().map(|live| releases_dir().join(live).join("amh")).filter(|old| old.is_file() && *old != new) {
        check(older_reads_newer(&new, &old))?;
    }
    let mut names = history();
    names.push(name.clone());
    write_history(&names)?;
    prune(&names);
    Ok(said + &switch(&name)?)
}

/// Switch back to the release before the live one; repeated, it goes further back.
/// Refuse a build that finds fault with this machine's settings: it might start no agents. This also shows that the build runs here at all.
/// The outer error: it does not run, which no `--hotfix` may pass, as `--rollback` would need it.
fn settings_fit(new: &Path) -> Result<Result<(), String>, String> {
    let out = Command::new(new)
        .args(["settings", "check"])
        .env("AMH_CLIENT", "0")
        .output()
        .map_err(|error| format!("the new build does not run here: {error}"))?;
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    match out.status.code() {
        Some(0) => Ok(Ok(())),
        Some(1) => Ok(Err(format!("the new build does not accept the settings of this machine:\n{said}"))),
        _ => Err(format!("the new build breaks off here ({}): {said}", out.status)),
    }
}

/// Refuse a build after which `--rollback` would fail: `new` takes over a store made by `old`, then `old` must read and write there again, and `new` must read that.
// Tables that only amhd makes are not in this store.
fn older_reads_newer(new: &Path, old: &Path) -> Result<(), String> {
    let root = std::env::temp_dir().join(format!("amh-rollback-trial-{}", std::process::id()));
    let failed = |error: std::io::Error| format!("amh: cannot try the rollback in {}: {error}", root.display());
    let (state, records) = (root.join("state"), root.join("records"));
    let tried = (|| {
        for dir in [&state, &records, &root.join("config")] {
            fs::create_dir_all(dir).map_err(failed)?;
        }
        fs::write(state.join("env.toml"), format!("work_logs = {}\n", serde_json::json!(records))).map_err(failed)?;
        fs::write(records.join("trial.md"), "---\nstatus: running\nrunat: script:trial\npending_task_items: []\n---\n").map_err(failed)?;
        let todo = |amh: &Path, args: &[&str]| -> Result<String, String> {
            let out = Command::new(amh)
                .arg("todo")
                .args(args)
                .args(["--task-file", "trial.md"])
                .env("HOME", &root)
                .env("AMH_CLIENT", "0")
                .env("AMH_STATE_DIR", &state)
                .env("AMH_CFG_DIR", root.join("config"))
                .env_remove("OMNIGENT_RUNNER_PRIMARY_SESSION_ID")
                .env_remove("OMO_AGENT_TASK_FILE")
                .output()
                .map_err(failed)?;
            match out.status.success() {
                true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
                false => Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()),
            }
        };
        let items = ["made by the old build", "added by the new build", "added after going back"];
        for (amh, item) in [old, new, old].into_iter().zip(items) {
            todo(amh, &["add", item])?;
        }
        for amh in [old, new] {
            let listed = todo(amh, &["list"])?;
            if !items.iter().all(|item| listed.contains(item)) {
                return Err(format!("{} does not list all items: {listed}", amh.display()));
            }
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    tried.map_err(|why: String| format!("the live build could not go on with what the new one writes, so there would be no way back: {why}"))
}

pub fn rollback() -> Result<String, String> {
    installed_only()?;
    let _lock = locked()?;
    let mut names = history();
    let live = live().ok_or("amh: the installed command is no release; nothing to roll back to")?;
    if names.last() != Some(&live) {
        return Err(
            "amh: the live release is not the last one recorded; nothing is changed".to_owned(),
        );
    }
    names.pop();
    let previous = names
        .last()
        .cloned()
        .ok_or("amh: no earlier release is kept")?;
    let mut said = String::new();
    // Rolling back from the daemon to a build without it (stage-2 rollback, docs/internals/daemon.md): clients first, then the units.
    let state_dir = crate::settings::state_dir();
    let mark = state_dir.join(crate::daemon::CLIENT_MARK);
    let daemon_live = mark.exists()
        || Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", "amhd.service"])
            .status()
            .is_ok_and(|s| s.success());
    if daemon_live && !has_daemon(&releases_dir().join(&previous).join("amh"))? {
        said += &leave_daemon(&state_dir, &mark)?;
    }
    // An older build reads whole task rows: put the older bodies kept in `task_old_body` back first, with the live service stopped so it cannot split them again; `switch` starts it.
    said += &flush_task_bodies()?;
    write_history(&names)?;
    Ok(said + &switch(&previous)?)
}

/// Stop the live service and put every task's older body back into its row.
fn flush_task_bodies() -> Result<String, String> {
    let path = crate::settings::state_dir().join("amh.sqlite3");
    if !path.exists() {
        return Ok(String::new());
    }
    for unit in ["amhd.service", "amh-watch.service"] {
        let _ = Command::new("systemctl")
            .args(["--user", "stop", unit])
            .status();
    }
    let mut database = crate::database::Database::open(&path)?;
    database.expand_export_records()?;
    let moved = database.flush_old_bodies()?;
    // Queued task-list moves and resolved requests go back where an older build reads them.
    database.fold_todo(true)?;
    database.fold_sent_rows()?;
    // Stopped marks an older build sets are not remembered: index them again when this build returns.
    database.delete_record("stopped-index:v1")?;
    let restored = database.restore_resolved()?;
    Ok(format!(
        "amh: {moved} long task bodies joined back and {restored} resolved requests put back for the older build\n"
    ))
}

/// Whether the build at `binary` has the daemon: `amh daemon` without `AMH_DAEMON=1` says it is off; older builds reject the command. Anything else is an error, never a guess.
fn has_daemon(binary: &Path) -> Result<bool, String> {
    let mut child = Command::new(binary)
        .arg("daemon")
        .env_remove("AMH_DAEMON")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("amh: cannot run {}: {e}", binary.display()))?;
    let began = std::time::Instant::now();
    while child.try_wait().map_err(|e| format!("amh: {e}"))?.is_none() {
        if began.elapsed() > std::time::Duration::from_secs(5) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "amh: `{} daemon` did not exit; cannot tell whether it has the daemon",
                binary.display()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut pipe, &mut stderr);
    }
    if stderr.contains("the daemon is off") {
        Ok(true)
    } else if stderr.contains("unrecognized subcommand") {
        Ok(false)
    } else {
        Err(format!(
            "amh: cannot tell whether {} has the daemon: {}",
            binary.display(),
            stderr.trim()
        ))
    }
}

/// Switch from amhd back to amh-watch: new commands run in-process, the outbox drains (60 s at most; what is left is listed, and amh-watch's own outbox worker sends it), clients still retrying finish, then amhd stops and amh-watch takes over, also at boot.
fn leave_daemon(state_dir: &Path, mark: &Path) -> Result<String, String> {
    // Each step may already be done by an earlier, interrupted rollback.
    if mark.exists() {
        fs::remove_file(mark).map_err(|e| format!("amh: cannot remove {}: {e}", mark.display()))?;
    }
    let mut said = String::from("amh: commands run in-process again\n");
    // A client retries a request for about 30 s; let those reach the daemon and queue first, then drain.
    std::thread::sleep(std::time::Duration::from_secs(30));
    let open = || -> Vec<(String, String, String)> {
        rusqlite::Connection::open(state_dir.join("amh.sqlite3"))
            .and_then(|db| {
                let mut query = db.prepare("SELECT id, recipient, substr(body, 1, 80) FROM outbox WHERE state IN ('pending', 'sending')")?;
                query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.gather()
            })
            .unwrap_or_default()
    };
    for _ in 0..60 {
        if open().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    run(&home(), "systemctl", &["--user", "stop", "amhd.service"])?;
    // Listed after the stop, so nothing can still be queued behind the list.
    for (id, to, body) in open() {
        said += &format!("amh: not delivered by amhd yet; amh-watch sends it, do not resend it: {id} to {to}: {body}\n");
    }
    run(&home(), "systemctl", &["--user", "disable", "amhd.service"])?;
    run(
        &home(),
        "systemctl",
        &["--user", "enable", "amh-watch.service"],
    )?;
    said += "amh: amhd stopped; amh-watch takes over (also at boot)\n";
    Ok(said)
}

/// Keep the releases named in the last `KEEP` history lines, and the live one.
fn prune(names: &[String]) {
    let kept: Vec<&String> = names.iter().rev().take(KEEP).gather();
    let live = live();
    for entry in fs::read_dir(releases_dir()).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let release = entry.path().join("amh").is_file() && !name.starts_with('.');
        if release && !kept.contains(&&name) && live.as_deref() != Some(name.as_str()) {
            let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o755));
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// The launchd job that runs amh on a Mac: `watch.launchd_label`, else the one of com.sichanghe.amhd (the daemon) and com.sichanghe.amh-watch that has a plist in ~/Library/LaunchAgents.
pub fn launchd_label(settings: &std::collections::BTreeMap<String, String>) -> String {
    match crate::settings::get(settings, "watch.launchd_label") {
        "" => {
            let agents = home().join("Library/LaunchAgents");
            ["com.sichanghe.amhd", "com.sichanghe.amh-watch"]
                .into_iter()
                .find(|label| agents.join(format!("{label}.plist")).exists())
                .unwrap_or("com.sichanghe.amh-watch")
                .to_owned()
        }
        label => label.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::links_to;
    use std::{fs, os::unix::fs::{PermissionsExt, symlink}, path::PathBuf};

    #[test]
    fn only_an_unrelated_history_counts_as_started_anew() -> Result<(), String> {
        let repo = std::env::temp_dir().join(format!("amh-started-anew-{}", std::process::id()));
        std::fs::create_dir_all(&repo).map_err(|e| e.to_string())?;
        let git = |args: &[&str]| super::run(&repo, "git", &[&["-c", "user.name=a", "-c", "user.email=a@example.org"], args].concat());
        git(&["init", "--quiet", "-b", "old"])?;
        git(&["commit", "--quiet", "--allow-empty", "-m", "first"])?;
        let first = git(&["rev-parse", "HEAD"])?;
        git(&["commit", "--quiet", "--allow-empty", "-m", "live"])?;
        let live = git(&["rev-parse", "HEAD"])?;
        git(&["checkout", "--quiet", "-b", "parallel", &first])?;
        git(&["commit", "--quiet", "--allow-empty", "-m", "parallel"])?;
        assert!(!super::started_anew(&repo, &live)?, "a parallel build shares the first commit");
        git(&["checkout", "--quiet", "--orphan", "new"])?;
        git(&["commit", "--quiet", "--allow-empty", "-m", "clean start"])?;
        assert!(super::started_anew(&repo, &live)?);
        std::fs::remove_dir_all(&repo).map_err(|e| e.to_string())
    }

    #[test]
    fn a_build_without_a_way_back_or_with_wrong_settings_is_refused() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("amh-release-trial-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let build = |name: &str, script: &str| -> std::io::Result<PathBuf> {
            let path = dir.join(name);
            fs::write(&path, format!("#!/bin/sh\n{script}\n"))?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
            Ok(path)
        };
        // Keeps the items in a file, as the real one does in its store.
        let good = build("good", r#"f=$AMH_STATE_DIR/items; [ "$1 $2" = "todo add" ] && echo "$3" >> "$f" || cat "$f""#)?;
        let blind = build("blind", r#"[ "$2" = add ] || echo "no such column" >&2; [ "$2" = add ]"#)?;
        assert_eq!(super::older_reads_newer(&good, &good), Ok(()));
        assert!(super::older_reads_newer(&good, &blind).is_err_and(|why| why.contains("no such column")));
        assert_eq!(super::settings_fit(&build("fits", "exit 0")?), Ok(Ok(())));
        assert!(super::settings_fit(&build("lacks", "echo not set; exit 1")?)?.is_err_and(|why| why.contains("not set")));
        assert!(super::settings_fit(&build("crashes", "kill -SEGV $$")?).is_err());
        assert!(super::settings_fit(&dir.join("absent")).is_err());
        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn a_link_through_the_installed_command_is_left_alone() {
        let root = std::env::temp_dir().join(format!("amh-release-links-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in [".cargo/bin", ".config/bin", "lib/v1"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let release = root.join("lib/v1/amh");
        fs::write(&release, "").unwrap();
        let installed = root.join(".cargo/bin/amh");
        symlink(&release, &installed).unwrap();
        let tracked = root.join(".config/bin/amh");
        symlink("../../.cargo/bin/amh", &tracked).unwrap();
        assert!(links_to(&tracked, &installed));
        // Straight to a release (what earlier versions wrote), or a plain copy: must be repointed.
        fs::remove_file(&tracked).unwrap();
        symlink(&release, &tracked).unwrap();
        assert!(!links_to(&tracked, &installed));
        fs::remove_file(&tracked).unwrap();
        fs::write(&tracked, "").unwrap();
        assert!(!links_to(&tracked, &installed));
        fs::remove_dir_all(&root).unwrap();
    }
}
