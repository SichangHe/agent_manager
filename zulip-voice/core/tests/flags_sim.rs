//! Read-flag queue: seeded random adds, failures, restarts and timers against the guarantees of `flags.rs`: no id lost, one request in flight, ids wait their batch, a failure waits its retry.
use std::collections::BTreeSet;
use voice_core::flags::*;

struct Rng(u64);
impl Rng { fn next(&mut self, n: u64) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 % n } }

fn run(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let mut f = Flags::new();
    let (mut now, mut next) = (1_000_000u64, 1u64);
    let mut want: BTreeSet<u64> = BTreeSet::new();   // added and not yet confirmed or forgotten
    let mut flying: Option<Vec<u64>> = None;
    let (mut last_add, mut last_fail) = (0u64, 0u64);
    for step in 0..300 {
        now += rng.next(2500);
        let ev = match rng.next(7) {
            0 | 1 => { let ids: Vec<u64> = (0..1 + rng.next(3)).map(|_| { next += 1; next }).collect(); want.extend(&ids); last_add = now; Ev::Add(ids) }
            2 => Ev::Tick,
            3 => Ev::Flush,
            4 | 5 if flying.is_some() => {
                let ok = rng.next(3) != 0;
                let sent = flying.take().unwrap();
                if ok { for id in &sent { want.remove(id); } } else { last_fail = now; }
                Ev::Sent { ok }
            }
            _ => { let id = *want.iter().next().unwrap_or(&0); want.remove(&id); Ev::Forget(vec![id]) }
        };
        let was_flush = matches!(ev, Ev::Flush);
        let out = f.step(ev, now);
        if !out.send.is_empty() {
            assert!(flying.is_none(), "seed {seed} step {step}: a second request while one is in flight");
            assert!(was_flush || now >= last_add + FLAG_BATCH_MS, "seed {seed} step {step}: sent before the batch delay");
            assert!(last_fail == 0 || now >= last_fail + FLAG_RETRY_MS, "seed {seed} step {step}: sent before the retry delay");
            flying = Some(out.send.clone());
        }
        let kept: BTreeSet<u64> = out.persist.iter().copied().collect();
        assert!(want.is_subset(&kept), "seed {seed} step {step}: lost {:?}", want.difference(&kept).collect::<Vec<_>>());
    }
    // calm: answer, tick until everything is out and confirmed (an answer can also start the next request)
    for _ in 0..200 {
        now += 20_000;
        let mut out = f.step(Ev::Tick, now);
        if flying.take().is_some() { out = f.step(Ev::Sent { ok: true }, now); }
        if !out.send.is_empty() { flying = Some(out.send); }
    }
    let left = f.step(Ev::Tick, now);
    assert!(flying.is_none() && left.persist.is_empty(), "seed {seed}: ids left after the calm: {left:?}");
}

#[test]
fn nothing_is_lost() {
    let n: u64 = std::env::var("SIM_RUNS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    match std::env::var("SIM_SEED").ok().and_then(|s| s.parse().ok()) { Some(s) => run(s), None => (0..n).for_each(run) }
}

/// Trace of nvim `queue_read` (2026-12-10): a scroll through a thread is one request after the quiet gap, not one per move.
#[test]
fn a_scroll_is_one_request() {
    let mut f = Flags::new();
    assert!(f.step(Ev::Add(vec![1]), 0).send.is_empty());
    assert_eq!(f.step(Ev::Add(vec![2, 3]), 1000).send, Vec::<u64>::new());
    assert_eq!(f.step(Ev::Tick, 2000).send, Vec::<u64>::new(), "the gap is counted from the last id");
    assert_eq!(f.step(Ev::Tick, 2500).send, vec![1, 2, 3]);
}

/// Trace of web `reads.mjs` (2026-12-10): a failed request is asked again later and survives a restart; our own flag coming back is ours.
#[test]
fn failure_retries_and_survives_restart() {
    let mut f = Flags::new();
    f.step(Ev::Add(vec![7]), 0);
    assert_eq!(f.step(Ev::Tick, 1500).send, vec![7]);
    let o = f.step(Ev::Sent { ok: false }, 2000);
    assert_eq!(o.persist, vec![7]);
    assert_eq!(o.wake_ms, Some(FLAG_RETRY_MS));
    assert!(f.step(Ev::Flush, 3000).send.is_empty(), "retry waits");
    assert_eq!(f.step(Ev::Tick, 2000 + FLAG_RETRY_MS).send, vec![7]);
    assert!(f.ours(7, 3000));
    assert!(!f.ours(7, 400_000));
    let mut g = Flags::new();
    assert_eq!(g.step(Ev::Restore(vec![7, 8]), 5000).send, vec![7, 8], "after a reload the saved ids go out at once");
}
