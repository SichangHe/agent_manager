//! `amh resources`: one list of the heavy and the long-running things on this machine, and a queue for its CPU, memory and disks.
//!
//! `run` records an entry, waits until the machine has room for it, runs the command and removes the entry. `add` records something that already runs, without waiting.
//! An entry ends with its processes, so a crash leaves nothing behind that could block the queue.
//!
//! Settings, `[resources]`, normally in a machine's own env.toml:
//! - `cpu_cores` (all of the machine), `memory_gib` (half of the machine): what all entries together may ask for.
//! - `disks` (`local`): comma-separated names of disks; one entry at a time has each.
//! - `slice` (none): Linux, a systemd user slice; `run` starts commands in it with what they asked for as their limits.
//!
//! The list is `amh-resources.json` in the state folder: program names and what agents wrote, never arguments, which can hold secrets.
// 🧑 "they have to enter the entry. As they start and get rid of it when they finish, and they would need to put in how much CPU, memory, I/O stress they expect. And when agents need to clean up, they can look at the list of long running stuff based on some sort of tags. Or perhaps it's just like a grep"
use crate::shared::GatherExt as _;
use crate::{actions, replies::now_s, settings, store::Store};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering::SeqCst};
use std::time::Duration;

type Settings = BTreeMap<String, String>;

/// How often a waiting entry looks whether there is room: reads one small file, and `/proc/PID/stat` once per entry.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// Names the entry to the commands it runs.
const ENTRY_VAR: &str = "AMH_RESOURCES_ENTRY";
/// A job that reads and writes this much takes its turn on the disk.
const DISK_TURN_GB: u32 = 1;

/// What an entry asks for, or what the machine has.
#[derive(Clone, Debug, Default, PartialEq)]
struct Amount {
    cpu_percent: u32,
    memory_mib: u32,
    disks: Vec<String>,
}

/// A process; `start` tells a reused PID apart.
#[derive(Clone, Debug, PartialEq)]
struct Process {
    pid: i32,
    start: String,
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    id: u64,
    task: String,
    what: String,
    program: String,
    dir: String,
    since_s: i64,
    asked: Amount,
    read_gb: u32,
    write_gb: u32,
    long_running: bool,
    /// Recorded by `add`: `amh` does not hold its process.
    added: bool,
    /// Still in the queue.
    waiting: bool,
    /// The entry lives as long as one of these, or a process in `cgroup`.
    processes: Vec<Process>,
    cgroup: String,
}

/// What `asked` lacks when `taken` is in use; empty when it fits. Pure.
fn lacking(total: &Amount, taken: &[Amount], asked: &Amount) -> Vec<String> {
    let cpu: u32 = taken.iter().map(|one| one.cpu_percent).sum();
    let memory: u32 = taken.iter().map(|one| one.memory_mib).sum();
    let mut lacks = Vec::new();
    if cpu + asked.cpu_percent > total.cpu_percent {
        lacks.push(format!("{} of {} CPU cores are taken", cores(cpu), cores(total.cpu_percent)));
    }
    if memory + asked.memory_mib > total.memory_mib {
        lacks.push(format!("{} of {} GiB of memory are taken", gib(memory), gib(total.memory_mib)));
    }
    for disk in &asked.disks {
        if taken.iter().any(|one| one.disks.contains(disk)) {
            lacks.push(format!("the disk `{disk}` is taken"));
        }
    }
    lacks
}

