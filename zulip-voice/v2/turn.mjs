/**
 * One tab of this browser speaks or listens at a time (playtest 2026-12-23: with the app open in two tabs a message was read aloud by both at once).
 * A tab has the turn while it reads aloud, listens or dictates; it is a Web Lock, so a closed or crashed tab loses it by itself.
 * `ask()`: take it if no other tab has it. `take()`: take it from the other tab too (the human pressed play or listen here); that tab's `onLost` runs. `free()`: give it back, a moment later
 * (`ask()` or `take()` meanwhile keeps it). A browser without Web Locks, or one that refuses, behaves as if there were no other tab.
 * It lives in `kept`: an app swap in the same page keeps the turn.
 */
const NAME = 'voice2-turn', FREE_AFTER_MS = 1000;
export function createTurn({log, locks = globalThis.navigator?.locks, now = Date.now}) {
  let end = null, asking = null, stealing = false, seq = 0, idleSince = null;   // `end`: gives the lock back; set while this tab has the turn
  const self = {
    onLost: () => {},
    mine: () => !locks || end !== null,
    ask: () => get({ifAvailable: true}),
    take: () => get({steal: true}),
    /** Called again and again while idle (no timer of its own: an app swap would drop it). */
    free() { idleSince ??= now(); if (end && now() - idleSince >= FREE_AFTER_MS) { end(); end = null; } },
  };
  function get(how) {
    idleSince = null;
    if (self.mine()) return Promise.resolve(true);
    if (asking && (stealing || !how.steal)) return asking;
    const n = ++seq; stealing = !!how.steal;
    const got = asking = new Promise(answer => {
      let mine = null;
      locks.request(NAME, how, lock => {
        if (n !== seq) { answer(false); return undefined; }   // a newer request of this tab took over
        answer(!!lock);
        return lock && new Promise(done => { mine = end = done; });
      }).catch(error => {
        answer(false);
        if (error.name !== 'AbortError') { log('app', `tabs: no lock (${error.message}): as if this were the only tab`); locks = null; return; }
        if (mine === null || end !== mine || n !== seq) return;   // this tab's own newer request, or given back already
        end = null;
        log('app', 'tabs: another tab of this browser speaks now: quiet here'); self.onLost();
      });
    }).then(ok => { if (n === seq) { asking = null; stealing = false; } return ok || self.mine(); });
    return got;
  }
  return self;
}
