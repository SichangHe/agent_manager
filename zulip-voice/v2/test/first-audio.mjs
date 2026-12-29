/**
  * Playback took very long: one request rendered all 4 chunks of a message (over 20 s) before any sound.
 * Fake relay with one GPU that renders one chunk at a time and answers a request once all its chunks are done;
 * a text already made or being made is not made again (the relay's `renderShared`, `aheadMade`; tested in guest-isolation.mjs). Asserts the first chunk starts
 * after about one chunk's rendering, every chunk is rendered once, and all chunks play in order. No silence between chunks, also after more messages than the player
  * has audio elements (seen on a phone: 1 s of silence before chunks 1 and 2). `node test/first-audio.mjs`
 */
import assert from 'node:assert/strict';

const SPEED = 1;   // audio seconds per real second
const EARLY_END_MS = 40;   // the element's `ended` comes this long before the stated length, so before the player's own look at the clock (every 40 ms, 25 ms ahead)
const LOAD_MS = 200;   // an audio element's `load()` to `canplay`
/** Ms of sound and of rendering by chunk, a tenth of a real case: a short first chunk, then long ones; 1 s of sound takes 0.27 s to make. */
const NETWORK_MS = 100, SOUND_MS = [500, 1400, 1900, 1900], WORK_MS = SOUND_MS.map(ms => 30 + ms * 0.27);   // `NETWORK_MS`: a request's way to the relay and back
const parts = new Map();
class FakeAudio extends EventTarget {
  constructor() { super(); this.src = ''; this.paused = true; this.readyState = 0; this._t = 0; this._at = 0; this.playbackRate = 1; }
  get part() { return parts.get(this.src); }
  get duration() { return this.part ? (this.part.durationMs - EARLY_END_MS) / 1000 : NaN; }
  get buffered() { const d = this.duration; return d > 0 ? {length: 1, end: () => d} : {length: 0}; }
  get currentTime() { const t = this.paused ? this._t : this._t + (performance.now() - this._at) / 1000 * SPEED; return Math.min(t, this.duration || 0); }
  set currentTime(v) { this._t = v; this._at = performance.now(); }
  get ended() { return this.part && this.currentTime >= this.duration; }
  setAttribute() {}
  load() { this.readyState = 0; this._t = 0; const src = this.src; setTimeout(() => { if (this.src === src && parts.has(src)) { this.readyState = 4; this.dispatchEvent(new Event('canplay')); } }, LOAD_MS); }
  play() { this._t = this.currentTime; this._at = performance.now(); this.paused = false; clearTimeout(this._end);
    const left = (this.duration - this._t) / SPEED * 1000; if (left > 0) this._end = setTimeout(() => { if (!this.paused) { this._t = this.duration; this.paused = true; this.dispatchEvent(new Event('ended')); } }, left);
    return Promise.resolve(); }
  pause() { if (this.paused) return; this._t = this.currentTime; this.paused = true; clearTimeout(this._end); this.dispatchEvent(new Event('pause')); }
}
globalThis.Audio = FakeAudio;
globalThis.document = {slots: new Set(), body: {append(el) { globalThis.document.slots.add(el); }}};
globalThis.navigator ??= {};

const MSG = 7, texts = Array.from({length: 4}, (_, i) => `sentence number ${i} of a long agent message.`);
const EARLIER = 7, earlier = Array.from({length: EARLIER}, (_, i) => `short message ${i}.`), EARLIER_SOUND_MS = 100;   // one more than the player's `N_SLOTS`
const soundOf = t => SOUND_MS[texts.indexOf(t)] ?? EARLIER_SOUND_MS, workOf = t => WORK_MS[texts.indexOf(t)] ?? 1;
const soundMs = ts => ts.reduce((ms, t) => ms + soundOf(t), 0);
let gpu = Promise.resolve(), n = 0;
const rendered = [], made = new Map();
const voice = {
  bundleFor: () => undefined,
  chunkIndex: (p, m, idx) => p.messageId === m && idx >= p.firstIdx && idx < p.firstIdx + p.texts.length ? idx - p.firstIdx : -1,
  ttsBatch: async ts => {
    await new Promise(r => setTimeout(r, NETWORK_MS));   // one GPU, chunks rendered one at a time in arrival order; the request answers when its last chunk is done
    for (const t of ts) if (!made.has(t)) made.set(t, gpu = gpu.then(() => new Promise(r => setTimeout(r, workOf(t)))).then(() => rendered.push(t)));
    await Promise.all(ts.map(t => made.get(t)));
    const id = `b${n++}`, p = {id, texts: ts, offsetsMs: ts.map((_, k) => soundMs(ts.slice(0, k))), durationMs: soundMs(ts), audioURL: `u:${id}`, arrivedMs: Date.now(), req: {}};
    parts.set(p.audioURL, p); return {ok: true, clip: p};
  },
  clipUrl: async p => ({ok: true, url: p.audioURL}),
};
const {createPlayer} = await import('../player.mjs');
const {loadCore} = await import('../zulip.mjs');
const core = await loadCore();
const starts = [];
let done, t0;
const player = createPlayer({core, kept: {}, mayPlay: () => true, log: () => {}, voice, onItemStart: (it, i) => starts.push({i, ms: performance.now() - t0}), onIdle: () => done()});
/** Plays a message to its end. */
async function read(msgId, chunks) {
  const finished = new Promise(r => { done = r; });
  starts.length = rendered.length = 0; t0 = performance.now();
  player.play(chunks.map((text, idx) => ({msgId, idx, text, key: `${msgId}:${idx}`})), 0);
  await Promise.race([finished, new Promise(r => setTimeout(r, 20000))]);
}
for (const [i, text] of earlier.entries()) await read(100 + i, [text]);
await read(MSG, texts);
console.log(`first audio after ${Math.round(starts[0]?.ms)} ms (rendering takes ${WORK_MS.map(Math.round).join(', ')} ms); starts ${starts.map(s => `${s.i}@${Math.round(s.ms)}`).join(' ')}`);
assert.deepEqual(starts.map(s => s.i), [0, 1, 2, 3], 'every chunk plays once, in order');
assert.ok(starts[0].ms < NETWORK_MS + LOAD_MS + WORK_MS[0] * 1.6, `first audio after ${Math.round(starts[0].ms)} ms, expected about ${Math.round(NETWORK_MS + LOAD_MS + WORK_MS[0])} ms`);
for (let i = 1; i < 4; i++) assert.ok(starts[i].ms - starts[i - 1].ms < SOUND_MS[i - 1] + 70, `silence before chunk ${i}: it started ${Math.round(starts[i].ms - starts[i - 1].ms)} ms after a chunk of ${SOUND_MS[i - 1]} ms`);
assert.equal(rendered.length, 4, `each chunk rendered once: ${rendered.length}`);
// a switch: the speech is loaded while the agent's name is said, so reading starts at once; a reading that comes during the load joins it
const NAME_MS = NETWORK_MS + LOAD_MS + 150, JOIN_MS = 150;
for (const [msgId, waitMs, limitMs] of [[200, NAME_MS, 60], [201, NETWORK_MS + JOIN_MS, LOAD_MS - JOIN_MS + 60]]) {
  const item = {msgId, idx: 0, text: `switched to ${msgId}.`};
  player.prepare(item);
  await new Promise(r => setTimeout(r, waitMs));
  await read(msgId, [item.text]);
  assert.ok(starts[0]?.ms < limitMs, `after a switch reading waited ${Math.round(starts[0]?.ms)} ms, expected under ${limitMs} ms`);
}
console.log('ok: first audio after one chunk, nothing rendered twice');
process.exit(0);
