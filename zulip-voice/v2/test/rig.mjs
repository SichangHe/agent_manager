/**
 * A browser rig for human-like playtests: the built page against the fake Zulip, with a timeline of everything the human would hear or see
 * (earcons, spoken prompts, cut sounds, reading started or paused, waiting sound, session open/closed), stamped in ms from `mark()`.
 */
import {mkdtempSync, rmSync} from 'node:fs';
import {execFileSync} from 'node:child_process';
import {tmpdir} from 'node:os';
import {createFake} from './fake-zulip.mjs';
import {openApp, serve, sleep} from './harness.mjs';
import {EARCON_NOTES} from '../recorder.mjs';

export const PARAGRAPHS = n => Array.from({length: n}, (_, i) => `Paragraph ${i + 1} of the report. The build finished, but two tests failed in the parser module, and the cause looks like a stale cache rather than the change itself, so I reran them twice with the same result.`).join('\n\n');
export const report = (topic, title, n = 4) => ({topic, content: `[${topic}] ${title}\n\n${PARAGRAPHS(n)}`});
const NAMES = Object.fromEntries(Object.entries(EARCON_NOTES).map(([k, v]) => [JSON.stringify(v), k]));

export const buildDist = () => { const d = mkdtempSync(tmpdir() + '/zv-int-'); process.on('exit', () => rmSync(d, {recursive: true, force: true})); execFileSync('node', [new URL('../build.mjs', import.meta.url).pathname, d], {stdio: 'ignore'}); return d; };

/** Opens a world. `seed(fake)` runs before the page loads. Returns {fake, app, hear, tl(), mark(), close()}. */
export async function rig(dist, {seed = () => {}, topic = 'alpha', ttsMs = 4000, browserName, mic = 'quiet'} = {}) {
  const fake = createFake({ttsMsPerChunk: ttsMs});
  seed(fake);
  const srv = await serve(dist);
  const app = await openApp({srv, fake, fakeMic: mic === 'tone' && 'tone', browserName, prefs: {'voice2-topic': topic, 'voice2-vc': true, 'voice2-kws': true}});
  if (mic !== 'tone') {   // a live microphone with nothing in it (or noise): the harness's own fake carries a constant tone that the page takes for speech
    await app.page.context().addInitScript(level => {
      window.__gum = 0;
      Object.defineProperty(MediaDevices.prototype, 'getUserMedia', {configurable: true, value: async () => { window.__gum++; const c = new AudioContext(), d = c.createMediaStreamDestination(), g = c.createGain(); g.gain.value = level; let o; if (level > 0) { const b = c.createBuffer(1, c.sampleRate * 2, c.sampleRate), x = b.getChannelData(0); for (let i = 0; i < x.length; i++) x[i] = Math.random() * 2 - 1; o = c.createBufferSource(); o.buffer = b; o.loop = true; } else o = c.createOscillator(); o.connect(g); g.connect(d); o.start(); return d.stream; }});
    }, mic === 'noise' ? Number(process.env.NOISE || 0.03) : 0);
    await app.page.reload();
  }
  await app.waitFor('app live', () => window.__voice?.events.info().state === 'live' && !window.__voice.events.info().loading, undefined, 20000);
  await app.unlock();
  await app.waitFor('microphone open', () => window.__voice.vctl.recorder.micOpen(), undefined, 20000);
  await app.page.evaluate(names => {
    const v = window.__voice, p = v.player, tl = window.__tl = [], now = () => Math.round(performance.now());
    window.__t0 = now();
    const put = what => tl.push({t: now() - window.__t0, what});
    const wrap = (obj, name, label) => { const o = obj[name]; obj[name] = function (...a) { const l = label(...a); if (l) put(l); const r = o.apply(this, a); if (name === 'say' && r?.then) r.then(() => put('say ended'), () => {}); return r; }; };
    wrap(p, 'earcon', notes => 'earcon ' + (names[JSON.stringify(notes)] ?? JSON.stringify(notes)));
    wrap(p, 'say', text => `say "${String(text).slice(0, 60)}"`);
    wrap(p, 'stopSay', () => 'CUT the spoken prompt or earcon (stopSay)');
    wrap(p, 'ambient', on => on ? 'waiting sound on' : 'waiting sound off');
    let st = '', se = null, su = null, cur = null;
    setInterval(() => {
      const s = p.snapshot().status; if (s !== st) { put('reading: ' + s); st = s; }
      const o = v.vctl.sessionOpen(); if (o !== se) { put('session ' + (o ? 'open' : 'closed')); se = o; }
      const u = v.vctl.suspended(); if (u !== su) { put('suspended ' + u); su = u; }
      const c = v.current(); if (c !== cur) { put('thread ' + c); cur = c; }
    }, 20);
    window.__uc = 0;
  }, NAMES);
  const ev = (fn, arg) => app.page.evaluate(fn, arg);
  const hear = {
    on: () => ev(() => window.__voice.vctl.hear.on()),
    kw: w => ev(w => { window.__tl.push({t: Math.round(performance.now() - window.__t0), what: 'HUMAN says the ' + w + ' word'}); window.__voice.vctl.hear.keyword(w); }, w),
    /** speech with no keyword: onset now, the transcript `ms` later */
    talk: async (text, ms = 1500) => { await ev(() => { const u = ++window.__uc; window.__tl.push({t: Math.round(performance.now() - window.__t0), what: 'HUMAN starts talking'}); window.__voice.vctl.hear.onset(u); }); await sleep(ms); await ev(t => { window.__tl.push({t: Math.round(performance.now() - window.__t0), what: 'HUMAN stops talking'}); window.__voice.vctl.hear.commands(t); }, text); },
    /** a whole reply as the human says it: the sentence, then the end word, then the transcript (with the end word in it) as the speech-to-text returns it */
    reply: async (text, ms = 2000) => { await ev(() => { const u = ++window.__uc; window.__tl.push({t: Math.round(performance.now() - window.__t0), what: 'HUMAN starts the reply'}); window.__voice.vctl.hear.onset(u); }); await sleep(ms); await ev(() => { window.__tl.push({t: Math.round(performance.now() - window.__t0), what: 'HUMAN says the end word'}); window.__voice.vctl.hear.keyword('TOMATO'); }); await sleep(400); await ev(t => window.__voice.vctl.hear.commands(t), text + ' tomato'); },
    /** a transcript with no onset (command words said right after the command word) */
    say: text => ev(t => { window.__uc++; window.__tl.push({t: Math.round(performance.now() - window.__t0), what: `HUMAN says "${t}"`}); window.__voice.vctl.hear.commands(t); }, text),
    tap: () => ev(() => { window.__tl.push({t: Math.round(performance.now() - window.__t0), what: 'HUMAN taps play/pause'}); document.getElementById('play').click(); }),
  };
  return {
    fake, app, hear, ev,
    mark: () => ev(() => { window.__t0 = Math.round(performance.now()); window.__tl.length = 0; }),
    tl: () => ev(() => window.__tl.slice()),
    /** Waits until the timeline has an entry matching `re`; returns its time. */
    until: async (re, ms = 20000) => { const t0 = Date.now(); for (;;) { const hit = (await ev(() => window.__tl.slice())).find(e => re.test(e.what)); if (hit) return hit; if (Date.now() - t0 > ms) throw Error(`timeout waiting for ${re}\n` + (await ev(() => window.__tl.map(e => e.t + ' ' + e.what).join('\n')))); await sleep(30); } },
    close: async () => { await app.close(); await srv.close(); },
  };
}
export {sleep};