/// What keeps the waiting entry `mine` from starting; empty when it may start. First come, first served, but an earlier entry
/// - that waits for a disk keeps only its place for the disk: CPU and memory would lie idle for as long as the disk's job takes;
/// - that does not fit beside the long-running entries keeps nothing: these may stay for weeks.
///
/// Pure.
fn in_the_way(total: &Amount, entries: &[Entry], mine: &Entry) -> Vec<String> {
    let running = || entries.iter().filter(|entry| !entry.waiting);
    let staying: Vec<Amount> = running().filter(|entry| entry.long_running).map(|entry| entry.asked.clone()).gather();
    if !lacking(total, &staying, &mine.asked).is_empty() {
        return vec!["it does not fit beside the long-running entries, so it waits until one of them ends".to_owned()];
    }
    let mut taken: Vec<Amount> = running().map(|entry| entry.asked.clone()).gather();
    for earlier in entries.iter().filter(|entry| entry.waiting && entry.id < mine.id) {
        if !lacking(total, &staying, &earlier.asked).is_empty() {
            continue;
        }
        let no_disk = earlier.asked.disks.iter().any(|disk| taken.iter().any(|one| one.disks.contains(disk)));
        taken.push(if no_disk { Amount { disks: earlier.asked.disks.clone(), ..Amount::default() } } else { earlier.asked.clone() });
    }
    lacking(total, &taken, &mine.asked)
}

fn cores(percent: u32) -> f64 {
    f64::from(percent) / 100.0
}

fn gib(mib: u32) -> f64 {
    (f64::from(mib) / 1024.0 * 100.0).round() / 100.0
}

/// A positive number with fractions, in units of `1 / per`.
fn scaled(flag: &str, text: &str, per: f64) -> Result<u32, String> {
    let number = text.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0 && n * per < 1e9);
    number.map(|n| (n * per).ceil() as u32).ok_or_else(|| format!("amh: {flag} must be a number above 0, not '{text}'"))
}

fn whole(flag: &str, text: &str) -> Result<u32, String> {
    text.parse().map_err(|_| format!("amh: {flag} must be a whole number, 0 or more, not '{text}'"))
}

/// The physical memory of this machine.
fn machine_mib() -> u32 {
    // SAFETY: sysconf has no memory preconditions.
    let bytes = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES).max(0) as u64 * libc::sysconf(libc::_SC_PAGESIZE).max(0) as u64 };
    u32::try_from(bytes >> 20).unwrap_or(u32::MAX)
}

fn machine(settings: &Settings) -> Result<Amount, String> {
    let set = |key: &str| Some(settings::get(settings, key)).filter(|text| !text.is_empty());
    let all_cores = std::thread::available_parallelism().map_or(1, usize::from) as u32;
    Ok(Amount {
        cpu_percent: set("resources.cpu_cores").map_or(Ok(all_cores * 100), |text| scaled("resources.cpu_cores", text, 100.0))?,
        memory_mib: set("resources.memory_gib").map_or(Ok(machine_mib() / 2), |text| scaled("resources.memory_gib", text, 1024.0))?,
        disks: set("resources.disks").unwrap_or("local").split(',').map(|disk| disk.trim().to_owned()).gather(),
    })
}

