//! Record work-log Markdown history in git and push it, without touching anyone's index, worktree, or hooks.
//!
//! Commits are built with plumbing in a private index (`GIT_INDEX_FILE`). Origin is merged in object space.
//! Only afterwards are the worktree and the shared index brought to the new commit, path by path, keeping local edits.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Files above this size are never committed.
// 🧑 "amh refuses to commit any file over 5 MB and tells the manager"
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;
const REMOTE: &str = "origin";
const PUSH_TRIES: usize = 3;
/// How the error starts when origin did not answer (network, DNS or login), as opposed to refusing the push.
pub const UNREACHABLE: &str = "amh: git origin unreachable";
const SYNC_TRIES: usize = 3;
const PATHSPEC: [&str; 2] = ["*.md", ":(exclude)amh_views"];

/// This machine's name (`remote::machine`); task files whose `machine:` names another machine are never committed here.
// 🧑 "each machine writes only its own tasks (those with its machine:) into work_logs, all on branch main"
static MACHINE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Machines whose agents are gone for good (`zulip.retired_machines`): this machine writes their task files.
static RETIRED: std::sync::RwLock<Vec<String>> = std::sync::RwLock::new(Vec::new());

/// Whether another machine is the main one: a task file that names no machine is then that one's.
static NOT_MAIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a file's `text` is another machine's task by its frontmatter; `not_main`: this is not the main machine. Notes and reports are nobody's.
// 2026-12-26: a new machine's first start moved and rewrote 107 files of a fresh clone, most of them old tasks without `machine:`.
fn theirs(text: &str, not_main: bool) -> bool {
    let task = || text.strip_prefix("---\n").and_then(|rest| rest.split_once("\n---\n")).is_some_and(|(front, _)| {
        ["status:", "runat:"].iter().all(|key| front.lines().any(|line| line.starts_with(key)))
    });
    machine_of(text).map_or_else(|| not_main && task(), foreign)
}

/// Set this machine's name once, before the first commit, and the retired machines.
pub fn set_machine(name: &str, retired: &str, secondary: bool) {
    let _ = MACHINE.set(name.to_owned());
    NOT_MAIN.store(secondary, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut list) = RETIRED.write() {
        *list = retired.split(',').map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned).collect();
    }
}

/// Whether a task file's `machine:` names a live machine other than this one.
fn foreign(name: &str) -> bool {
    MACHINE.get().is_some_and(|me| name != me) && !RETIRED.read().is_ok_and(|list| list.iter().any(|n| n == name))
}

/// The `machine:` of a task file's frontmatter, if any.
pub fn machine_of(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("---\n")?;
    let front = &rest[..rest.find("\n---\n").unwrap_or(rest.len())];
    front.lines().find_map(|line| line.strip_prefix("machine: ")).map(str::trim).filter(|name| !name.is_empty())
}

/// Whether `path` is another machine's task file, by its frontmatter here or at `head`.
fn others(shared: &Repo, head: &str, path: &str) -> bool {
    let theirs = |text: &str| theirs(text, NOT_MAIN.load(std::sync::atomic::Ordering::Relaxed));
    fs::read_to_string(shared.root.join(path)).is_ok_and(|text| theirs(&text))
        || shared.text(&["show", &format!("{head}:{path}")]).is_ok_and(|text| theirs(&text))
}

/// What one run did.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub committed: bool,
    pub pushed: bool,
    /// Changed files left uncommitted for exceeding `MAX_BYTES`, with their sizes.
    pub oversize: Vec<(String, u64)>,
    /// Merge decisions worth telling the manager, such as a frontmatter conflict resolved for the local side.
    pub notes: Vec<String>,
}

struct Repo {
    root: PathBuf,
    index: Option<PathBuf>,
}

impl Repo {
    fn run(&self, args: &[&str], input: Option<&[u8]>) -> Result<Output, String> {
        // `timeout` (coreutils) bounds a hung git; macOS has none on launchd's PATH (nslm1: "git: No such file or directory"), so git runs bare there.
        static HAS_TIMEOUT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let bounded = *HAS_TIMEOUT.get_or_init(|| {
            Command::new("timeout").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
        });
        let mut command = match bounded {
            true => {
                let mut command = Command::new("timeout");
                // A new machine's first fetch or push moves the whole history (66 MB took ~48 s on sapphire2, longer on a slow link): network steps get 30 min.
                let network = matches!(args.first(), Some(&"fetch" | &"push" | &"ls-remote"));
                command.args([if network { "1800s" } else { "300s" }, "git"]);
                command
            }
            false => Command::new("git"),
        };
        // English messages: `lost_race` reads them.
        command.env("LC_ALL", "C").arg("-C").arg(&self.root).args(args);
        if let Some(index) = &self.index {
            command.env("GIT_INDEX_FILE", index);
        }
        let mut child = command
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("amh: git: {e}"))?;
        if let Some(input) = input {
            let mut stdin = child.stdin.take().ok_or("amh: git stdin unavailable")?;
            stdin
                .write_all(input)
                .map_err(|e| format!("amh: git: {e}"))?;
        }
        child
            .wait_with_output()
            .map_err(|e| format!("amh: git: {e}"))
    }

    /// Run git and return trimmed-of-nothing stdout, failing on a non-zero exit.
    fn out(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
        let output = self.run(args, input)?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        Err(format!(
            "amh: git {} failed ({}): {}",
            args.first().unwrap_or(&""),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }

    fn text(&self, args: &[&str]) -> Result<String, String> {
        Ok(String::from_utf8_lossy(&self.out(args, None)?)
            .trim()
            .to_owned())
    }

    fn with_index(&self, index: PathBuf) -> Repo {
        Repo {
            root: self.root.clone(),
            index: Some(index),
        }
    }

    fn succeeds(&self, args: &[&str]) -> Result<bool, String> {
        Ok(self.run(args, None)?.status.success())
    }
}

fn nul_list(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

/// A `mode sha stage\tpath` line of `ls-files -s`/`-u` or `ls-tree`-style output.
fn index_entries(bytes: &[u8]) -> Vec<(String, String, u8, String)> {
    nul_list(bytes)
        .into_iter()
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let mut parts = meta.split(' ');
            Some((
                parts.next()?.to_owned(),
                parts.next()?.to_owned(),
                parts.next()?.parse().ok()?,
                path.to_owned(),
            ))
        })
        .collect()
}

