//! Downloading the files a guest linked in a Zulip post into that guest's work directory, in ordered batches.
// Caller, guest, topic and the guest's ownership of each attachment are checked against Zulip's own data. No other URL is fetched and no credential
// follows a redirect. Downloads are bounded, with no path traversal, symlinks or overwrites, and keys stay inside amh.
// A post may link any number of files: they are taken in ordered batches, and files with the same name do not overwrite each other.

use crate::shared::{AddAll as _, GatherExt as _};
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
        .gather()
}

/// The links of a post this guest may download, all or nothing:
/// the sender is one of the guest's own Zulip accounts (`guest.KEY.zulip_senders`), and every link is an upload that account owns
/// (from that account's own `GET /attachments`, `owned`). Anything unverifiable fails closed.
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
    let foreign: Vec<usize> = links.iter().enumerate().filter(|(_, link)| !owns(link)).map(|(index, _)| index).gather();
    if !foreign.is_empty() {
        return Err(format!("links {foreign:?} are not the guest's own uploads; nothing is downloaded"));
    }
    Ok(links.to_vec())
}

/// The first line of an ownership attestation in the agents' channel (topic `ATTEST_TOPIC`), followed by its JSON.
pub const ATTEST_MARK: &str = "amh guest attestation\n";
pub const ATTEST_TOPIC: &str = "guest-attest";
/// Characters of links per attestation post, well under Zulip's 10000 per message.
const PART_CHARS: usize = 6000;

/// Ownership of one post's uploads, as the guest's own Zulip account reports it on the machine that holds its key:
/// the machine's bot posts it in the agents' channel, so Zulip, not its text, says which machine it came from.
// Only a result from an authenticated bot counts, bound to the configured guest account, the post ID and each exact upload path;
// nothing the guest supplies, and no match by index alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attestation {
    /// The guest profile key (`guest.KEY`).
    pub guest: String,
    /// The Zulip user whose own `GET /attachments` was read.
    pub account: u64,
    pub message: u64,
    /// The post's sender, stream and topic as that account saw them.
    pub sender: u64,
    pub stream: String,
    pub topic: String,
    /// Each exact upload path in the post's order, and whether `account` owns it.
    pub links: Vec<String>,
    pub owned: Vec<bool>,
}

impl Attestation {
    /// Built where the guest's key is: `post` is that account's `GET messages/ID` message, `uploads` its `GET /attachments` path IDs.
    pub fn of(guest: &str, account: u64, post: &serde_json::Value, uploads: &[String]) -> Result<Self, String> {
        let message = post["id"].as_u64().ok_or("the post has no ID")?;
        let links = links(post["content"].as_str().unwrap_or_default());
        let owned = links
            .iter()
            .map(|link| uploads.iter().any(|path| path == link || percent_decode(path) == percent_decode(link)))
            .gather();
        Ok(Attestation {
            guest: guest.to_owned(),
            account,
            message,
            sender: post["sender_id"].as_u64().ok_or("the post has no sender")?,
            stream: post["display_recipient"].as_str().unwrap_or_default().to_owned(),
            topic: post["subject"].as_str().unwrap_or_default().trim().to_owned(),
            links,
            owned,
        })
    }

    /// The posts that carry it: Zulip takes at most 10000 characters a message, so the links go in parts of at most
    /// `PART_CHARS` characters, each with the whole's `run` (when it was made), `from` (its first link's place) and `total`.
    pub fn texts(&self, run: u64) -> Vec<String> {
        let mut texts = Vec::new();
        let mut from = 0;
        while from < self.links.len() || (from == 0 && texts.is_empty()) {
            let mut to = from;
            let mut size = 0;
            while to < self.links.len() && (to == from || size + self.links[to].len() + 12 <= PART_CHARS) {
                size += self.links[to].len() + 12;
                to += 1;
            }
            let json = serde_json::json!({
                "guest": self.guest, "account": self.account, "message": self.message, "sender": self.sender,
                "stream": self.stream, "topic": self.topic, "run": run, "from": from, "total": self.links.len(),
                "links": self.links[from..to], "owned": self.owned[from..to],
            });
            texts.push(format!("{ATTEST_MARK}{json}"));
            if to == self.links.len() {
                break;
            }
            from = to;
        }
        texts
    }