/// When `pid` started; `None` when it does not run. Linux reads `/proc`, elsewhere this starts `ps`.
fn start_of(pid: i32) -> Option<String> {
    if !Path::new("/proc/self/stat").exists() {
        return crate::limits::start_of(pid);
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The program name, in parentheses, may itself hold spaces and parentheses.
    let fields: Vec<&str> = stat.rsplit_once(") ")?.1.split(' ').gather();
    (!["Z", "X"].contains(fields.first()?)).then(|| fields.get(19).map(|start| (*start).to_owned()))?
}

fn process(pid: i32) -> Option<Process> {
    Some(Process { pid, start: start_of(pid)? })
}

/// The first process in a cgroup; `None` when it is empty or gone.
fn first_in(cgroup: &str) -> Option<i32> {
    if cgroup.is_empty() {
        return None;
    }
    std::fs::read_to_string(format!("/sys/fs/cgroup{cgroup}/cgroup.procs")).ok()?.lines().next()?.parse().ok()
}

fn alive(entry: &Entry) -> bool {
    let runs = |process: &Process| match start_of(process.pid) {
        Some(start) => start == process.start,
        // Without `/proc`, `ps` itself may have failed: then only the PID tells.
        // SAFETY: signal 0 only asks whether the process exists.
        None => !Path::new("/proc/self/stat").exists() && unsafe { libc::kill(process.pid, 0) } == 0,
    };
    entry.processes.iter().any(runs) || first_in(&entry.cgroup).is_some()
}

impl Entry {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id, "task": self.task, "what": self.what, "program": self.program, "dir": self.dir, "since_s": self.since_s,
            "cpu_percent": self.asked.cpu_percent, "memory_mib": self.asked.memory_mib, "disks": self.asked.disks,
            "read_gb": self.read_gb, "write_gb": self.write_gb, "long_running": self.long_running, "added": self.added, "waiting": self.waiting,
            "processes": self.processes.iter().map(|p| json!([p.pid, p.start])).gather::<Vec<_>>(), "cgroup": self.cgroup,
        })
    }

    fn from_json(value: &Value) -> Option<Entry> {
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        let number = |key: &str| u32::try_from(value[key].as_u64()?).ok();
        Some(Entry {
            id: value["id"].as_u64()?,
            task: text("task")?,
            what: text("what")?,
            program: text("program")?,
            dir: text("dir")?,
            since_s: value["since_s"].as_i64()?,
            asked: Amount {
                cpu_percent: number("cpu_percent")?,
                memory_mib: number("memory_mib")?,
                disks: value["disks"].as_array()?.iter().filter_map(Value::as_str).map(str::to_owned).gather(),
            },
            read_gb: number("read_gb")?,
            write_gb: number("write_gb")?,
            long_running: value["long_running"].as_bool()?,
            added: value["added"].as_bool()?,
            waiting: value["waiting"].as_bool()?,
            processes: value["processes"].as_array()?.iter().filter_map(|p| Some(Process { pid: i32::try_from(p[0].as_i64()?).ok()?, start: p[1].as_str()?.to_owned() })).gather(),
            cgroup: text("cgroup")?,
        })
    }

    fn line(&self, now_s: i64, closed: bool) -> String {
        let minutes = (now_s - self.since_s).max(0) / 60;
        let age = match minutes {
            0..120 => format!("{minutes} min"),
            120..2880 => format!("{} h", minutes / 60),
            _ => format!("{} days", minutes / 1440),
        };
        let state = match (self.waiting, self.long_running) {
            (true, _) => "waiting",
            (_, true) => "long-running",
            _ => "running",
        };
        let pid = first_in(&self.cgroup).or_else(|| self.processes.last().map(|process| process.pid)).unwrap_or_default();
        let disks = if self.asked.disks.is_empty() { String::new() } else { format!(", has the disk {}", self.asked.disks.join(" and ")) };
        let disks = if self.waiting { disks.replace("has", "wants") } else { disks };
        format!(
            "#{} {state} for {age}: {}\n    {}{}, pid {pid} ({}) in {}\n    {} CPU cores, {} GiB memory, reads {} GB, writes {} GB{disks}",
            self.id, self.what, self.task, if closed { " (this task is closed)" } else { "" }, self.program, self.dir,
            cores(self.asked.cpu_percent), gib(self.asked.memory_mib), self.read_gb, self.write_gb,
        )
    }
}

/// The list, changed by one process at a time.
struct Ledger(PathBuf);

impl Ledger {
    fn here() -> Ledger {
        Ledger(settings::state_dir())
    }

    /// Show `change` the live entries, and the last ID given out, and write them back when it or a death changed them.
    fn with<T>(&self, change: impl FnOnce(&mut Vec<Entry>, &mut u64) -> T) -> Result<T, String> {
        let file = self.0.join("amh-resources.json");
        let failed = |error: std::io::Error| format!("amh: {}: {error}", file.display());
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(self.0.join("amh-resources.lock")).map_err(failed)?;
        lock.lock().map_err(failed)?;
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => r#"{"last":0,"entries":[]}"#.to_owned(),
            Err(error) => return Err(failed(error)),
        };
        let broken = || format!("amh: {} is damaged: look at what runs, then delete the file", file.display());
        let value: Value = serde_json::from_str(&text).map_err(|_| broken())?;
        let mut last = value["last"].as_u64().ok_or_else(broken)?;
        let before: Option<Vec<Entry>> = value["entries"].as_array().ok_or_else(broken)?.iter().map(Entry::from_json).collect();
        let (before, last_before) = (before.ok_or_else(broken)?, last);
        let mut entries = before.clone();
        entries.retain(alive);
        let out = change(&mut entries, &mut last);
        if entries != before || last != last_before {
            let new = self.0.join("amh-resources.json.new");
            let value = json!({"last": last, "entries": entries.iter().map(Entry::to_json).gather::<Vec<_>>()});
            std::fs::write(&new, value.to_string()).and_then(|()| std::fs::rename(&new, &file)).map_err(failed)?;
        }
        Ok(out)
    }

    fn insert(&self, mut entry: Entry) -> Result<u64, String> {
        self.with(|entries, last| {
            *last += 1;
            entry.id = *last;
            entries.push(entry);
            *last
        })
    }
}

