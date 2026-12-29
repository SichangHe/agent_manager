//! Deterministic simulation of playback under faults: slow and failing loads, rejected and blocked starts, stalls,
//! chunks whose audio does not follow, input sessions, and the user's skips, pauses, resumes and new messages.
//! Every run replays from its seed. Checked after every step:
//! - audio starts only outside input sessions (the app pauses what plays when one opens)
//! - audio that plays is the current item's (never an old bundle under the next highlight)
//! - items end once each, in order, from where the user last started
//! - once things are calm, every queued item gets heard and playback goes idle
use voice_core::play::{self, Event, Player, Req, Status};

/// xorshift64*: tiny, deterministic, no dependency.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 { self.0 ^= self.0 >> 12; self.0 ^= self.0 << 25; self.0 ^= self.0 >> 27; self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) }
    fn chance(&mut self, per_mille: u64) -> bool { self.next() % 1000 < per_mille }
    fn below(&mut self, n: u64) -> u64 { self.next() % n }
}

const TICK: u64 = 50;
const CHUNK_MS: u64 = 1500;

/// The glue and the audio element, as the simulation sees them.
struct World {
    p: Player,
    /// Per item: its audio follows the previous item's in the same bundle.
    follows: Vec<bool>,
    load: Option<(u64, u64, bool)>,
    start: Option<(u64, u64, u8)>,
    /// The element is playing; `Some(i)`: item `i`'s audio, `None`: audio that belongs to no current item.
    playing: bool,
    content: Option<u64>,
    pos_ms: u64,
    stalled: bool,
    moved: bool,
    next_expected: u64,
    heard: Vec<u64>,
}

impl World {
    fn feed(&mut self, rng: &mut Rng, e: Event, may_play: bool, t: u64, faulty: bool, seed: u64) -> Result<(), String> {
        if let Event::Play { start, .. } = e { self.next_expected = start; self.heard.clear(); }
        let (next, out) = play::step(self.p, e, may_play, t);
        if std::env::var("SIM_TRACE").is_ok() && t > 0 { eprintln!("t={t} {e:?} may={may_play} -> {:?} i={} n={} aw={:?} req={:?} pa={} ne={}", next.status, next.index, next.n, next.awaiting, out.req, out.pause_audio, self.next_expected); }
        self.p = next;
        if out.pause_audio { self.playing = false; }
        if out.started.is_some() && !may_play { return Err(format!("seed {seed}: playback started during an input session at t={t}")); }
        if let Some(i) = out.ended {
            if i != self.next_expected { return Err(format!("seed {seed}: item {i} ended, expected {} at t={t}", self.next_expected)); }
            self.next_expected = i + 1;
            self.heard.push(i);
        }
        match out.req {
            Req::None => {}
            Req::Load => {
                let ok = self.p.index < self.p.n && (!faulty || !rng.chance(150));
                self.load = Some((t + 50 + rng.below(if faulty { 4000 } else { 300 }), self.p.gen, ok));
            }
            Req::Start => {
                if !may_play { return Err(format!("seed {seed}: start during an input session at t={t}")); }
                // `play()` makes the element audible at once; the promise settles later
                self.playing = true; self.content = Some(self.p.index); self.pos_ms = 0; self.stalled = false;
                let r = if faulty && rng.chance(50) { 1 } else if faulty && rng.chance(50) { 2 } else { 0 };
                self.start = Some((t + 20 + rng.below(300), self.p.gen, r));
            }
        }
        if self.playing && self.content != Some(self.p.index) && self.p.status != Status::Idle {
            return Err(format!("seed {seed}: audio of {:?} plays under item {} at t={t}", self.content, self.p.index));
        }
        Ok(())
    }
}

