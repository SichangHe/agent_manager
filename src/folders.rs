//! The folder an agent starts in, when it lies on a network share whose server may be gone.
//!
//! Such a share does not answer at all, and a program that asks for a folder on it hangs. So an agent whose start folder does not answer gets a small local one,
//! with a note that names its work folder. Omnigent takes Claude's conversation along to the new folder.

use crate::shared::{GatherExt as _};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::omnigent;

type Settings = BTreeMap<String, String>;

/// A share that is only busy answers within this time.
const ANSWER: Duration = Duration::from_secs(8);
/// A turn that hangs with its folder is ended for a message once the folder has not answered for this long.
const HUNG: Duration = Duration::from_secs(300);

/// The paths asked about that have not answered yet, and since when. A program that hangs on such a path may not be stopped, so there is one for each path.
static ASKED: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());

/// How long `path` has not answered; `None` when it answers, be it that nothing is there.
pub fn silent(path: &Path) -> Option<Duration> {
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let shares = shares(&mounts);
    if shares.is_empty() || !on_share(path, &shares) {
        return None;
    }
    // Another program: amh could not end while a thread of its own hangs there.
    silent_with(path, ANSWER, |path| {
        let null = std::process::Stdio::null;
        let _ = std::process::Command::new("stat").arg("-L").arg("--").arg(path).current_dir("/").stdin(null()).stdout(null()).stderr(null()).status();
    })
}

/// Where network shares are mounted, from the text of `/proc/self/mountinfo`; also FUSE, behind which there may be a server. Pure.
fn shares(mounts: &str) -> Vec<PathBuf> {
    let share = |line: &str| {
        let (fields, kind) = line.split_once(" - ")?;
        let kind = kind.split(' ').next()?;
        let network = ["nfs", "nfs4", "cifs", "smb3", "9p", "ceph"].contains(&kind) || kind.starts_with("fuse.");
        network.then(|| PathBuf::from(fields.split(' ').nth(4).unwrap_or_default().replace("\\040", " ")))
    };
    mounts.lines().filter_map(share).gather()
}

/// Whether `path` leads to one of `shares`, by itself or through a link; nothing on a share is looked at.
fn on_share(path: &Path, shares: &[PathBuf]) -> bool {
    let mut path = path.to_owned();
    for _ in 0..40 {
        let mut at = PathBuf::new();
        let mut parts = path.components();
        let link = loop {
            let Some(part) = parts.next() else {
                return false;
            };
            if part == std::path::Component::ParentDir && at.is_absolute() {
                at.pop();
                continue;
            }
            at.push(part);
            if shares.contains(&at) {
                return true;
            }
            if let Ok(target) = std::fs::read_link(&at) {
                at.pop();
                break at.join(target).join(parts.as_path());
            }
        };
        path = link;
    }
    false
}