    /// One part of an attestation: the attestation of its links, and its run, first link's place and total.
    pub fn parse(text: &str) -> Option<(Self, u64, usize, usize)> {
        let json: serde_json::Value = serde_json::from_str(text.strip_prefix(ATTEST_MARK)?.trim()).ok()?;
        let strings = |key: &str| -> Option<Vec<String>> { json[key].as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).gather() };
        let part = Attestation {
            guest: json["guest"].as_str()?.to_owned(),
            account: json["account"].as_u64()?,
            message: json["message"].as_u64()?,
            sender: json["sender"].as_u64()?,
            stream: json["stream"].as_str()?.to_owned(),
            topic: json["topic"].as_str()?.to_owned(),
            links: strings("links")?,
            owned: json["owned"].as_array()?.iter().map(serde_json::Value::as_bool).gather::<Option<_>>()?,
        };
        Some((part, json["run"].as_u64()?, json["from"].as_u64()? as usize, json["total"].as_u64()? as usize))
    }

    /// The whole attestation from the parts of one run (any order), if they agree and cover every link exactly once.
    pub fn assemble(parts: &[(Self, usize, usize)]) -> Option<Self> {
        let (first, _, total) = parts.first()?;
        let mut whole = Attestation { links: vec![String::new(); *total], owned: vec![false; *total], ..first.clone() };
        let mut seen = vec![false; *total];
        for (part, from, part_total) in parts {
            let same = part.guest == first.guest
                && part.account == first.account
                && part.message == first.message
                && part.sender == first.sender
                && part.stream == first.stream
                && part.topic == first.topic;
            if !same || part_total != total || part.links.len() != part.owned.len() || from + part.links.len() > *total {
                return None;
            }
            for (offset, (link, owned)) in part.links.iter().zip(&part.owned).enumerate() {
                if std::mem::replace(&mut seen[from + offset], true) {
                    return None;
                }
                whole.links[from + offset] = link.clone();
                whole.owned[from + offset] = *owned;
            }
        }
        seen.iter().all(|seen| *seen).then_some(whole)
    }
}

/// The upload paths an attestation proves the guest's own account owns, if it is bound to this guest, this post as Zulip
/// has it now (`post`: the main machine's own `GET messages/ID`), and exactly its links in order; otherwise why not. `attester` is the
/// Zulip sender of the attestation post, which must be one of `attesters`.
pub fn attested_uploads(
    attestation: &Attestation,
    attester: Option<u64>,
    attesters: &[u64],
    guest: &str,
    senders: &[u64],
    post: &serde_json::Value,
) -> Result<Vec<String>, String> {
    let wrong = |what: &str| Err(format!("the ownership attestation {what}; nothing is downloaded"));
    if !attester.is_some_and(|id| attesters.contains(&id)) {
        return wrong("was not posted by a configured attesting bot (guest.KEY.attest_bots)");
    }
    if guest.is_empty() || attestation.guest != guest {
        return wrong("is for another guest");
    }
    if !senders.contains(&attestation.account) {
        return wrong("was read with an account that is not the guest's (guest.KEY.zulip_senders)");
    }
    if Some(attestation.message) != post["id"].as_u64() {
        return wrong("is for another post");
    }
    if Some(attestation.sender) != post["sender_id"].as_u64()
        || Some(attestation.stream.as_str()) != post["display_recipient"].as_str()
        || Some(attestation.topic.as_str()) != post["subject"].as_str().map(str::trim)
    {
        return wrong("saw another sender, channel or topic than the post has now");
    }
    if attestation.links != links(post["content"].as_str().unwrap_or_default()) {
        return wrong("lists other links or another order than the post has now (edited since?)");
    }
    if attestation.owned.len() != attestation.links.len() {
        return wrong("is malformed");
    }
    Ok(attestation.links.iter().zip(&attestation.owned).filter(|(_, owned)| **owned).map(|(link, _)| link.clone()).gather())
}

/// A manifest entry: the saved file's name and the exact upload path it came from.
/// Older entries are a bare name.
type Manifest = BTreeMap<usize, serde_json::Value>;

fn manifest_path(dir: &Path, message: &str) -> PathBuf {
    dir.join(format!(".amh-guest-files-{message}.json"))
}

