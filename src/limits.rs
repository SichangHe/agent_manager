//! Limits on what each agent's commands use, for machines without cgroups (Macs): over the memory or CPU limit for a while, the biggest commands are paused and the agent is told.
//!
//! Settings, all under `[limits]`, normally in a machine's own env.toml:
//! - `mode`: unset (off), `log` (only write down what would be paused) or `enforce`.
//! - `cpu_cores` (2), `memory_gib` (4): per agent, all its commands together, detached ones included.
//! - `for_s` (60): how long over the limit before acting.
//! - `background` (`true`): macOS only, agents run at background priority (`taskpolicy -b`), in either mode.
//! - `exempt`: more program names never touched, comma-separated; `EXEMPT` always holds.
//! - `end_paused_s` (0, never): end a command paused for memory when its agent has not acted for this long.
//!
//! Only processes that agents started are touched, never the human's own apps. A runaway command is paused rather than killed, and its agent told.
//!
//! What was or would be paused is in `amh-limits.jsonl` in the state folder.
use crate::shared::{GatherExt as _, AddAll as _, SortShared as _};
use crate::{omnigent, settings, store::Store};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    process::Command,
    time::Duration,
};

type Settings = BTreeMap<String, String>;

pub const EVERY: Duration = Duration::from_secs(10);
/// Tell the agent again when its command is still paused after this long: a blocked agent may have missed the first message.
const REMIND_S: i64 = 30 * 60;
/// Programs never paused or slowed, by the name of the executable or of the script it runs: Omnigent, amh, the proxy, and the voice services.
/// Homebrew names the proxy `cliproxyapi`; `proxy-helpers` is its throttle and gate in Rust.
const EXEMPT: [&str; 17] = [
    "tmux", "omnigent", "amh", "amhd", "cli-proxy-api", "cliproxyapi", "codex-throttle", "proxy-helpers", "wtts", "wstt", "audio-service.py", "mac-speech.py", "stt-worker", "relay.mjs",
    "launchd", "ssh-agent", "sshd",
];
/// The agents' own programs: never paused, since a paused agent cannot be told anything.
const HARNESS: [&str; 5] = ["claude", "codex", "codex-code-mode-host", "cursor-agent", "agy"];

/// One process. `start` tells a reused PID apart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub start: String,
    pub cpu_s: f64,
    pub memory: u64,
    pub stopped: bool,
    pub command: String,
    /// The Omnigent session its environment names, and the Codex home folder's hash.
    pub session: Option<String>,
    pub codex_home: Option<String>,
}

/// The names a command runs under: its executable, and the script or module among its first arguments.
fn names(command: &str) -> Vec<&str> {
    let base = |word: &str| -> usize { word.rfind('/').map_or(0, |i| i + 1) };
    let mut words = command.split_whitespace();
    let mut out: Vec<&str> = words.next().map(|w| &w[base(w)..]).into_iter().gather();
    // Interpreters: "python -P -m omnigent.runner", "node /x/relay.mjs".
    if out.first().is_some_and(|name| ["python", "Python", "node", "bun", "deno", "uv"].iter().any(|i| name.starts_with(i))) {
        out.add_all(words.take(6).take_while(|w| !["-c", "-e", "-p", "--eval", "--print"].contains(w)).filter(|w| !w.starts_with('-')).take(1).map(|w| &w[base(w)..]));
    }
    out
}

fn is_one_of(command: &str, list: &[&str]) -> bool {
    names(command).iter().any(|name| list.iter().any(|known| name == known || (*known == "omnigent" && name.starts_with("omnigent."))))
}

/// A command as it may be written down: the names only, never arguments, which can hold secrets.
pub fn shown(command: &str) -> String {
    let script = |name: &str| {
        let ends = name.rsplit_once('.').is_some_and(|(_, end)| ["py", "js", "mjs", "cjs", "ts"].contains(&end));
        ends || name.starts_with("omnigent") || EXEMPT.contains(&name) || HARNESS.contains(&name)
    };
    // The second word may be an option's value, so it is shown only when it is plainly a program.
    names(command).into_iter().enumerate().filter(|(i, name)| *i == 0 || script(name)).map(|(_, name)| name).gather::<Vec<_>>().join(" ")
}

