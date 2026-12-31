//! Runs unmodified programs under simulation: 1 seed decides time, thread order, crashes and what their peers answer.
//!
//! `shim.c` is preloaded into each program and reports here whenever a thread has to wait, and at some calls that change something.
//! 1 thread runs at a time; the time moves on when all wait.
use std::collections::BinaryHeap;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

pub const MS: u64 = 1_000_000;
pub const S: u64 = 1000 * MS;
/// The wall clock at the start of each run: 2026-12-01 00:00:00 UTC.
pub const EPOCH_S: u64 = 1_796_083_200;

/// Splitmix64.
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    pub fn between(&mut self, low: u64, high: u64) -> u64 {
        low + self.below(high - low + 1)
    }
    pub fn chance(&mut self, per_mille: u64) -> bool {
        self.below(1000) < per_mille
    }
    pub fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len() as u64) as usize]
    }
}

#[repr(C)]
struct Shared {
    now: u64,
    budget: i64,
    epoch: u64,
    rng: u64,
    epoch_s: u64,
    full: u64,
    bad_per_million: u64,
    disk_rng: u64,
    n_bad: u64,
    signal: u64,
}

#[repr(C)]
#[derive(Clone)]
struct Req {
    op: u32,
    tid: u32,
    a: u64,
    b: u64,
    c: u64,
    s: [u8; 232],
}
/// How `die` in `shim.c` ends a program.
const CANNOT: i32 = 99;
const HELLO: u32 = 0;
const POINT: u32 = 1;
const FWAIT: u32 = 2;
const FWAKE: u32 = 3;
const SLEEP: u32 = 4;
const IO: u32 = 5;
const SPAWN: u32 = 6;
const SPAWNED: u32 = 7;
const EXIT: u32 = 8;
const JOIN: u32 = 9;
const CONNECT: u32 = 10;

#[derive(Debug, Clone, PartialEq)]
enum State {
    /// Waits only for its turn, with the answer to its last call.
    Ready(i64),
    Futex { at: u64, addr: u64 },
    Sleep { at: u64 },
    /// Tries its call again when something moved since `epoch`, or at `at`.
    Io { at: u64, epoch: u64 },
    Join { tid: u32 },
    Gone,
}

struct Thread {
    proc: usize,
    tid: u32,
    /// Its folder in `/proc`.
    task: PathBuf,
    ctl: Option<OwnedFd>,
    state: State,
    /// Held back by the simulation until then, as on a busy machine.
    stalled_until: u64,
    connecting: Option<ConnId>,
}

struct Proc {
    child: Child,
    name: String,
    alive: bool,
    n_threads: u32,
    /// Killed after that many more points.
    kill_in: Option<i64>,
    /// To deliver at its next turn; 0: none.
    signal: u64,
}

/// What a program finds when it connects somewhere.
pub enum Route {
    /// Another program of this run.
    Inside,
    /// Peer number N of the world.
    Peer(u32),
    /// Fails with this error number.
    Fails(i32),
}

pub type ProcId = usize;
pub type ConnId = usize;

/// The world around the programs.
pub trait World {
    fn route(&mut self, sim: &mut Sim, from: ProcId, to: &str) -> Route;
    fn connected(&mut self, _sim: &mut Sim, _conn: ConnId, _peer: u32) {}
    /// All bytes that came on `conn` and were not taken yet.
    fn received(&mut self, sim: &mut Sim, conn: ConnId, peer: u32, bytes: &mut Vec<u8>);
    fn closed(&mut self, _sim: &mut Sim, _conn: ConnId) {}
    /// An event set with `Sim::at` is due.
    fn event(&mut self, sim: &mut Sim, event: u64);
    /// A program ended; its exit status, or `None` when a signal ended it.
    fn ended(&mut self, sim: &mut Sim, proc: ProcId, code: Option<i32>);
}

struct Conn {
    stream: Option<UnixStream>,
    peer: u32,
    inbox: Vec<u8>,
}

pub struct Config {
    /// Mean number of points between 2 forced thread switches; 0 for none.
    pub switch_every: u64,
    /// Of 1000 switches, how many hold the thread back for up to `stall_max`.
    pub stall_per_mille: u64,
    pub stall_max: u64,
}