fn read_manifest(dir: &Path, message: &str) -> Manifest {
    fs::read_to_string(manifest_path(dir, message))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// The files that guests uploaded and `save_batch` saved anywhere below `root`, from the manifests beside them. Lists every folder below `root` once.
pub fn saved_below(root: &Path) -> Vec<PathBuf> {
    let (mut folders, mut saved) = (vec![root.to_path_buf()], Vec::new());
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(entry.path());
            } else if let Some(message) = entry.file_name().to_str().and_then(|name| name.strip_prefix(".amh-guest-files-")?.strip_suffix(".json")) {
                let manifest = read_manifest(&folder, message);
                let names = manifest.values().filter_map(|entry| entry["name"].as_str().or(entry.as_str()));
                saved.add_all(names.filter(|name| !name.contains('/')).map(|name| folder.join(name)));
            }
        }
    }
    saved
}

/// Whether `name` is what `free_name` could have made of `local`: `local` itself or `stem (N).ext` with N >= 2.
fn name_fits(name: &str, local: &str) -> bool {
    if name == local {
        return true;
    }
    let (stem, ext) = match local.rfind('.') {
        Some(at) if at > 0 => (&local[..at], &local[at..]),
        _ => (local, ""),
    };
    name.strip_prefix(stem)
        .and_then(|rest| rest.strip_suffix(ext))
        .and_then(|rest| rest.strip_prefix(" (")?.strip_suffix(')'))
        .and_then(|n| n.parse::<u32>().ok())
        .is_some_and(|n| n >= 2)
}

/// Whether manifest entry `index` is the post's link `index` today, opening nothing: the saved file is a regular file
/// (no symlink), and the entry's recorded path is exactly that link, or, for an entry without a path, its name could come
/// only from that link (no other link in the post would be saved under the same name).
pub fn reconciled(dir: &Path, links: &[String], index: usize, entry: &serde_json::Value) -> Result<(), &'static str> {
    let link = links.get(index).ok_or("the post has no such link now")?;
    let name = entry.as_str().or_else(|| entry["name"].as_str()).ok_or("the entry names no file")?;
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return Err("the entry's file name is not a plain name");
    }
    if !fs::symlink_metadata(dir.join(name)).is_ok_and(|meta| meta.is_file()) {
        return Err("the saved file is missing or not a regular file");
    }
    match entry["path"].as_str() {
        Some(path) if path == link => Ok(()),
        Some(_) => Err("the entry's path is not the post's link at that place"),
        None => {
            let local = local_name(link);
            if !name_fits(name, &local) {
                return Err("the file name does not come from the post's link at that place");
            }
            if links.iter().filter(|other| local_name(other) == local).count() > 1 {
                return Err("several links in the post would be saved under that name");
            }
            Ok(())
        }
    }
}

/// What the audit of saved files found, by count only.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Audit {
    pub verified: usize,
    pub unverifiable: usize,
    pub ambiguous: usize,
}

/// For links already saved (the manifest's entries): how many reconcile with the post's links and pass `verified_links`
/// link by link, how many reconcile but do not pass, and how many cannot be reconciled; no file is opened.
// A prior save is no authorization: unverifiable files are reported by count only, without opening or downloading them again.
pub fn audit_saved(dir: &Path, message: &str, sender: Option<u64>, senders: &[u64], links: &[String], owned: Option<&[String]>) -> Audit {
    let mut audit = Audit::default();
    for (index, entry) in &read_manifest(dir, message) {
        if reconciled(dir, links, *index, entry).is_err() {
            audit.ambiguous += 1;
        } else if verified_links(sender, senders, std::slice::from_ref(&links[*index]), owned).is_ok() {
            audit.verified += 1;
        } else {
            audit.unverifiable += 1;
        }
    }
    audit
}