fn silent_with(path: &Path, limit: Duration, ask: impl FnOnce(&Path) + Send + 'static) -> Option<Duration> {
    let known = ASKED.lock().ok()?.get(path).map(Instant::elapsed);
    if let Some(waited) = known {
        // Another thread asked just now: give it its time.
        let end = limit.saturating_sub(waited);
        let began = Instant::now();
        while began.elapsed() < end {
            if !ASKED.lock().ok()?.contains_key(path) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        return ASKED.lock().ok()?.get(path).map(Instant::elapsed);
    }
    ASKED.lock().ok()?.insert(path.to_owned(), Instant::now());
    let (tell, told) = mpsc::channel();
    let asked = path.to_owned();
    std::thread::spawn(move || {
        ask(&asked);
        if let Ok(mut all) = ASKED.lock() {
            all.remove(&asked);
        }
        let _ = tell.send(());
    });
    told.recv_timeout(limit).err().map(|_| limit)
}

/// Whether an agent can be given `dir`: an absolute folder that exists, or whose share does not answer now.
pub fn usable(dir: &str) -> bool {
    Path::new(dir).is_absolute() && (silent(Path::new(dir)).is_some() || Path::new(dir).is_dir())
}

/// The local start folder of the agent called `name`, whose work is in `work`; made if missing.
pub fn local(state_dir: &Path, name: &str, work: &str) -> Result<String, String> {
    use std::hash::{Hash, Hasher};
    let mut key = std::collections::hash_map::DefaultHasher::new();
    (name, work).hash(&mut key);
    let label: String = name.trim_end_matches(".md").chars().take(200).map(|c| if c.is_ascii_alphanumeric() || "-_".contains(c) { c } else { '_' }).gather();
    let dir = state_dir.join("folders").join(format!("{label}-{:016x}", key.finish()));
    let failed = |error: std::io::Error| format!("cannot make the local folder {}: {error}", dir.display());
    std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(&dir).map_err(failed)?;
    let note = format!(
        "Your work folder is {work}. It is on a network share; you start here, on the local disk, so that you stay reachable when the share is down.\n\
         - Work there: `cd` to it, and use full paths. Keep no work here.\n\
         - Read its CLAUDE.md or AGENTS.md first, if it has one: it is not loaded by itself.\n\
         - If it does not answer, commands on it hang: check with `timeout 5 ls {work}`, do what needs no share, and answer messages.\n"
    );
    for file in ["CLAUDE.md", "AGENTS.md"] {
        std::fs::write(dir.join(file), &note).map_err(failed)?;
    }
    Ok(dir.to_string_lossy().into_owned())
}

/// The folder to start an agent called `name` in: `dir`, or a local one when `dir` does not answer.
pub fn start(state_dir: &Path, name: &str, dir: &str) -> Result<String, String> {
    match silent(Path::new(dir)) {
        Some(_) => local(state_dir, name, dir),
        None => Ok(dir.to_owned()),
    }
}

/// How the note about a moved folder begins.
pub const NOTE: &str = "(amh: your work folder";

/// Before a message goes to the agent `current` (Omnigent's session): when its folder does not answer, give it a local one. The line that tells the agent, if so.
pub fn fall_back(settings: &Settings, address: &str, current: &Value) -> Result<Option<String>, String> {
    let work = current["workspace"].as_str().unwrap_or_default();
    // Meta Harness keeps its agents' folders itself.
    if !work.starts_with('/') || crate::meta_harness::runs(settings, omnigent::session(address)?) {
        return Ok(None);
    }
    let Some(waited) = silent(Path::new(work)) else {
        return Ok(None);
    };
    let in_turn = current["status"] == "running" || !current["active_response_id"].is_null();
    if in_turn && current["runner_online"] == true && waited < HUNG {
        return Ok(None);
    }
    let dir = local(&crate::settings::state_dir(), current["title"].as_str().unwrap_or_default(), work)?;
    change(settings, address, current, &dir)?;
    crate::watch::log_line(&format!("{address}: its folder {work} does not answer; it starts in {dir} from now on"));
    Ok(Some(format!("{NOTE} {work} does not answer, its network share may be down. You now start in {dir}; commands on the share hang, so test it first with `timeout 5 ls`.)")))
}

/// Let the agent `current` start in `dir` from now on. Its program is stopped first; the next message starts it there, with its conversation.
pub fn change(settings: &Settings, address: &str, current: &Value, dir: &str) -> Result<(), String> {
    if crate::meta_harness::runs(settings, omnigent::session(address)?) {
        return Err(format!("{address} runs under Meta Harness, which keeps its folder"));
    }
    if !current["git_branch"].is_null() {
        return Err(format!("{address} runs in a git worktree that Omnigent made for it; its folder stays"));
    }
    if current["runner_online"] == true {
        omnigent::stop(settings, address)?;
    }
    let database = match crate::settings::get(settings, "omnigent.database") {
        "" => std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".omnigent/chat.db"),
        path => PathBuf::from(path),
    };
    set(&database, omnigent::session(address)?, dir)
}

