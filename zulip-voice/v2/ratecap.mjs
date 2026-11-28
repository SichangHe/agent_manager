/**
 * Hard cap on Zulip calls per key: at most `cap` calls start in any 60 s window (Zulip allows 200 per key per minute).
 * 🧑 "make it so that there's never a chance that the web app hits the rate limit ever": every call of a key must pass `take()`,
 * which waits for a free slot instead of sending, so the key's owner alone can never exceed `cap`.
 * Low-priority calls (cleanup, optional refreshes) may only use `lowCap` slots, so they never delay replies.
 * Shared by the page (zulip.mjs) and the relay (service/relay.mjs).
 */
export function createRateCap({cap, lowCap = Math.floor(cap / 2), windowMs = 60000, now = () => Date.now()}) {
  const starts = [];   // start times inside the window, oldest first
  const waiting = [];  // {low, resolve}, served high priority first, then in order
  let pausedUntil = 0, timer = null;
  const prune = () => { while (starts.length && starts[0] <= now() - windowMs) starts.shift(); };
  function pump() {
    timer = null;
    prune();
    while (waiting.length && now() >= pausedUntil) {
      const i = waiting.findIndex(w => !w.low); const pick = i >= 0 ? i : 0;
      const limit = waiting[pick].low ? lowCap : cap;
      if (starts.length >= limit) break;
      starts.push(now());
      waiting.splice(pick, 1)[0].resolve();
    }
    if (waiting.length && !timer) {
      const freeAt = starts.length ? starts[0] + windowMs + 1 : now();
      timer = setTimeout(pump, Math.max(10, pausedUntil - now(), freeAt - now()));
    }
  }
  return {
    /** Resolves when this call may start; the slot is counted from then. */
    take(low = false) { return new Promise(resolve => { waiting.push({low, resolve}); pump(); }); },
    /** Someone else on the same key used it up (a 429 arrived): nothing starts for `ms`. */
    pause(ms) { pausedUntil = Math.max(pausedUntil, now() + ms); if (timer) { clearTimeout(timer); timer = null; } pump(); },
    used: () => { prune(); return starts.length; },
    queued: () => waiting.length,
    pausedMs: () => Math.max(0, pausedUntil - now()),
  };
}
