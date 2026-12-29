//! Deterministic simulation of the event connection under faults: lost answers, outages, expired queues, kicks, stalls.
//! Every run replays from its seed. Checked on every run:
//! - at most one request in flight
//! - within one queue, events arrive in order with no gap and no repeat
//! - once the network is calm, the client catches up with every event and shows Live
use voice_core::conn::{self, Action, Conn, Event, PollOutcome, Status};

/// xorshift64*: tiny, deterministic, no dependency.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 { self.0 ^= self.0 >> 12; self.0 ^= self.0 << 25; self.0 ^= self.0 >> 27; self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) }
    fn chance(&mut self, per_mille: u64) -> bool { self.next() % 1000 < per_mille }
    fn below(&mut self, n: u64) -> u64 { self.next() % n }
}

#[derive(Clone, Copy)]
enum Req { Register, Poll { from: i64 } }

fn run(seed: u64) -> Result<(), String> {
    let mut rng = Rng(seed | 1);
    let mut latest: i64 = -1;
    // the server's queue for this client: `Some(epoch)` while it exists
    let mut queue_alive = false;
    let mut c = Conn::new();
    // the request in flight: (answer due, request, aborted)
    let mut pending: Option<(u64, Req, bool)> = None;
    let mut last_applied: Option<i64> = None;
    let end = 20 * 60_000;
    let calm_from = 15 * 60_000;
    let mut offline_until = 0u64;
    let mut t = 0u64;
    while t < end {
        let faulty = t < calm_from;
        if faulty && rng.chance(2) { offline_until = t + rng.below(40_000); }
        let online = t >= offline_until;
        if t < end - 120_000 && rng.chance(20) { latest += 1; }
        if faulty && rng.chance(1) { queue_alive = false; }
        let mut events = vec![Event::Tick { now: t }];
        if faulty && rng.chance(3) { events.push(Event::Kick); }
        if let Some((due, req, aborted)) = pending { if t >= due {
            pending = None;
            let lost = !online || faulty && rng.chance(100);
            events.push(match req {
                Req::Register if lost => Event::Registered(None),
                Req::Register => { queue_alive = true; Event::Registered(Some(latest)) }
                Req::Poll { .. } if aborted => Event::Polled(PollOutcome::Aborted),
                Req::Poll { .. } if lost => Event::Polled(PollOutcome::Failed),
                Req::Poll { .. } if !queue_alive => Event::Polled(PollOutcome::BadQueue),
                Req::Poll { .. } if faulty && rng.chance(20) => Event::Polled(PollOutcome::RateLimited { retry_at: t + rng.below(10_000) }),
                Req::Poll { from } => {
                    let start = last_applied.map_or(from, |a| a.max(from));
                    for id in (from + 1)..=latest {
                        if id <= start { continue; }
                        if last_applied.is_some_and(|a| id != a + 1) { return Err(format!("seed {seed}: event {id} after {last_applied:?}")); }
                        last_applied = Some(id);
                    }
                    if from < start { return Err(format!("seed {seed}: poll from {from} repeats events up to {start}")); }
                    Event::Polled(PollOutcome::Ok { max_id: (latest > from).then_some(latest) })
                }
            });
        } }
        for e in events {
            let (next, action) = conn::step(c, e, t);
            c = next;
            match action {
                Action::None => {}
                Action::Register | Action::Poll { .. } => {
                    if pending.is_some() { return Err(format!("seed {seed}: two requests in flight at t={t}")); }
                    let req = match action { Action::Poll { last_event_id, .. } => Req::Poll { from: last_event_id }, _ => Req::Register };
                    let long = matches!(action, Action::Poll { dont_block: false, .. }) && latest == c.queue.unwrap_or(latest);
                    let stall = faulty && rng.chance(10);
                    pending = Some((t + 50 + rng.below(if stall { 200_000 } else if long { 30_000 } else { 2_000 }), req, false));
                }
                Action::Abort => { if let Some(p) = pending.as_mut() { p.0 = t; p.2 = true; } }
                Action::Init { .. } => { last_applied = c.queue; }
            }
        }
        t += 50;
    }
    if last_applied != Some(latest) && latest >= 0 { return Err(format!("seed {seed}: ended at {last_applied:?}, latest {latest}")); }
    if c.status() != Status::Live { return Err(format!("seed {seed}: not live at the end")); }
    Ok(())
}

#[test]
fn simulate_conn() {
    let runs: u64 = std::env::var("SIM_RUNS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    let base: u64 = std::env::var("SIM_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1);
    let failures: Vec<String> = (base..base + runs).filter_map(|s| run(s).err()).collect();
    assert!(failures.is_empty(), "{} of {runs} runs failed; first: {}", failures.len(), failures[0]);
}