/// The open entries of `task`, for the one who closes it.
pub fn left_by(task: &str) -> Vec<String> {
    let entries = Ledger::here().with(|entries, _| entries.clone()).unwrap_or_default();
    entries.iter().filter(|entry| entry.task == task).map(|entry| entry.line(now_s(), false)).gather()
}

pub fn act(values: &Value) -> Result<u8, String> {
    let settings = settings::load().map_err(|message| format!("amh: {message}"))?;
    let ledger = Ledger::here();
    match values["action"].as_str() {
        Some("run") => {
            let command: Vec<&str> = values["command"].as_array().into_iter().flatten().filter_map(Value::as_str).gather();
            run(&settings, &ledger, entry(&settings, values, &command.join(" "))?, &command)
        }
        Some("add") => {
            let text = values["pid"].as_str().unwrap_or_default();
            let found = text.parse().ok().filter(|pid| *pid > 1).and_then(process).ok_or_else(|| format!("amh: no process {text} runs here"))?;
            let program = crate::limits::command_of(found.pid);
            let recorded = entry(&settings, values, &program)?;
            // The folder of the process, not of who records it; macOS has no `/proc` to read it from.
            let dir = std::fs::read_link(format!("/proc/{}/cwd", found.pid)).map_or_else(|_| "an unknown folder".to_owned(), |dir| dir.display().to_string());
            let id = ledger.insert(Entry { added: true, dir, processes: vec![found], ..recorded })?;
            println!("recorded as #{id}; the entry goes when the process ends");
            Ok(0)
        }
        Some("remove") => {
            let text = values["id"].as_str().unwrap_or_default();
            let id: u64 = text.trim_start_matches('#').parse().map_err(|_| format!("amh: '{text}' is not the number of an entry"))?;
            ledger.with(|entries, _| match entries.iter().position(|entry| entry.id == id) {
                None => Err(format!("amh: there is no entry #{id}")),
                Some(at) if !entries[at].added => Err(format!("amh: #{id} was started by `amh resources run`: stop it, and its entry goes")),
                Some(at) => Ok(drop(entries.remove(at))),
            })??;
            Ok(0)
        }
        _ => {
            let words: Vec<String> = values["word"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_lowercase).gather();
            let entries = ledger.with(|entries, _| entries.clone())?;
            print!("{}", list(&machine(&settings)?, &entries, &words, &|task| Store::new(&settings).load(task).is_ok_and(|task| !task.is_active())));
            Ok(0)
        }
    }
}

/// The entries whose text has all of `words`, and what is free. Loads each shown task once.
fn list(total: &Amount, entries: &[Entry], words: &[String], closed: &dyn Fn(&str) -> bool) -> String {
    let lines = entries.iter().map(|entry| entry.line(now_s(), closed(&entry.task)));
    let mut out: String = lines.filter(|line| words.iter().all(|word| line.to_lowercase().contains(word))).map(|line| line + "\n").collect();
    if out.is_empty() {
        out = if words.is_empty() { "nothing is recorded\n" } else { "no entry has these words\n" }.to_owned();
    }
    let running = || entries.iter().filter(|entry| !entry.waiting);
    let free: Vec<&str> = total.disks.iter().filter(|disk| !running().any(|entry| entry.asked.disks.contains(disk))).map(String::as_str).gather();
    let free = if free.is_empty() { "none".to_owned() } else { free.join(", ") };
    out + &format!(
        "In all: {} of {} CPU cores, {} of {} GiB memory; free disks: {free}\n",
        cores(running().map(|entry| entry.asked.cpu_percent).sum()), cores(total.cpu_percent), gib(running().map(|entry| entry.asked.memory_mib).sum()), gib(total.memory_mib),
    )
}