/// Commit changed Markdown to the current branch, merge and push origin, and move the local branch forward.
///
/// Files that are tracked, then removed from the shared index by someone, are left alone.
/// `hold` takes the store lock for building and recording the commit, so no export rewrites a file meanwhile; fetching and pushing run without it.
pub fn commit_and_push<L>(
    root: &Path,
    hold: impl FnOnce() -> Result<L, String>,
) -> Result<Outcome, String> {
    let shared = Repo {
        root: root.to_owned(),
        index: None,
    };
    // Only a work-log folder that is itself a repository's root is committed: one inside another repository (a lab host's ~/amh_work_logs in the human's home repo) is not ours to commit.
    // Only "not a git repository" is a quiet skip; any other failure (git missing from a launchd PATH, a broken repo) is reported, never swallowed.
    let top = match shared.text(&["rev-parse", "--show-toplevel"]) {
        Ok(top) => Some(PathBuf::from(top)),
        Err(error) if error.contains("not a git repository") => None,
        Err(error) => return Err(error),
    };
    // The same folder by identity (device and inode), so letter case on a case-insensitive Mac disk or a symlinked path never makes it look like another repo.
    let same = |a: &Path, b: &Path| {
        use std::os::unix::fs::MetadataExt;
        a.metadata().ok().zip(b.metadata().ok()).is_some_and(|(a, b)| (a.dev(), a.ino()) == (b.dev(), b.ino()))
    };
    if !top.as_deref().is_some_and(|top| same(top, root)) {
        return Ok(Outcome::default());
    }
    let branch = shared
        .text(&["symbolic-ref", "--short", "-q", "HEAD"])
        .map_err(|_| {
            "amh: HEAD is not on a branch (rebase in progress?); retrying later".to_owned()
        })?;
    // A freshly initialized work-log repo (a new machine's `machine-NAME`) has an unborn branch: give it an empty root commit, so the usual path builds on it.
    if shared.text(&["rev-parse", "-q", "--verify", "HEAD"]).is_err() {
        let empty = shared.text(&["mktree"]).or_else(|_| shared.text(&["hash-object", "-t", "tree", "-w", "/dev/null"]))?;
        let root_commit = String::from_utf8_lossy(&shared.out(&["commit-tree", &empty, "-m", "amh: start of this machine's work logs"], Some(b""))?).trim().to_owned();
        shared.out(&["update-ref", &format!("refs/heads/{branch}"), &root_commit, ""], None)?;
    }
    let head = shared.text(&["rev-parse", "HEAD"])?;
    let git_dir = PathBuf::from(shared.text(&["rev-parse", "--absolute-git-dir"])?);
    let private = shared.with_index(git_dir.join("amh.index"));
    let mut outcome = Outcome::default();
    let held = hold()?;
    let ours = match own_commit(&shared, &private, &head, &mut outcome)? {
        // The branch moves before the index so a lost race never leaves the index ahead of HEAD.
        Some(commit) if move_branch(&shared, &branch, &commit, &head) => {
            sync_local(&shared, &head, &commit, None)?;
            commit
        }
        Some(_) => {
            outcome.committed = false;
            return Ok(outcome);
        }
        None => head,
    };
    drop(held);
    if shared.text(&["remote", "get-url", REMOTE]).is_err() {
        return Ok(outcome);
    }
    publish(&shared, &branch, ours, &mut outcome)?;
    Ok(outcome)
}

/// Build a commit of the changed, non-ignored, small Markdown files on top of `head` in the private index.
fn own_commit(
    shared: &Repo,
    private: &Repo,
    head: &str,
    outcome: &mut Outcome,
) -> Result<Option<String>, String> {
    let head_tree = shared.text(&["rev-parse", &format!("{head}^{{tree}}")])?;
    let reusable = private.index.as_ref().is_some_and(|p| p.exists())
        && private
            .text(&["write-tree"])
            .is_ok_and(|tree| tree == head_tree);
    if !reusable {
        private.out(&["read-tree", &head_tree], None)?;
        // read-tree leaves stat data empty. Without a refresh, diff-files sends every
        // unchanged task through a separate git show while the export lock is held.
        private.out(&["update-index", "-q", "--refresh"], None)?;
    }
    let spec = |first: &'static [&'static str]| -> Vec<&'static str> {
        first
            .iter()
            .chain(["--"].iter())
            .chain(PATHSPEC.iter())
            .copied()
            .collect()
    };
    let mut paths = nul_list(&private.out(&spec(&["diff-files", "-z", "--name-only"]), None)?);
    paths.extend(nul_list(&private.out(
        &spec(&["ls-files", "-z", "--others", "--exclude-standard"]),
        None,
    )?));
    let unstaged_removals = nul_list(&shared.out(
        &[
            "diff",
            "--cached",
            "-z",
            "--name-only",
            "--diff-filter=D",
            head,
            "--",
        ],
        None,
    )?);
    paths.retain(|path| !unstaged_removals.contains(path));
    paths.sort();
    paths.dedup();
    let listed = paths.iter().fold(Vec::new(), |mut all, path| {
        all.extend_from_slice(path.as_bytes());
        all.push(0);
        all
    });
    let ignored = nul_list(
        &private
            .run(&["check-ignore", "-z", "--stdin"], Some(&listed))?
            .stdout,
    );
    paths.retain(|path| !ignored.contains(path));
    let mut keep = Vec::new();
    for path in paths {
        if others(shared, head, &path) {
            continue;
        }
        match fs::symlink_metadata(shared.root.join(&path)) {
            Ok(meta) if !meta.is_file() => {}
            Ok(meta) if meta.len() > MAX_BYTES => outcome.oversize.push((path, meta.len())),
            _ => keep.push(path),
        }
    }
    let listed = keep.iter().fold(Vec::new(), |mut all, path| {
        all.extend_from_slice(path.as_bytes());
        all.push(0);
        all
    });
    private.out(
        &["update-index", "--add", "--remove", "-z", "--stdin"],
        Some(&listed),
    )?;
    let tree = private.text(&["write-tree"])?;
    if tree == head_tree {
        return Ok(None);
    }
    let commit = shared.text(&[
        "commit-tree",
        &tree,
        "-p",
        head,
        "-m",
        "docs: record work logs",
    ])?;
    outcome.committed = true;
    Ok(Some(commit))
}

