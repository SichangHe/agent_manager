//! Run the real `amh resources` with real commands, in its own state folder and without a slice.
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Machine(PathBuf);

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Machine {
    fn new(name: &str) -> Machine {
        let root = std::env::temp_dir().join(format!("amh-resources-{name}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("logs")).unwrap();
        std::fs::write(root.join("env.toml"), format!("work_logs = \"{}\"\n[resources]\ncpu_cores = 4\nmemory_gib = 8\ndisks = \"a, b\"\n", root.join("logs").display())).unwrap();
        Machine(root)
    }

    fn amh(&self, line: &str, command: &[&str]) -> Command {
        let mut amh = Command::new(env!("CARGO_BIN_EXE_amh"));
        amh.arg("resources").args(line.split_whitespace()).args(command).env("AMH_STATE_DIR", &self.0).env("AMH_CFG_DIR", &self.0).env("AMH_HUMAN_STARTED", "0");
        amh.env_remove("AMH_RESOURCES_ENTRY").env_remove("OMO_AGENT_TASK_FILE").stdin(Stdio::null());
        amh
    }

    fn says(&self, line: &str) -> String {
        let out = self.amh(line, &[]).output().unwrap();
        String::from_utf8(out.stdout).unwrap() + &String::from_utf8(out.stderr).unwrap()
    }

    /// Wait until the list has `text`.
    fn until(&self, text: &str) {
        let began = Instant::now();
        while !self.says("list").contains(text) {
            assert!(began.elapsed() < Duration::from_secs(30), "no `{text}` in:\n{}", self.says("list"));
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn start(&self, line: &str, script: &str) -> Child {
        self.amh(line, &["--", "sh", "-c", script]).spawn().unwrap()
    }
}

fn signal(pid: u32, name: &str) {
    assert!(Command::new("kill").args([name, &pid.to_string()]).status().unwrap().success());
}

fn wait_for(file: &Path) {
    let began = Instant::now();
    while !file.exists() {
        assert!(began.elapsed() < Duration::from_secs(30), "{} never came", file.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

const SMALL: &str = "--cpu-cores 0.5 --memory-gib 0.5 --read-gb 0 --write-gb 0";

/// 🧑 "wait behind each other"
#[test]
fn a_job_waits_for_the_disk_and_a_killed_one_blocks_nobody() {
    let here = Machine::new("queue");
    let (go, second) = (here.0.join("go"), here.0.join("second"));
    let mut first = here.start(&format!("run --for first --disk a {SMALL}"), &format!("while [ ! -e {} ]; do sleep 0.05; done; exit 7", go.display()));
    here.until("#1 running");
    let mut killed = here.start(&format!("run --for killed --disk a {SMALL}"), "true");
    here.until("#2 waiting");
    let mut last = here.start(&format!("run --for last --disk a --disk b {SMALL}"), &format!("touch {}", second.display()));
    here.until("#3 waiting");
    assert!(here.amh(&format!("run --for other {SMALL}"), &["--", "true"]).status().unwrap().success(), "a job that needs no disk does not wait");
    signal(killed.id(), "-KILL");
    killed.wait().unwrap();
    assert!(!here.says("list").contains("#2"));
    assert!(!second.exists());
    std::fs::write(&go, "").unwrap();
    assert_eq!(first.wait().unwrap().code(), Some(7));
    assert!(last.wait().unwrap().success());
    assert!(second.exists());
    assert!(here.says("list").starts_with("nothing is recorded"));
}

/// 🧑 "when agents need to clean up, they can look at the list of long running stuff"
#[test]
fn a_command_stays_listed_until_it_ends() {
    let here = Machine::new("stays");
    let pid_file = here.0.join("pid");
    let script = format!("echo $$ > {0}.new; mv {0}.new {0}; exec sleep 300", pid_file.display());
    let mut share = here.start(&format!("run --long-running --for Teamtype-share {SMALL}"), &script);
    wait_for(&pid_file);
    let pid: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    here.until(&format!("pid {pid}"));
    signal(share.id(), "-KILL");
    share.wait().unwrap();
    let found = here.says("list teamtype long-running");
    assert!(found.contains("#1 long-running") && found.contains("0.5 CPU cores"), "{found}");
    assert!(here.says("remove 1").contains("stop it"));
    signal(pid, "-TERM");
    here.until("nothing is recorded");

    let mut old = Command::new("sleep").arg("300").current_dir("/").spawn().unwrap();
    here.says(&format!("add --pid {} --long-running --for old {SMALL}", old.id()));
    assert!(here.says("list old").contains("(sleep) in "));
    if cfg!(target_os = "linux") {
        assert!(here.says("list old").contains("(sleep) in /\n"));
    }
    here.says("remove 2");
    assert!(here.says("list").starts_with("nothing is recorded"));
    assert!(old.try_wait().unwrap().is_none(), "`remove` leaves the process alone");
    here.says(&format!("add --pid {} --long-running --for old {SMALL}", old.id()));
    old.kill().unwrap();
    old.wait().unwrap();
    assert!(here.says("list").starts_with("nothing is recorded"));
}

#[test]
fn stopping_it_stops_the_command_and_too_much_is_refused() {
    let here = Machine::new("stop");
    let mut job = here.start(&format!("run --for job {SMALL}"), "exec sleep 300");
    here.until("#1 running");
    // The entry holds 2 processes once the command runs.
    let began = Instant::now();
    while std::fs::read_to_string(here.0.join("amh-resources.json")).unwrap().matches("],[").count() == 0 {
        assert!(began.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20));
    }
    signal(job.id(), "-TERM");
    assert_eq!(job.wait().unwrap().code(), Some(128 + 15));
    let nohup = here.0.join("nohup");
    let line = format!("trap '' HUP; {} resources run --for nohup {SMALL} -- sh -c 'kill -HUP $PPID; sleep 0.2; touch {}'", env!("CARGO_BIN_EXE_amh"), nohup.display());
    let mut shell = Command::new("sh");
    shell.args(["-c", &line]).env("AMH_STATE_DIR", &here.0).env("AMH_CFG_DIR", &here.0).env("AMH_HUMAN_STARTED", "0");
    assert!(shell.env_remove("AMH_RESOURCES_ENTRY").env_remove("OMO_AGENT_TASK_FILE").status().unwrap().success());
    assert!(nohup.exists(), "a hangup that the caller ignores does not end the command");
    assert!(here.says("list").starts_with("nothing is recorded"));
    for (line, why) in [
        ("--cpu-cores 5 --memory-gib 1 --read-gb 0 --write-gb 0", "too much for this machine"),
        ("--cpu-cores 1 --memory-gib 1 --read-gb 2 --write-gb 0", "needs its turn on the disk"),
        ("--cpu-cores 1 --memory-gib 1 --read-gb 2 --write-gb 0 --disk c", "no disk `c`"),
        ("--cpu-cores 1 --memory-gib 1 --read-gb 2 --write-gb 0 --disk a --long-running", "nobody else"),
    ] {
        let out = here.amh(&format!("run --for big {line}"), &["--", "true"]).output().unwrap();
        assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains(why), "{line}: {out:?}");
    }
}

#[test]
fn a_command_inside_uses_what_the_outer_one_got() {
    let here = Machine::new("inside");
    let amh = env!("CARGO_BIN_EXE_amh");
    let inner = |memory: &str| format!("timeout 20 {amh} resources run --for inner --cpu-cores 1 --memory-gib {memory} --read-gb 0 --write-gb 0 --disk a -- true");
    let outer = "run --for outer --disk a --cpu-cores 1 --memory-gib 5 --read-gb 3 --write-gb 0";
    assert!(here.start(outer, &inner("5")).wait().unwrap().success());
    assert_eq!(here.start(outer, &inner("6")).wait().unwrap().code(), Some(1));
    let stays = inner("5").replace("--disk a", "--long-running");
    assert_eq!(here.start(outer, &stays).wait().unwrap().code(), Some(1), "a long-running one must not hide inside");
}
