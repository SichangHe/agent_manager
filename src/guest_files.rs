//! Downloading the files a guest linked in a Zulip post into that guest's work directory, in ordered batches.
// The main manager (#113): "Provide supported AMH download ... Verify caller, guest, original topic and actual guest-owned attachments against trusted metadata,
// no arbitrary URLs or forwarding credentials on redirects. Bound downloads, prevent traversal, symlinks and overwrites. Keep credentials internal."
// guest_g8556.md (via the main manager): "retrieval support ordered batches, with no per-message count cap and no overwrite of files with the same name."

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Links fetched per run at most (`--count`, default 50 in the CLI).
pub const MAX_BATCH: usize = 100;
/// Bytes per file and per run.
pub const MAX_FILE: u64 = 50 << 20;
pub const MAX_RUN: u64 = 500 << 20;

/// The upload paths a post links to, in order: `REALM/RANDOM/NAME` after `](/user_uploads/`, nothing else (no other site, no `..`).
pub fn links(content: &str) -> Vec<String> {
    content
        .split("](/user_uploads/")
        .skip(1)
        .filter_map(|piece| piece.split(')').next())
        .filter(|path| valid_path(path))
        .map(str::to_owned)
        .collect()
}

/// The links of a post this guest may download, all or nothing:
/// the sender is one of the guest's own Zulip accounts (`guest.KEY.zulip_senders`), and every link is an upload that account owns
/// (from that account's own `GET /attachments`, `owned`). Anything unverifiable fails closed.
// The main manager (#113): "Require trusted sender and attachment ownership or an equivalent guest-scoped authorization boundary. Fail closed if unverifiable."
pub fn verified_links(sender: Option<u64>, senders: &[u64], links: &[String], owned: Option<&[String]>) -> Result<Vec<String>, String> {
    if senders.is_empty() {
        return Err("the guest's Zulip accounts are not configured (guest.KEY.zulip_senders); nothing is downloaded".to_owned());
    }
    if !sender.is_some_and(|id| senders.contains(&id)) {
        return Err("the post was not sent by the guest's own Zulip account; nothing is downloaded".to_owned());
    }
    let Some(owned) = owned else {
        return Err("the guest's uploads cannot be listed (guest.KEY.fetch_env_file unset), so ownership is unverified; nothing is downloaded".to_owned());
    };
    let owns = |link: &String| owned.iter().any(|path| path == link || percent_decode(path) == percent_decode(link));
    let foreign: Vec<usize> = links.iter().enumerate().filter(|(_, link)| !owns(link)).map(|(index, _)| index).collect();
    if !foreign.is_empty() {
        return Err(format!("links {foreign:?} are not the guest's own uploads; nothing is downloaded"));
    }
    Ok(links.to_vec())
}

/// For links already saved (the manifest's indexes): how many pass `verified_links` link by link, and how many do not; no file is opened.
// The main manager (#113): "verify sender and attachment authorization for existing manifest entries too, without opening document contents or re-downloading. Do not treat a prior save as authorization. Report any unverifiable files by count only."
pub fn audit_saved(dir: &Path, message: &str, sender: Option<u64>, senders: &[u64], links: &[String], owned: Option<&[String]>) -> (usize, usize) {
    let manifest: BTreeMap<usize, String> = fs::read_to_string(dir.join(format!(".amh-guest-files-{message}.json")))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let mut ok = 0;
    for index in manifest.keys() {
        let passes = links.get(*index).is_some_and(|link| verified_links(sender, senders, std::slice::from_ref(link), owned).is_ok());
        if passes {
            ok += 1;
        }
    }
    (ok, manifest.len() - ok)
}

fn valid_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    parts.len() == 3
        && !parts[0].is_empty()
        && parts[0].bytes().all(|b| b.is_ascii_digit())
        && !parts[1].is_empty()
        && parts[1].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !parts[2].is_empty()
        && parts[2] != "."
        && parts[2] != ".."
        && !parts[2].contains(['\\', '?', '#'])
}

/// A safe local file name from the link's last segment: percent-decoded, no path separators, no leading dot, no control characters.
pub fn local_name(path: &str) -> String {
    let raw = path.rsplit('/').next().unwrap_or_default();
    let decoded = percent_decode(raw);
    let mut name: String = decoded
        .chars()
        .map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c })
        .collect();
    while name.starts_with('.') {
        name.replace_range(0..1, "_");
    }
    if name.is_empty() {
        name = "file".to_owned();
    }
    name
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
            && let Ok(byte) = u8::from_str_radix(&text[i + 1..i + 3], 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `name`, or `stem (2).ext`, `stem (3).ext`, ... : the first that `taken` does not hold.
pub fn free_name(name: &str, taken: &dyn Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_owned();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(at) if at > 0 => (&name[..at], &name[at..]),
        _ => (name, ""),
    };
    (2..).map(|n| format!("{stem} ({n}){ext}")).find(|candidate| !taken(candidate)).unwrap_or_default()
}