/// Fetch, merge origin when it moved, push, and move the local branch to the pushed commit.
fn publish(shared: &Repo, branch: &str, ours: String, outcome: &mut Outcome) -> Result<(), String> {
    let tracking = format!("refs/remotes/{REMOTE}/{branch}");
    let mut last = String::new();
    for _ in 0..PUSH_TRIES {
        let fetched = shared.run(
            &[
                "fetch",
                "-q",
                "--no-tags",
                REMOTE,
                &format!("+refs/heads/{branch}:{tracking}"),
            ],
            None,
        )?;
        let theirs = if fetched.status.success() {
            shared.text(&["rev-parse", &tracking]).ok()
        } else {
            // Only an origin that answers, and lists no such branch, lacks the branch (the push below creates it).
            // The Mac, Dec 22: with DNS down both commands failed, which passed for a missing branch and ended as "push was rejected repeatedly".
            let listed = shared.run(&["ls-remote", "--heads", REMOTE, &format!("refs/heads/{branch}")], None)?;
            if !listed.status.success() {
                return Err(format!("{UNREACHABLE}: {}", failure("ls-remote", &listed)));
            }
            if !listed.stdout.is_empty() {
                return Err(format!("amh: {}", failure("fetch", &fetched)));
            }
            None
        };
        let mut target = ours.clone();
        if let Some(theirs) = theirs {
            if shared.succeeds(&["merge-base", "--is-ancestor", &theirs, &ours])? {
                if theirs == ours {
                    return Ok(());
                }
            } else if shared.succeeds(&["merge-base", "--is-ancestor", &ours, &theirs])? {
                if move_branch(shared, branch, &theirs, &ours) {
                    sync_local(shared, &ours, &theirs, Some(&mut outcome.notes))?;
                }
                return Ok(());
            } else {
                target = merge(shared, &ours, &theirs, &mut outcome.notes)?;
            }
        }
        let pushed = shared.run(
            &[
                "push",
                "-q",
                "--no-verify",
                REMOTE,
                &format!("{target}:refs/heads/{branch}"),
            ],
            None,
        )?;
        if !pushed.status.success() {
            let why = failure("push", &pushed);
            if !lost_race(&String::from_utf8_lossy(&pushed.stderr)) {
                // Trying again at once cannot help; the next commit run does.
                let reachable = shared.succeeds(&["ls-remote", "--heads", REMOTE])?;
                return Err(format!("{}: {why}", if reachable { "amh" } else { UNREACHABLE }));
            }
            last = why;
            continue;
        }
        outcome.pushed = true;
        if target != ours && move_branch(shared, branch, &target, &ours) {
            sync_local(shared, &ours, &target, Some(&mut outcome.notes))?;
        }
        shared.out(&["update-ref", &tracking, &target], None)?;
        return Ok(());
    }
    Err(format!("amh: git push was rejected {PUSH_TRIES} times: {last}"))
}

/// Whether a failed push's `stderr` says origin moved meanwhile, so fetching and merging again can help.
fn lost_race(stderr: &str) -> bool {
    ["[rejected]", "non-fast-forward", "fetch first", "cannot lock ref"].iter().any(|sign| stderr.contains(sign))
}

/// What a failed git `step` said: its exit status and error text on one line, without credentials in URLs, at most 400 characters.
fn failure(step: &str, output: &Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr);
    let words: Vec<String> = text.split_whitespace().map(without_login).collect();
    format!(
        "git {step} failed ({}{}): {}",
        output.status,
        if output.status.code() == Some(124) { ", timed out" } else { "" },
        words.join(" ").chars().take(400).collect::<String>()
    )
}

/// `word` with the login part of a URL in it (`https://USER:TOKEN@host`) replaced by `***`.
fn without_login(word: &str) -> String {
    let Some((scheme, rest)) = word.split_once("://") else { return word.to_owned() };
    let host_end = rest.find('/').unwrap_or(rest.len());
    match rest[..host_end].rfind('@') {
        Some(at) => format!("{scheme}://***{}", &rest[at..]),
        None => word.to_owned(),
    }
}

/// Move the branch only if nobody else moved it meanwhile; their move wins, `false` is returned, and the next run resumes from it.
fn move_branch(shared: &Repo, branch: &str, to: &str, from: &str) -> bool {
    shared
        .out(
            &["update-ref", &format!("refs/heads/{branch}"), to, from],
            None,
        )
        .is_ok()
}

/// The frontmatter (through its closing `---` line) and the rest of a Markdown file.
fn split_frontmatter(bytes: &[u8]) -> (&[u8], &[u8]) {
    if !bytes.starts_with(b"---\n") {
        return (&[], bytes);
    }
    match bytes.windows(5).skip(3).position(|w| w == b"\n---\n") {
        Some(at) => bytes.split_at(at + 3 + 5),
        None => (&[], bytes),
    }
}

/// Line-wise union of two edits of `base`; files are append-mostly logs, so this loses the least.
fn union(dir: &Path, base: &[u8], mine: &[u8], other: &[u8]) -> Result<Vec<u8>, String> {
    let write = |name: &str, bytes: &[u8]| -> Result<PathBuf, String> {
        let file = dir.join(name);
        fs::write(&file, bytes).map_err(|e| format!("amh: merge: {e}"))?;
        Ok(file)
    };
    let (m, b, o) = (write("m", mine)?, write("b", base)?, write("o", other)?);
    let merged = Command::new("git")
        .args(["merge-file", "-p", "--union"])
        .args([&m, &b, &o])
        .output()
        .map_err(|e| format!("amh: git merge-file: {e}"))?;
    if merged.status.code().is_none_or(|code| code > 127) {
        return Err("amh: git merge-file failed".to_owned());
    }
    Ok(merged.stdout)
}

/// Top-level `key: value` fields of a frontmatter, each with its continuation lines, in order; the `---` lines are dropped.
fn fields(front: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(front);
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines().filter(|l| *l != "---") {
        match line.split_once(':') {
            Some((key, _)) if !line.starts_with([' ', '-']) => {
                out.push((key.to_owned(), format!("{line}\n")))
            }
            _ => match out.last_mut() {
                Some((_, value)) => value.push_str(&format!("{line}\n")),
                None => out.push((String::new(), format!("{line}\n"))),
            },
        }
    }
    out
}

/// The JSON array inside a `request_records: '...'` field, keyed by request id.
fn records(field: &str) -> Option<Vec<(String, serde_json::Value)>> {
    let quoted = field.trim_end().split_once(": ")?.1;
    let inner = quoted
        .strip_prefix('\'')?
        .strip_suffix('\'')?
        .replace("''", "'");
    let list: Vec<serde_json::Value> = serde_json::from_str(&inner).ok()?;
    list.into_iter()
        .map(|r| Some((r.get("id")?.as_str()?.to_owned(), r)))
        .collect()
}