/// One command of an agent: the topmost process under the agent's program (or cut loose from it), with everything below.
#[derive(Clone, Debug, PartialEq)]
pub struct Tree {
    pub root: usize,
    /// Indices into the table, parents before children.
    pub all: Vec<usize>,
    /// The process in it that uses the most CPU: the root is often only the shell around it.
    pub busiest: usize,
    pub cores: f64,
    pub memory: u64,
}

/// The session of each process seen under its agent, by PID and start time.
type Seen = BTreeMap<(i32, String), String>;

/// Which session each process belongs to, `None` when nothing proves one. Its own environment decides, else its nearest ancestor's (Apple's programs hide theirs).
/// `homes` remembers which session each Codex home folder serves: Codex's app server, which runs the commands, does not name the session, but the terminal client using the same folder does.
/// `seen` remembers what was found: macOS hides the environment of its own shells, so one that is cut loose from its agent can be known only from an earlier look.
fn owners(table: &[Proc], homes: &mut BTreeMap<String, String>, seen: &mut Seen) -> Vec<Option<String>> {
    for proc in table {
        if let (Some(session), Some(home)) = (&proc.session, &proc.codex_home) {
            homes.insert(home.clone(), session.clone());
        }
    }
    let at: BTreeMap<i32, usize> = table.iter().enumerate().map(|(i, p)| (p.pid, i)).gather();
    let owners: Vec<Option<String>> = table
        .iter()
        .map(|proc| {
            let mut proc = proc;
            for _ in 0..64 {
                if let Some(session) = &proc.session {
                    return Some(session.clone());
                }
                if let Some(home) = &proc.codex_home {
                    return homes.get(home).cloned();
                }
                if let Some(session) = seen.get(&(proc.pid, proc.start.clone())).filter(|_| !at.contains_key(&proc.ppid) || proc.ppid == 1) {
                    return Some(session.clone());
                }
                proc = &table[*at.get(&proc.ppid)?];
            }
            None
        })
        .gather();
    *seen = table.iter().zip(&owners).filter_map(|(p, owner)| Some(((p.pid, p.start.clone()), owner.clone()?))).gather();
    owners
}

/// Every agent's commands. `rate` gives a process's CPU use in cores since the last look.
fn commands(table: &[Proc], owners: &[Option<String>], exempt: &[&str], rate: impl Fn(&Proc) -> f64) -> BTreeMap<String, Vec<Tree>> {
    let mut children: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
    let at: BTreeMap<i32, usize> = table.iter().enumerate().map(|(i, p)| (p.pid, i)).gather();
    for (i, proc) in table.iter().enumerate() {
        children.entry(proc.ppid).or_default().push(i);
    }
    // Never touched: exempt programs, the agents' programs, and whatever an agent's program runs under (its shell, its terminal).
    let mut kept: Vec<bool> = table.iter().map(|p| is_one_of(&p.command, exempt) || is_one_of(&p.command, &HARNESS)).gather();
    for i in 0..table.len() {
        if !kept[i] {
            continue;
        }
        let mut up = table[i].ppid;
        while let Some(&parent) = at.get(&up) {
            if kept[parent] {
                break;
            }
            kept[parent] = true;
            up = table[parent].ppid;
        }
    }
    let ours = |i: usize| owners[i].is_some() && !kept[i];
    let mut out: BTreeMap<String, Vec<Tree>> = BTreeMap::new();
    for (i, proc) in table.iter().enumerate() {
        // A root's parent is kept or somebody else's.
        if !ours(i) || at.get(&proc.ppid).is_some_and(|&p| ours(p) && owners[p] == owners[i]) {
            continue;
        }
        let mut all = vec![i];
        let mut next = 0;
        while next < all.len() {
            for &child in children.get(&table[all[next]].pid).into_iter().flatten() {
                if ours(child) && owners[child] == owners[i] {
                    all.push(child);
                }
            }
            next += 1;
        }
        let tree = Tree {
            root: i,
            busiest: all.iter().copied().max_by(|&a, &b| rate(&table[a]).total_cmp(&rate(&table[b]))).unwrap_or(i),
            cores: all.iter().map(|&i| rate(&table[i])).sum(),
            memory: all.iter().map(|&i| table[i].memory).sum(),
            all,
        };
        out.entry(owners[i].clone().unwrap_or_default()).or_default().push(tree);
    }
    out
}