/// Omnigent has no request for this: its own database holds the folder, and its server, host and runners read it at each start.
fn set(database: &Path, session: &str, dir: &str) -> Result<(), String> {
    let failed = |error: rusqlite::Error| format!("cannot change the folder of {session} in {}: {error}", database.display());
    let open = rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(failed)?;
    open.busy_timeout(Duration::from_secs(10)).map_err(failed)?;
    let changed = open.execute("UPDATE omnigent_conversation_metadata SET workspace = ?1 WHERE lower(hex(id)) = ?2", [dir, session]).map_err(failed)?;
    match changed {
        1 => Ok(()),
        n => Err(format!("{n} sessions called {session} in {}; its folder is not changed", database.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_on_a_share_are_asked_about() -> Result<(), Box<dyn std::error::Error>> {
        let mounts = "36 25 0:31 / /mnt/home rw,relatime shared:20 - nfs4 nas:/v rw,hard\n25 1 8:1 / / rw - ext4 /dev/sda1 rw\n40 25 0:44 / /mnt/a\\040b rw - cifs //x/y rw\n";
        let shares = shares(mounts);
        assert_eq!(shares, [PathBuf::from("/mnt/home"), PathBuf::from("/mnt/a b")]);
        let root = std::env::temp_dir().join(format!("amh-share-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root)?;
        std::os::unix::fs::symlink("/mnt/home/x", root.join("link"))?;
        std::os::unix::fs::symlink("round", root.join("round"))?;
        assert!(on_share(Path::new("/mnt/home/x/y"), &shares) && on_share(&root.join("link/deep"), &shares));
        assert!(!on_share(Path::new("/mnt/homes"), &shares) && !on_share(&root, &shares) && !on_share(&root.join("round"), &shares));
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn parent_components_cannot_hide_a_network_share() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("amh-parent-{}", std::process::id()));
        let local = root.join("local");
        std::fs::create_dir_all(&local)?;
        // The temporary folder of macOS is behind a link.
        let (root, local) = (root.canonicalize()?, local.canonicalize()?);
        std::os::unix::fs::symlink("../share", local.join("link"))?;
        let shares = [root.join("share")];
        let direct = on_share(&local.join("../share/work"), &shares);
        let link = on_share(&local.join("link/work"), &shares);
        std::fs::remove_dir_all(root)?;
        assert!(direct && link, "direct {direct}, through relative symlink {link}");
        Ok(())
    }

    #[test]
    fn a_folder_that_hangs_is_noticed_and_asked_about_once() {
        let short = Duration::from_millis(80);
        assert_eq!(silent(Path::new("/")), None);
        assert_eq!(silent(Path::new("/no/such/folder")), None, "missing is an answer");
        let path = Path::new("/amh-test-hangs");
        let (open, wait) = mpsc::channel::<()>();
        assert_eq!(silent_with(path, short, move |_| drop(wait.recv())), Some(short));
        let began = Instant::now();
        assert!(silent_with(path, short, |_| panic!("one thread per path")).is_some_and(|waited| waited >= short));
        assert!(began.elapsed() < short, "known to hang: no second wait");
        drop(open);
        while ASKED.lock().unwrap().contains_key(path) {
            std::thread::yield_now();
        }
        assert_eq!(silent_with(path, short, |_| ()), None, "it answers again");
    }

    #[test]
    fn fallback_instructions_do_not_overwrite_another_tasks_folder() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("amh-local-{}", std::process::id()));
        let one = local(&root, "job.a.md", "/share/first").map_err(std::io::Error::other)?;
        let two = local(&root, "job_a.md", "/share/second").map_err(std::io::Error::other)?;
        let kept = std::fs::read_to_string(Path::new(&one).join("AGENTS.md"))?;
        std::fs::remove_dir_all(root)?;
        assert_ne!(one, two);
        assert!(kept.contains("/share/first"));
        Ok(())
    }

    #[test]
    fn the_local_folder_names_the_work_folder_and_omnigent_gets_it() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("amh-folders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = local(&root, "../a b.md", "/mnt/x")?;
        assert!(dir.starts_with(&format!("{}/folders/___a_b-", root.display())), "{dir}");
        assert!(std::fs::read_to_string(Path::new(&dir).join("AGENTS.md"))?.contains("/mnt/x"));
        let path = root.join("chat.db");
        let open = rusqlite::Connection::open(&path)?;
        open.execute_batch("CREATE TABLE omnigent_conversation_metadata (id BLOB, workspace TEXT); INSERT INTO omnigent_conversation_metadata VALUES (x'0aff', '/mnt/x'), (x'0bff', '/mnt/y');")?;
        set(&path, "0aff", &dir)?;
        assert!(set(&path, "0cff", &dir).is_err_and(|error| error.starts_with("0 sessions")));
        let kept: Vec<String> = open.prepare("SELECT workspace FROM omnigent_conversation_metadata ORDER BY id")?.query_map([], |row| row.get(0))?.gather::<Result<_, _>>()?;
        assert_eq!(kept, [dir, "/mnt/y".to_owned()]);
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }
}
