/**
 * One shared rate-limit gate for every Zulip call of the page. After a 429 nothing posts until the reset time Zulip gave (`Retry-After` / `X-RateLimit-Reset`);
 * callers wait on `clear()` instead of retrying on their own timers, and are released one `staggerMs` apart so the end of the wait is not a burst.
 */
export function createGate({now = Date.now, sleep = ms => new Promise(resolve => setTimeout(resolve, ms)), staggerMs = 300, random = Math.random} = {}) {
  let untilMs = 0, consecutive = 0, lastHitMs = 0, nextSlotMs = 0;
  const leftMs = () => Math.max(0, untilMs - now());
  return {
    leftMs,
    /** A 429 arrived: `askedS` is the wait Zulip asked for (0 when it said nothing). Waits at least 3 s, doubling while 429s keep coming (at most 60 s). Returns the wait in ms. */
    hit(askedS) {
      consecutive = now() - lastHitMs < 120000 ? consecutive + 1 : 1; lastHitMs = now();
      untilMs = Math.max(untilMs, now() + Math.min(60, Math.max(3, askedS) * 2 ** (consecutive - 1)) * 1000 + random() * 500);
      return leftMs();
    },
    /** Resolves when the limit is over (at once when there is none). Waiters pass one `staggerMs` apart, in call order. */
    async clear() {
      if (!leftMs()) return;
      await sleep(leftMs());
      const slot = Math.max(now(), nextSlotMs); nextSlotMs = slot + staggerMs;
      if (slot > now()) await sleep(slot - now());
      if (leftMs()) await this.clear();   // another 429 came meanwhile
    },
  };
}
