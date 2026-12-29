/**
 * Keyword spotting in the browser (sherpa-onnx streaming zipformer, WebAssembly) for the start word "attention" and the end word "tomato".
 * Loaded lazily when voice control turns on; assets live in the hashed `kws-<hash>/` directory written by `build.mjs`.
 * The detector hears the microphone directly, so a start word pauses playback with no upload and no server round trip.
 */
import {parseBpe, encodeBpe} from './bpe.mjs';
import {zhKwsTokens, hasHan, ROLE_TOKEN} from './text.mjs';
const KWS_BASE = './kws/';   // build.mjs rewrites this to the hashed asset directory
const THRESHOLD = 0.25;   // tuned in research-kws: 41/42 clips, no false hit in 35 minutes of agent speech

/** A spotter over the loaded model with `keywords` (one `PIECES [:boost] [#threshold] @TAG` per line). */
// Stored models (with buttons to clear the cache or delete a model): model files are kept in Cache Storage (one entry per hashed URL), so they download once per version
export const MODEL_CACHE = 'voice-models';
async function cachedBytes(url) {
  let cache = null;
  try { cache = await caches.open(MODEL_CACHE); const hit = await cache.match(url); if (hit) return new Uint8Array(await hit.arrayBuffer()); } catch { cache = null; }   // no Cache Storage (private mode): plain fetch
  const r = await fetch(url);
  if (!r.ok) throw Error(`${url.split('/').pop()}: HTTP ${r.status}`);
  const buf = await r.arrayBuffer();
  try { await cache?.put(url, new Response(buf.slice(0))); } catch { /* full: next time downloads again */ }
  return new Uint8Array(buf);
}
/** `{en, zh}`: megabytes of each language's model stored (shared runtime files count under `shared`). */
export async function storedModels() {
  const out = {en: 0, zh: 0, shared: 0};
  try {
    const cache = await caches.open(MODEL_CACHE);
    for (const req of await cache.keys()) { const r = await cache.match(req), n = (await r.arrayBuffer()).byteLength, name = req.url.split('/').pop(); out[name.startsWith('zh-') ? 'zh' : /onnx|tokens|bpe/.test(name) ? 'en' : 'shared'] += n / 1048576; }
  } catch { /* no Cache Storage */ }
  return out;
}
/** Deletes the stored models of `lang` ('en' | 'zh'), or all with `lang` null. */
export async function deleteModels(lang = null) {
  try {
    if (!lang) return await caches.delete(MODEL_CACHE);
    const cache = await caches.open(MODEL_CACHE);
    for (const req of await cache.keys()) { const name = req.url.split('/').pop(), isZh = name.startsWith('zh-'), isModel = /onnx|tokens|bpe/.test(name); if (isModel && (lang === 'zh') === isZh) await cache.delete(req); }
    return true;
  } catch { return false; }
}
/** The tuned lines of the words the spotter knows; a hit is reported as the word heard, and the core says what the word does (`role_of`). */
const BUILT_IN = {attention: '▁AT T ENT ION', tomato: '▁TO MA T O', potato: '▁PO T AT O #0.15 :2.0', tornado: '▁TO R N AD O'};
const ROLES = ['start', 'end', 'command', 'cancel'], roleTag = role => ROLE_TOKEN[role].toUpperCase();
/** Keyword lines for `words` (role -> word): English uses the tuned built-in lines for the default words; Chinese words become pinyin tokens
 * (threshold 0.15, boost 2.0, zero false hits in 5.3 h). Words the model cannot spell go the server path. */
function keywordLines(lang, words, bpe) {
  if (lang === 'en') {
    return ROLES.map(role => {
      const w = (words?.[role] ?? ROLE_TOKEN[role]).toLowerCase();
      if (BUILT_IN[w]) return `${BUILT_IN[w]} @${w.toUpperCase()}`;
      if (hasHan(w) || !bpe) return null;
      const t = encodeBpe(bpe, w); return t.length ? `${t.join(' ')} @${roleTag(role)}` : null;
    }).filter(Boolean).join('\n');
  }
  return ROLES.map(role => { const t = hasHan(words?.[role]) ? zhKwsTokens(words[role]) : null; return t ? `${t.join(' ')} #0.15 :2.0 @${roleTag(role)}` : null; }).filter(Boolean).join('\n');
}
const RING_SAMPLES = 16000;