/// What one run did: files saved (index, name), links already saved earlier, and the index to continue from (`None`: all done).
#[derive(Debug, Default)]
pub struct Outcome {
    pub saved: Vec<(usize, String)>,
    pub skipped: usize,
    pub next: Option<usize>,
    pub total: usize,
}

/// Save links `from..from+count` of `all` into `dir`, which already passed the scope checks.
/// The manifest `dir/.amh-guest-files-MESSAGE.json` maps each link's index to the file it was saved as, so a rerun skips what is done and never saves a link twice.
/// A name already used in `dir` gets ` (2)`, ` (3)`, ...; files are created with `create_new`, so nothing is overwritten.
pub fn save_batch(
    dir: &Path,
    message: &str,
    all: &[String],
    from: usize,
    count: usize,
    fetch: &mut dyn FnMut(&str, u64) -> Result<Vec<u8>, String>,
) -> Result<Outcome, String> {
    let count = count.clamp(1, MAX_BATCH);
    let manifest_path = dir.join(format!(".amh-guest-files-{message}.json"));
    let mut manifest: BTreeMap<usize, String> = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let mut outcome = Outcome { total: all.len(), ..Outcome::default() };
    let mut used = 0u64;
    let end = (from + count).min(all.len());
    for (index, path) in all.iter().enumerate().take(end).skip(from) {
        if manifest.get(&index).is_some_and(|name| dir.join(name).is_file()) {
            outcome.skipped += 1;
            continue;
        }
        let bytes = fetch(path, MAX_FILE.min(MAX_RUN - used))?;
        used += bytes.len() as u64;
        let name = free_name(&local_name(path), &|candidate| {
            fs::symlink_metadata(dir.join(candidate)).is_ok()
        });
        let target = dir.join(&name);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|error| format!("cannot create {}: {error}", target.display()))?;
        file.write_all(&bytes).map_err(|error| format!("cannot write {}: {error}", target.display()))?;
        manifest.insert(index, name.clone());
        fs::write(&manifest_path, serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?)
            .map_err(|error| format!("cannot write the manifest: {error}"))?;
        outcome.saved.push((index, name));
        if used >= MAX_RUN {
            outcome.next = Some(index + 1).filter(|next| *next < all.len());
            return Ok(outcome);
        }
    }
    outcome.next = Some(end).filter(|next| *next < all.len());
    Ok(outcome)
}