/// The entry the flags describe, without its processes; refuses what the machine can never give.
fn entry(settings: &Settings, values: &Value, program: &str) -> Result<Entry, String> {
    let need = |key: &str| values[key].as_str().unwrap_or_default();
    let total = machine(settings)?;
    let mut disks: Vec<String> = values["disk"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).gather();
    disks.sort();
    disks.dedup();
    let asked = Amount { cpu_percent: scaled("--cpu-cores", need("cpu_cores"), 100.0)?, memory_mib: scaled("--memory-gib", need("memory_gib"), 1024.0)?, disks };
    let (read_gb, write_gb) = (whole("--read-gb", need("read_gb"))?, whole("--write-gb", need("write_gb"))?);
    let (added, long_running) = (values["action"] == "add", values["long_running"] == true);
    if let Some(disk) = asked.disks.iter().find(|disk| !total.disks.contains(disk)) {
        return Err(format!("amh: this machine has no disk `{disk}`; its disks: {}", total.disks.join(", ")));
    }
    if long_running && !asked.disks.is_empty() {
        return Err("amh: --long-running cannot have a --disk: nobody else would ever get it".to_owned());
    }
    if !long_running && asked.disks.is_empty() && read_gb.saturating_add(write_gb) > DISK_TURN_GB {
        return Err(format!("amh: a job that reads and writes over {DISK_TURN_GB} GB needs its turn on the disk: add --disk, one of: {}", total.disks.join(", ")));
    }
    if !added && (asked.cpu_percent > total.cpu_percent || asked.memory_mib > total.memory_mib) {
        return Err(format!("amh: too much for this machine: all entries together get {} CPU cores and {} GiB of memory", cores(total.cpu_percent), gib(total.memory_mib)));
    }
    let what = need("for").split_whitespace().gather::<Vec<_>>().join(" ");
    if what.is_empty() {
        return Err("amh: say with --for what this is, in words that others would search for".to_owned());
    }
    let named = Some(need("task_file")).filter(|name| !name.is_empty());
    let task = match (Store::new(settings).own(named), named) {
        (Ok(task), _) => task.name,
        (Err(error), Some(_)) => return Err(error),
        (Err(_), None) if actions::human_terminal() => "the human".to_owned(),
        (Err(_), None) => "unknown task".to_owned(),
    };
    Ok(Entry {
        id: 0, task, what, program: crate::limits::shown(program), dir: std::env::current_dir().unwrap_or_default().display().to_string(), since_s: now_s(),
        asked, read_gb, write_gb, long_running, added, waiting: false, processes: Vec::new(), cgroup: String::new(),
    })
}

/// The command `run` waits for, and the last signal that asked to stop it.
static CHILD: AtomicI32 = AtomicI32::new(0);
static STOPPED: AtomicI32 = AtomicI32::new(0);

extern "C" fn pass_on(signal: libc::c_int) {
    STOPPED.store(signal, SeqCst);
    let pid = CHILD.load(SeqCst);
    if pid > 0 {
        // SAFETY: kill is async-signal-safe; the child is not reaped before CHILD is cleared, so the PID is still its own.
        unsafe { libc::kill(pid, signal) };
    }
}