/** Identity of a command phrase list: the same phrases in another order (the thread list re-sorts all the time) are the same spotter. */
export const commandKey = phrases => JSON.stringify(phrases.map(p => [p.tag, p.text, p.threshold ?? 0]).sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)));
/** Seconds of history a restarted stream is primed with: the wanted preroll, but never less than the audio the stream it replaces had already heard (a restart must not drop audio; the ring keeps 1 s). */
export function restartPreroll(prerollS, oldAgeMs = 0) { return Math.min(RING_SAMPLES / 16000, Math.max(prerollS, oldAgeMs / 1000 + 0.1)); }
/** Notices audio frames that arrive late (the page was busy): `tick(now)` returns the gap in ms when it exceeds `limitMs` since the previous frame, else 0. Audio frames come every ~85 ms. */
/** The worker message for one audio frame: `muted` frames (our own chime playing) only go into the ring, so the spotter is never deaf: it can replay them when speech starts. */
export const feedMessage = (id, samples, own, cmd, muted = false) => ({type: 'feed', id, samples, own: own || muted, cmd: cmd && !muted, ringOnly: muted});
export function createGapMonitor(limitMs = 400) { let last = 0; return {tick(now) { const gap = last ? now - last : 0; last = now; return gap > limitMs ? Math.round(gap) : 0; }}; }

/**
 * The spotter lives in a Web Worker (kws-worker.js, in the hashed asset directory): compile, model load, rebuilds and decoding never run on the page's thread.
 * `onHits({words, tags})` receives what the worker heard (start/end words, command tags); `feed`, `restart` and `feedCommands` only send audio and return [].
 */
