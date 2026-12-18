/**
 * How long the human waited for audio: from the player wanting a clip (status `loading`) to it playing, split into where the time went.
 * 🧑 2026-12-18 "Sometimes the web app takes forever to ... play a playback. I think we should just embed something in the client side that reports these things automatically."
 * The `lat playback` line counts from the message's server time, so it also holds the time the message waited behind others and the time the human talked
 * (143 s on 2026-12-18 19:33 was mostly that); this one counts only the wait for audio, and `activeMs` leaves out the time playback was held for the human.
 */
export const SLOW_MS = 8000;   // active wait for audio that makes a report
export const REPORT_GAP_MS = 600000;   // at most one automatic report per 10 minutes

/** `onDone(w)` on every start after a load: `{key, totalMs, heldMs, activeMs, errors, marks}`; marks are `name +ms(detail)` from the start of the wait. */
export function createPlayWait({now = () => performance.now(), onDone}) {
  let w = null;
  const close = t => { if (w?.heldSince != null) { w.heldMs += t - w.heldSince; w.heldSince = null; } };
  return {
    /** Every player status change (`idle loading playing paused blocked error`) with the item key it is at. */
    status(status, key) {
      const t = now();
      if (!w) { if (status === 'loading') w = {t0: t, heldMs: 0, heldSince: null, errors: 0, marks: []}; return; }
      if (status === 'paused' || status === 'blocked') { w.heldSince ??= t; return; }
      close(t);
      if (status === 'error') { w.errors++; this.mark('error'); }
      else if (status === 'idle') w = null;   // stopped: nobody waits any more
      else if (status === 'playing') {
        const totalMs = Math.round(t - w.t0), heldMs = Math.round(w.heldMs), done = {key, totalMs, heldMs, activeMs: totalMs - heldMs, errors: w.errors, marks: w.marks};
        w = null; onDone?.(done);
      }
    },
    /** A step of the open wait (nothing when no wait is open); `atMs` (page clock) for a step that happened at another time, e.g. a request sent before the wait began. */
    mark(name, detail, atMs) { if (w) w.marks.push(`${name} ${Math.round((atMs ?? now()) - w.t0) >= 0 ? '+' : ''}${Math.round((atMs ?? now()) - w.t0)}ms${detail ? `(${detail})` : ''}`); },
    open: () => !!w,
  };
}

/** One line for the log and the report: `wait 6510:0 total=21000ms active=17800ms held=3200ms errors=0 tts-sent +3ms(...) ...`. */
export const formatWait = d => `wait ${d.key ?? '?'} total=${d.totalMs}ms active=${d.activeMs}ms held=${d.heldMs}ms errors=${d.errors}${d.marks.length ? ' ' + d.marks.join(' ') : ''}`;

/** The TTS request's timings (`voice.ttsBatch`'s `req`) as `post=.. lag=.. queue=.. work=..(synth ..) back=..`: posting, Zulip to relay, relay queue, relay work, the way back. */
export function formatTts(req) {
  if (!req) return '';
  const f = (name, v) => Number.isFinite(v) ? ` ${name}=${Math.round(v)}` : '';
  return `rt=${req.totalMs}${req.attempts > 1 ? ` attempts=${req.attempts}` : ''}${req.late ? ' late-answer-used' : ''}${f('post', req.postMs)}${f('lag', req.lagMs)}${f('queue', req.queueMs)}${f('work', req.workMs)}${f('synth', req.synthMs)}${f('back', req.backMs)}`;
}

/** Whether a finished wait is reported: slow enough, none in the last `REPORT_GAP_MS`, and not on a metered network (`net` as `recent.mjs` `netKind`: 2 cellular, 3 data saver). */
export const shouldReport = ({activeMs, sinceLastMs, net}) => activeMs > SLOW_MS && sinceLastMs >= REPORT_GAP_MS && net !== 2 && net !== 3;

/** The report's text: the wait line, then the log lines (`{t, cat, msg}`, `t` epoch ms) from `beforeMs` before the wait began to now, newest kept when over `maxChars`. */
export function reportText(d, lines, {endMs = Date.now(), beforeMs = 5000, maxChars = 7000} = {}) {
  const from = endMs - d.totalMs - beforeMs;
  const hhmmss = t => new Date(t).toISOString().slice(11, 23);
  let body = lines.filter(l => l.t >= from).map(l => `${hhmmss(l.t)} ${String(l.cat).padEnd(6)} ${l.msg}`).join('\n');
  if (body.length > maxChars) body = '...\n' + body.slice(-maxChars);
  return `${formatWait(d)}\n--- log from ${Math.round((d.totalMs + beforeMs) / 1000)} s back ---\n${body}`;
}