/// Wait for room, run the command, and return its exit status (128 + N when signal N ended it).
/// Adds 10 to 50 ms and, in a slice, 2 short-lived processes; while it waits or the command runs, 1 sleeping process.
fn run(settings: &Settings, ledger: &Ledger, entry: Entry, command: &[&str]) -> Result<u8, String> {
    let slice = settings::get(settings, "resources.slice");
    let asked = entry.asked.clone();
    // A script that is itself under `run` may call it again: it uses what its caller got. Waiting there for more could block both forever.
    let outer = std::env::var(ENTRY_VAR).ok().and_then(|id| id.parse::<u64>().ok());
    let outer = match outer {
        Some(id) => ledger.with(|entries, _| entries.iter().find(|entry| entry.id == id).cloned())?,
        None => None,
    };
    if let Some(outer) = outer {
        if entry.long_running && !outer.long_running {
            return Err(format!("amh: this runs inside entry #{}, which is not long-running: start it outside, or nobody would find it", outer.id));
        }
        let fits = asked.cpu_percent <= outer.asked.cpu_percent && asked.memory_mib <= outer.asked.memory_mib && asked.disks.iter().all(|disk| outer.asked.disks.contains(disk));
        if !fits {
            return Err(format!("amh: this runs inside entry #{}, which asked for less: ask there for all that is needed, {} CPU cores, {} GiB and the disks", outer.id, cores(asked.cpu_percent), gib(asked.memory_mib)));
        }
        let status = Command::new(command[0]).args(&command[1..]).status().map_err(|error| format!("amh: {}: {error}", command[0]))?;
        return Ok(code(status));
    }
    let long_running = entry.long_running;
    if !slice.is_empty() {
        let cap = Command::new("systemctl").args(["--user", "show", "-p", "MemoryMax", "--value", slice]).output().map_err(|error| format!("amh: systemctl: {error}"))?;
        let cap = String::from_utf8_lossy(&cap.stdout).trim().to_owned();
        if cap.parse::<u64>().is_err() {
            return Err(format!("amh: nothing was started: `resources.slice` is {slice}, which has no MemoryMax (systemd says '{cap}')"));
        }
    }
    let me = process(std::process::id() as i32).ok_or("amh: cannot read when this process started")?;
    let total = machine(settings)?;
    let id = ledger.insert(Entry { waiting: true, processes: vec![me], ..entry })?;
    let mut told = false;
    loop {
        let lacks = ledger.with(|entries, _| {
            let at = entries.iter().position(|entry| entry.id == id).ok_or_else(|| format!("amh: entry #{id} is gone from the list; nothing was started"))?;
            let lacks = in_the_way(&total, entries, &entries[at]);
            if lacks.is_empty() {
                entries[at].waiting = false;
                entries[at].since_s = now_s();
            }
            Ok::<_, String>(lacks)
        })??;
        if lacks.is_empty() {
            break;
        }
        if !told {
            eprintln!("amh: #{id} waits for its turn: {}; see `amh resources list`", lacks.join(", "));
            told = true;
        }
        std::thread::sleep(LOOK_EVERY);
    }
    let unit = format!("amh-resources-{id}.scope");
    let mut words: Vec<String> = Vec::new();
    if !slice.is_empty() {
        words = ["systemd-run", "--user", "--scope", "--quiet", "--collect"].map(str::to_owned).to_vec();
        words.push(format!("--unit={unit}"));
        words.push(format!("--slice={slice}"));
        for limit in [format!("MemoryMax={}M", asked.memory_mib), "MemorySwapMax=0".to_owned(), format!("CPUQuota={}%", asked.cpu_percent), "TasksMax=2048".to_owned()] {
            words.push("-p".to_owned());
            words.push(limit);
        }
    }
    // Something that stays is often talked to, such as a shared editor session; a job can give way to everything else.
    if !long_running {
        words.push("nice".to_owned());
        words.push("-n19".to_owned());
    }
    words.extend(command.iter().map(|word| (*word).to_owned()));
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only touches atomics and calls kill. Without SA_RESTART, so that the wait below is interrupted.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut action);
            // Ignored by our caller, such as `nohup`: then the command ignores it too.
            if action.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            action = std::mem::zeroed();
            action.sa_sigaction = pass_on as *const () as usize;
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
    let forget = || ledger.with(|entries, _| entries.retain(|entry| entry.id != id));
    let child = match Command::new(&words[0]).args(&words[1..]).env(ENTRY_VAR, id.to_string()).spawn() {
        Ok(child) => child,
        Err(error) => {
            forget()?;
            return Err(format!("amh: {}: {error}", words[0]));
        }
    };
    let pid = child.id() as i32;
    CHILD.store(pid, SeqCst);
    // A signal that came just before the child was known.
    let early = STOPPED.load(SeqCst);
    if early != 0 {
        // SAFETY: our own child, not reaped yet.
        unsafe { libc::kill(pid, early) };
    }
    // With its own process and cgroup in the entry, the command stays listed when this `amh` is killed.
    let cgroup = if slice.is_empty() { String::new() } else { scope_of(pid, &unit) };
    // A failure here costs only that; the command already runs.
    let noted = ledger.with(|entries, _| {
        if let Some(mine) = entries.iter_mut().find(|entry| entry.id == id) {
            mine.processes.extend(process(pid));
            mine.cgroup.clone_from(&cgroup);
        }
    });
    if let Err(error) = noted {
        eprintln!("{error}");
    }
    let mut stopping = false;
    let status = loop {
        if STOPPED.load(SeqCst) != 0 && !stopping {
            stopping = true;
            // Also what the command started, and by force after systemd's time limit.
            if !cgroup.is_empty() {
                let _ = Command::new("systemctl").args(["--user", "stop", "--no-block", &unit]).status();
            }
        }
        let mut status = 0;
        // SAFETY: `status` outlives the call, and the child is ours and reaped only here.
        let done = unsafe { libc::waitpid(pid, &mut status, 0) };
        if done == pid {
            CHILD.store(0, SeqCst);
            break std::process::ExitStatus::from_raw(status);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(format!("amh: lost {}: {error}", command[0]));
        }
    };
    // What the command left running in the background keeps the entry, but never the turn on a disk.
    let left = ledger.with(|entries, _| {
        entries.retain(|entry| entry.id != id || first_in(&entry.cgroup).is_some());
        if let Some(mine) = entries.iter_mut().find(|entry| entry.id == id) {
            mine.asked.disks.clear();
            mine.processes.clear();
        }
    });
    if let Err(error) = left {
        eprintln!("{error}");
    }
    if code(status) == 137 && !stopping && !cgroup.is_empty() {
        eprintln!("amh: the command was killed; if it needed more than {} GiB of memory, raise --memory-gib", gib(asked.memory_mib));
    }
    Ok(code(status))
}