pub struct Sim {
    pub dir: PathBuf,
    pub rng: Rng,
    pub config: Config,
    shared: *mut Shared,
    ctl: UnixListener,
    net: UnixListener,
    threads: Vec<Thread>,
    procs: Vec<Proc>,
    conns: Vec<Conn>,
    events: BinaryHeap<std::cmp::Reverse<(u64, u64, u64)>>,
    n_events: u64,
    conns_seen: u64,
    pub trace: Option<std::fs::File>,
    /// Hash of all that was decided; the same for the same seed.
    pub digest: u64,
    pub steps: u64,
    pub stopped: bool,
}

impl Sim {
    pub fn new(dir: &Path, seed: u64, config: Config) -> std::io::Result<Self> {
        let page = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(dir.join("shared"))?;
        page.set_len(4096)?;
        // SAFETY: a fresh mapping of a file of this size; it lives until `drop`.
        let shared = unsafe { libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, page.as_raw_fd(), 0) };
        if shared == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        let shared = shared.cast::<Shared>();
        let mut rng = Rng(seed);
        // SAFETY: the page is ours alone until a program starts.
        unsafe { *shared = Shared { now: S, budget: 0, epoch: 1, rng: rng.next(), epoch_s: EPOCH_S, full: 0, bad_per_million: 0, disk_rng: seed, n_bad: 0, signal: 0 } };
        for name in ["ctl", "net"] {
            let _ = std::fs::remove_file(dir.join(name));
        }
        Ok(Self {
            dir: dir.to_owned(), rng, config, shared,
            ctl: seqpacket(&dir.join("ctl"))?,
            net: UnixListener::bind(dir.join("net"))?,
            threads: vec![], procs: vec![], conns: vec![], events: BinaryHeap::new(), n_events: 0, conns_seen: 0,
            trace: None, digest: 0xcbf2_9ce4_8422_2325, steps: 0, stopped: false,
        })
    }

    pub fn now(&self) -> u64 {
        // SAFETY: only the thread that has its turn writes there, and it waits for us now.
        unsafe { std::ptr::read_volatile(&raw const (*self.shared).now) }
    }
    fn set_now(&mut self, now: u64) {
        // SAFETY: as in `now`.
        unsafe { std::ptr::write_volatile(&raw mut (*self.shared).now, now) }
    }
    fn epoch(&self) -> u64 {
        // SAFETY: as in `now`.
        unsafe { std::ptr::read_volatile(&raw const (*self.shared).epoch) }
    }
    fn moved(&mut self) {
        // SAFETY: as in `now`.
        unsafe { (*self.shared).epoch += 1 }
    }

    /// From now on the disk is full, and of a million writes to files so many fail.
    pub fn set_disk(&mut self, full: bool, bad_per_million: u64) {
        self.note(&format!("disk: full {full}, failing {bad_per_million} of a million"));
        // SAFETY: as in `now`.
        unsafe {
            std::ptr::write_volatile(&raw mut (*self.shared).full, u64::from(full));
            std::ptr::write_volatile(&raw mut (*self.shared).bad_per_million, bad_per_million);
        }
    }
    /// How many writes the disk refused or cut short.
    pub fn disk_refusals(&self) -> u64 {
        // SAFETY: as in `now`.
        unsafe { std::ptr::read_volatile(&raw const (*self.shared).n_bad) }
    }

    pub fn note(&mut self, line: &str) {
        for byte in line.bytes() {
            self.digest = (self.digest ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        let now = self.now();
        if let Some(trace) = &mut self.trace {
            let _ = writeln!(trace, "{:>12.6} {line}", now as f64 / 1e9);
        }
    }

    /// Have `World::event` called with `event` at the time `at`.
    pub fn at(&mut self, at: u64, event: u64) {
        self.n_events += 1;
        self.events.push(std::cmp::Reverse((at, self.n_events, event)));
    }

    /// Start a program inside the simulation; what it prints goes to `NAME.out` and `NAME.err`.
    pub fn start(&mut self, name: &str, program: &Path, args: &[&str], env: &[(&str, String)], shim: &Path) -> std::io::Result<ProcId> {
        let file = |end: &str| std::fs::OpenOptions::new().append(true).create(true).open(self.dir.join(format!("{name}.{end}")));
        let id = self.procs.len();
        let mut command = Command::new(program);
        command
            .args(args)
            .env_clear()
            .envs(env.iter().map(|(key, value)| (key, value)))
            .env("LD_PRELOAD", shim)
            .env("SIMRUN_DIR", &self.dir)
            .env("SIMRUN_PID", (1000 + id).to_string())
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .stdout(file("out")?)
            .stderr(file("err")?);
        // SAFETY: 1 system call between fork and exec. The same addresses in each run, so what depends on them repeats.
        unsafe {
            command.pre_exec(|| match libc::personality(libc::ADDR_NO_RANDOMIZE as libc::c_ulong) {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        let child = command.spawn()?;
        self.note(&format!("start {name} as {id}"));
        self.procs.push(Proc { child, name: name.to_owned(), alive: true, n_threads: 0, kill_in: None, signal: 0 });
        self.greet(id);
        Ok(id)
    }

    pub fn alive(&self, proc: ProcId) -> bool {
        self.procs[proc].alive
    }
    pub fn name(&self, proc: ProcId) -> &str {
        &self.procs[proc].name
    }

    /// Kill the program after `points` more of its calls that change something.
    pub fn kill_in(&mut self, proc: ProcId, points: i64) {
        self.procs[proc].kill_in = Some(points);
    }
    /// Deliver a signal at the next turn of one of its threads.
    pub fn signal(&mut self, proc: ProcId, signal: i32) {
        if self.procs[proc].alive {
            self.note(&format!("signal {signal} to {proc}"));
            self.procs[proc].signal = signal as u64;
        }
    }

    /// Take in a new thread that says hello.
    fn greet(&mut self, proc: ProcId) {
        let mut poll = libc::pollfd { fd: self.ctl.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: 1 valid entry.
        while unsafe { libc::poll(&mut poll, 1, 20_000) } != 1 {
            assert!(std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted, "program {} never said hello", self.procs[proc].name);
        }
        // SAFETY: a listening socket; the result is checked.
        let fd = unsafe { libc::accept4(self.ctl.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC) };
        assert!(fd >= 0, "accept: {}", std::io::Error::last_os_error());
        // SAFETY: just accepted, ours.
        let ctl = unsafe { OwnedFd::from_raw_fd(fd) };
        let hello = read_req(&ctl).expect("a hello");
        assert_eq!(hello.op, HELLO);
        self.procs[proc].n_threads += 1;
        let task = PathBuf::from(format!("/proc/{}/task/{}", hello.a, hello.b));
        self.threads.push(Thread { proc, tid: hello.tid, task, ctl: Some(ctl), state: State::Ready(0), stalled_until: 0, connecting: None });
    }

    pub fn send(&mut self, conn: ConnId, bytes: &[u8]) {
        if let Some(stream) = &mut self.conns[conn].stream {
            let _ = stream.write_all(bytes);
            self.moved();
        }
    }
    /// `shutdown`, not only `close`: a program that another job is starting holds a copy of the socket until it runs.
    fn cut(&mut self, conn: ConnId) {
        if let Some(stream) = self.conns[conn].stream.take() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
    pub fn hang_up(&mut self, conn: ConnId) {
        self.cut(conn);
        self.moved();
    }

    /// Run until the world stops it or the time `until`; false when nothing can go on.
    pub fn run(&mut self, world: &mut dyn World, until: u64) -> bool {
        while !self.stopped {
            if self.now() >= until {
                return false;
            }
            if !self.step(world) {
                self.note("nothing can go on");
                return false;
            }
        }
        true
    }

    fn step(&mut self, world: &mut dyn World) -> bool {
        self.steps += 1;
        let (now, epoch) = (self.now(), self.epoch());
        if self.events.peek().is_some_and(|next| next.0.0 <= now) {
            let std::cmp::Reverse((_, _, event)) = self.events.pop().expect("just seen");
            world.event(self, event);
            self.net_in(world);
            return true;
        }
        let gone = |threads: &[Thread], proc: usize, tid: u32| !threads.iter().any(|t| t.proc == proc && t.tid == tid && t.state != State::Gone);
        let mut ready = vec![];
        let mut next = self.events.peek().map_or(u64::MAX, |next| next.0.0);
        for (i, thread) in self.threads.iter().enumerate() {
            if thread.stalled_until > now {
                next = next.min(thread.stalled_until);
                continue;
            }
            let (can, at) = match &thread.state {
                State::Ready(_) => (true, 0),
                State::Futex { at, .. } | State::Sleep { at } => (*at != 0 && *at <= now, *at),
                State::Io { at, epoch: seen } => (*seen != epoch || (*at != 0 && *at <= now), *at),
                State::Join { tid } => (gone(&self.threads, thread.proc, *tid), 0),
                State::Gone => (false, 0),
            };
            if can {
                ready.push(i);
            } else if at != 0 {
                next = next.min(at);
            }
        }
        if ready.is_empty() {
            if next == u64::MAX {
                return false;
            }
            self.set_now(next);
            return true;
        }
        let i = *self.rng.pick(&ready);
        let answer = match self.threads[i].state.clone() {
            State::Ready(answer) => answer,
            State::Futex { .. } => 1,
            State::Io { epoch: seen, .. } => i64::from(seen == epoch),
            _ => 0,
        };
        self.give_turn(world, i, answer);
        true
    }

    fn give_turn(&mut self, world: &mut dyn World, i: usize, answer: i64) {
        let proc = self.threads[i].proc;
        let mut budget = match self.config.switch_every {
            0 => i64::MAX / 2,
            n => 1 + self.rng.below(2 * n) as i64,
        };
        if let Some(kill_in) = self.procs[proc].kill_in {
            budget = budget.min(kill_in.max(1));
        }
        // SAFETY: as in `now`.
        unsafe {
            (*self.shared).budget = budget;
            (*self.shared).signal = std::mem::take(&mut self.procs[proc].signal);
        }
        self.threads[i].state = State::Ready(0);
        let ctl = self.threads[i].ctl.as_ref().expect("a living thread");
        // SAFETY: 8 bytes of a local value.
        unsafe { libc::send(ctl.as_raw_fd(), (&raw const answer).cast(), 8, libc::MSG_NOSIGNAL) };
        if let Some(conn) = self.threads[i].connecting.take() {
            // It connects for real right away.
            let (stream, _) = self.net.accept().expect("the connection");
            stream.set_nonblocking(true).expect("nonblocking");
            self.conns[conn].stream = Some(stream);
            let peer = self.conns[conn].peer;
            world.connected(self, conn, peer);
        }
        let ctl = self.threads[i].ctl.as_ref().expect("a living thread");
        let request = read_req(ctl);
        // SAFETY: as in `now`.
        let left = unsafe { std::ptr::read_volatile(&raw const (*self.shared).budget) };
        if let Some(kill_in) = &mut self.procs[proc].kill_in {
            *kill_in -= budget - left;
        }
        self.net_in(world);
        let Some(request) = request else {
            // The program ended, or a thread died without a word.
            return self.reap(world, proc);
        };
        let what = String::from_utf8_lossy(&request.s).trim_end_matches('\0').replace(&*self.dir.to_string_lossy(), "DIR");
        let name = ["hello", "point", "wait", "wake", "sleep", "io", "spawn", "spawned", "exit", "join", "connect"][request.op as usize];
        self.note(&format!("{}.{} {name} {what}", proc, request.tid));
        self.threads[i].state = match request.op {
            POINT => State::Ready(0),
            FWAIT => State::Futex { at: request.b, addr: request.a },
            FWAKE => {
                let mut asleep: Vec<usize> = (0..self.threads.len())
                    .filter(|&t| self.threads[t].proc == proc && matches!(self.threads[t].state, State::Futex { addr, .. } if addr == request.a))
                    .collect();
                let mut woken = 0;
                while !asleep.is_empty() && (woken as u64) < request.b {
                    let t = asleep.swap_remove(self.rng.below(asleep.len() as u64) as usize);
                    self.threads[t].state = State::Ready(0);
                    woken += 1;
                }
                State::Ready(woken)
            }
            SLEEP => State::Sleep { at: request.a.max(1) },
            IO => State::Io { at: request.a, epoch: self.epoch() },
            SPAWN => State::Ready(i64::from(self.procs[proc].n_threads)),
            SPAWNED => {
                self.greet(proc);
                State::Ready(0)
            }
            EXIT => {
                // Only when it is really gone, so that nothing of its end, such as giving back a lock, runs beside the next thread.
                let began = std::time::Instant::now();
                while runs(&self.threads[i].task) {
                    assert!(began.elapsed().as_secs() < 20, "a thread of {} does not end", self.procs[proc].name);
                    std::thread::yield_now();
                }
                self.moved();
                self.threads[i].ctl = None;
                State::Gone
            }
            JOIN => State::Join { tid: request.a as u32 },
            CONNECT => match world.route(self, proc, &what) {
                Route::Inside => State::Ready(0),
                Route::Fails(error) => State::Ready(-i64::from(error)),
                Route::Peer(peer) => {
                    self.conns.push(Conn { stream: None, peer, inbox: vec![] });
                    self.threads[i].connecting = Some(self.conns.len() - 1);
                    State::Ready(1)
                }
            },
            op => panic!("unknown call {op}"),
        };
        if self.procs[proc].kill_in.is_some_and(|left| left <= 0) {
            self.note(&format!("kill {proc} at {what}"));
            self.kill(world, proc);
            return;
        }
        if request.op == POINT && self.rng.chance(self.config.stall_per_mille) {
            let until = self.now() + self.rng.between(1, self.config.stall_max.max(1));
            self.threads[i].stalled_until = until;
        }
    }

    /// Bytes from the programs to the peers.
    fn net_in(&mut self, world: &mut dyn World) {
        if self.conns_seen == self.epoch() {
            return;
        }
        self.conns_seen = self.epoch();
        for conn in 0..self.conns.len() {
            let Some(mut stream) = self.conns[conn].stream.take() else { continue };
            let mut buffer = [0u8; 65536];
            let mut fresh = false;
            let end = loop {
                match stream.read(&mut buffer) {
                    Ok(0) => break true,
                    Ok(n) => {
                        self.conns[conn].inbox.extend_from_slice(&buffer[..n]);
                        fresh = true;
                    }
                    Err(error) => break error.kind() != std::io::ErrorKind::WouldBlock,
                }
            };
            self.conns[conn].stream = Some(stream);
            if fresh {
                let mut inbox = std::mem::take(&mut self.conns[conn].inbox);
                let peer = self.conns[conn].peer;
                world.received(self, conn, peer, &mut inbox);
                self.conns[conn].inbox = inbox;
            }
            if end {
                self.cut(conn);
                world.closed(self, conn);
            }
        }
    }

    pub fn kill(&mut self, world: &mut dyn World, proc: ProcId) {
        if self.procs[proc].alive {
            let _ = self.procs[proc].child.kill();
            self.reap(world, proc);
        }
    }

    fn reap(&mut self, world: &mut dyn World, proc: ProcId) {
        let status = self.procs[proc].child.wait().expect("a child");
        self.procs[proc].alive = false;
        for thread in self.threads.iter_mut().filter(|t| t.proc == proc) {
            thread.state = State::Gone;
            thread.ctl = None;
        }
        self.threads.retain(|t| t.state != State::Gone || t.proc != proc);
        self.moved();
        self.net_in(world);
        // As when this machine has no threads left: not a fault of the program, and the run would not repeat.
        assert!(status.code() != Some(CANNOT), "the simulation cannot go on, see {}.err in {}", self.procs[proc].name, self.dir.display());
        self.note(&format!("ended {proc} {:?}", status.code()));
        world.ended(self, proc, status.code());
    }

    /// What each thread waits for, for a report.
    pub fn threads(&self) -> String {
        let line = |t: &Thread| format!("{}.{} {:?}", self.procs[t.proc].name, t.tid, t.state);
        self.threads.iter().filter(|t| t.state != State::Gone).map(line).collect::<Vec<_>>().join("\n")
    }
}

impl Drop for Sim {
    fn drop(&mut self) {
        for proc in &mut self.procs {
            if proc.alive {
                let _ = proc.child.kill();
                let _ = proc.child.wait();
            }
        }
        // SAFETY: mapped in `new`, not used after this.
        unsafe { libc::munmap(self.shared.cast(), 4096) };
    }
}

fn seqpacket(path: &Path) -> std::io::Result<UnixListener> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: plain socket calls on a local address; results are checked.
    unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let listener = UnixListener::from_raw_fd(fd);
        let mut at: libc::sockaddr_un = std::mem::zeroed();
        at.sun_family = libc::AF_UNIX as u16;
        for (to, from) in at.sun_path.iter_mut().zip(path.as_os_str().as_bytes()) {
            *to = *from as libc::c_char;
        }
        if libc::bind(fd, (&raw const at).cast(), size_of::<libc::sockaddr_un>() as u32) != 0 || libc::listen(fd, 128) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(listener)
    }
}

/// Whether a thread is still there, and not only until someone takes note of its end.
fn runs(task: &Path) -> bool {
    std::fs::read_to_string(task.join("stat")).is_ok_and(|stat| stat.rsplit(')').next().is_some_and(|rest| !rest.starts_with(" Z") && !rest.starts_with(" X")))
}

/// The next call of the thread at `ctl`; `None` when it is gone.
fn read_req(ctl: &OwnedFd) -> Option<Req> {
    // SAFETY: `Req` is plain numbers; the length is checked.
    unsafe {
        let mut request: Req = std::mem::zeroed();
        loop {
            let n = libc::recv(ctl.as_raw_fd(), (&raw mut request).cast(), size_of::<Req>(), 0);
            if n == size_of::<Req>() as isize {
                return Some(request);
            }
            if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
    }
}