/// Three-way merge of request records by id: a record changed on one side takes that change; changed on both, a resolved one wins, else the local one.
fn merge_records(base: &str, mine: &str, other: &str, base_body: &str, body: &str) -> Option<String> {
    let (b, m, o) = (
        records(base).unwrap_or_default(),
        records(mine)?,
        records(other)?,
    );
    let find = |list: &[(String, serde_json::Value)], id: &str| {
        list.iter().find(|(k, _)| k == id).map(|(_, v)| v.clone())
    };
    let mut ids: Vec<String> = m.iter().map(|(k, _)| k.clone()).collect();
    ids.extend(
        o.iter()
            .map(|(k, _)| k.clone())
            .filter(|k| find(&m, k).is_none()),
    );
    let mut out = Vec::new();
    for id in ids {
        let (bv, mv, ov) = (find(&b, &id), find(&m, &id), find(&o, &id));
        let pick = match (mv, ov) {
            (Some(mv), Some(ov)) if bv.as_ref() == Some(&mv) => Some(ov),
            (Some(mv), Some(ov)) if bv.as_ref() == Some(&ov) || mv == ov => Some(mv),
            (Some(mv), Some(ov)) => Some(
                if mv["resolved_at"].is_null() && !ov["resolved_at"].is_null() {
                    ov
                } else {
                    mv
                },
            ),
            // Gone on one side: dropped only if the log records its removal, since a machine that never loaded the record also lacks it.
            (Some(v), None) | (None, Some(v)) => {
                let text = v["text"].as_str().unwrap_or_default();
                {
                    // 🤖 mac_main_manager.md: a Mac merge dropped human.md#97 because an older item with the same text had been removed long before; only a removal line this merge adds counts.
                    let gone = |end: &str| {
                        let line = format!("removed open item: {text}{end}");
                        body.matches(&line).count() > base_body.matches(&line).count()
                    };
                    (text.is_empty() || !(gone(")") || gone("; evidence:"))).then_some(v)
                }
            }
            (None, None) => None,
        };
        out.extend(pick);
    }
    let json = serde_json::to_string(&out).ok()?.replace('\'', "''");
    Some(format!("request_records: '{json}'\n"))
}

/// Three-way merge of a list field's `- item` lines, item by item like `merge_records`: an item either side has stays, unless this merge logs its removal (`removed open item: TEXT`); a side that lost it without such a line, e.g. a machine whose database never held it, drops nothing.
fn merge_list(key: &str, mine: &str, other: &str, base_body: &str, body: &str) -> String {
    let items = |v: &str| v.lines().skip(1).map(str::to_owned).collect::<Vec<_>>();
    let (m, o) = (items(mine), items(other));
    // The item's text from its YAML line: `  - 'it''s'` or `  - plain`.
    let text = |line: &str| {
        let raw = line.trim_start().trim_start_matches("- ");
        match raw.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
            Some(inner) => inner.replace("''", "'"),
            None => raw.trim_matches('"').to_owned(),
        }
    };
    let removed = |line: &str| {
        let t = text(line);
        [")", "; evidence:"].iter().any(|end| {
            let mark = format!("removed open item: {t}{end}");
            body.matches(&mark).count() > base_body.matches(&mark).count()
        })
    };
    let mut out = format!("{key}:\n");
    for line in m.iter().filter(|l| o.contains(l) || !removed(l)) {
        out.push_str(&format!("{line}\n"));
    }
    for line in o.iter().filter(|l| !m.contains(l) && !removed(l)) {
        out.push_str(&format!("{line}\n"));
    }
    out
}

/// Field-by-field three-way merge of frontmatters, so both machines' changes survive.
fn merge_frontmatter(
    path: &str,
    base: &[u8],
    mine: &[u8],
    other: &[u8],
    base_body: &str,
    body: &str,
    notes: &mut Vec<String>,
) -> Vec<u8> {
    if mine == base || mine.is_empty() {
        return other.to_vec();
    }
    if other == base || other.is_empty() || mine == other {
        return mine.to_vec();
    }
    let (b, m, o) = (fields(base), fields(mine), fields(other));
    let get = |list: &[(String, String)], key: &str| {
        list.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    };
    let mut keys: Vec<String> = m.iter().map(|(k, _)| k.clone()).collect();
    keys.extend(
        o.iter()
            .map(|(k, _)| k.clone())
            .filter(|k| get(&m, k).is_none()),
    );
    let mut out = String::from("---\n");
    for key in keys {
        let (bv, mv, ov) = (get(&b, &key), get(&m, &key), get(&o, &key));
        let value = match (mv, ov) {
            (Some(mv), Some(ov)) if mv == ov || bv.as_ref() == Some(&ov) => Some(mv),
            (Some(mv), Some(ov)) if bv.as_ref() == Some(&mv) => Some(ov),
            (Some(mv), Some(ov)) => Some(if key == "request_records" {
                merge_records(bv.as_deref().unwrap_or(""), &mv, &ov, base_body, body).unwrap_or_else(|| {
                    notes.push(format!(
                        "{path}: unreadable request_records; kept the local ones"
                    ));
                    mv
                })
            } else if key == "request_next" {
                let n = |v: &str| {
                    v.split_once(": ")
                        .and_then(|(_, n)| n.trim().parse::<u64>().ok())
                        .unwrap_or(0)
                };
                format!("request_next: {}\n", n(&mv).max(n(&ov)))
            } else if [&mv, &ov].iter().all(|v| {
                let head = v.lines().next().unwrap_or_default();
                head == format!("{key}:") || head == format!("{key}: []")
            }) {
                // 🤖 oak_main_manager: "pending_task_items should merge by item, like request_records"; an empty list is written `key: []`, which has no items to merge.
                merge_list(&key, &mv, &ov, base_body, body)
            } else {
                notes.push(format!(
                    "{path}: both sides changed {key}; kept the local value, origin's was dropped"
                ));
                mv
            }),
            (Some(v), None) | (None, Some(v)) => (bv.as_ref() != Some(&v)).then_some(v),
            (None, None) => None,
        };
        out.push_str(&value.unwrap_or_default());
    }
    out.push_str("---\n");
    out.into_bytes()
}

/// Merge two edits of a file: the body by union; the frontmatter, which a union would corrupt with duplicate keys, from the local side when both changed it.
fn merge_file(
    dir: &Path,
    path: &str,
    base: &[u8],
    mine: &[u8],
    other: &[u8],
    notes: &mut Vec<String>,
) -> Result<Vec<u8>, String> {
    let ((bf, bb), (mf, mb), (of, ob)) = (
        split_frontmatter(base),
        split_frontmatter(mine),
        split_frontmatter(other),
    );
    if mf.is_empty() && of.is_empty() {
        return union(dir, base, mine, other);
    }
    let body = dedupe_removals(&String::from_utf8_lossy(&union(dir, bb, mb, ob)?)).into_bytes();
    let base_body = dedupe_removals(&String::from_utf8_lossy(bb));
    // Another machine's task: its frontmatter is that machine's to write, so origin's wins.
    let elsewhere = [mf, of].iter().any(|front| machine_of(&String::from_utf8_lossy(front)).is_some_and(foreign));
    let mut merged = match elsewhere && !of.is_empty() {
        true => of.to_vec(),
        false => merge_frontmatter(path, bf, mf, of, &base_body, &String::from_utf8_lossy(&body), notes),
    };
    merged.extend(body);
    Ok(merged)
}

