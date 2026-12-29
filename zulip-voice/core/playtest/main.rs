//! Text-level playtest driver: a script of timed human events goes through the voice core (`voice::Core::step`, the API the FFI and tests/traces use),
//! and what the human would experience comes out as a timeline. Run: `cargo run --release --example playtest -- script.pt` (see playtest/README.md).
use std::collections::BTreeMap;
use voice_core::grammar::Topic;
use voice_core::voice::*;

const EARCON_MS: u64 = 300;
const SAY_MS: u64 = 1500;
const CHUNK_MS: u64 = 4000;
const SWITCH_MS: u64 = 50;
const LOAD_MS: u64 = 900;
const SILENCE_FLAG_MS: u64 = 6000;
const TIMERS: [Timer; 9] = [Timer::Empty, Timer::End, Timer::Command, Timer::Choice, Timer::Verify, Timer::Pulse, Timer::PlayAck, Timer::Replace, Timer::Loading];

enum Due { Timer(usize), Sound, Chunk, Later(usize) }

struct Sh {
    core: Core, now: u64, timers: [Option<u64>; 9], sound: Option<(u64, u64)>, chunk_end: Option<u64>, later: Vec<(u64, Ev, String)>,
    topics: Vec<String>, unread: BTreeMap<String, u32>, cold: Vec<String>, current: String, prev: String, voice: bool, redirect: bool, shell_autoplay: bool,
    playing: bool, paused_mid: bool, out: Vec<String>, session: bool, speaking: BTreeMap<u64, u64>, quiet_since: u64, flagged: bool,
}
/// Speech length: a flat 1.5 s, or with PT_REALISTIC set 400 ms plus 60 ms per character (a long help takes ten seconds).
fn spoken_ms(t: &str) -> u64 { if std::env::var_os("PT_REALISTIC").is_some() { 400 + 60 * t.chars().count() as u64 } else { SAY_MS } }
fn secs(ms: u64) -> String { format!("{:>6}.{:03}", ms / 1000, ms % 1000) }
fn spoken(n: &str) -> String { n.rsplit(" > ").next().unwrap_or(n).to_string() }
fn prompt(p: &Prompt) -> String {
    match p {
        Prompt::NoConn => "No connection.".into(), Prompt::Unrecognized(t) => format!("(shown: not a command: {t})"), Prompt::DidYouMean(c) => format!("Did you mean {c}?"), Prompt::TryHelp => "Say help for commands.".into(), Prompt::Help(t) => t.clone(), Prompt::NotCommand(t) => format!("That was not a command: {t}"), Prompt::Which => "Which agent?".into(),
        Prompt::SwitchTo(n) => format!("Switch to {}? (yes/no)", spoken(n)), Prompt::Choices(ns) => format!("Which one: {}?", ns.iter().enumerate().map(|(i, n)| format!("{}) {}", i + 1, spoken(n))).collect::<Vec<_>>().join(", ")),
        Prompt::NoAgent(n) => format!("No agent called {n}."), Prompt::Paused => "Paused.".into(), Prompt::Playing => "Playing.".into(), Prompt::SendingLog => "Sending the log.".into(), Prompt::LogFailed => "The log was not sent.".into(), Prompt::MicLost(r) => format!("Microphone lost: {r}."),
        Prompt::Notice(t) => t.clone(), Prompt::Nav(n) => format!("(navigate {n:?})"), Prompt::Ignored(t) => format!("(ignored: {t})"), Prompt::Many(ps) => ps.iter().map(prompt).collect::<Vec<_>>().join(" "),
    }
}
impl Sh {
    fn line(&mut self, who: &str, text: String) { let l = format!("{} {:<6} {}", secs(self.now), who, text); self.out.push(l); }
    fn flag(&mut self, text: String) { let l = format!("{} !!     {}", secs(self.now), text); self.out.push(l); }
    fn unread_here(&self) -> u32 { *self.unread.get(&self.current).unwrap_or(&0) }
    fn ev(&mut self, ev: Ev) {
        let mut q = vec![ev];
        while let Some(ev) = q.pop() {
            let acts = self.core.step(ev, self.now);
            for a in acts { self.apply(a, &mut q); }
            self.session = self.core.session_open();
        }
    }
    fn start_reading(&mut self, why: &str, q: &mut Vec<Ev>) {
        if self.playing || self.unread_here() == 0 { if !self.playing { self.line("READ", format!("({why}: nothing to read in {})", self.current)); } return; }
        if self.sound.is_some() { self.flag(format!("reading started over a sound ({why})")); }
        if self.core.session_open() { self.flag(format!("reading started inside an open session ({why})")); }
        if self.speaking.values().any(|t| self.now.saturating_sub(*t) < 30_000) { self.flag(format!("reading started while the human is speaking ({why})")); }
        self.playing = true; self.chunk_end = Some(self.now + CHUNK_MS);
        let l = format!("{} in {}, {} unread chunk(s) left ({why})", if self.paused_mid { "resumes" } else { "starts" }, self.current, self.unread_here());
        self.line("READ", l); self.paused_mid = false; q.push(Ev::ChunkStarted);
    }
    fn change_thread(&mut self, name: String, q_delay: u64) {
        // an urgent thread redirects to the agent's own thread; the shell reports both changes
        let target = name.strip_prefix("urgent · ").filter(|_| self.redirect).map(str::to_string);
        self.later.push((self.now + q_delay, Ev::ThreadChanged { name: name.clone(), playable: false }, format!("open:{name}")));
        if let Some(t) = target { self.later.push((self.now + q_delay + 100, Ev::ThreadChanged { name: t.clone(), playable: false }, format!("open:{t}"))); }
    }
    fn apply(&mut self, a: Act, q: &mut Vec<Ev>) {
        match a {
            Act::Play | Act::ReadFrom { .. } => { self.line("CORE", "asks the shell to play".into()); self.start_reading("core Play", q); }
            Act::Pause => { if self.playing { self.playing = false; self.paused_mid = true; self.chunk_end = None; self.line("READ", "paused".into()); } }
            Act::Sound { id, ref sound } => {
                if self.sound.is_some() { self.flag("two sounds at once".into()); }
                if self.playing { self.flag("a sound plays over the reading (talking over the user's listening)".into()); }
                if matches!(sound, Sound::Urgent(..)) && (self.core.session_open() || !self.speaking.is_empty()) { self.flag("unsolicited sound while the human speaks or is in a session".into()); }
                let (txt, ms) = match sound {
                    Sound::Earcon(e) => (format!("earcon {e:?}"), EARCON_MS), Sound::Say(p) => { let t = prompt(p); let ms = spoken_ms(&t); (format!("says \"{}\"", t), ms) }
                    Sound::Announce(n) => { let t = format!("Now on {}", spoken(n)); let ms = spoken_ms(&t); (format!("says \"{}\"", t), ms) } Sound::Waiting => ("waiting sound".to_string(), 600_000), Sound::Urgent(n, s) => (format!("urgent beeps{}", if *s { format!(", says \"{}\"", spoken(n)) } else { String::new() }), 2000),
                };
                self.line("SOUND", txt); self.sound = Some((id, self.now + ms));
            }
            Act::StopSound => { if let Some((id, _)) = self.sound { self.sound = Some((id, self.now)); if std::env::var_os("PT_TRACE").is_some() { self.line("STOP", "the sound playing is cut".into()); } } }
            Act::Draft(t) => { if !t.is_empty() { self.line("DRAFT", format!("\"{t}\"")); } }
            Act::Send(t, to) => self.line("SEND", format!("reply to {}: \"{t}\"", if to.is_empty() { &self.current } else { &to })),
            Act::Unheard(us) => self.line("AUDIO", format!("the audio of speech {us:?} goes with the reply")),
            Act::SendLate { to, text, utts } => self.line("LATE", format!("to {to}, after the send by hand: \"{text}\", audio of speech {utts:?}")),
            Act::SwitchThread(n) => { self.line("SWITCH", format!("to \"{n}\"")); self.drop_play(); self.change_thread(n, SWITCH_MS); }
            Act::SwitchBack => { let p = self.prev.clone(); self.line("SWITCH", format!("back to \"{p}\"")); self.drop_play(); self.change_thread(p, SWITCH_MS); }
            Act::SwitchNext(n) => {
                // before its first thread change the core does not know the current thread: the shells ignore a name that is the current one and take the first other (as here)
                let n = if *n == self.current || n.is_empty() { self.topics.iter().find(|t| **t != self.current).cloned().unwrap_or_default() } else { n.clone() };
                self.line("SWITCH", format!("next agent \"{n}\"")); self.drop_play(); self.change_thread(n, SWITCH_MS);
            }
            Act::Navigate(n) => { self.line("NAV", format!("{n:?}")); self.start_reading("navigate", q); }
            Act::Notify(p) => self.line("TOAST", prompt(&p)),
            Act::StartTimer(t, ms) => self.timers[t as usize] = Some(self.now + ms),
            Act::CancelTimer(t) => self.timers[t as usize] = None,
            Act::Log(m) => self.line("log", m),
            Act::Autoplay(on) => self.line("autoplay", if on { "on" } else { "off" }.into()),
            Act::Flush | Act::CaptureFrom(_) | Act::UploadLog => {}
            Act::Warm(ns) => self.line("WARM", ns.join(", ")),
            Act::Heard(t) => self.line("heard", t),
        }
    }
    /// The shell stops the old thread's audio when it switches.
    fn drop_play(&mut self) { if self.playing { self.playing = false; self.chunk_end = None; self.line("READ", "stopped (switching away)".into()); } self.paused_mid = false; }
    fn fire(&mut self, d: Due) {
        match d {
            Due::Timer(i) => { self.timers[i] = None; self.ev(Ev::TimerFired(TIMERS[i])); }
            Due::Sound => { let (id, _) = self.sound.take().unwrap(); if std::env::var_os("PT_TRACE").is_some() { self.line("SOUND", "ended".into()); } self.ev(Ev::SoundDone(id)); }
            Due::Chunk => {
                self.chunk_end = None;
                let n = self.unread.entry(self.current.clone()).or_insert(0); *n = n.saturating_sub(1); let left = *n;
                if left > 0 { self.chunk_end = Some(self.now + CHUNK_MS); self.line("READ", format!("next chunk, {left} left")); }
                else { self.playing = false; self.line("READ", format!("finished everything in {}", self.current)); self.ev(Ev::ChunkEnded { more: false }); }
            }
            Due::Later(i) => {
                let (_, ev, tag) = self.later.remove(i);
                if let Some(name) = tag.strip_prefix("open:") {
                    // the shell shows the thread; `playable` is what it knows then: cached unread, or nothing yet for a cold thread
                    if self.current != name { self.prev = self.current.clone(); }
                    self.current = name.to_string(); self.playing = false; self.chunk_end = None; self.paused_mid = false;
                    let cold = self.cold.contains(&self.current);
                    let playable = !cold && self.unread_here() > 0;
                    self.line("SHOW", format!("thread {} ({} unread{})", self.current, self.unread_here(), if cold { ", not loaded yet" } else { "" }));
                    if cold { self.later.push((self.now + LOAD_MS, Ev::MessageArrived { here: true, own: false, id: 0, sender: 0 }, "loaded".into())); }
                    let _ = ev; self.ev(Ev::ThreadChanged { name: name.to_string(), playable });
                    if self.shell_autoplay && !cold { self.later.push((self.now + 50, Ev::MessageArrived { here: false, own: false, id: 0, sender: 0 }, "autoplay".into())); }
                } else if tag == "loaded" {
                    self.cold.retain(|c| *c != self.current);
                    self.line("SHOW", format!("{} loaded", self.current)); self.ev(ev);
                    if self.shell_autoplay { self.shell_autoplay_try(); }
                } else if tag == "autoplay" { self.shell_autoplay_try(); }
                else { self.ev(ev); }
            }
        }
    }
    /// The shells start reading by themselves when a thread opens with unread messages and nothing holds it (web `maybeAutoplay`).
    fn shell_autoplay_try(&mut self) {
        if self.playing || self.unread_here() == 0 || self.core.held() || self.core.suspended() || self.session || !self.speaking.is_empty() { return; }
        if self.sound.is_some() || self.core.sound_busy() { self.later.push((self.now + 200, Ev::MessageArrived { here: false, own: false, id: 0, sender: 0 }, "autoplay".into())); return; }
        let mut q = vec![]; self.start_reading("shell autoplay", &mut q); for e in q { self.ev(e); }
    }
    fn next_due(&self, until: u64) -> Option<(u64, u8, Due)> {
        let mut best: Option<(u64, u8, Due)> = None;
        let mut c = |t: u64, k: u8, d: Due| if t <= until && best.as_ref().is_none_or(|b| (t, k) < (b.0, b.1)) { best = Some((t, k, d)); };
        for (i, t) in self.timers.iter().enumerate() { if let Some(t) = t { c(*t, 0, Due::Timer(i)); } }
        if let Some((_, t)) = self.sound { c(t, 1, Due::Sound); }
        if let Some(t) = self.chunk_end { c(t, 2, Due::Chunk); }
        for (i, (t, _, _)) in self.later.iter().enumerate() { c(*t, 3, Due::Later(i)); }
        best
    }
    fn run_to(&mut self, until: u64) {
        while let Some((t, _, d)) = self.next_due(until) { self.silence_check(t); self.now = self.now.max(t); self.fire(d); }
        self.silence_check(until); self.now = self.now.max(until);
    }
    /// A flag for the longest stretch where the human gets nothing, though something is waiting to be read and nothing holds it.
    fn silence_check(&mut self, upto: u64) {
        let stuck = self.voice && self.unread_here() > 0 && !self.playing && self.sound.is_none() && self.core.idle() && self.speaking.is_empty() && !self.core.held() && !self.core.suspended();
        if !stuck { self.quiet_since = upto.max(self.now); self.flagged = false; return; }
        if !self.flagged && upto.saturating_sub(self.quiet_since) >= SILENCE_FLAG_MS {
            self.flagged = true; let at = self.quiet_since + SILENCE_FLAG_MS; let n = self.now; self.now = at;
            self.flag(format!("{} s of silence in {}: {} unread chunk(s), nothing playing, no session, no pause held", SILENCE_FLAG_MS / 1000, self.current, self.unread_here())); self.now = n;
        }
    }
}

