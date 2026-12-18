//! Files sent with `amh tell agent --attach`: the receiver finds each at a known local path, on this machine or another.
// 🧑 (via oak_verus_learning.md) "AMH should be able to send files." ... "I meant you should ask the relevant agent to make it work like that."
// oak_verus_learning.md: a 282-line export went Mac -> Oak pasted through `amh tell` in 5 parts and was reassembled by hand.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// The line that names a file in a message: `amh file: [NAME](/user_uploads/PATH) SIZE bytes` between machines;
/// on the receiving side it becomes `amh file: saved at LOCAL (SIZE bytes)`.
pub const MARK: &str = "amh file: ";
/// Bytes per file and per message (Zulip's usual upload limit is 25 MB).
pub const MAX_FILE: u64 = 25 << 20;
pub const MAX_MESSAGE: u64 = 100 << 20;

/// The folder a message's files are saved in: `STATE/received/ID/`, private.
pub fn received_dir(state: &Path, id: &str) -> Result<PathBuf, String> {
    let dir = state.join("received").join(id);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// The files to send, checked: regular files (no directories, devices or symlinks to them), each at most `MAX_FILE`,
/// together at most `MAX_MESSAGE`, with distinct names.
pub fn checked(paths: &[String]) -> Result<Vec<(PathBuf, u64)>, String> {
    let mut out: Vec<(PathBuf, u64)> = Vec::new();
    let mut total = 0;
    for path in paths {
        let real = fs::canonicalize(path).map_err(|e| format!("cannot find {path}: {e}"))?;
        let meta = fs::metadata(&real).map_err(|e| format!("cannot read {path}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("{path} is not a regular file"));
        }
        if meta.len() > MAX_FILE {
            return Err(format!("{path} is over {} MB; split it or put it where the receiver can read it", MAX_FILE >> 20));
        }
        total += meta.len();
        if total > MAX_MESSAGE {
            return Err(format!("the files are over {} MB together; send them in several messages", MAX_MESSAGE >> 20));
        }
        let name = plain_name(&real);
        if out.iter().any(|(other, _)| plain_name(other) == name) {
            return Err(format!("two files are named {name}; rename one"));
        }
        out.push((real, meta.len()));
    }
    Ok(out)
}

/// A file name safe to save under: the last component with `/`, control characters and a leading dot replaced.
pub fn plain_name(path: &Path) -> String {
    let name: String = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c })
        .collect();
    match name.trim() {
        "" | "." | ".." => "file".to_owned(),
        name if name.starts_with('.') => format!("_{}", &name[1..]),
        name => name.to_owned(),
    }
}

/// Write `bytes` as a new private file `name` in `dir`.
pub fn save(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let path = dir.join(name);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.write_all(bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

/// The line that names an uploaded file in a message between machines.
pub fn upload_line(name: &str, url: &str, size: u64) -> String {
    format!("{MARK}[{}]({url}) {size} bytes", name.replace(['[', ']', '(', ')'], "_"))
}

/// The line that names a file saved here.
pub fn saved_line(path: &Path, size: u64) -> String {
    format!("{MARK}saved at {} ({size} bytes)", path.display())
}

/// A message from another machine with each `amh file:` upload line replaced by where its file is saved here:
/// `fetch(UPLOAD_PATH, limit)` reads one upload; a file that cannot be fetched is named in its line, not dropped silently.
pub fn take_in(text: &str, dir: &dyn Fn() -> Result<PathBuf, String>, fetch: &mut dyn FnMut(&str, u64) -> Result<Vec<u8>, String>) -> String {
    let mut used = 0u64;
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix(MARK) else {
            out.push(line.to_owned());
            continue;
        };
        let parsed = rest.strip_prefix('[').and_then(|r| r.split_once("](/user_uploads/")).and_then(|(name, r)| {
            let (path, _) = r.split_once(')')?;
            Some((name.to_owned(), path.to_owned()))
        });
        let Some((name, path)) = parsed.filter(|(_, path)| crate::guest_files::links(&format!("](/user_uploads/{path})")).len() == 1) else {
            out.push(line.to_owned());
            continue;
        };
        let name = plain_name(Path::new(&name));
        let saved = (|| {
            let bytes = fetch(&path, MAX_FILE.min(MAX_MESSAGE.saturating_sub(used)))?;
            used += bytes.len() as u64;
            let size = bytes.len() as u64;
            Ok::<_, String>((save(&dir()?, &name, &bytes)?, size))
        })();
        out.push(match saved {
            Ok((local, size)) => saved_line(&local, size),
            Err(error) => format!("{MARK}{name} could not be fetched here ({error}); ask the sender to send it again"),
        });
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("amh-af-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap_or_default();
        dir
    }

    #[test]
    fn upload_lines_become_private_local_files_and_other_lines_stay() -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        let state = temp("in");
        let text = format!(
            "here it is\n{}\n{}\namh file: [x](https://evil/user_uploads/1/A/x) 1 bytes\n{}",
            upload_line("export.md", "/user_uploads/2/Ab/export.md", 3),
            upload_line(".bashrc", "/user_uploads/2/Cd/.bashrc", 1),
            upload_line("gone.txt", "/user_uploads/2/Ef/gone.txt", 1),
        );
        let dir = || received_dir(&state, "77");
        let mut asked = Vec::new();
        let mut fetch = |path: &str, _| {
            asked.push(path.to_owned());
            if path.contains("gone") { Err("HTTP 404".to_owned()) } else { Ok(b"abc".to_vec()) }
        };
        let out = take_in(&text, &dir, &mut fetch);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "here it is");
        let saved = state.join("received/77/export.md");
        assert_eq!(lines[1], saved_line(&saved, 3));
        assert_eq!(fs::read(&saved).map_err(|e| e.to_string())?, b"abc");
        assert_eq!(fs::metadata(&saved).map_err(|e| e.to_string())?.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(state.join("received/77")).map_err(|e| e.to_string())?.permissions().mode() & 0o777, 0o700);
        assert!(lines[2].contains("received/77/_bashrc"), "no hidden file");
        assert!(lines[3].contains("https://evil"), "another site's link is left as text, not fetched");
        assert!(lines[4].contains("gone.txt could not be fetched here (HTTP 404)"));
        assert_eq!(asked, ["2/Ab/export.md", "2/Cd/.bashrc", "2/Ef/gone.txt"]);
        let _ = fs::remove_dir_all(&state);
        Ok(())
    }

    #[test]
    fn only_regular_files_within_limits_with_distinct_names_are_sent() -> Result<(), String> {
        let dir = temp("out");
        fs::create_dir_all(dir.join("b")).map_err(|e| e.to_string())?;
        fs::write(dir.join("a.md"), "x").map_err(|e| e.to_string())?;
        fs::write(dir.join("b/a.md"), "y").map_err(|e| e.to_string())?;
        let p = |name: &str| dir.join(name).display().to_string();
        assert_eq!(checked(&[p("a.md")])?.len(), 1);
        assert!(checked(&[p("b")]).is_err(), "a directory");
        assert!(checked(&[p("missing")]).is_err());
        assert!(checked(&[p("a.md"), p("b/a.md")]).unwrap_err().contains("two files"));
        assert!(checked(&["/dev/null".to_owned()]).is_err());
        assert_eq!(plain_name(Path::new("..")), "file");
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