/// The body with each `(removed open item: ...)` note kept once, at its first place.
// 🤖 human.md reached 6.3 MB, over the commit limit: each union merge of two machines' bodies repeated the removal notes (24,952 notes, 598 distinct).
pub fn dedupe_removals(body: &str) -> String {
    const MARK: &str = "(removed open item: ";
    let Some(first) = body.find(MARK) else {
        return body.to_owned();
    };
    let mut out = body[..first].to_owned();
    let mut seen = std::collections::BTreeSet::new();
    let rest = &body[first..];
    let starts: Vec<usize> = rest.match_indices(MARK).map(|(at, _)| at).collect();
    for (i, &at) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(rest.len());
        let entry = rest[at..end].trim();
        if seen.insert(entry.to_owned()) {
            out.push_str(entry);
            out.push_str("\n\n");
        }
    }
    out
}

/// Where `commit` keeps the task file `path` of the root after it was filed under a month folder.
fn filed_path(shared: &Repo, commit: &str, path: &str) -> Option<String> {
    if path.contains('/') {
        return None;
    }
    let tops = shared.text(&["ls-tree", "--name-only", commit]).ok()?;
    tops.lines()
        .filter(|top| top.len() == 6 && top.bytes().all(|b| b.is_ascii_digit()))
        .map(|top| format!("{top}/{path}"))
        .find(|candidate| {
            shared
                .succeeds(&["cat-file", "-e", &format!("{commit}:{candidate}")])
                .unwrap_or(false)
        })
}

/// A merge commit of `ours` and `theirs` made in a temporary index.
///
/// An edit on one side of a file the other side filed under a month folder is applied to the filed copy, not the root.
fn merge(
    shared: &Repo,
    ours: &str,
    theirs: &str,
    notes: &mut Vec<String>,
) -> Result<String, String> {
    let base = shared.text(&["merge-base", ours, theirs]).ok();
    let scratch = tempdir(shared)?;
    let temp = shared.with_index(scratch.join("merge.index"));
    let mut args = vec!["read-tree", "-m", "--aggressive"];
    let empty;
    match &base {
        Some(base) => args.push(base),
        None => {
            empty = shared.text(&["hash-object", "-t", "tree", "/dev/null"])?;
            args.push(&empty);
        }
    }
    args.extend([ours, theirs]);
    temp.out(&args, None)?;
    let mut stages: BTreeMap<String, [Option<(String, String)>; 3]> = BTreeMap::new();
    for (mode, sha, stage, path) in index_entries(&temp.out(&["ls-files", "-u", "-z"], None)?) {
        stages.entry(path).or_default()[usize::from(stage) - 1] = Some((mode, sha));
    }
    let blob = |entry: &Option<(String, String)>| -> Result<Vec<u8>, String> {
        match entry {
            Some((_, sha)) => shared.out(&["cat-file", "blob", sha], None),
            None => Ok(Vec::new()),
        }
    };
    let store = |bytes: &[u8]| -> Result<String, String> {
        Ok(
            String::from_utf8_lossy(&shared.out(&["hash-object", "-w", "--stdin"], Some(bytes))?)
                .trim()
                .to_owned(),
        )
    };
    for (path, [base, mine, other]) in stages {
        let moved = match (&mine, &other, &base) {
            (None, Some(_), Some(_)) => filed_path(shared, ours, &path).map(|at| (at, true)),
            (Some(_), None, Some(_)) => filed_path(shared, theirs, &path).map(|at| (at, false)),
            _ => None,
        };
        let (target, chosen) = match (mine, other, moved) {
            (mine, other, Some((at, we_moved))) => {
                let side = if we_moved { ours } else { theirs };
                let filed = Some((
                    "100644".to_owned(),
                    shared.text(&["rev-parse", &format!("{side}:{at}")])?,
                ));
                let (m, o) = if we_moved {
                    (filed, other)
                } else {
                    (mine, filed)
                };
                let merged = merge_file(
                    &scratch,
                    &path,
                    &blob(&base)?,
                    &blob(&m)?,
                    &blob(&o)?,
                    notes,
                )?;
                temp.out(&["update-index", "--force-remove", &path], None)?;
                (at, Some(("100644".to_owned(), store(&merged)?)))
            }
            (Some(mine), Some(other), None) => {
                let merged = merge_file(
                    &scratch,
                    &path,
                    &blob(&base)?,
                    &blob(&Some(mine.clone()))?,
                    &blob(&Some(other))?,
                    notes,
                )?;
                (path, Some((mine.0, store(&merged)?)))
            }
            // Deleted on one side, edited on the other: keep the edit.
            (one, other, None) => (path, one.or(other)),
        };
        if let Some((mode, sha)) = chosen {
            temp.out(
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("{mode},{sha},{target}"),
                ],
                None,
            )?;
        }
    }
    let tree = temp.text(&["write-tree"])?;
    let merged = shared.text(&[
        "commit-tree",
        &tree,
        "-p",
        ours,
        "-p",
        theirs,
        "-m",
        "docs: merge origin work logs",
    ]);
    let _ = fs::remove_dir_all(&scratch);
    merged
}

