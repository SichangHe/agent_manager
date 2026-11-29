//! Deterministic simulation of the human's Zulip key under faults: page, relay and Neovim share one key,
//! the network drops requests, loses answers and goes offline for a while. Every run replays from its seed.
//! Checked on every run:
//! - no 429 ever, while the users' caps add up to at most Zulip's 200/min
//! - every message the user sent reaches the server exactly once, or ends visibly failed or cancelled
//! - once the network is back for good, every message that is not cancelled gets delivered
use voice_core::outbox::{self, CheckOutcome, Event, PostOutcome, Request, State};
use voice_core::ratecap::RateCap;

/// xorshift64*: tiny, deterministic, no dependency.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 { self.0 ^= self.0 >> 12; self.0 ^= self.0 << 25; self.0 ^= self.0 >> 27; self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) }
    fn chance(&mut self, per_mille: u64) -> bool { self.next() % 1000 < per_mille }
    fn below(&mut self, n: u64) -> u64 { self.next() % n }
}

const ZULIP_LIMIT: usize = 200;
const WINDOW: u64 = 60_000;

/// Zulip's view: one sliding-window counter for the key, and the posted messages (by local id).
struct Server { calls: Vec<u64>, posted: Vec<u64>, too_many: u64 }
impl Server {
    /// Counts one call at `t`; false means Zulip answers 429.
    fn admit(&mut self, t: u64) -> bool {
        self.calls.retain(|&c| c + WINDOW > t);
        if self.calls.len() >= ZULIP_LIMIT { self.too_many += 1; return false; }
        self.calls.push(t);
        true
    }
}

struct Msg { local_id: u64, state: State, pending: Option<(u64, Request)> }

fn run(seed: u64) -> Result<(), String> {
    let mut rng = Rng(seed | 1);
    let mut server = Server { calls: Vec::new(), posted: Vec::new(), too_many: 0 };
    // the three users of the human's key and their caps (page 100, relay 20, Neovim 60)
    let mut page = RateCap::new(100, 50, WINDOW);
    let mut others = [(RateCap::new(20, 5, WINDOW), 0u64), (RateCap::new(60, 30, WINDOW), 0u64)];
    let mut msgs: Vec<Msg> = Vec::new();
    let end = 20 * 60_000;   // 20 minutes
    let calm_from = 15 * 60_000;   // network perfect from here: liveness
    let mut offline_until = 0u64;
    let mut t = 0u64;
    while t < end {
        let faulty = t < calm_from;
        if faulty && rng.chance(2) { offline_until = t + rng.below(30_000); }
        let online = t >= offline_until;
        // the other users hammer the key as hard as their caps allow
        for (cap, _) in others.iter_mut() {
            while cap.try_take(t, rng.chance(300)).is_ok() {
                if !server.admit(t) { return Err(format!("seed {seed}: 429 for another user at t={t}")); }
            }
        }
        // the user sends now and then, and sometimes cancels
        if msgs.len() < 40 && rng.chance(20) { msgs.push(Msg { local_id: msgs.len() as u64, state: State::Queued { attempt: 0, not_before: 0, unsure: false }, pending: None }); }
        if faulty && rng.chance(3) && !msgs.is_empty() {
            let i = rng.below(msgs.len() as u64) as usize;
            if msgs[i].pending.is_none() { msgs[i].state = outbox::step(msgs[i].state, Event::Cancel, t).0; }
        }
        // the page also polls and refreshes: background calls through the same cap
        if rng.chance(300) { if page.try_take(t, true).is_ok() && !server.admit(t) { return Err(format!("seed {seed}: 429 for page background at t={t}")); } }
        for m in msgs.iter_mut() {
            // an answer arrives
            if let Some((due, req)) = m.pending { if t >= due {
                m.pending = None;
                let lost = faulty && rng.chance(150) || !online;
                let ev = match req {
                    Request::Post => {
                        // the post may land on the server even when its answer is lost
                        let landed = !faulty || !rng.chance(100);
                        if landed { server.posted.push(m.local_id); }
                        if lost { Event::Posted(PostOutcome::Unknown) } else if landed { Event::Posted(PostOutcome::Ok { server_id: m.local_id }) } else { Event::Posted(PostOutcome::Refused) }
                    }
                    Request::Check => if lost { Event::Checked(CheckOutcome::Unknown) }
                        else if server.posted.contains(&m.local_id) { Event::Checked(CheckOutcome::Found { server_id: m.local_id }) } else { Event::Checked(CheckOutcome::Absent) },
                    Request::None => continue,
                };
                m.state = outbox::step(m.state, ev, t).0;
            } }
            if m.pending.is_some() { continue; }
            // the user retries failed messages once the network is calm
            if !faulty && matches!(m.state, State::Failed) { m.state = outbox::step(m.state, Event::Retry, t).0; }
            let (next, req) = outbox::step(m.state, Event::Tick { now: t, online }, t);
            if matches!(req, Request::None) { m.state = next; continue; }
            // a request goes out only through the cap; refused means try again next tick
            if page.try_take(t, false).is_err() { continue; }
            if !server.admit(t) { return Err(format!("seed {seed}: 429 for the page at t={t}")); }
            m.state = next;
            m.pending = Some((t + 100 + rng.below(if faulty { 5_000 } else { 500 }), req));
        }
        t += 50;
    }
    // exactly once, and liveness
    for m in &msgs {
        let n = server.posted.iter().filter(|&&id| id == m.local_id).count();
        if n > 1 { return Err(format!("seed {seed}: message {} posted {n} times", m.local_id)); }
        match m.state {
            State::Delivered { .. } if n == 1 => {}
            State::Cancelled => {}
            s => return Err(format!("seed {seed}: message {} ended in {} with {n} on the server", m.local_id, name(s))),
        }
    }
    if server.too_many > 0 { return Err(format!("seed {seed}: {} 429s", server.too_many)); }
    Ok(())
}

fn name(s: State) -> &'static str {
    match s { State::Queued { .. } => "queued", State::Posting { .. } => "posting", State::Checking { .. } => "checking", State::Delivered { .. } => "delivered", State::Failed => "failed", State::Cancelled => "cancelled" }
}

#[test]
fn simulate() {
    let runs: u64 = std::env::var("SIM_RUNS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    let base: u64 = std::env::var("SIM_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1);
    let failures: Vec<String> = (base..base + runs).filter_map(|s| run(s).err()).collect();
    assert!(failures.is_empty(), "{} of {runs} runs failed; first: {}", failures.len(), failures[0]);
}