/// The destination: `dir` inside the guest's work directory, created if missing, not a symlink anywhere below the work directory.
pub fn destination(workdir: &str, dir: &str) -> Result<PathBuf, String> {
    let home = fs::canonicalize(workdir).map_err(|e| format!("the guest's work directory is unusable: {e}"))?;
    let wanted = Path::new(dir);
    let wanted = if wanted.is_absolute() { wanted.to_path_buf() } else { home.join(wanted) };
    if wanted.components().any(|part| matches!(part, std::path::Component::ParentDir)) {
        return Err(format!("{dir}: `..` is not allowed"));
    }
    let relative = wanted
        .strip_prefix(&home)
        .map_err(|_| format!("{dir} is outside the guest's work directory {}", home.display()))?
        .to_path_buf();
    let mut at = home.clone();
    for part in relative.components() {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(format!("{} is a symlink", at.display())),
            Ok(meta) if !meta.is_dir() => return Err(format!("{} is not a directory", at.display())),
            Ok(_) => {}
            Err(_) => fs::create_dir(&at).map_err(|e| format!("cannot create {}: {e}", at.display()))?,
        }
    }
    Ok(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("amh-gf-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap_or_default();
        dir
    }

    #[test]
    fn only_the_guest_s_own_account_and_uploads_pass() {
        let links = vec!["1/A/a.docx".to_owned(), "1/B/%E5%A4%A7.docx".to_owned()];
        let owned = vec!["1/A/a.docx".to_owned(), "1/B/大.docx".to_owned(), "1/C/other.docx".to_owned()];
        assert_eq!(verified_links(Some(7), &[7], &links, Some(&owned)).map(|l| l.len()), Ok(2));
        // other sender, no configured sender, unverifiable ownership: refused
        assert!(verified_links(Some(8), &[7], &links, Some(&owned)).is_err());
        assert!(verified_links(None, &[7], &links, Some(&owned)).is_err());
        assert!(verified_links(Some(7), &[], &links, Some(&owned)).is_err());
        assert!(verified_links(Some(7), &[7], &links, None).is_err());
        // a copied foreign link (someone else's upload) refuses the whole post
        let copied = vec!["1/A/a.docx".to_owned(), "1/Z/steven.docx".to_owned()];
        assert!(verified_links(Some(7), &[7], &copied, Some(&owned)).unwrap_err().contains("[1]"));
    }

    #[test]
    fn saved_files_are_audited_by_count_without_trusting_the_save() -> Result<(), String> {
        let dir = temp("audit");
        let links: Vec<String> = (0..4).map(|i| format!("1/K{i}/f{i}.docx")).collect();
        let mut fetch = |_: &str, _| Ok(vec![1]);
        save_batch(&dir, "m", &links, 0, 3, &mut fetch)?;
        let owned: Vec<String> = links[..2].to_vec();
        assert_eq!(audit_saved(&dir, "m", Some(7), &[7], &links, Some(&owned)), (2, 1));
        assert_eq!(audit_saved(&dir, "m", Some(8), &[7], &links, Some(&owned)), (0, 3));
        assert_eq!(audit_saved(&dir, "m", Some(7), &[7], &links, None), (0, 3));
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn only_upload_paths_are_links() {
        let content = "[a](/user_uploads/1/Ab-_9/a.docx) [x](https://evil/user_uploads/1/A/x) [b](/user_uploads/1/A/../../etc) [c](/user_uploads/x/A/c) [d](/user_uploads/2/B/%E5%A4%A7.docx)";
        assert_eq!(links(content), ["1/Ab-_9/a.docx", "2/B/%E5%A4%A7.docx"]);
        assert_eq!(local_name("2/B/%E5%A4%A7.docx"), "大.docx");
        assert_eq!(local_name("2/B/..hidden"), "_.hidden");
        assert_eq!(local_name("2/B/a%2Fb.docx"), "a_b.docx");
    }

    #[test]
    fn batches_cross_100_keep_order_never_overwrite_and_rerun_cleanly() -> Result<(), String> {
        let dir = temp("batch");
        // 112 links in one post, two pairs sharing a name, plus a file of the same name already there
        let mut all: Vec<String> = (0..112).map(|i| format!("1/K{i}/f{i}.docx")).collect();
        all[5] = "1/Dup1/same.docx".into();
        all[105] = "1/Dup2/same.docx".into();
        fs::write(dir.join("f7.docx"), b"theirs").map_err(|e| e.to_string())?;
        let calls = std::cell::Cell::new(0usize);
        let mut fetch = |path: &str, limit: u64| {
            calls.set(calls.get() + 1);
            assert!(limit > 0);
            Ok(path.as_bytes().to_vec())
        };
        let first = save_batch(&dir, "z1", &all, 0, 1000, &mut fetch)?;
        assert_eq!((first.saved.len(), first.next), (MAX_BATCH, Some(100)));
        let second = save_batch(&dir, "z1", &all, 100, 50, &mut fetch)?;
        assert_eq!((second.saved.len(), second.next, second.total), (12, None, 112));
        // order: indexes ascend across both runs
        let order: Vec<usize> = first.saved.iter().chain(&second.saved).map(|(i, _)| *i).collect();
        assert_eq!(order, (0..112).collect::<Vec<_>>());
        // same names: the second gets " (2)"; the pre-existing f7.docx is untouched
        assert_eq!(second.saved.iter().find(|(i, _)| *i == 105).map(|(_, n)| n.as_str()), Some("same (2).docx"));
        assert_eq!(fs::read(dir.join("f7.docx")).map_err(|e| e.to_string())?, b"theirs");
        assert!(dir.join("f7 (2).docx").is_file());
        // rerun: nothing fetched again, nothing new written
        let before = calls.get();
        let again = save_batch(&dir, "z1", &all, 0, 100, &mut fetch)?;
        assert_eq!((again.saved.len(), again.skipped, calls.get()), (0, 100, before));
        assert_eq!(calls.get(), 112);
        // a second post with a name already used continues the numbering, never overwrites
        let other = save_batch(&dir, "z2", &["1/X/same.docx".to_owned()], 0, 10, &mut fetch)?;
        assert_eq!(other.saved[0].1, "same (3).docx");
        let files = fs::read_dir(&dir).map_err(|e| e.to_string())?.count();
        assert_eq!(files, 112 + 1 + 1 + 2); // links, theirs, z2's file, two manifests
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn a_failed_fetch_stops_the_batch_and_a_rerun_resumes() -> Result<(), String> {
        let dir = temp("fail");
        let all: Vec<String> = (0..5).map(|i| format!("1/K{i}/f{i}.docx")).collect();
        let mut fail_at_3 = |path: &str, _| if path.contains("f3") { Err("network".to_owned()) } else { Ok(vec![1]) };
        assert!(save_batch(&dir, "z", &all, 0, 10, &mut fail_at_3).is_err());
        let mut ok = |_: &str, _| Ok(vec![1]);
        let done = save_batch(&dir, "z", &all, 0, 10, &mut ok)?;
        assert_eq!((done.skipped, done.saved.len(), done.next), (3, 2, None));
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn the_destination_stays_inside_the_work_directory() -> Result<(), String> {
        let home = temp("dest");
        let outside = temp("dest-out");
        let _ = std::os::unix::fs::symlink(&outside, home.join("link"));
        let home_s = home.display().to_string();
        assert!(destination(&home_s, "attachments/书").is_ok());
        assert!(destination(&home_s, "../x").is_err());
        assert!(destination(&home_s, &outside.display().to_string()).is_err());
        assert!(destination(&home_s, "link/sub").is_err());
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&outside);
        Ok(())
    }
}
