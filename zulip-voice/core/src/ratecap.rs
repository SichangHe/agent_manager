//! Hard cap on Zulip calls per key: at most `cap` call starts in any window of `window_ms`.
//!
//! 🧑 "make it so that there's never a chance that the web app hits the rate limit ever and you need to guarantee this in the future 100%."
//! The guarantee is `history_ok`: any `cap + 1` consecutive starts span at least `window_ms`, so no window that long holds more than `cap`.
//! Verus proves every `try_take` keeps it. `pause` (a 429 caused by another user of the key) and the low lane only refuse more.
use vstd::prelude::*;

verus! {

/// `h`: every start ever granted, oldest first (ghost). The guarantee.
pub open spec fn history_ok(h: Seq<u64>, cap: nat, window: u64) -> bool {
    &&& forall|i: int, j: int| 0 <= i <= j < h.len() ==> h[i] <= h[j]
    &&& forall|k: int| cap <= k < h.len() ==> #[trigger] h[k] - h[k - cap] >= window
}

pub struct RateCap {
    pub cap: u64,
    pub low_cap: u64,
    pub window_ms: u64,
    /// Starts still inside the window, oldest first: the newest `starts.len()` entries of `history`.
    pub starts: Vec<u64>,
    pub paused_until: u64,
    /// Latest time seen; time never goes back.
    pub now: u64,
    pub history: Ghost<Seq<u64>>,
}

/// Why a call may not start yet, and when to ask again.
pub enum Refusal {
    Full { retry_at: u64 },
    Paused { retry_at: u64 },
}

impl RateCap {
    pub open spec fn wf(&self) -> bool {
        &&& 0 < self.cap <= 1000
        &&& self.low_cap <= self.cap
        &&& 0 < self.window_ms
        &&& self.starts.len() <= self.cap
        &&& self.starts.len() <= self.history@.len()
        &&& self.starts@ =~= self.history@.subrange(self.history@.len() - self.starts.len(), self.history@.len() as int)
        &&& history_ok(self.history@, self.cap as nat, self.window_ms)
        &&& forall|i: int| 0 <= i < self.history@.len() ==> self.history@[i] <= self.now
        // everything no longer buffered has left the window
        &&& forall|i: int| 0 <= i < self.history@.len() - self.starts.len() ==> self.history@[i] as int + self.window_ms as int <= self.now as int
    }

    pub open spec fn time(&self) -> u64 { self.now }

    pub fn new(cap: u64, low_cap: u64, window_ms: u64) -> (r: RateCap)
        requires 0 < cap <= 1000, low_cap <= cap, 0 < window_ms,
        ensures r.wf(), r.history@.len() == 0, r.cap == cap, r.window_ms == window_ms,
    {
        RateCap { cap, low_cap, window_ms, starts: Vec::new(), paused_until: 0, now: 0, history: Ghost(Seq::empty()) }
    }

    /// Advances the clock to `now` (never backwards) and drops starts that left the window.
    fn advance(&mut self, now: u64)
        requires old(self).wf(),
        ensures self.wf(), self.history@ == old(self).history@, self.cap == old(self).cap, self.low_cap == old(self).low_cap,
            self.window_ms == old(self).window_ms, self.paused_until == old(self).paused_until, self.now == (if now > old(self).now { now } else { old(self).now }),
    {
        if now > self.now { self.now = now; }
        while self.starts.len() > 0 && self.now >= self.window_ms && self.starts[0] <= self.now - self.window_ms
            invariant self.wf(), self.history@ == old(self).history@, self.cap == old(self).cap, self.low_cap == old(self).low_cap,
                self.window_ms == old(self).window_ms, self.paused_until == old(self).paused_until, self.now == (if now > old(self).now { now } else { old(self).now }),
            decreases self.starts.len(),
        {
            let ghost n = self.history@.len() as int;
            let ghost k = self.starts.len() as int;
            assert(self.starts@[0] == self.history@[n - k]);
            self.starts.remove(0);
            assert forall|i: int| 0 <= i < n - (k - 1) implies self.history@[i] as int + self.window_ms as int <= self.now as int by {
                if i < n - k {} else { assert(i == n - k); }
            }
            assert(self.starts@ =~= self.history@.subrange(n - (k - 1), n));
        }
    }

    /// Asks to start one call at `now`. `low`: optional work (cleanup, live previews), limited to `low_cap`.
    pub fn try_take(&mut self, now: u64, low: bool) -> (r: Result<(), Refusal>)
        requires old(self).wf(),
        ensures self.wf(), self.cap == old(self).cap, self.window_ms == old(self).window_ms,
            r is Ok ==> self.history@ == old(self).history@.push(self.time()),
            r is Err ==> self.history@ == old(self).history@,
            // the time recorded is the caller's (or the latest one seen, when the caller's clock went back)
            self.time() == (if now > old(self).time() { now } else { old(self).time() }),
            // a pause refuses until it is over, and the low lane keeps to its own cap
            self.time() < old(self).paused_until ==> r is Err, self.paused_until == old(self).paused_until, self.low_cap == old(self).low_cap,
            low && r is Ok ==> self.starts.len() <= self.low_cap,
    {
        self.advance(now);
        if self.now < self.paused_until { return Err(Refusal::Paused { retry_at: self.paused_until }); }
        let limit = if low { self.low_cap } else { self.cap };
        if self.starts.len() as u64 >= limit {
            let retry_at = if self.starts.len() > 0 { self.starts[0].saturating_add(self.window_ms) } else { self.now.saturating_add(self.window_ms) };
            return Err(Refusal::Full { retry_at });
        }
        let ghost h = self.history@;
        let ghost n = h.len() as int;
        let ghost cap = self.cap as int;
        proof {
            // the start `cap` places back is no longer buffered, so it left the window
            if n >= cap { assert(n - cap < n - self.starts.len()); }
        }
        self.starts.push(self.now);
        self.history = Ghost(h.push(self.now));
        assert(self.starts@ =~= self.history@.subrange(self.history@.len() - self.starts.len(), self.history@.len() as int));
        Ok(())
    }

    /// Another user of the key caused a 429: nothing starts before `until`.
    pub fn pause(&mut self, until: u64)
        requires old(self).wf(),
        ensures self.wf(), self.history@ == old(self).history@, self.cap == old(self).cap, self.window_ms == old(self).window_ms,
            self.paused_until >= until, self.paused_until >= old(self).paused_until, self.time() == old(self).time(), self.low_cap == old(self).low_cap,
    {
        if until > self.paused_until { self.paused_until = until; }
    }

    /// Starts in the current window (for display).
    pub fn used(&self) -> usize { self.starts.len() }
}

} // verus!