fn tempdir(shared: &Repo) -> Result<PathBuf, String> {
    let git_dir = PathBuf::from(shared.text(&["rev-parse", "--absolute-git-dir"])?);
    let dir = git_dir.join(format!("amh-scratch-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| format!("amh: merge: {e}"))?;
    Ok(dir)
}

/// Bring the shared index, and with `worktree` the files, from commit `from` to commit `to`, per changed path.
///
/// A path is only moved when the worktree or index still holds what `from` had, so uncommitted edits stay as edits against `to`.
/// A worktree file that has local edits gets `from`->`to` merged into it, keeping both.
fn sync_local(
    shared: &Repo,
    from: &str,
    to: &str,
    mut worktree: Option<&mut Vec<String>>,
) -> Result<(), String> {
    let diff = shared.out(
        &["diff-tree", "-r", "-z", "--no-renames", "--raw", from, to],
        None,
    )?;
    let fields = nul_list(&diff);
    let mut changes = Vec::new();
    for pair in fields.chunks(2) {
        let [meta, path] = pair else { continue };
        let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        if let [old_mode, new_mode, old_sha, new_sha, _] = parts[..] {
            changes.push((
                path.clone(),
                (old_mode.to_owned(), old_sha.to_owned()),
                (new_mode.to_owned(), new_sha.to_owned()),
            ));
        }
    }
    let zero = "0".repeat(40);
    let mut info = Vec::new();
    let current: BTreeMap<String, String> =
        index_entries(&shared.out(&["ls-files", "-s", "-z", "--"], None)?)
            .into_iter()
            .filter(|(_, _, stage, _)| *stage == 0)
            .map(|(_, sha, _, path)| (path, sha))
            .collect();
    for (path, old, new) in &changes {
        let held = current.get(path).map_or(zero.as_str(), String::as_str);
        if held == old.1 {
            let mode = if new.0 == "000000" {
                "0"
            } else {
                new.0.as_str()
            };
            info.extend_from_slice(format!("{mode} {}\t{path}\0", new.1).as_bytes());
        }
        if let Some(notes) = worktree.as_deref_mut() {
            sync_file(shared, path, &old.1, &new.1, notes)?;
        }
    }
    if !info.is_empty() {
        shared.out(&["update-index", "-z", "--index-info"], Some(&info))?;
    }
    Ok(())
}

/// Apply `old`->`new` to one worktree file: replace it when untouched, else merge, else leave it.
///
/// The file is read again right before it is replaced; if someone wrote to it meanwhile, the work is redone on the new content.
fn sync_file(
    shared: &Repo,
    path: &str,
    old: &str,
    new: &str,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    let file = shared.root.join(path);
    let missing = |sha: &str| sha.chars().all(|c| c == '0');
    let blob = |sha: &str| -> Result<Vec<u8>, String> {
        if missing(sha) {
            Ok(Vec::new())
        } else {
            shared.out(&["cat-file", "blob", sha], None)
        }
    };
    let (old_bytes, new_bytes) = (blob(old)?, blob(new)?);
    for _ in 0..SYNC_TRIES {
        let have = fs::read(&file).ok();
        let result = match &have {
            None if missing(old) => Some(new_bytes.clone()),
            None => return Ok(()),
            Some(have) if *have == new_bytes && !missing(new) => return Ok(()),
            Some(have) if *have == old_bytes => {
                if missing(new) {
                    if fs::read(&file).ok() == have.clone().into() {
                        let _ = fs::remove_file(&file);
                    }
                    return Ok(());
                }
                Some(new_bytes.clone())
            }
            Some(_) if missing(new) => return Ok(()),
            Some(have) => {
                let dir = tempdir(shared)?;
                let merged = merge_file(&dir, path, &old_bytes, have, &new_bytes, notes);
                let _ = fs::remove_dir_all(&dir);
                Some(merged?)
            }
        };
        let Some(bytes) = result else { return Ok(()) };
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("amh: {e}"))?;
        }
        let temp = file.with_file_name(format!(
            ".{}.amh-tmp",
            file.file_name().unwrap_or_default().to_string_lossy()
        ));
        fs::write(&temp, bytes).map_err(|e| format!("amh: {e}"))?;
        if fs::read(&file).ok() == have {
            return fs::rename(&temp, &file).map_err(|e| format!("amh: {e}"));
        }
        let _ = fs::remove_file(&temp);
    }
    notes.push(format!(
        "{path}: kept changing while syncing; left as it was, shows as a local edit"
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn put(dir: &Path, name: &str, text: &str) {
        fs::write(dir.join(name), text).unwrap();
    }

    /// An origin plus two clones, `a` (the amh worktree) and `b` (another machine), on `main`.
    fn setup(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let top = std::env::temp_dir().join(format!("amh-history-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(&top).unwrap();
        let origin = top.join("origin.git");
        sh(&top, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        let (a, b) = (top.join("a"), top.join("b"));
        sh(&top, &["clone", "-q", origin.to_str().unwrap(), "a"]);
        sh(&a, &["config", "user.name", "T"]);
        sh(&a, &["config", "user.email", "t@example.invalid"]);
        put(&a, ".gitignore", "amh_views/\nskip.md\n");
        put(&a, "t.md", "one\ntwo\nthree\n");
        put(&a, "code.txt", "x\n");
        sh(&a, &["add", "."]);
        sh(&a, &["commit", "-qm", "init"]);
        sh(&a, &["push", "-q", "origin", "main"]);
        sh(&top, &["clone", "-q", origin.to_str().unwrap(), "b"]);
        sh(&b, &["config", "user.name", "T"]);
        sh(&b, &["config", "user.email", "t@example.invalid"]);
        (top, origin, a, b)
    }

    #[test]
    fn commits_only_small_tracked_or_new_markdown_and_pushes() {
        let (top, origin, a, _b) = setup("commit");
        put(&a, "t.md", "one\ntwo\nthree\nfour\n");
        put(&a, "new.md", "new\n");
        put(&a, "skip.md", "ignored\n");
        fs::create_dir_all(a.join("amh_views")).unwrap();
        put(&a, "amh_views/events.md", "generated\n");
        put(&a, "code.txt", "edited\n");
        sh(&a, &["add", "code.txt"]);
        fs::write(a.join("huge.md"), vec![b'x'; (MAX_BYTES + 1) as usize]).unwrap();
        let out = commit_and_push(&a, || Ok(())).unwrap();
        assert!(out.committed && out.pushed);
        assert_eq!(out.oversize, vec![("huge.md".to_owned(), MAX_BYTES + 1)]);
        let files = sh(&origin, &["ls-tree", "-r", "--name-only", "main"]);
        assert_eq!(
            files.lines().collect::<Vec<_>>(),
            [".gitignore", "code.txt", "new.md", "t.md"]
        );
        assert_eq!(sh(&origin, &["show", "main:code.txt"]), "x");
        assert_eq!(
            sh(&a, &["diff", "--cached", "--name-only"]),
            "code.txt",
            "shared index keeps others' staging"
        );
        assert_eq!(
            sh(&a, &["rev-parse", "HEAD"]),
            sh(&origin, &["rev-parse", "main"])
        );
        assert_eq!(sh(&a, &["status", "--porcelain", "-uno"]), "M  code.txt");
        assert!(!commit_and_push(&a, || Ok(())).unwrap().committed);
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn a_file_removed_from_the_index_stays_out() {
        let (top, origin, a, _b) = setup("rm");
        sh(&a, &["rm", "-q", "--cached", "t.md"]);
        put(&a, "t.md", "changed\n");
        commit_and_push(&a, || Ok(())).unwrap();
        assert!(
            sh(&origin, &["ls-tree", "-r", "--name-only", "main"]).contains("t.md"),
            "history keeps the file"
        );
        assert_eq!(sh(&a, &["status", "--porcelain", "-uno"]), "D  t.md");
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn merges_origin_without_touching_local_edits() {
        let (top, origin, a, b) = setup("merge");
        put(&b, "other.md", "from b\n");
        put(&b, "t.md", "one\ntwo\nthree\nfrom b\n");
        sh(&b, &["add", "."]);
        sh(&b, &["commit", "-qm", "b"]);
        sh(&b, &["push", "-q", "origin", "main"]);
        // a: its own committed append, plus an uncommitted code edit and an uncommitted edit of a file b changed.
        put(&a, "t.md", "one\ntwo\nthree\nfrom a\n");
        put(&a, "code.txt", "local edit\n");
        let out = commit_and_push(&a, || Ok(())).unwrap();
        assert!(out.pushed);
        let merged = sh(&origin, &["show", "main:t.md"]);
        assert!(
            merged.contains("from a") && merged.contains("from b"),
            "{merged}"
        );
        assert_eq!(fs::read_to_string(a.join("other.md")).unwrap(), "from b\n");
        assert_eq!(
            fs::read_to_string(a.join("t.md")).unwrap(),
            format!("{merged}\n")
        );
        assert_eq!(
            fs::read_to_string(a.join("code.txt")).unwrap(),
            "local edit\n"
        );
        assert_eq!(
            sh(&a, &["status", "--porcelain"]),
            "M code.txt",
            "only the local edit shows as a change"
        );
        assert_eq!(
            sh(&a, &["rev-parse", "HEAD"]),
            sh(&origin, &["rev-parse", "main"])
        );
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn fast_forwards_over_origin_and_keeps_uncommitted_edits_of_the_same_file() {
        let (top, origin, a, b) = setup("ff");
        put(&b, "t.md", "one\ntwo\nthree\nfrom b\n");
        sh(&b, &["commit", "-qam", "b"]);
        sh(&b, &["push", "-q", "origin", "main"]);
        // a's own file `new.md` is uncommitted-and-committed by amh; t.md is edited locally at its top.
        put(&a, "t.md", "zero\none\ntwo\nthree\n");
        let out = commit_and_push(&a, || Ok(())).unwrap();
        assert!(out.pushed);
        assert_eq!(
            fs::read_to_string(a.join("t.md")).unwrap().lines().count(),
            5
        );
        assert_eq!(
            sh(&a, &["rev-parse", "HEAD"]),
            sh(&origin, &["rev-parse", "main"])
        );
        assert_eq!(
            sh(&a, &["diff", "--stat"]),
            "",
            "worktree equals the commit, nothing looks reverted"
        );
        fs::remove_dir_all(top).unwrap();
    }

    const FM: &str = "---\nstatus: running\nrunat: x\n---\n\nbody\n";

    #[test]
    fn frontmatter_conflict_keeps_the_local_side_and_reports() {
        let (top, origin, a, b) = setup("fm");
        put(&a, "f.md", FM);
        sh(&a, &["add", "f.md"]);
        sh(&a, &["commit", "-qm", "f"]);
        sh(&a, &["push", "-q", "origin", "main"]);
        sh(&b, &["pull", "-q"]);
        put(&b, "f.md", &FM.replace("running", "blocked"));
        sh(&b, &["commit", "-qam", "b"]);
        sh(&b, &["push", "-q", "origin", "main"]);
        put(
            &a,
            "f.md",
            &FM.replace("running", "done")
                .replace("body\n", "body\nmore\n"),
        );
        let out = commit_and_push(&a, || Ok(())).unwrap();
        let merged = sh(&origin, &["show", "main:f.md"]);
        assert_eq!(merged.matches("status:").count(), 1, "{merged}");
        assert!(merged.contains("status: done") && merged.contains("more"));
        assert!(
            out.notes.iter().any(|n| n.contains("f.md")),
            "{:?}",
            out.notes
        );
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn an_edit_of_a_task_that_the_other_side_filed_lands_in_the_month_folder() {
        let (top, origin, a, b) = setup("moved");
        // a files t.md under 202611; b appends to it at the root.
        fs::create_dir(a.join("202611")).unwrap();
        sh(&a, &["mv", "t.md", "202611/t.md"]);
        put(&b, "t.md", "one\ntwo\nthree\nfrom b\n");
        sh(&b, &["commit", "-qam", "b"]);
        sh(&b, &["push", "-q", "origin", "main"]);
        commit_and_push(&a, || Ok(())).unwrap();
        let files = sh(&origin, &["ls-tree", "-r", "--name-only", "main"]);
        assert!(
            files.contains("202611/t.md") && !files.lines().any(|l| l == "t.md"),
            "{files}"
        );
        assert!(sh(&origin, &["show", "main:202611/t.md"]).contains("from b"));
        assert!(!a.join("t.md").exists());
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn tracked_files_matching_gitignore_are_still_committed() {
        let (top, origin, a, _b) = setup("tracked-ignored");
        put(&a, "skip.md", "v1\n");
        sh(&a, &["add", "-f", "skip.md"]);
        sh(&a, &["commit", "-qm", "force"]);
        put(&a, "skip.md", "v2\n");
        commit_and_push(&a, || Ok(())).unwrap();
        assert_eq!(sh(&origin, &["show", "main:skip.md"]), "v2");
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn an_unreachable_origin_is_not_called_a_rejected_push() {
        let (top, origin, a, _b) = setup("unreachable");
        put(&a, "t.md", "one\ntwo\nthree\nfour\n");
        sh(&a, &["remote", "set-url", "origin", top.join("gone.git").to_str().unwrap()]);
        let error = commit_and_push(&a, || Ok(())).unwrap_err();
        assert!(error.starts_with(UNREACHABLE), "{error}");
        assert!(error.contains("does not appear to be a git repository"), "git's reason is kept: {error}");
        // Back online, the commit made meanwhile goes out.
        sh(&a, &["remote", "set-url", "origin", origin.to_str().unwrap()]);
        assert!(commit_and_push(&a, || Ok(())).unwrap().pushed);
        assert_eq!(sh(&origin, &["show", "main:t.md"]), "one\ntwo\nthree\nfour");
        let _ = fs::remove_dir_all(top);
    }

    #[test]
    fn push_failures_are_told_apart_and_logins_removed() {
        assert!(lost_race(" ! [rejected] main -> main (fetch first)"));
        assert!(!lost_race("ssh: Could not resolve hostname github.com"));
        assert!(!lost_race(" ! [remote rejected] main -> main (pre-receive hook declined)"));
        assert_eq!(without_login("'https://me:tok@en@github.com/x/y.git/':"), "'https://***@github.com/x/y.git/':");
        assert_eq!(without_login("https://github.com/x@y"), "https://github.com/x@y");
    }

    #[test]
    fn a_failing_push_is_an_error() {
        let (top, _origin, a, _b) = setup("fail");
        sh(
            &a,
            &["remote", "set-url", "origin", "/nonexistent/origin.git"],
        );
        put(&a, "t.md", "changed\n");
        let err = commit_and_push(&a, || Ok(())).unwrap_err();
        assert!(err.contains("amh: git"), "{err}");
        assert!(
            sh(&a, &["log", "--oneline"]).contains("record work logs"),
            "commit is kept locally"
        );
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn unborn_branch_gets_a_first_commit() {
        let dir = std::env::temp_dir().join(format!("amh-unborn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().unwrap();
        git(&["init", "-q", "-b", "machine-x"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.join("a.md"), "hi\n").unwrap();
        let out = commit_and_push(&dir, || Ok(()));
        let log = String::from_utf8_lossy(&git(&["log", "--format=%s", "machine-x"]).stdout).into_owned();
        assert!(log.contains("start of this machine"), "{out:?} {log}");
        assert!(String::from_utf8_lossy(&git(&["show", "machine-x:a.md"]).stdout).contains("hi"), "{out:?} {log}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod frontmatter_tests {
    use super::*;

    #[test]
    fn a_task_file_without_a_machine_is_the_main_machines() {
        let task = "---\nstatus: done\nrunat: retired\n---\nbody\n";
        assert!(theirs(task, true) && !theirs(task, false));
        assert!(!theirs("# A report\nstatus: x\nrunat: y\n", true));
    }


    fn rec(id: &str, resolved: bool) -> String {
        let r = if resolved { "\"x\"" } else { "null" };
        format!("{{\"id\":\"{id}\",\"resolved_at\":{r},\"text\":\"it''s {id}\"}}")
    }

    fn doc(status: &str, next: u32, recs: &[String], items: &[&str]) -> String {
        let mut s = format!(
            "---\nstatus: {status}\nrequest_next: {next}\nrequest_records: '[{}]'\npending_task_items:\n",
            recs.join(",")
        );
        for i in items {
            s.push_str(&format!("  - '{i}'\n"));
        }
        s + "---\nbody\n"
    }

    /// Both machines' new records survive; a record dropped on one side stays unless the log says it was removed.
    #[test]
    fn both_sides_keep_their_records() {
        let (r1, r4, r5) = (rec("t#1", false), rec("t#4", false), rec("t#5", false));
        let base = doc(
            "running",
            2,
            &[r1.clone(), r4.clone(), r5.clone()],
            &["one"],
        );
        let mine = doc(
            "running",
            3,
            &[rec("t#1", true), rec("t#2", false)],
            &["two"],
        );
        let other = doc(
            "blocked",
            4,
            &[r1, rec("t#3", false), r4, r5],
            &["one", "three"],
        );
        let mut notes = Vec::new();
        let front = |d: &String| split_frontmatter(d.as_bytes()).0.to_vec();
        let got = merge_frontmatter(
            "t.md",
            &front(&base),
            &front(&mine),
            &front(&other),
            "",
            "(removed open item: it's t#4)\n(removed open item: one; evidence: done)\n",
            &mut notes,
        );
        let want = doc(
            "blocked",
            4,
            &[
                rec("t#1", true),
                rec("t#2", false),
                rec("t#3", false),
                rec("t#5", false),
            ],
            &["two", "three"],
        );
        assert_eq!(
            String::from_utf8(got).unwrap(),
            want.trim_end_matches("body\n")
        );
        assert!(notes.is_empty(), "{notes:?}");
    }

    /// A machine that exports an empty list drops no record whose text matches a removal logged before this merge (human.md#97, Dec 13).
    #[test]
    fn an_old_removal_line_with_the_same_text_drops_nothing() {
        let r4 = rec("t#4", false);
        let base = doc("running", 5, &[r4.clone()], &[]);
        let mine = doc("running", 1, &[], &[]);
        let other = doc("running", 6, &[r4.clone(), rec("t#5", false)], &[]);
        let front = |d: &String| split_frontmatter(d.as_bytes()).0.to_vec();
        let old = "(removed open item: it's t#4)\n";
        let mut notes = Vec::new();
        let got = merge_frontmatter("t.md", &front(&base), &front(&mine), &front(&other), old, old, &mut notes);
        assert!(String::from_utf8(got).unwrap().contains("t#4"));
        let mut notes = Vec::new();
        let got = merge_frontmatter("t.md", &front(&base), &front(&mine), &front(&other), "", old, &mut notes);
        assert!(!String::from_utf8(got).unwrap().contains("\"id\":\"t#4\""));
    }

    /// An item one side lacks stays unless this merge logs its removal: the Mac exported `pending_task_items: []` on Dec 13.
    #[test]
    fn a_side_with_an_empty_list_drops_no_item() {
        let base = doc("running", 1, &[], &["a", "b"]);
        let mine = doc("running", 1, &[], &["a", "b", "c"]);
        let other = "---\nstatus: running\nrequest_next: 1\nrequest_records: '[]'\npending_task_items: []\n---\nbody\n".to_owned();
        let front = |d: &String| split_frontmatter(d.as_bytes()).0.to_vec();
        let mut notes = Vec::new();
        let got = merge_frontmatter("t.md", &front(&base), &front(&mine), &front(&other), "", "(removed open item: b; evidence: x)\n", &mut notes);
        let got = String::from_utf8(got).unwrap();
        assert!(got.contains("  - 'a'\n") && got.contains("  - 'c'\n") && !got.contains("'b'"), "{got}");
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    #[ignore]
    fn real_files() {
        let read = |k: &str| fs::read(std::env::var(k).unwrap()).unwrap();
        let (b, m, o) = (read("FM_B"), read("FM_M"), read("FM_O"));
        let mut notes = Vec::new();
        let got = merge_frontmatter(
            "x",
            split_frontmatter(&b).0,
            split_frontmatter(&m).0,
            split_frontmatter(&o).0,
            &String::from_utf8_lossy(split_frontmatter(&b).1),
            &String::from_utf8_lossy(&[split_frontmatter(&m).1, split_frontmatter(&o).1].concat()),
            &mut notes,
        );
        fs::write(std::env::var("FM_OUT").unwrap(), got).unwrap();
        eprintln!("{notes:?}");
    }

    #[test]
    fn repeated_removal_notes_are_kept_once() {
        let body = "intro\n\n(removed open item: a; evidence: x)\n\n(removed open item: b)\n(removed open item: a; evidence: x)\n\n";
        assert_eq!(
            super::dedupe_removals(body),
            "intro\n\n(removed open item: a; evidence: x)\n\n(removed open item: b)\n\n"
        );
        assert_eq!(super::dedupe_removals("no notes\n"), "no notes\n");
    }

}