/// The cgroup of `pid` once systemd moved it into `unit`; empty when it ended before.
fn scope_of(pid: i32, unit: &str) -> String {
    while let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/cgroup")) {
        if let Some(cgroup) = text.trim().rsplit_once(':').map(|(_, path)| path).filter(|path| path.ends_with(unit)) {
            return cgroup.to_owned();
        }
        if start_of(pid).is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    String::new()
}

fn code(status: std::process::ExitStatus) -> u8 {
    status.code().or_else(|| status.signal().map(|signal| 128 + signal)).unwrap_or(1) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(id: u64, cpu_percent: u32, memory_mib: u32, disks: &[&str]) -> Entry {
        Entry {
            id, task: "a.md".to_owned(), what: "x".to_owned(), program: "x".to_owned(), dir: "/".to_owned(), since_s: 0,
            asked: Amount { cpu_percent, memory_mib, disks: disks.iter().map(|d| (*d).to_owned()).gather() },
            read_gb: 0, write_gb: 0, long_running: false, added: false, waiting: true, processes: Vec::new(), cgroup: String::new(),
        }
    }

    /// 🧑 "wait behind each other, so they don't blow up CPU, memory, and I/O"
    #[test]
    fn never_over_the_machine_and_every_job_gets_its_turn_in_order() {
        let total = Amount { cpu_percent: 400, memory_mib: 1000, disks: vec!["a".to_owned(), "b".to_owned()] };
        let free = |entries: &[Entry], id: u64| in_the_way(&total, entries, entries.iter().find(|entry| entry.id == id).unwrap()).is_empty();
        let mut seed = 7_u64;
        let mut random = |below: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % below
        };
        let (mut entries, mut last, mut started): (Vec<Entry>, u64, u64) = (Vec::new(), 0, 0);
        for step in 0..20_000 {
            if step < 15_000 && entries.len() < 12 && random(2) == 0 {
                last += 1;
                let disks: &[&str] = [&[] as &[&str], &["a"], &["b"], &["a", "b"]][random(4) as usize];
                entries.push(asks(last, 1 + random(400) as u32, 1 + random(1000) as u32, disks));
            } else if let Some(at) = (!entries.is_empty()).then(|| random(entries.len() as u64) as usize) && !entries[at].waiting {
                entries.remove(at);
            }
            let ids: Vec<u64> = entries.iter().filter(|entry| entry.waiting).map(|entry| entry.id).gather();
            for id in ids {
                if free(&entries, id) {
                    let earlier: Vec<u64> = entries.iter().filter(|entry| entry.waiting && entry.id < id).map(|entry| entry.id).gather();
                    let could: Vec<bool> = earlier.iter().map(|id| free(&entries, *id)).gather();
                    entries.iter_mut().find(|entry| entry.id == id).unwrap().waiting = false;
                    started += 1;
                    let can: Vec<bool> = earlier.iter().map(|id| free(&entries, *id)).gather();
                    assert_eq!(could, can, "#{id} delayed an earlier one");
                }
            }
            let running: Vec<&Entry> = entries.iter().filter(|entry| !entry.waiting).gather();
            assert!(running.iter().map(|entry| entry.asked.cpu_percent).sum::<u32>() <= 400);
            assert!(running.iter().map(|entry| entry.asked.memory_mib).sum::<u32>() <= 1000);
            for disk in &total.disks {
                assert!(running.iter().filter(|entry| entry.asked.disks.contains(disk)).count() <= 1);
            }
            assert!(!running.is_empty() || entries.is_empty(), "jobs wait for nothing");
        }
        while let Some(at) = entries.iter().position(|entry| !entry.waiting) {
            entries.remove(at);
            for at in 0..entries.len() {
                if entries[at].waiting && free(&entries, entries[at].id) {
                    entries[at].waiting = false;
                    started += 1;
                }
            }
        }
        assert_eq!((entries.len(), started), (0, last));
    }

    #[test]
    fn a_job_that_must_wait_long_does_not_hold_up_others() {
        let total = Amount { cpu_percent: 400, memory_mib: 1000, disks: vec!["a".to_owned()] };
        let stays = Entry { waiting: false, long_running: true, ..asks(1, 10, 400, &[]) };
        let copies = Entry { waiting: false, ..asks(2, 10, 10, &["a"]) };
        let entries = [stays, copies, asks(3, 10, 700, &[]), asks(4, 10, 500, &["a"]), asks(5, 10, 500, &[]), asks(6, 10, 10, &["a"])];
        let may = |at: usize| in_the_way(&total, &entries, &entries[at]).is_empty();
        assert_eq!([may(2), may(3), may(4), may(5)], [false, false, true, false]);
    }

    #[test]
    fn an_entry_survives_its_file_and_is_found_by_its_words() {
        let entry = Entry { what: "Teamtype share of the paper".to_owned(), long_running: true, waiting: false, processes: vec![process(std::process::id() as i32).unwrap()], ..asks(3, 50, 512, &[]) };
        assert_eq!(Entry::from_json(&entry.to_json()), Some(entry.clone()));
        let total = Amount { cpu_percent: 400, memory_mib: 1024, disks: vec!["a".to_owned()] };
        let found = |words: &[&str]| list(&total, std::slice::from_ref(&entry), &words.iter().map(|w| (*w).to_owned()).gather::<Vec<_>>(), &|_| true).contains("#3 long-running");
        assert!(found(&[]) && found(&["teamtype", "long-running", "closed"]) && !found(&["teamtype", "video"]));
    }
}