/// What is over the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Over {
    Cpu,
    Memory,
}

/// The biggest commands whose pause brings the rest under `limit`.
fn pick(trees: &[Tree], limit: f64, size: impl Fn(&Tree) -> f64) -> Vec<Tree> {
    let mut sorted: Vec<&Tree> = trees.iter().gather();
    sorted.shared_sort_by(|a, b| size(b).total_cmp(&size(a)));
    let mut left: f64 = trees.iter().map(&size).sum();
    let mut out = Vec::new();
    for tree in sorted {
        if left <= limit {
            break;
        }
        left -= size(tree);
        out.push(tree.clone());
    }
    out
}

struct Limits {
    enforce: bool,
    cores: f64,
    memory: f64,
    for_s: i64,
    end_paused_s: i64,
    background: bool,
}

impl Limits {
    /// `None`: off. A number that does not parse is an error, not a default.
    fn from(settings: &Settings) -> Result<Option<Self>, String> {
        let number = |key: &str, default: f64| match settings::get(settings, key) {
            "" => Ok(default),
            text => text.parse::<f64>().ok().filter(|n| *n >= 0.0).ok_or_else(|| format!("{key} = {text}: not a number")),
        };
        let enforce = match settings::get(settings, "limits.mode") {
            "" | "off" => return Ok(None),
            "log" => false,
            "enforce" => true,
            other => return Err(format!("limits.mode = {other}: use log, enforce or off")),
        };
        #[allow(clippy::cast_possible_truncation)]
        Ok(Some(Self {
            enforce,
            cores: number("limits.cpu_cores", 2.0)?,
            memory: number("limits.memory_gib", 4.0)? * GIB,
            for_s: number("limits.for_s", 60.0)? as i64,
            end_paused_s: number("limits.end_paused_s", 0.0)? as i64,
            background: settings::get(settings, "limits.background") == "true",
        }))
    }
}

const GIB: f64 = (1u64 << 30) as f64;

/// A command paused by amh, until it runs again or is gone.
struct Paused {
    session: String,
    over: Over,
    at: i64,
    reminded: bool,
    name: String,
    procs: Vec<(i32, String)>,
}

#[derive(Default)]
pub struct Watch {
    /// CPU seconds and time of the last look, by process.
    last: BTreeMap<(i32, String), f64>,
    last_at: Option<std::time::Instant>,
    homes: BTreeMap<String, String>,
    seen: Seen,
    over_since: BTreeMap<(String, Over), i64>,
    paused: Vec<Paused>,
    slowed: BTreeSet<(i32, String)>,
}

