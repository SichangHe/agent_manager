/**
 * Browser check of interruption-matrix cells (core/playtest/matrix): the same state, the same human action, in the built page.
 * Usage: node test/interruptions.mjs OUT.json [row/col ...]    (no cells: the default sample). BROWSER=firefox for firefox. Needs no real Zulip or microphone.
 * Each cell: set the state up, stamp the action, do it, watch 13 s; the timeline is in ms from the action.
 */
import {writeFileSync} from 'node:fs';
import {buildDist, rig, report, sleep} from './rig.mjs';

const WINDOW_MS = 13000;
const SEED = {
  reading: f => { f.post(report('alpha', 'A', 6)); f.post(report('beta', 'B', 3)); },
  idle: () => {},
};
const withMsgs = ['reading', 'unrecognized', 'earcon', 'announce', 'help', 'which', 'resumed', 'loading'];
const SETUP = {
  idle: async () => { await sleep(1500); },
  reading: async r => { await r.until(/reading: playing/); await sleep(1500); },
  earcon: async r => { await r.hear.kw('ATTENTION'); await r.until(/earcon ready/); await sleep(100); },
  announce: async r => { await r.hear.kw('TORNADO'); await sleep(600); await r.hear.say('switch to beta'); await r.until(/say "Now on/); await sleep(300); },
  help: async r => { await r.hear.kw('TORNADO'); await sleep(600); await r.hear.say('help'); await r.until(/say "Reading/); await sleep(300); },
  unrecognized: async r => { await r.hear.kw('TORNADO'); await sleep(600); await r.hear.say('flibbertigibbet'); await r.until(/say "Say help/); await sleep(100); },
  sent: async r => { r.fake.setStt('buy milk tomato'); await r.hear.kw('ATTENTION'); await sleep(800); await r.hear.talk('buy milk', 800); await r.hear.kw('TOMATO'); await r.until(/earcon done/); await sleep(100); },
  which: async r => { await r.hear.kw('TORNADO'); await sleep(600); await r.hear.say('switch to'); await r.until(/say "Which/); await sleep(300); },
  urgent: async r => { r.fake.post({topic: 'urgent · beta', content: 'urgent thing', unread: true}); await r.until(/earcon limited/); await sleep(300); },
  pulse: async r => { await r.hear.kw('ATTENTION'); await r.until(/earcon pulseInput/, 12000); await sleep(100); },
  resumed: async r => { await r.hear.kw('TORNADO'); await sleep(600); await r.hear.say('pause'); await r.until(/say "Paused/); await sleep(2500); await r.hear.kw('TORNADO'); await sleep(600); await r.hear.say('play'); await r.until(/say "Playing/); await sleep(300); },
  loading: async r => { r.fake.holdRelay(true); await r.app.page.evaluate(() => document.getElementById('agent').click()); await r.app.page.evaluate(() => [...document.querySelectorAll('#topics li')].find(li => /beta/.test(li.textContent)).click()); await r.until(/waiting sound on/, 8000); await sleep(300); },
};
const ACT = {
  talk: r => r.hear.talk('I just remembered I need milk'),
  start: r => r.hear.kw('ATTENTION'), command: r => r.hear.kw('TORNADO'), end: r => r.hear.kw('TOMATO'), cancel: r => r.hear.kw('POTATO'),
  tap: r => r.hear.tap(),
  message: async r => { r.fake.post({topic: 'alpha', content: '[alpha] New\n\nA second message arrives.'}); await r.ev(() => window.__tl.push({t: Math.round(performance.now() - window.__t0), what: 'AGENT new message in alpha'})); },
};
export const SAMPLE = ['reading/talk', 'reading/command', 'reading/message', 'reading/tap', 'reading/start', 'earcon/command', 'earcon/talk', 'announce/talk', 'announce/command', 'announce/tap', 'announce/message',
  'help/talk', 'help/command', 'help/start', 'urgent/talk', 'urgent/start', 'urgent/command', 'pulse/tap', 'pulse/talk', 'resumed/talk', 'resumed/command', 'loading/command', 'loading/tap', 'idle/message', 'idle/talk'];

export async function runCell(dist, cell, browserName) {
  const [row, col] = cell.split('/');
  const r = await rig(dist, {seed: withMsgs.includes(row) ? SEED.reading : SEED.idle, browserName});
  try {
    await r.hear.on();
    await SETUP[row](r);
    await r.ev(() => window.__tl.push({t: Math.round(performance.now() - window.__t0), what: '>>> ACTION'}));
    await ACT[col](r);
    await sleep(WINDOW_MS);
    const tl = await r.tl(), T = tl.find(e => e.what === '>>> ACTION').t;
    return {cell, T, events: tl.map(e => ({dt: e.t - T, what: e.what})), errors: r.app.errors, draft: await r.ev(() => document.getElementById('draft')?.value ?? null), sent: r.fake.messages.filter(m => m.sender_id === 1 && !m.content.startsWith('{')).map(m => m.content), log: (await r.app.log()).split('\n').slice(-45)};
  } finally { await r.close(); }
}
if (import.meta.url === `file://${process.argv[1]}`) {
  const [out, ...cells0] = process.argv.slice(2), cells = cells0.length ? cells0 : SAMPLE, dist = process.env.DIST ?? buildDist(), res = {}, todo = [...cells];
  await Promise.all(Array.from({length: Number(process.env.PARALLEL) || 4}, async () => { for (let c; (c = todo.shift()) !== undefined;) { try { res[c] = await runCell(dist, c, process.env.BROWSER); } catch (e) { res[c] = {cell: c, error: String(e.message).slice(0, 800)}; } console.error('done', c); } }));
  writeFileSync(out, JSON.stringify(res, null, 1) + '\n');
}
