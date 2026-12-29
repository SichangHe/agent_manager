/**
 * Switch latency in the built page: from the human's "switch to beta" (the command's final) to the spoken "beta" and to the first audio of beta's message.
 * Usage: node test/switch-latency.mjs [warm|cold ...]   BROWSER=firefox|webkit. `warm`: the core had warmed beta before the command; `cold`: it had not (the thread is far down the list).
 * The fake relay answers a speech request in 10 ms and has no service pre-render, so what is measured is the page's own waiting.
 * Prints the ms from the command to each step and exits 1 when a warmed switch takes 1000 ms or more to its first audio, or nothing was warmed.
 */
import {buildDist, rig, report, sleep} from './rig.mjs';

export async function measure(dist, kind, browserName) {
  const r = await rig(dist, {browserName, ttsMs: 700, topic: 'gamma', seed: f => { f.post(report('alpha', 'A', 6)); f.post(report('beta', 'B', 3)); f.post({...report('gamma', 'G', 1), unread: false}); if (kind === 'cold') for (const n of ['c1', 'c2', 'c3']) f.post({...report(n, 'N', 1), unread: false}); f.setPriorities(kind === 'cold' ? {alpha: 1, c1: 2, c2: 3, c3: 4, beta: 5, gamma: 6} : {alpha: 1, beta: 2, gamma: 3}); }});
  try {
    await r.hear.on();
    await r.ev(() => document.getElementById('agent').click());   // a first switch (to alpha) is what makes the core warm the next threads
    await r.ev(() => [...document.querySelectorAll('#topics li')].find(li => /alpha/.test(li.textContent)).click());
    await r.until(/reading: playing/);
    await sleep(kind === 'warm' ? 2500 : 300);   // the warm renders are in memory by now
    await r.hear.kw('TORNADO'); await sleep(600);
    await r.hear.say('switch to beta');
    const T = (await r.tl()).filter(e => /HUMAN says "switch/.test(e.what)).pop().t;
    await r.until(/thread beta/); await sleep(7000);
    const tl = await r.tl(), at = re => { const e = tl.find(x => x.t >= T && re.test(x.what)); return e ? e.t - T : null; };
    const startedBeta = await r.ev(() => window.__voice.log.text().split('\n').filter(l => /audio\s+start/.test(l)).slice(-1)[0]);
    return {kind, switched: at(/^thread beta/), nowOnStarts: at(/say "beta"/), nowOnEnds: at(/say ended/), firstAudioAfterSwitch: at(/reading: playing/), tl: tl.filter(e => e.t >= T - 700).map(e => `${e.t - T} ${e.what}`), startedBeta, warmedChunks: await r.ev(() => (window.__voice.log.text().match(/warmed \d+ chunk/g) ?? []).length)};
  } finally { await r.close(); }
}
if (import.meta.url === `file://${process.argv[1]}`) {
  const kinds = process.argv.slice(2).length ? process.argv.slice(2) : ['warm', 'cold'], dist = process.env.DIST ?? buildDist();
  let bad = false;
  for (const k of kinds) { const m = await measure(dist, k, process.env.BROWSER); console.log(JSON.stringify(m, null, 1)); if (k === 'warm' && (!(m.firstAudioAfterSwitch < 1000) || !m.warmedChunks)) bad = true; }
  process.exit(bad ? 1 : 0);
}