impl Watch {
    /// Look once and act. `table` is the process list, `now` Unix seconds.
    #[allow(clippy::cast_precision_loss)]
    pub fn look(&mut self, settings: &Settings, store: &Store, table: &[Proc], now: i64) -> Result<(), String> {
        let Some(limits) = Limits::from(settings)? else {
            *self = Self::default();
            return Ok(());
        };
        let exempt: Vec<&str> = EXEMPT.into_iter().chain(settings::get(settings, "limits.exempt").split(',').map(str::trim).filter(|n| !n.is_empty())).gather();
        let owners = owners(table, &mut self.homes, &mut self.seen);
        let gap_s = self.last_at.map(|at| at.elapsed().as_secs_f64());
        let last = std::mem::take(&mut self.last);
        let rate = |proc: &Proc| {
            let before = last.get(&(proc.pid, proc.start.clone()));
            match (gap_s, before) {
                (Some(gap), Some(before)) if gap > 0.0 => (proc.cpu_s - before).max(0.0) / gap,
                _ => 0.0,
            }
        };
        let agents = commands(table, &owners, &exempt, rate);
        self.last = table.iter().map(|p| ((p.pid, p.start.clone()), p.cpu_s)).gather();
        self.last_at = Some(std::time::Instant::now());
        if limits.background && cfg!(target_os = "macos") {
            self.slow(table, &owners, &exempt);
        }
        self.follow_up(settings, store, table, &limits, now);
        let mut over_now = BTreeSet::new();
        for (session, trees) in &agents {
            // What is paused already uses no CPU, and its memory was acted on.
            let trees: Vec<Tree> = trees.iter().filter(|tree| !table[tree.root].stopped).cloned().gather();
            for (over, limit) in [(Over::Cpu, limits.cores), (Over::Memory, limits.memory)] {
                let size = |tree: &Tree| if over == Over::Cpu { tree.cores } else { tree.memory as f64 };
                let total: f64 = trees.iter().map(size).sum();
                if total <= limit {
                    continue;
                }
                let key = (session.clone(), over);
                let since = *self.over_since.entry(key.clone()).or_insert(now);
                over_now.insert(key.clone());
                if now - since < limits.for_s {
                    continue;
                }
                self.over_since.insert(key, now);
                self.act(settings, store, table, &limits, session, over, total, &pick(&trees, limit, size), now);
            }
        }
        self.over_since.retain(|key, _| over_now.contains(key));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn act(&mut self, settings: &Settings, store: &Store, table: &[Proc], limits: &Limits, session: &str, over: Over, total: f64, picked: &[Tree], now: i64) {
        let mut stopped = Vec::new();
        for tree in picked {
            let procs: Vec<(i32, String)> = tree.all.iter().map(|&i| (table[i].pid, table[i].start.clone())).gather();
            // Parents first, so none starts a replacement for a paused child.
            if limits.enforce && procs.iter().filter(|(pid, start)| signal(*pid, start, libc::SIGSTOP)).count() == 0 {
                continue;
            }
            stopped.push(tree);
            if limits.enforce {
                self.paused.push(Paused { session: session.to_owned(), over, at: now, reminded: false, name: shown(&table[tree.root].command), procs });
            }
        }
        if stopped.is_empty() {
            return;
        }
        let used = match over {
            Over::Cpu => format!("{total:.1} CPU cores (limit {})", limits.cores),
            Over::Memory => format!("{:.1} GiB of memory (limit {})", total / GIB, limits.memory / GIB),
        };
        let biggest = |tree: &Tree| match over {
            Over::Cpu => tree.busiest,
            Over::Memory => tree.all.iter().copied().max_by_key(|&i| table[i].memory).unwrap_or(tree.root),
        };
        let line = json!({"t": now, "session": session, "over": used, "for_s": limits.for_s, "paused": limits.enforce,
            "commands": stopped.iter().map(|tree| json!({"pid": table[tree.root].pid, "name": shown(&table[tree.root].command), "biggest": shown(&table[biggest(tree)].command), "biggest_pid": table[biggest(tree)].pid, "processes": tree.all.len(),
                "cores": (tree.cores * 10.0).round() / 10.0, "mib": tree.memory >> 20, "detached": table[tree.root].ppid == 1})).gather::<Vec<_>>()});
        let written = std::fs::OpenOptions::new().create(true).append(true).open(store.state_dir.join("amh-limits.jsonl")).and_then(|mut file| writeln!(file, "{line}"));
        if let Err(error) = written {
            crate::watch::log_line(&format!("limits: cannot write amh-limits.jsonl: {error}"));
        }
        crate::watch::log_line(&format!("limits: omnigent://{session}: {used}; {} {} commands", if limits.enforce { "paused" } else { "would pause" }, stopped.len()));
        if !limits.enforce {
            return;
        }
        let list: Vec<String> = stopped.iter().take(5).map(|tree| format!("- PID {} ({}, {} processes, the biggest: {})", table[tree.root].pid, shown(&table[tree.root].command), tree.all.len(), shown(&table[biggest(tree)].command))).gather();
        let more = if stopped.len() > 5 { format!("\n- and {} more: see {}", stopped.len() - 5, store.state_dir.join("amh-limits.jsonl").display()) } else { String::new() };
        let pids: Vec<String> = stopped.iter().take(5).flat_map(|tree| tree.all.iter().map(|&i| table[i].pid.to_string())).take(40).gather();
        let end = match (over, limits.end_paused_s) {
            (Over::Memory, s) if s > 0 => format!(" A paused command keeps its memory, so amh ends it if it is still paused after {} min.", s / 60),
            _ => String::new(),
        };
        tell(
            settings,
            session,
            &format!(
                "Your commands together used {used} for over {} s on this machine, so amh paused the biggest ones (SIGSTOP); nothing was killed:\n{}{more}\nYou decide: end them (`kill PID`, then `kill -CONT PID`), or make them smaller and start again, or resume them with `kill -CONT` once other work of yours has ended; still over the limit, they are paused again.{end}\nAll paused PIDs{}: {}",
                limits.for_s,
                list.join("\n"),
                if stopped.len() > 5 { " of the first 5" } else { "" },
                pids.join(" ")
            ),
        );
    }

    /// Forget commands that run again or are gone; remind once about the others, and end those paused for memory too long where that is set.
    fn follow_up(&mut self, settings: &Settings, store: &Store, table: &[Proc], limits: &Limits, now: i64) {
        self.paused.retain_mut(|paused| {
            let still: Vec<&(i32, String)> = paused.procs.iter().filter(|(pid, start)| table.iter().any(|p| p.pid == *pid && p.start == *start && p.stopped)).gather();
            if still.is_empty() {
                return false;
            }
            if limits.enforce && limits.end_paused_s > 0 && paused.over == Over::Memory && now - paused.at >= limits.end_paused_s {
                // SIGKILL on the next look for whatever ignored SIGTERM.
                let kind = if paused.reminded { libc::SIGKILL } else { libc::SIGTERM };
                for (pid, start) in still {
                    if signal(*pid, start, kind) {
                        signal(*pid, start, libc::SIGCONT);
                    }
                }
                if !paused.reminded {
                    crate::watch::log_line(&format!("limits: omnigent://{}: ended {}, paused for memory since {}", paused.session, paused.name, paused.at));
                    tell(settings, &paused.session, &format!("amh ended your command PID {} ({}): it was paused for its memory for {} min.", paused.procs[0].0, paused.name, (now - paused.at) / 60));
                }
                paused.reminded = true;
                return true;
            }
            if !paused.reminded && now - paused.at >= REMIND_S {
                paused.reminded = true;
                tell(settings, &paused.session, &format!("Your command PID {} ({}) is still paused by amh's limits after {} min. End it or resume it (`kill -CONT PID`). Details: {}", paused.procs[0].0, paused.name, (now - paused.at) / 60, store.state_dir.join("amh-limits.jsonl").display()));
            }
            true
        });
    }

    /// Put each agent's processes at background priority once; children started later inherit it.
    // Background priority suits a machine where the human works; elsewhere it would only slow agents.
    fn slow(&mut self, table: &[Proc], owners: &[Option<String>], exempt: &[&str]) {
        let alive: BTreeSet<(i32, String)> = table.iter().map(|p| (p.pid, p.start.clone())).gather();
        self.slowed.retain(|known| alive.contains(known));
        for (proc, owner) in table.iter().zip(owners) {
            let key = (proc.pid, proc.start.clone());
            if owner.is_none() || is_one_of(&proc.command, exempt) || self.slowed.contains(&key) || start_of(proc.pid).as_ref() != Some(&proc.start) {
                continue;
            }
            if let Ok(done) = Command::new("/usr/sbin/taskpolicy").args(["-b", "-p", &proc.pid.to_string()]).output()
                && done.status.success()
            {
                self.slowed.insert(key);
            }
        }
    }
}

fn tell(settings: &Settings, session: &str, text: &str) {
    if let Err(error) = omnigent::send(settings, &format!("{}{session}", omnigent::PREFIX), &crate::work::envelope("amh", text)) {
        crate::watch::log_line(&format!("limits: cannot tell omnigent://{session}: {error}"));
    }
}

/// Signal `pid` only if it is still the process that started at `start`.
fn signal(pid: i32, start: &str, signal: i32) -> bool {
    pid > 1 && start_of(pid).as_deref() == Some(start) && unsafe {
        // SAFETY: kill has no memory preconditions.
        libc::kill(pid, signal) == 0
    }
}

fn ps(args: &[&str]) -> Result<String, String> {
    let done = Command::new("ps").env("LC_ALL", "C").env("TZ", "UTC").args(args).output().map_err(|e| format!("ps: {e}"))?;
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}

pub fn start_of(pid: i32) -> Option<String> {
    let text = ps(&["-o", "lstart=", "-p", &pid.to_string()]).ok()?;
    let start = text.split_whitespace().gather::<Vec<_>>().join(" ");
    (!start.is_empty()).then_some(start)
}

/// The command line of a process; empty when it is gone.
pub fn command_of(pid: i32) -> String {
    ps(&["-ww", "-o", "command=", "-p", &pid.to_string()]).unwrap_or_default().trim().to_owned()
}

/// "1-02:03:04", "129:05.28" or "00:01" as seconds.
fn seconds(time: &str) -> Option<f64> {
    let (days, rest) = time.split_once('-').map_or(Some((0.0, time)), |(d, rest)| Some((d.parse().ok()?, rest)))?;
    rest.split(':').try_fold(0.0, |sum, part| Some(sum * 60.0 + part.parse::<f64>().ok()?)).map(|s| s + days * 86400.0)
}

/// One line of `ps -o pid=,ppid=,stat=,rss=,time=,lstart=,command=`.
fn parse(line: &str) -> Option<Proc> {
    let mut words = line.split_whitespace();
    let (pid, ppid) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
    let stat = words.next()?;
    let memory = words.next()?.parse::<u64>().ok()? * 1024;
    let cpu_s = seconds(words.next()?)?;
    let start = words.by_ref().take(5).gather::<Vec<_>>().join(" ");
    Some(Proc { pid, ppid, start, cpu_s, memory, stopped: stat.starts_with('T'), command: words.gather::<Vec<_>>().join(" "), session: None, codex_home: None })
}

/// The first value after `mark` in a command line with its environment: hexadecimal only, so nothing else of the environment is kept.
fn hex_after(text: &str, mark: &str) -> Option<String> {
    let rest = &text[text.find(mark)? + mark.len()..];
    let id: String = rest.chars().take_while(char::is_ascii_hexdigit).gather();
    (id.len() == 32).then_some(id)
}

fn agent_of(env: &str) -> Option<String> {
    hex_after(env, "OMNIGENT_RUNNER_PRIMARY_SESSION_ID=").or_else(|| hex_after(env, "MH_AGENT="))
}

/// This user's processes. The environments are read for the two markers and dropped at once: they hold tokens.
pub fn processes() -> Result<Vec<Proc>, String> {
    let uid = unsafe {
        // SAFETY: getuid has no preconditions.
        libc::getuid()
    }
    .to_string();
    let mut table: Vec<Proc> = ps(&["-ww", "-U", &uid, "-o", "pid=,ppid=,stat=,rss=,time=,lstart=,command="])?.lines().filter_map(parse).gather();
    let mut marks: BTreeMap<i32, (Option<String>, Option<String>)> = BTreeMap::new();
    if cfg!(target_os = "macos") {
        for line in ps(&["-wwE", "-U", &uid, "-o", "pid=,command="])?.lines() {
            if let Some(pid) = line.split_whitespace().next().and_then(|pid| pid.parse().ok()) {
                marks.insert(pid, (agent_of(line), hex_after(line, "/codex-native/")));
            }
        }
    } else {
        for proc in &table {
            let env = std::fs::read(format!("/proc/{}/environ", proc.pid)).unwrap_or_default();
            let env = String::from_utf8_lossy(&env);
            marks.insert(proc.pid, (agent_of(&env), hex_after(&env, "/codex-native/")));
        }
    }
    for proc in &mut table {
        (proc.session, proc.codex_home) = marks.remove(&proc.pid).unwrap_or_default();
        if let Some(memory) = footprint(proc.pid) {
            proc.memory = memory;
        }
    }
    Ok(table)
}

/// What macOS counts against a process, compressed and GPU memory included; RSS misses most of it.
#[cfg(target_os = "macos")]
fn footprint(pid: i32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: `info` is a zeroed rusage_info_v2, the struct the RUSAGE_INFO_V2 flavour fills.
    unsafe { (libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, info.as_mut_ptr().cast()) == 0).then(|| info.assume_init().ri_phys_footprint) }
}