export function createKeywordSpotter({log, onHits = () => {}}) {
  const gaps = createGapMonitor(); let building = null;   // `building`: the last command spotter rebuild, named in the late-frame log
  let worker = null, cmdWorker = null, pendingWorker = null, assets = null, cmdBuild = 0, loading = null, status = 'off', detail = '', bpe = null, ready = false, cmdReady = false, cmdKey = '', altStart = 0, altUntil = 0, cmdAltStart = 0, cmdAltUntil = 0, seq = 0;   // status: off | loading | ready | failed
  let config = {lang: 'en', words: null};
  const waiting = new Map();   // build key -> resolve
  const send = (message, transfer = []) => worker?.postMessage(message, transfer);
  function onMessage({data}) {
    if (data.type === 'hits') onHits({words: data.words, tags: data.tags});
    else if (data.type === 'built') { waiting.get(data.which + data.key)?.(data.ms); waiting.delete(data.which + data.key); }
    else if (data.type === 'error') log('kws', `worker: ${data.message}`);
  }
  async function load() {
    const t0 = performance.now(), base = new URL(KWS_BASE, import.meta.url).href, pre = config.lang === 'zh' ? 'zh-' : '';
    const stage = name => log('kws', `${name} +${Math.round(performance.now() - t0)}ms`);
    const w = worker = new Worker(base + 'worker.js');
    w.onmessage = onMessage;
    const wasmUp = new Promise((resolve, reject) => { const first = ({data}) => { if (data.type === 'wasm') { w.removeEventListener('message', first); resolve(); } else if (data.type === 'error') reject(Error(data.message)); }; w.addEventListener('message', first); w.onerror = e => reject(Error(e.message || 'worker failed')); });
    const bytes = name => cachedBytes(base + name);
    const [wasmBinary, ...model] = await Promise.all([bytes('sherpa-onnx-wasm.wasm'), ...['encoder', 'decoder', 'joiner'].map(n => bytes(`${pre}${n}.int8.onnx`)), bytes(`${pre}tokens.txt`)]);
    stage('files fetched');
    const files = {'encoder.onnx': model[0], 'decoder.onnx': model[1], 'joiner.onnx': model[2], 'tokens.txt': model[3]};
    assets = {base, wasmBinary, files};   // kept: each command-spotter build starts a fresh worker from them
    send({type: 'init', ...assets});
    bpe = config.lang === 'zh' ? null : parseBpe(await bytes('bpe.model'));   // the Chinese model spells with pinyin, not BPE: the command window spotter stays off (server path)
    await wasmUp;
    stage(`wasm compiled, model files written (${config.lang})`);
    const lines = keywordLines(config.lang, config.words, bpe);
    log('kws', `keywords (${config.lang}): ${lines.replace(/\n/g, ' | ')}`);
    if (!lines) throw Error('no keyword the model can spell');
    const built = new Promise(r => waiting.set('kw', r));
    send({type: 'build', which: 'kw', lines, threshold: config.lang === 'zh' ? 0.15 : THRESHOLD, key: ''});
    await built;
    ready = true; status = 'ready'; detail = `${Math.round(performance.now() - t0)}ms`;
    log('kws', `ready in ${detail}`);
  }
  const stop = () => { worker?.terminate(); cmdWorker?.terminate(); worker = cmdWorker = pendingWorker = assets = null; cmdBuild++; waiting.clear(); };
  return {
    ready: () => ready,
    /** `{status, detail}` for the debug sheet. */
    state: () => ({status, detail}),
    /** Starts loading; resolves `{ok: true}` or `{ok: false, error}` (never throws). */
    async load(cfg) {
      if (cfg) config = cfg;
      if (!loading) {
        status = 'loading'; log('kws', 'loading the on-device model');
        const p = loading = Promise.race([load(), new Promise((_, reject) => setTimeout(() => reject(Error('timed out after 40 s')), 40000))]).then(() => ({ok: true}), error => {
          if (loading !== p) return {ok: false, error: 'unloaded'};   // unload() ran meanwhile: a newer load may own the worker
          loading = null; ready = false; stop(); status = 'failed'; detail = error.message; log('kws', `unavailable: ${error.message}`); return {ok: false, error: error.message};
        });
      }
      return loading;
    },
    /**
     * Command window: a second spotter listening for exactly `phrases` (`{tag, text, threshold?}`), tokenised here, built in the worker. Rebuilt only when the list changes.
     * Resolves to the milliseconds the (re)build took in the worker (0 when nothing changed); the page is never blocked, and the old spotter listens until the new one exists.
     */
    async setCommands(phrases, retry = true) {
      if (!ready || !bpe) return 0;
      const key = commandKey(phrases);
      if (key === cmdKey) return 0;
      cmdKey = key;
      const lines = phrases.map(p => { const t = encodeBpe(bpe, p.text); return t.length ? `${t.join(' ')} ${p.threshold ? '#' + p.threshold + ' ' : ''}@${p.tag}` : null; }).filter(Boolean).join('\n');
      // a fresh worker builds the new spotter while the current workers keep decoding (hits are never held up by a rebuild); the old command worker ends once the new one is ready
      const mine = ++cmdBuild, base = assets;
      const nw = new Worker(base.base + 'worker.js'); pendingWorker = nw;
      const ms = await new Promise(resolve => {
        nw.onerror = () => resolve(-1);
        nw.onmessage = ({data}) => {
          if (data.type === 'wasm') nw.postMessage({type: 'build', which: 'cmd', lines, threshold: 0.3, key});
          else if (data.type === 'built') resolve(data.ms);
          else if (data.type === 'error') { log('kws', `command worker: ${data.message}`); resolve(-1); }
        };
        nw.postMessage({type: 'init', ...base});
      });
      if (pendingWorker === nw) pendingWorker = null;
      if (mine !== cmdBuild) { nw.terminate(); return 0; }   // unloaded or rebuilt again meanwhile
      if (ms < 0) { nw.terminate(); cmdKey = ''; return retry ? this.setCommands(phrases, false) : 0; }   // WebKit crashed one once as it was built (seen in web-tests): once more, in a new worker
      nw.onmessage = onMessage; cmdWorker?.terminate(); cmdWorker = nw;
      cmdReady = !!lines; building = {ms, at: performance.now()};
      log('kws', `command spotter: ${phrases.length} phrases built in ${ms}ms (in its own worker; hits were not held up)`);
      return ms;
    },
    commandsReady: () => cmdReady,
    /** Feeds the command spotter (command mode only): sent with the next audio frame, hits arrive through `onHits`. */
    feedCommands() { return []; },
    /** Clears the command stream's audio history (call when command mode opens, so earlier speech cannot complete a phrase). */
    resetCommands() { cmdWorker?.postMessage({type: 'resetCommands'}); },
    /** Feeds 16 kHz mono float samples (`cmd`: the command spotter hears them too); the keywords heard (`ATTENTION`, `TOMATO`) arrive through `onHits`. Returns []. */
    feed(samples, ownSound = false, cmd = false, muted = false) {
      const gap = gaps.tick(performance.now());
      if (gap) log('kws', `late audio frames: ${gap} ms since the previous batch${building && performance.now() - building.at < gap + 100 ? ` (a command spotter rebuild ran ${building.ms} ms)` : ''}`);
      if (ready) { const m = feedMessage(++seq, samples, ownSound, cmd, muted); send(m); cmdWorker?.postMessage(m); pendingWorker?.postMessage({...m, cmd: false}); }   // a command worker still building hears the audio too (ring only): when it takes over it is not deaf
      return [];
    },
    /**
     * A second stream primed with the last `prerollS` seconds: a keyword after a pause is found reliably only when the stream starts at (just before) the speech
     * (study: an isolated word after 1 s of silence was heard 38% of the time, after a restart 100%). Call when speech starts; the replay's hits arrive through `onHits`.
     */
    restart(prerollS = 0.6) {
      if (!ready) return [];
      const now = performance.now(), age = now < altUntil ? now - altStart : 0; altStart = now; altUntil = now + 4000;
      send({type: 'restart', id: ++seq, which: 'kw', preroll: restartPreroll(prerollS, age)});
      return [];
    },
    restartCommands(prerollS = 0.6) {
      if (!cmdReady) return [];
      const now = performance.now(), age = now < cmdAltUntil ? now - cmdAltStart : 0; cmdAltStart = now; cmdAltUntil = now + 4000;
      cmdWorker?.postMessage({type: 'restart', id: ++seq, which: 'cmd', preroll: restartPreroll(prerollS, age)});
      return [];
    },
    /** Frees the model (voice control off): the worker ends. */
    unload() { stop(); ready = cmdReady = false; loading = bpe = null; cmdKey = ''; status = 'off'; detail = ''; },
  };
}