fn run(seed: u64) -> Result<(), String> {
    let mut rng = Rng(seed | 1);
    let mut w = World { p: Player::new(), follows: Vec::new(), load: None, start: None, playing: false, content: None, pos_ms: 0, stalled: false, moved: false, next_expected: 0, heard: Vec::new() };
    let end = 25 * 60_000;
    let calm_from = 15 * 60_000;
    let mut session_until = 0u64;
    let mut t = 0u64;
    while t < end {
        let faulty = t < calm_from;
        let mut events: Vec<Event> = Vec::new();
        if faulty && rng.chance(2) { session_until = t + rng.below(20_000); events.push(Event::Pause { done: false }); }
        let may_play = t >= session_until;
        // the user
        if faulty && rng.chance(3) {
            let n = 1 + rng.below(12);
            w.follows = (0..n).map(|_| rng.chance(700)).collect();
            let start = rng.below(n);
            events.push(Event::Play { n, start });
        }
        if t < end - 4 * 60_000 && rng.chance(2) {
            let more = 1 + rng.below(5);
            for _ in 0..more { let f = rng.chance(700); w.follows.push(f); }
            events.push(Event::Append { more });
        }
        if faulty && rng.chance(3) { events.push(Event::Pause { done: rng.chance(300) }); }
        if rng.chance(if faulty { 3 } else { 20 }) { events.push(Event::Resume); }
        if !faulty && w.p.status == Status::Blocked { events.push(Event::Retry); }
        // results
        if let Some((due, gen, ok)) = w.load { if t >= due { w.load = None; events.push(Event::Loaded { gen, ok }); } }
        if let Some((due, gen, r)) = w.start { if t >= due {
            w.start = None;
            if r != 0 && gen == w.p.gen { w.playing = false; }
            events.push(Event::Started { gen, ok: r == 0, blocked: r == 1 });
        } }
        // the audio
        if w.playing && !w.stalled {
            if faulty && rng.chance(2) { w.stalled = true; }
            else {
                w.pos_ms += TICK; w.moved = true;
                if w.pos_ms >= CHUNK_MS {
                    let i = w.p.index;
                    let last = i + 1 >= w.p.n;
                    let follows = !last && w.follows.get(i as usize + 1).copied().unwrap_or(false);
                    if last || rng.chance(200) {
                        w.playing = false; events.insert(0, Event::Ended);
                    } else {
                        w.pos_ms = 0;
                        w.content = if follows { Some(i + 1) } else { None };
                        events.insert(0, Event::Boundary { contiguous: follows });
                    }
                }
            }
        }
        if t % 1000 == 0 { events.push(Event::Tick { progressed: w.moved }); w.moved = false; }
        for e in events { w.feed(&mut rng, e, may_play, t, faulty, seed)?; }
        t += TICK;
    }
    if w.p.status != Status::Idle || w.p.index != w.p.n {
        return Err(format!("seed {seed}: ended {:?} at item {} of {}", status_name(w.p.status), w.p.index, w.p.n));
    }
    Ok(())
}

fn status_name(s: Status) -> &'static str {
    match s { Status::Idle => "idle", Status::Loading => "loading", Status::Playing => "playing", Status::Paused => "paused", Status::Blocked => "blocked", Status::Error => "error" }
}

#[test]
fn simulate_play() {
    let runs: u64 = std::env::var("SIM_RUNS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    let base: u64 = std::env::var("SIM_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1);
    let failures: Vec<String> = (base..base + runs).filter_map(|s| run(s).err()).collect();
    assert!(failures.is_empty(), "{} of {runs} runs failed; first: {}", failures.len(), failures[0]);
}

/// Web, 'clip expired': the shell's URL re-mint never answers, so `Loaded` never comes. The player must not stay `Loading`: it errors after `LOAD_STALL_MS` and asks for the load again.
#[test]
fn unanswered_load_recovers() {
    let (p, o) = play::step(Player::new(), Event::Play { n: 2, start: 0 }, true, 0);
    assert!(o.req == Req::Load && p.status == Status::Loading);
    let (p, o) = play::step(p, Event::Tick { progressed: false }, true, play::LOAD_STALL_MS);
    assert!(o.req == Req::None && p.status == Status::Loading, "too early");
    let (p, o) = play::step(p, Event::Tick { progressed: false }, true, play::LOAD_STALL_MS + 1);
    assert!(p.status == Status::Error && o.interrupt, "an unanswered load becomes an error");
    let (stale, _) = play::step(p, Event::Loaded { gen: p.gen, ok: true }, true, play::LOAD_STALL_MS + 2);
    assert!(stale == p, "the late answer is ignored");
    let (p, o) = play::step(p, Event::Tick { progressed: false }, true, play::LOAD_STALL_MS + 1 + play::RETRY_CAP_MS);
    assert!(o.req == Req::Load && p.status == Status::Loading && p.index == 0, "the same item loads again");
}