#[cfg(not(target_os = "macos"))]
fn footprint(_: i32) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const HOME: &str = "cccccccccccccccccccccccccccccccc";

    fn proc(pid: i32, ppid: i32, command: &str, session: Option<&str>, home: Option<&str>) -> Proc {
        Proc { pid, ppid, start: format!("s{pid}"), memory: 1 << 20, command: command.into(), session: session.map(Into::into), codex_home: home.map(Into::into), ..Proc::default() }
    }

    /// Both layouts, a detached command, a voice service started by an agent, and the human's own programs.
    fn table() -> Vec<Proc> {
        vec![
            proc(10, 1, "python -P -m omnigent.host._daemon_entry --server x", None, None),
            proc(11, 10, "python -P -m omnigent.runner._zygote", None, None),
            // Claude: a tmux of its own; Apple's zsh hides its environment.
            proc(20, 1, "tmux -S /tmp/omnigent-terminal-x/tmux.sock", Some(A), None),
            proc(21, 20, "fish -c claude --resume", Some(A), None),
            proc(22, 21, "/opt/bin/claude --resume", Some(A), None),
            proc(23, 22, "/bin/zsh -c make", None, None),
            proc(24, 23, "make -j8", None, None),
            proc(25, 1, "python3 loop.py --token hunter2", Some(A), None),
            proc(26, 1, "node /x/service/relay.mjs", Some(A), None),
            proc(27, 22, "/x/python -I -m omnigent.harnesses.bridge serve-mcp", Some(A), None),
            // Codex: commands under the host's app server, which names no session; its terminal client does.
            proc(30, 11, "codex app-server", None, Some(HOME)),
            proc(31, 30, "/bin/zsh -c cargo", None, None),
            proc(32, 1, "codex resume --remote ws://x", Some(B), Some(HOME)),
            // The human's.
            proc(40, 1, "tmux new", None, None),
            proc(41, 40, "claude", None, None),
            proc(42, 41, "/bin/zsh -c make", None, None),
            proc(43, 1, "/Applications/Safari.app/Contents/MacOS/Safari", None, None),
        ]
    }

    #[test]
    fn the_proxy_is_exempt_under_each_of_its_names() {
        for command in ["/x/cli-proxy-api -config c", "/opt/homebrew/opt/cliproxyapi/bin/cliproxyapi", "/x/proxy-helpers gate --port 1"] {
            assert!(is_one_of(command, &EXEMPT), "{command}");
        }
    }

    #[test]
    fn only_commands_proven_to_be_an_agents_are_counted() {
        let table = table();
        let owners = owners(&table, &mut BTreeMap::new(), &mut Seen::new());
        let found = commands(&table, &owners, &EXEMPT, |_| 0.5);
        let pids = |session: &str| found[session].iter().map(|tree| tree.all.iter().map(|&i| table[i].pid).gather::<Vec<_>>()).gather::<Vec<_>>();
        assert_eq!(found.len(), 2);
        assert_eq!(pids(A), vec![vec![23, 24], vec![25]]);
        assert_eq!(pids(B), vec![vec![31]]);
        assert!((found[A][0].cores - 1.0).abs() < 1e-9);
        let uneven = commands(&table, &owners, &EXEMPT, |p| if p.pid == 24 { 1.0 } else { 0.1 });
        assert_eq!(table[uneven[A][0].busiest].pid, 24, "the child that works, not the shell around it");
        assert_eq!(shown(&table[7].command), "python3 loop.py", "arguments are never written down");
        for hidden in ["python3 -c s3cret=1", "node --token s3cret x.js", "node -e s3cret", "curl -H s3cret"] {
            assert!(!shown(hidden).contains("s3cret"), "{hidden}");
        }
        // Codex's app server with no client known: nothing proves the owner.
        let alone: Vec<Proc> = table.iter().filter(|p| p.pid != 32).cloned().gather();
        assert_eq!(super::owners(&alone, &mut BTreeMap::new(), &mut Seen::new())[11], None);
    }

    #[test]
    fn a_shell_that_hides_its_session_is_remembered_after_it_detaches() {
        let line = |pid: i32, ppid: i32, start: &str, command: &str| parse(&format!("{pid} {ppid} R 1000 0:01.00 Tue Jan 05 10:00:{start} 2026 {command}")).unwrap();
        let mut agent = line(20, 1, "01", "claude");
        agent.session = Some(A.into());
        let mut seen = Seen::new();
        let mut look = |table: &[Proc]| owners(table, &mut BTreeMap::new(), &mut seen);
        let mine = || Some(A.to_owned());
        assert_eq!(look(&[agent.clone(), line(21, 20, "02", "/bin/sh loop"), line(22, 1, "03", "/bin/sh other")]), [mine(), mine(), None]);
        // Cut loose, with a new child.
        assert_eq!(look(&[agent.clone(), line(21, 1, "02", "/bin/sh loop"), line(23, 21, "04", "/usr/bin/yes")]), [mine(), mine(), mine()]);
        assert_eq!(look(&[line(21, 1, "09", "/bin/sh loop")]), [None], "the PID again, but another process");
    }

    /// Not a check: the busy command of the next test. A shell would not do: macOS hides its environment.
    #[test]
    fn busy_when_asked() {
        while std::env::var_os("AMH_TEST_BUSY").is_some() {
            std::hint::spin_loop();
        }
    }

    #[test]
    fn the_biggest_commands_go_first_and_only_as_many_as_needed() {
        let tree = |root: usize, cores: f64| Tree { root, all: vec![root], busiest: root, cores, memory: 0 };
        let roots = |trees: &[Tree], limit| pick(trees, limit, |t| t.cores).iter().map(|t| t.root).gather::<Vec<_>>();
        assert_eq!(roots(&[tree(0, 0.5), tree(1, 3.0), tree(2, 1.0)], 2.0), [1]);
        // Many tiny loops of one agent count together.
        let tiny: Vec<Tree> = (0..600).map(|i| tree(i, 0.005)).gather();
        let paused = roots(&tiny, 2.0).len();
        assert!((200..=201).contains(&paused), "{paused}");
    }

    #[test]
    fn reads_ps_of_both_systems() {
        assert_eq!(seconds("129:05.28"), Some(129.0 * 60.0 + 5.28));
        assert_eq!(seconds("1-02:03:04"), Some(93784.0));
        assert_eq!(seconds("-"), None);
        let proc = parse("  25     1 T+   2544   0:03.50 Tue Jan 05 10:00:01 2026     python3 loop.py").unwrap();
        assert_eq!((proc.pid, proc.ppid, proc.stopped, proc.memory, proc.cpu_s), (25, 1, true, 2544 * 1024, 3.5));
        assert_eq!((proc.start.as_str(), proc.command.as_str()), ("Tue Jan 05 10:00:01 2026", "python3 loop.py"));
        assert_eq!(hex_after(&format!("x OMNIGENT_RUNNER_PRIMARY_SESSION_ID={A} B=1"), "SESSION_ID=").as_deref(), Some(A));
        assert_eq!(hex_after("SESSION_ID=short", "SESSION_ID="), None);
    }

    /// A real busy command, marked as an agent's by its environment: logged only in `log` mode, paused in `enforce`, left alone after it is resumed and ended.
    #[test]
    fn a_real_runaway_command_is_paused_not_killed() {
        let root = std::env::temp_dir().join(format!("amh-limits-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store { root: root.clone(), state_dir: root.clone() };
        // A session this machine's Omnigent does not know, on a port nothing listens on: the notice fails, the pause must not.
        let session = format!("{:032x}", std::process::id());
        let mut child = Command::new(std::env::current_exe().unwrap()).args(["--exact", "limits::tests::busy_when_asked"]).env("AMH_TEST_BUSY", "1").stdout(std::process::Stdio::null()).env("OMNIGENT_RUNNER_PRIMARY_SESSION_ID", &session).spawn().unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        let mine = || processes().unwrap().into_iter().filter(|p| p.pid == pid).gather::<Vec<_>>();
        let mut settings: Settings = [("limits.mode", "log"), ("limits.cpu_cores", "0.05"), ("limits.for_s", "0"), ("omnigent.url", "http://127.0.0.1:9")].map(|(k, v)| (k.into(), v.into())).into();
        let mut watch = Watch::default();
        let mut look = |settings: &Settings| {
            watch.look(settings, &store, &mine(), 1000).unwrap();
            std::thread::sleep(Duration::from_millis(1500));
            watch.look(settings, &store, &mine(), 1010).unwrap();
        };
        let logged = || std::fs::read_to_string(root.join("amh-limits.jsonl")).unwrap_or_default();
        look(&settings);
        let (after_log, log) = (mine()[0].clone(), logged());
        settings.insert("limits.mode".into(), "enforce".into());
        look(&settings);
        let after_enforce = mine()[0].clone();
        assert!(!signal(pid, "another start", libc::SIGKILL), "a reused PID is not signalled");
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(after_log.session.as_deref(), Some(session.as_str()));
        assert!(!after_log.stopped && log.contains("\"paused\":false") && log.contains(&session), "{log}");
        assert!(after_enforce.stopped, "{after_enforce:?}");
    }
}
