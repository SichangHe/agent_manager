//! The outgoing queue (`send.rs`) against a shell that answers late, wrongly or never, and a connection that comes and goes.
//! Guarantee checked after every step: a send ends as sent or failed (the human can retry) within `SEND_BUDGET_MS` of online time
//! while it is the head of its thread's queue; never pending forever, whatever the shell does or fails to do.
//! A message behind another one of its thread does not spend its budget; a silent shell ends every queued message as failed.
//! Every run replays from its seed (`SIM_SEED=S`, `SIM_RUNS=N`).
use std::collections::BTreeMap;
use voice_core::send::{Sender, SEND_BUDGET_MS};

struct Rng(u64);
impl Rng { fn next(&mut self, n: u64) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 % n } }

const US: char = '\u{1f}';
const RS: char = '\u{1e}';

#[derive(Default)]
struct World { state: BTreeMap<String, &'static str>, spent: BTreeMap<String, u64>, order: Vec<(String, String)>, asked: Vec<(String, bool, u64)> }

impl World {
    fn pending(&self, id: &str) -> bool { matches!(self.state.get(id), Some(&"queued") | Some(&"sending")) }
    fn apply(&mut self, out: &str, now: u64) {
        for rec in out.split(RS).filter(|r| !r.is_empty()) {
            let f: Vec<&str> = rec.split(US).collect();
            match f[0] {
                "state" => { let n: &'static str = match f[2] { "sending" => "sending", "queued" => "queued", "failed" => "failed", "sent" => "sent", _ => "other" }; self.state.insert(f[1].into(), n); if n == "sent" || n == "failed" { self.asked.retain(|a| a.0 != f[1]); } }
                "post" => self.asked.push((f[1].into(), false, now)),
                "check" => self.asked.push((f[1].into(), true, now)),
                _ => {}
            }
        }
    }
}

fn run(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let mut s = Sender::new();
    let mut w = World::default();
    let (mut now, mut online, mut n) = (1_000_000u64, true, 0u32);
    let silent_after = 150 + rng.next(100);   // from here the shell answers nothing at all
    for step in 0..400u64 {
        let dt = match rng.next(10) { 0 => rng.next(200_000), 1..=3 => rng.next(30_000), _ => rng.next(2_000) };
        // online time passes for the head of each thread's queue
        let mut seen: Vec<&str> = vec![];
        let heads: Vec<String> = w.order.iter().filter(|(id, k)| { let h = w.pending(id) && !seen.contains(&k.as_str()); if w.pending(id) { seen.push(k); } h }).map(|o| o.0.clone()).collect();
        if online { for id in heads { *w.spent.entry(id).or_default() += dt; } }
        now += dt;
        let silent = step >= silent_after;
        let mut reconnect = false;
        let out = match rng.next(8) {
            0 | 1 => {   // a new message
                n += 1; let id = format!("m{n}"); let key = format!("t{}", rng.next(2)); let voice = rng.next(2);
                w.order.push((id.clone(), key.clone())); w.spent.insert(id.clone(), 0);
                s.step(0, &format!("{id}{US}{key}{US}text {n}"), voice as f64, online as u8 as f64, now)
            }
            2 => { online = !online; if online { reconnect = true; s.step(7, "", 0.0, 0.0, now) } else { s.step(1, "", 0.0, 0.0, now) } }
            3 => {   // the human retries a failed one
                let failed: Vec<String> = w.state.iter().filter(|(_, v)| **v == "failed").map(|(k, _)| k.clone()).collect();
                if failed.is_empty() { s.step(1, "", online as u8 as f64, 0.0, now) } else { let id = failed[rng.next(failed.len() as u64) as usize].clone(); w.spent.insert(id.clone(), 0); s.step(5, &id, 0.0, 0.0, now) }
            }
            4 | 5 if !silent && !w.asked.is_empty() => {   // the shell answers one request: delivered, refused, no answer, or a check that finds nothing
                let (id, check, _) = w.asked.remove(rng.next(w.asked.len() as u64) as usize);
                if check { s.step(3, &id, rng.next(2) as f64, 0.0, now) } else { s.step(2, &id, rng.next(4) as f64, 100.0 + n as f64, now) }
            }
            _ => s.step(1, "", online as u8 as f64, 0.0, now),
        };
        // a state that returns to queued/sending after `failed` (retry, reconnect) starts a new budget
        if reconnect { for id in w.spent.keys().cloned().collect::<Vec<_>>() { if out.contains(&format!("expired{US}{id}{US}")) { w.spent.insert(id, 0); } } }   // a message that failed and was retried by the reconnect in one step starts again
        let before: BTreeMap<String, &'static str> = w.state.clone();
        w.apply(&out, now);
        for (id, st) in &w.state { if (*st == "queued" || *st == "sending") && before.get(id) == Some(&"failed") { w.spent.insert(id.clone(), 0); } }
        for (id, _) in &w.order {
            if w.pending(id) { assert!(w.spent[id] <= SEND_BUDGET_MS, "seed {seed} step {step}: {id} pending for {} ms of online time (state {:?})", w.spent[id], w.state[id]); }
        }
    }
    // the shell now says nothing: with the connection up, every message ends as sent or failed
    online = true; now += 1;
    let out = s.step(7, "", 0.0, 0.0, now); w.apply(&out, now);
    for _ in 0..200 {
        now += SEND_BUDGET_MS;
        let out = s.step(1, "", 1.0, 0.0, now); w.apply(&out, now);
        // failed ones come back on reconnect only; a tick does not retry them
    }
    for (id, _) in &w.order {
        assert!(!w.pending(id), "seed {seed}: {id} is still {:?} after a silent shell and {} s online", w.state.get(id), 200 * SEND_BUDGET_MS / 1000);
    }
}

#[test]
fn a_send_never_stays_pending() {
    if let Some(seed) = std::env::var("SIM_SEED").ok().and_then(|s| s.parse().ok()) { run(seed); return; }
    let runs: u64 = std::env::var("SIM_RUNS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    for seed in 1..=runs { run(seed); }
}