fn valid_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').gather();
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
        .gather();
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
    let manifest_path = manifest_path(dir, message);
    let mut manifest = read_manifest(dir, message);
    // An entry that no longer matches the post (edited or reordered since) stops the run: nothing is skipped or saved on a guess.
    for (index, entry) in &manifest {
        if let Err(why) = reconciled(dir, all, *index, entry) {
            return Err(format!("saved entry {index} does not reconcile with the post: {why}; nothing is downloaded"));
        }
    }
    let mut outcome = Outcome { total: all.len(), ..Outcome::default() };
    let mut used = 0u64;
    let end = (from + count).min(all.len());
    for (index, path) in all.iter().enumerate().take(end).skip(from) {
        if manifest.contains_key(&index) {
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
        manifest.insert(index, serde_json::json!({"name": name, "path": path}));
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
        let copied = vec!["1/A/a.docx".to_owned(), "1/Z/their.docx".to_owned()];
        assert!(verified_links(Some(7), &[7], &copied, Some(&owned)).unwrap_err().contains("[1]"));
    }

    #[test]
    fn saved_files_are_audited_by_count_without_trusting_the_save() -> Result<(), String> {
        let dir = temp("audit");
        let links: Vec<String> = (0..4).map(|i| format!("1/K{i}/f{i}.docx")).gather();
        let mut fetch = |_: &str, _| Ok(vec![1]);
        save_batch(&dir, "m", &links, 0, 3, &mut fetch)?;
        let owned: Vec<String> = links[..2].to_vec();
        let audit = |verified, unverifiable| Audit { verified, unverifiable, ambiguous: 0 };
        assert_eq!(audit_saved(&dir, "m", Some(7), &[7], &links, Some(&owned)), audit(2, 1));
        assert_eq!(audit_saved(&dir, "m", Some(8), &[7], &links, Some(&owned)), audit(0, 3));
        assert_eq!(audit_saved(&dir, "m", Some(7), &[7], &links, None), audit(0, 3));
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    fn post(links: &[String]) -> serde_json::Value {
        let content: String = links.iter().map(|l| format!("[f](/user_uploads/{l}) ")).gather();
        serde_json::json!({"id": 5, "sender_id": 7, "display_recipient": "guest-1", "subject": "shop", "content": content})
    }

    #[test]
    fn attestations_split_under_zulip_s_limit_and_reassemble_in_any_order() {
        let links: Vec<String> = (0..122).map(|i| format!("2/{i:024}/{}.docx", "%E5%A4%A7".repeat(12))).gather();
        let whole = Attestation::of("demo", 7, &post(&links), &links[..100]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(whole.owned.iter().filter(|o| **o).count(), 100);
        let texts = whole.texts(1);
        assert!(texts.len() > 1 && texts.iter().all(|t| t.chars().count() < 10_000));
        let mut parts: Vec<_> = texts.iter().filter_map(|t| Attestation::parse(t)).map(|(a, _, from, total)| (a, from, total)).gather();
        parts.reverse();
        assert_eq!(Attestation::assemble(&parts), Some(whole.clone()));
        // a missing or doubled part is no attestation
        assert_eq!(Attestation::assemble(&parts[1..]), None);
        let mut doubled = parts.clone();
        doubled.push(parts[0].clone());
        assert_eq!(Attestation::assemble(&doubled), None);
        assert_eq!(Attestation::parse(&texts[0].replacen(ATTEST_MARK, "", 1)), None);
    }

    #[test]
    fn an_attestation_counts_only_for_its_guest_account_post_and_exact_links() {
        let links: Vec<String> = (0..3).map(|i| format!("1/K{i}/f{i}.docx")).gather();
        let now = post(&links);
        let good = Attestation::of("demo", 7, &now, &links).unwrap_or_else(|e| panic!("{e}"));
        let check = |a: &Attestation, attester: u64, post: &serde_json::Value| attested_uploads(a, Some(attester), &[90], "demo", &[7], post);
        assert_eq!(check(&good, 90, &now), Ok(links.clone()));
        assert!(check(&good, 91, &now).is_err(), "another bot");
        assert!(attested_uploads(&good, None, &[90], "demo", &[7], &now).is_err());
        assert!(attested_uploads(&good, Some(90), &[90], "other", &[7], &now).is_err(), "another guest");
        assert!(attested_uploads(&good, Some(90), &[90], "", &[7], &now).is_err(), "no profile");
        let other_account = Attestation { account: 8, ..good.clone() };
        assert!(check(&other_account, 90, &now).is_err(), "read with a non-guest account");
        let other_post = Attestation { message: 6, ..good.clone() };
        assert!(check(&other_post, 90, &now).is_err());
        let mut moved = now.clone();
        moved["subject"] = "other".into();
        assert!(check(&good, 90, &moved).is_err(), "moved topic");
        // edited (a link swapped for someone else's) or reordered since the attestation: refused
        let edited = post(&[links[0].clone(), "1/Z/their.docx".to_owned(), links[2].clone()]);
        assert!(check(&good, 90, &edited).unwrap_err().contains("edited"));
        let reordered = post(&[links[1].clone(), links[0].clone(), links[2].clone()]);
        assert!(check(&good, 90, &reordered).is_err());
        // a link the account does not own stays out, so the whole post is refused downstream
        let partial = Attestation::of("demo", 7, &now, &links[..2]).unwrap_or_else(|e| panic!("{e}"));
        let owned = check(&partial, 90, &now).unwrap_or_default();
        assert!(verified_links(Some(7), &[7], &links, Some(&owned)).unwrap_err().contains("[2]"));
    }

    #[test]
    fn saved_entries_reconcile_by_exact_path_or_an_unambiguous_name() -> Result<(), String> {
        let dir = temp("reconcile");
        let links: Vec<String> = vec!["1/A/a.docx".into(), "1/B/b.docx".into(), "1/C/a.docx".into(), "1/D/d.docx".into()];
        for name in ["a.docx", "b.docx", "a (2).docx", "d (2).docx"] {
            fs::write(dir.join(name), "x").map_err(|e| e.to_string())?;
        }
        let bare = |name: &str| serde_json::Value::from(name);
        // an old bare-name entry reconciles when only that link could have made the name
        assert_eq!(reconciled(&dir, &links, 1, &bare("b.docx")), Ok(()));
        assert_eq!(reconciled(&dir, &links, 3, &bare("d (2).docx")), Ok(()));
        assert!(reconciled(&dir, &links, 0, &bare("a.docx")).is_err(), "two links make a.docx");
        assert!(reconciled(&dir, &links, 1, &bare("d (2).docx")).is_err(), "index-only match");
        assert!(reconciled(&dir, &links, 9, &bare("b.docx")).is_err());
        assert!(reconciled(&dir, &links, 1, &bare("../b.docx")).is_err());
        assert!(reconciled(&dir, &links, 3, &bare("d (3).docx")).is_err(), "missing file");
        // a new entry carries its path, which must be the link at that place
        let full = |name: &str, path: &str| serde_json::json!({"name": name, "path": path});
        assert_eq!(reconciled(&dir, &links, 2, &full("a (2).docx", "1/C/a.docx")), Ok(()));
        assert!(reconciled(&dir, &links, 0, &full("a (2).docx", "1/C/a.docx")).is_err());
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn a_reordered_post_stops_a_resumed_batch_and_shows_in_the_audit() -> Result<(), String> {
        let dir = temp("reorder");
        let links: Vec<String> = (0..3).map(|i| format!("1/K{i}/f{i}.docx")).gather();
        let mut fetch = |_: &str, _| Ok(vec![1]);
        save_batch(&dir, "m", &links, 0, 2, &mut fetch)?;
        let reordered = vec![links[1].clone(), links[0].clone(), links[2].clone()];
        assert!(save_batch(&dir, "m", &reordered, 0, 3, &mut fetch).unwrap_err().contains("reconcile"));
        let audit = audit_saved(&dir, "m", Some(7), &[7], &reordered, Some(&links));
        assert_eq!(audit, Audit { verified: 0, unverifiable: 0, ambiguous: 2 });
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
        let mut all: Vec<String> = (0..112).map(|i| format!("1/K{i}/f{i}.docx")).gather();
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
        let order: Vec<usize> = first.saved.iter().chain(&second.saved).map(|(i, _)| *i).gather();
        assert_eq!(order, (0..112).gather::<Vec<_>>());
        assert_eq!(saved_below(&dir).iter().filter(|path| path.is_file()).count(), 112);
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
        let all: Vec<String> = (0..5).map(|i| format!("1/K{i}/f{i}.docx")).gather();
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
        assert!(destination(&home_s, "attachments/shop").is_ok());
        assert!(destination(&home_s, "../x").is_err());
        assert!(destination(&home_s, &outside.display().to_string()).is_err());
        assert!(destination(&home_s, "link/sub").is_err());
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&outside);
        Ok(())
    }
}
