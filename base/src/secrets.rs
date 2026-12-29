//! Logins kept in a secret store: a setting, or a line of a login file, may say `secret:NAME` instead of the value. The value is read when it is needed, and stays out of the settings, the logs and all errors.
// Passwords should be hard to print out, so they need not sit in plain text.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::settings;

type Settings = BTreeMap<String, String>;

pub const PREFIX: &str = "secret:";
/// Longest wait for the store.
const WAIT: Duration = Duration::from_secs(10);
/// How long a value is used before it is read again; Zulip needs its key several times a minute.
const KEEP: Duration = Duration::from_secs(600);
/// Wait before a store that failed is asked again.
const AGAIN: Duration = Duration::from_secs(60);

static KNOWN: Mutex<BTreeMap<String, (Instant, String)>> = Mutex::new(BTreeMap::new());

/// The value `text` stands for: that of the named secret, or `text` itself.
pub fn value(settings: &Settings, text: &str) -> Result<String, String> {
    let Some(name) = text.trim().strip_prefix(PREFIX).map(str::trim) else {
        return Ok(text.to_owned());
    };
    let command = settings::get(settings, "secrets.command");
    let id = format!("{command}\n{name}");
    let mut known = KNOWN.lock().map_err(|_| "the secrets are unavailable after a crash")?;
    if let Some((at, value)) = known.get(&id)
        && at.elapsed() < KEEP
    {
        return Ok(value.clone());
    }
    match read(command, name, WAIT) {
        Ok(value) => {
            known.insert(id, (Instant::now(), value.clone()));
            Ok(value)
        }
        // A store that fails for a while does not cut off what worked.
        Err(why) => match known.get_mut(&id) {
            Some((at, value)) => {
                *at = Instant::now().checked_sub(KEEP - AGAIN).unwrap_or(*at);
                eprintln!("amh: {why}; using the value read before");
                Ok(value.clone())
            }
            None => Err(why),
        },
    }
}

/// The key that the setting `key` names: a file that holds it, or `secret:NAME`.
pub fn key(settings: &Settings, key: &str) -> Result<String, String> {
    let given = settings::get(settings, key);
    if given.trim().starts_with(PREFIX) {
        return value(settings, given);
    }
    std::fs::read_to_string(given).map_err(|error| format!("cannot read the key file `{key}`: {error}"))
}

/// What `command` prints for the secret `name`. An error never quotes what it printed.
fn read(command: &str, name: &str, wait: Duration) -> Result<String, String> {
    use std::os::unix::process::CommandExt as _;
    if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)) {
        return Err(format!("`{PREFIX}` needs a name of letters, digits, `-`, `_` and `.`"));
    }
    let failed = |why: &str| format!("cannot read the secret {name} with `secrets.command`: {why}");
    if !command.contains("{name}") {
        return Err(failed("the setting must be a command that prints one secret, with {name} for its name"));
    }
    let mut child = Command::new("sh")
        .args(["-c", &command.replace("{name}", name)])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| failed(&error.to_string()))?;
    let mut pipe = child.stdout.take().ok_or_else(|| failed("no output"))?;
    let out = std::thread::spawn(move || {
        let mut out = String::new();
        pipe.read_to_string(&mut out).map(|_| out).unwrap_or_default()
    });
    let until = Instant::now() + wait;
    let status = loop {
        match child.try_wait().map_err(|error| failed(&error.to_string()))? {
            Some(status) => break status,
            None if Instant::now() > until => {
                // The shell and all it started.
                unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) };
                let _ = child.wait();
                return Err(failed("it did not finish in time"));
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let out = out.join().unwrap_or_default();
    match out.trim_end_matches(['\n', '\r']) {
        _ if !status.success() => Err(failed(&format!("it ended with {status}"))),
        "" => Err(failed("it printed nothing")),
        value => Ok(value.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_secret_is_read_by_the_command_and_never_quoted() {
        let with = |command: &str| Settings::from([("secrets.command".to_owned(), command.to_owned())]);
        assert_eq!(value(&with(""), "plain word").as_deref(), Ok("plain word"));
        assert_eq!(value(&with("printf 'v-%s\\n' {name}"), "secret:mail-key").as_deref(), Ok("v-mail-key"));
        for (command, name) in [("echo s3cret; false", "a"), ("", "a"), ("echo s3cret", "a"), ("echo s3cret {name}", "a; rm x"), ("echo s3cret {name}", "")] {
            let why = value(&with(command), &format!("secret:{name}")).unwrap_err();
            assert!(!why.contains("s3cret"), "{why}");
        }
        let start = Instant::now();
        assert!(read("sleep 5; echo {name}", "slow", Duration::from_millis(50)).unwrap_err().contains("in time"));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_value_is_kept_and_outlives_a_broken_store() -> std::io::Result<()> {
        let file = std::env::temp_dir().join(format!("amh-secret-{}", std::process::id()));
        let settings = Settings::from([("secrets.command".to_owned(), format!("cat {} # {{name}}", file.display()))]);
        std::fs::write(&file, "one\n")?;
        assert_eq!(value(&settings, "secret:x").as_deref(), Ok("one"));
        std::fs::write(&file, "two\n")?;
        assert_eq!(value(&settings, "secret:x").as_deref(), Ok("one"), "kept for a while");
        let age = || KNOWN.lock().unwrap().values_mut().for_each(|(at, _)| *at = at.checked_sub(KEEP).unwrap_or(*at));
        age();
        assert_eq!(value(&settings, "secret:x").as_deref(), Ok("two"));
        std::fs::remove_file(&file)?;
        age();
        assert_eq!(value(&settings, "secret:x").as_deref(), Ok("two"), "the store is broken");
        assert!(value(&settings, "secret:y").is_err());
        Ok(())
    }
}