fn kw(s: &str) -> Kw { match s { "ATTENTION" => Kw::Attention, "POTATO" => Kw::Potato, "TORNADO" => Kw::Tornado, _ => Kw::Tomato } }

fn main() {
    let path = std::env::args().nth(1).expect("usage: playtest script.pt");
    let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let mut cfg = Cfg::default();
    let mut sh = Sh { core: Core::new(), now: 0, timers: [None; 9], sound: None, chunk_end: None, later: vec![], topics: vec![], unread: BTreeMap::new(), cold: vec![], current: String::new(), prev: String::new(), voice: true, redirect: false, shell_autoplay: true, playing: false, paused_mid: false, out: vec![], session: false, speaking: BTreeMap::new(), quiet_since: 0, flagged: false };
    let mut events: Vec<(u64, usize, String)> = vec![];
    let mut errs = vec![];
    for (n, l) in src.lines().enumerate() {
        let l = l.trim();
        if l.is_empty() || l.starts_with('#') { continue; }
        if let Some(r) = l.strip_prefix("cfg ") { for kv in r.split_whitespace() { match kv.split_once('=') { Some(("autoplay", v)) => cfg.autoplay = v == "1", Some(("switch_confirm", v)) => cfg.switch_confirm = v == "1", Some(("shell_autoplay", v)) => sh.shell_autoplay = v == "1", Some(("redirect", v)) => sh.redirect = v == "1", Some(("voice", v)) => sh.voice = v == "1", _ => errs.push(format!("line {}: bad cfg {kv}", n + 1)) } } }
        else if let Some(r) = l.strip_prefix("topics ") { sh.topics = r.split('|').map(|s| s.trim().to_string()).collect(); }
        else if let Some(r) = l.strip_prefix("unread ") { for kv in r.split_whitespace() { if let Some((k, v)) = kv.split_once('=') { sh.unread.insert(k.replace("~", " "), v.parse().unwrap_or(0)); } } }
        else if let Some(r) = l.strip_prefix("cold ") { sh.cold = r.split('|').map(str::to_string).collect(); }
        else if let Some(r) = l.strip_prefix("current ") { sh.current = r.trim().to_string(); }
        else if let Some((t, rest)) = l.split_once(' ') { match t.parse::<u64>() { Ok(t) => events.push((t, n, rest.to_string())), Err(_) => errs.push(format!("line {}: unknown line: {l}", n + 1)) } }
        else { errs.push(format!("line {}: unknown line: {l}", n + 1)); }
    }
    events.sort_by_key(|e| (e.0, e.1));
    if sh.current.is_empty() { sh.current = sh.topics.first().cloned().unwrap_or_default(); }
    sh.prev = sh.topics.iter().find(|t| **t != sh.current).cloned().unwrap_or_default();
    let ts: Vec<Topic> = sh.topics.iter().enumerate().map(|(i, n)| Topic { name: n.clone(), max_id: i as u64, ..Default::default() }).collect();
    let autoplay_on = cfg.autoplay;
    sh.ev(Ev::Config(cfg)); sh.ev(Ev::Topics(ts)); sh.ev(Ev::VoiceOn(sh.voice));
    sh.line("START", format!("on {}, {} unread, voice {}, autoplay {}", sh.current, sh.unread_here(), if sh.voice { "on" } else { "off" }, if autoplay_on { "on" } else { "off" }));
    if sh.unread_here() > 0 { sh.ev(Ev::MessageArrived { here: true, own: false, id: 0, sender: 0 }); }
    let mut utt = 0u64;
    let mut end = 0;
    for (t, n, rest) in events {
        sh.run_to(t); end = end.max(t);
        let (kind, arg) = rest.split_once(' ').unwrap_or((&rest, ""));
        match kind {
            "kw" => { sh.line("HUMAN", format!("(keyword spotter hears {arg})")); sh.ev(Ev::Keyword { word: kw(arg), end_ms: t }); }
            "say" => {   // say <ms> <text>: one utterance, onset now, a partial halfway, final after <ms>
                let (ms, text) = arg.split_once(' ').unwrap_or(("1000", arg)); let ms: u64 = ms.parse().unwrap_or(1000);
                utt += 1; let u = utt; sh.line("HUMAN", format!("says (takes {ms} ms) \"{text}\"")); sh.speaking.insert(u, t); sh.ev(Ev::Onset { utt: u });
                let half = text.split_whitespace().take(text.split_whitespace().count().div_ceil(2)).collect::<Vec<_>>().join(" ");
                sh.run_to(t + ms / 2); sh.ev(Ev::Partial { utt: u, text: half });
                sh.run_to(t + ms); sh.speaking.remove(&u); sh.ev(Ev::Final { utt: u, text: text.to_string(), speech_ms: ms, no_speech: 0.0, logprob: -0.1 });
                end = end.max(t + ms);
            }
            "onset" => { utt += 1; sh.speaking.insert(utt, t); sh.line("HUMAN", "starts speaking".into()); sh.ev(Ev::Onset { utt }); }
            "partial" => { sh.ev(Ev::Partial { utt, text: arg.to_string() }); }
            "final" => { sh.speaking.remove(&utt); sh.line("HUMAN", format!("transcript \"{arg}\"")); sh.ev(Ev::Final { utt, text: arg.to_string(), speech_ms: 1200, no_speech: 0.0, logprob: -0.1 }); }
            "silence" => { sh.line("HUMAN", format!("is silent for {arg} ms")); let ms: u64 = arg.parse().unwrap_or(0); sh.run_to(t + ms); end = end.max(t + ms); }
            "message" => { let to = if arg.is_empty() { sh.current.clone() } else { arg.to_string() }; *sh.unread.entry(to.clone()).or_insert(0) += 1; sh.line("AGENT", format!("new message in {to}")); let here = to == sh.current; sh.ev(Ev::MessageArrived { here, own: false, id: 0, sender: 0 }); if here { sh.shell_autoplay_try(); } }
            "urgent" => { sh.line("AGENT", format!("urgent message in {arg}")); sh.ev(Ev::Urgent { topic: arg.to_string() }); }
            "tap" => { sh.line("HUMAN", format!("taps {arg}")); sh.ev(Ev::Tap(if arg == "send" { Tap::SendDraft } else { Tap::TogglePause })); }
            "click" => { sh.line("HUMAN", format!("clicks thread {arg}")); sh.drop_play(); sh.change_thread(arg.to_string(), 50); }
            "voice" => { sh.voice = arg == "1"; sh.line("HUMAN", format!("voice control {}", if sh.voice { "on" } else { "off" })); sh.ev(Ev::VoiceOn(sh.voice)); }
            "typing" => { sh.ev(Ev::Dictating(arg == "1")); }
            _ => errs.push(format!("line {}: unknown event {rest}", n + 1)),
        }
    }
    sh.run_to(end + 15_000);
    for e in &errs { println!("SCRIPT ERROR: {e}"); }
    for l in &sh.out { println!("{l}"); }
    println!("{} END    reading={} unread-here={} held={} suspended={} session={}", secs(sh.now), sh.playing, sh.unread_here(), sh.core.held(), sh.core.suspended(), sh.core.session_open());
}
