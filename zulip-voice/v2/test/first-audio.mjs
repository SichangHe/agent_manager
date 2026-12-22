/**
 * 🧑 2026-12-19 "Sometimes the web app takes forever to. Play a play playback.": one request rendered all 4 chunks of a message (work=24127 ms) before any sound.
 * Fake relay with one GPU that renders N ms per chunk, one chunk at a time, and answers a request once all its chunks are done;
 * a text already made or being made is not made again (the relay's `renderShared`, `aheadMade`; tested in guest-isolation.mjs). Asserts the first chunk starts
 * after about one chunk's rendering, every chunk is rendered once, and all chunks play in order. `node test/first-audio.mjs`
 */
import assert from 'node:assert/strict';

const N = 400, SPEED = 1;   // ms of rendering per chunk; audio seconds per real second
const parts = new Map();
class FakeAudio extends EventTarget {
  constructor() { super(); this.src = ''; this.paused = true; this.readyState = 0; this._t = 0; this._at = 0; this.playbackRate = 1; }
  get part() { return parts.get(this.src); }
  get duration() { return this.part ? this.part.durationMs / 1000 : NaN; }
  get buffered() { const d = this.duration; return d > 0 ? {length: 1, end: () => d} : {length: 0}; }
  get currentTime() { const t = this.paused ? this._t : this._t + (performance.now() - this._at) / 1000 * SPEED; return Math.min(t, this.duration || 0); }
  set currentTime(v) { this._t = v; this._at = performance.now(); }
  get ended() { return this.part && this.currentTime >= this.duration; }
  setAttribute() {}
  load() { this.readyState = 0; this._t = 0; const src = this.src; setTimeout(() => { if (this.src === src && parts.has(src)) { this.readyState = 4; this.dispatchEvent(new Event('canplay')); } }, 5); }
  play() { this._t = this.currentTime; this._at = performance.now(); this.paused = false; clearTimeout(this._end);
    const left = (this.duration - this._t) / SPEED * 1000; if (left > 0) this._end = setTimeout(() => { if (!this.paused) { this._t = this.duration; this.paused = true; this.dispatchEvent(new Event('ended')); } }, left);
    return Promise.resolve(); }
  pause() { if (this.paused) return; this._t = this.currentTime; this.paused = true; clearTimeout(this._end); this.dispatchEvent(new Event('pause')); }
}
globalThis.Audio = FakeAudio;
globalThis.document = {slots: new Set(), body: {append(el) { globalThis.document.slots.add(el); }}};
globalThis.navigator ??= {};

const MSG = 7, texts = Array.from({length: 4}, (_, i) => `sentence number ${i} of a long agent message.`), DUR = 3 * N;   // audio of a chunk: about 3x its rendering (0.33x realtime)
let gpu = Promise.resolve(), n = 0;
const rendered = [], made = new Map();
const voice = {
  bundleFor: () => undefined,
  chunkIndex: (p, m, idx) => p.messageId === m && idx >= p.firstIdx && idx < p.firstIdx + p.texts.length ? idx - p.firstIdx : -1,
  ttsBatch: async ts => {   // one GPU, chunks rendered one at a time in arrival order; the request answers when its last chunk is done
    for (const t of ts) if (!made.has(t)) made.set(t, gpu = gpu.then(() => new Promise(r => setTimeout(r, N))).then(() => rendered.push(t)));
    await Promise.all(ts.map(t => made.get(t)));
    const id = `b${n++}`, p = {id, texts: ts, offsetsMs: ts.map((_, k) => k * DUR), durationMs: ts.length * DUR, audioURL: `u:${id}`, arrivedMs: Date.now(), req: {}};
    parts.set(p.audioURL, p); return {ok: true, clip: p};
  },
  clipUrl: async p => ({ok: true, url: p.audioURL}),
};
const {createPlayer} = await import('../player.mjs');
const {loadCore} = await import('../zulip.mjs');
const core = await loadCore();
const starts = [];
let done; const finished = new Promise(r => { done = r; });
const t0 = performance.now();
const player = createPlayer({core, kept: {}, mayPlay: () => true, log: () => {}, voice, onItemStart: (it, i) => starts.push({i, ms: performance.now() - t0}), onIdle: () => done()});
player.play(texts.map((text, idx) => ({msgId: MSG, idx, text, key: `${MSG}:${idx}`})), 0);
await Promise.race([finished, new Promise(r => setTimeout(r, 20000))]);
console.log(`first audio after ${Math.round(starts[0]?.ms)} ms (one chunk renders in ${N} ms, the message in ${4 * N} ms); starts ${starts.map(s => `${s.i}@${Math.round(s.ms)}`).join(' ')}`);
assert.deepEqual(starts.map(s => s.i), [0, 1, 2, 3], 'every chunk plays once, in order');
assert.ok(starts[0].ms < N * 1.6, `first audio after ${Math.round(starts[0].ms)} ms, expected about one chunk (${N} ms)`);
assert.ok(starts[1].ms - starts[0].ms < DUR + 300, 'the rest arrives while the first chunk plays: no gap');
assert.equal(rendered.length, 4, `each chunk rendered once: ${rendered.length}`);
console.log('ok: first audio after one chunk, nothing rendered twice');
process.exit(0);
