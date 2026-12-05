/**
 * Keyword spotting in the browser (sherpa-onnx streaming zipformer, WebAssembly) for the start word "attention" and the end word "tomato".
 * Loaded lazily when voice control turns on; assets live in the hashed `kws-<hash>/` directory written by `build.mjs`.
 * The detector hears the microphone directly, so a start word pauses playback with no upload and no server round trip.
 */
import {parseBpe, encodeBpe} from './bpe.mjs';
import {zhKwsTokens, hasHan, ROLE_TOKEN} from './text.mjs';
const KWS_BASE = './kws/';   // build.mjs rewrites this to the hashed asset directory
const THRESHOLD = 0.25;   // tuned in research-kws: 41/42 clips, no false hit in 35 minutes of agent speech

// 🧑 "I did not get any indicators": loading the spotter again after unload re-ran these scripts, which threw "Can't create duplicate variable: 'Stream'" and left the on-device words off. Each script now loads once per page.
const loadScript = (kept, src) => { kept.scripts ??= new Map();   // in `kept`: an app swap loads new modules into the same page, whose scripts must not run again
  if (!kept.scripts.has(src)) kept.scripts.set(src, loadScriptOnce(src).catch(e => { kept.scripts.delete(src); throw e; })); return kept.scripts.get(src); };
const loadScriptOnce = src => new Promise((resolve, reject) => { const el = document.createElement('script'); el.src = src; el.onload = resolve; el.onerror = () => reject(Error('failed to load ' + src)); document.head.append(el); });

/** A spotter over the loaded model with `keywords` (one `PIECES [:boost] [#threshold] @TAG` per line). */
// 🧑 "stored models, clear-cache/delete-model buttons": model files are kept in Cache Storage (one entry per hashed URL), so they download once per version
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
const ROLE_TAG = {start: 'ATTENTION', end: 'TOMATO', command: 'POTATO', cancel: 'TORNADO'};
/** Keyword lines for `words` (role -> word): English uses the tuned built-in lines for the default words; Chinese words become pinyin tokens
 * (research-kws/zh/candidates.md: threshold 0.15, boost 2.0, zero false hits in 5.3 h). Words the model cannot spell go the server path. */
function keywordLines(lang, words, bpe) {
  if (lang === 'en') {
    const builtIn = {start: '▁AT T ENT ION', end: '▁TO MA T O', command: '▁PO T AT O #0.15 :2.0', cancel: '▁TO R N AD O'};
    return Object.entries(ROLE_TAG).map(([role, tag]) => {
      const w = (words?.[role] ?? ROLE_TOKEN[role]).toLowerCase();
      if (w === ROLE_TOKEN[role]) return `${builtIn[role]} @${tag}`;
      if (hasHan(w) || !bpe) return null;
      const t = encodeBpe(bpe, w); return t.length ? `${t.join(' ')} @${tag}` : null;
    }).filter(Boolean).join('\n');
  }
  return Object.entries(ROLE_TAG).map(([role, tag]) => { const t = hasHan(words?.[role]) ? zhKwsTokens(words[role]) : null; return t ? `${t.join(' ')} #0.15 :2.0 @${tag}` : null; }).filter(Boolean).join('\n');
}
function makeKws(keywords, threshold, module) {
  return new (Function('return Kws')())({   // a top-level class of a classic script is a global binding, not a window property
    featConfig: {samplingRate: 16000, featureDim: 80},
    modelConfig: {transducer: {encoder: './encoder.onnx', decoder: './decoder.onnx', joiner: './joiner.onnx'}, tokens: './tokens.txt', provider: 'cpu', modelType: '', numThreads: 1, debug: 0, modelingUnit: 'bpe', bpeVocab: ''},
    maxActivePaths: 4, numTrailingBlanks: 1, keywordsScore: 1.0, keywordsThreshold: threshold, keywords,
  }, module);
}

/** Gain that brings quiet microphones up to a level the model was trained on (a phone held at arm's length peaks around 0.03): follows the peak of the last few seconds, at most 12x. */
function agc(samples, state, ownSound = false) {
  let p = 0; for (let i = 0; i < samples.length; i++) { const a = Math.abs(samples[i]); if (a > p) p = a; }
  // 🧑 2026-11-30 "Keywords don't. Really get detected": the mode beat now plays while the user speaks; its echo set the peak, cutting the gain for ~4 s. Our own sounds leave the peak as it was.
  if (!ownSound) state.peak = Math.max(p, state.peak * 0.9985);   // ~4 s memory at 12 chunks a second
  const gain = Math.max(1, Math.min(12, 0.3 / Math.max(state.peak, 0.01)));
  if (gain === 1) return samples;
  const out = new Float32Array(samples.length); for (let i = 0; i < samples.length; i++) out[i] = Math.max(-1, Math.min(1, samples[i] * gain));
  return out;
}
const RING_SAMPLES = 16000;
/** Feeds `samples` to `stream` of spotter `k` and returns the keywords it reports. */
function pump(k, stream, samples) {
  stream.acceptWaveform(16000, samples);
  const hits = [];
  while (k.isReady(stream)) { k.decode(stream); const r = k.getResult(stream); if (r.keyword) { hits.push(r.keyword); k.reset(stream); } }
  return hits;
}   // one second of audio kept for restarts

/** Identity of a command phrase list: the same phrases in another order (the thread list re-sorts all the time) are the same spotter. */
export const commandKey = phrases => JSON.stringify(phrases.map(p => [p.tag, p.text, p.threshold ?? 0]).sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)));
/** Seconds of history a restarted stream is primed with: the wanted preroll, but never less than the audio the stream it replaces had already heard (a restart must not drop audio; the ring keeps 1 s). */
export function restartPreroll(prerollS, oldAgeMs = 0) { return Math.min(RING_SAMPLES / 16000, Math.max(prerollS, oldAgeMs / 1000 + 0.1)); }
/** Notices audio frames that arrive late (the page was busy): `tick(now)` returns the gap in ms when it exceeds `limitMs` since the previous frame, else 0. Audio frames come every ~85 ms. */
export function createGapMonitor(limitMs = 400) { let last = 0; return {tick(now) { const gap = last ? now - last : 0; last = now; return gap > limitMs ? Math.round(gap) : 0; }}; }

export function createKeywordSpotter({log, kept}) {
  const gaps = createGapMonitor(); let building = null;   // `building`: what the page was busy with (a spotter rebuild), named in the late-frame log
  const agcState = {peak: 0};
  let lastX = null;   // the gain-adjusted samples of the latest `feed`, which the command spotter shares
  let kws = null, stream = null, loading = null, status = 'off', detail = '', wasm = null, bpe = null, cmd = null, cmdStream = null, cmdKey = '', ring = new Float32Array(0), peak = 0, alt = null, altUntil = 0, cmdAlt = null, cmdAltUntil = 0, altStart = 0, cmdAltStart = 0;   // status: off | loading | ready | failed
  let config = {lang: 'en', words: null};
  async function load() {
    const t0 = performance.now(), base = new URL(KWS_BASE, import.meta.url).href, pre = config.lang === 'zh' ? 'zh-' : '';
    const stage = name => log('kws', `${name} +${Math.round(performance.now() - t0)}ms`);
    kept.kwsBase = base;   // the shell refuses a swap to other assets: their scripts cannot load twice
    for (const name of ['shim.js', 'sherpa-onnx-wasm-web.js', 'sherpa-onnx-kws.js']) await loadScript(kept, base + name);
    stage('scripts loaded');
    const bytes = name => cachedBytes(base + name);
    const wasmBinary = await bytes('sherpa-onnx-wasm.wasm');
    stage('wasm fetched');
    const module = await window.Module({wasmBinary, locateFile: p => base + p, instantiateWasm: (imports, done) => { WebAssembly.instantiate(wasmBinary, imports).then(r => done(r.instance, r.module), error => log('kws', `wasm instantiate failed: ${error.message}`)); return {}; }});   // asynchronous compile: Chrome refuses a synchronous one for a module over 8 MB on the main thread (the loader is patched in build.mjs to await it)
    stage('wasm compiled');
    for (const name of ['encoder', 'decoder', 'joiner']) module.FS.writeFile(`${name}.onnx`, await bytes(`${pre}${name}.int8.onnx`));
    module.FS.writeFile('tokens.txt', await bytes(`${pre}tokens.txt`));
    bpe = config.lang === 'zh' ? null : parseBpe(await bytes('bpe.model'));   // the Chinese model spells with pinyin, not BPE: the command window spotter stays off (server path)
    stage(`model files written (${config.lang})`);
    wasm = module;
    const lines = keywordLines(config.lang, config.words, bpe);
    log('kws', `keywords (${config.lang}): ${lines.replace(/\n/g, ' | ')}`);
    if (!lines) throw Error('no keyword the model can spell');
    kws = makeKws(lines, config.lang === 'zh' ? 0.15 : THRESHOLD, module);
    stream = kws.createStream();
    status = 'ready'; detail = `${Math.round(performance.now() - t0)}ms`;
    log('kws', `ready in ${detail}`);
  }
  return {
    ready: () => !!kws,
    /** `{status, detail}` for the debug sheet. */
    state: () => ({status, detail}),
    /** Starts loading; resolves `{ok: true}` or `{ok: false, error}` (never throws). */
    async load(cfg) {
      if (cfg) config = cfg;
      if (!loading) { status = 'loading'; log('kws', 'loading the on-device model'); }
      loading ??= Promise.race([load(), new Promise((_, reject) => setTimeout(() => reject(Error('timed out after 40 s')), 40000))]).then(() => ({ok: true}), error => { loading = null; status = 'failed'; detail = error.message; log('kws', `unavailable: ${error.message}`); return {ok: false, error: error.message}; });
      return loading;
    },
    /**
     * Command window: a second spotter listening for exactly `phrases` (`{tag, text, threshold?}`), tokenised in the browser. Rebuilt only when the list changes.
     * Returns the milliseconds the (re)build took.
     */
    setCommands(phrases) {
      if (!wasm || !bpe) return 0;
      const key = commandKey(phrases);
      if (key === cmdKey && cmd) return 0;
      const t0 = performance.now();
      const lines = phrases.map(p => { const t = encodeBpe(bpe, p.text); return t.length ? `${t.join(' ')} ${p.threshold ? '#' + p.threshold + ' ' : ''}@${p.tag}` : null; }).filter(Boolean).join('\n');
      // the old spotter keeps listening until the new one exists (nothing is torn down before the build ends); the build itself is one blocking wasm call, so the caller picks a quiet moment
      const next = lines ? makeKws(lines, 0.3, wasm) : null, nextStream = next?.createStream() ?? null;
      const old = [cmdStream, cmd]; cmd = next; cmdStream = nextStream; cmdKey = key;
      try { old[0]?.free(); old[1]?.free(); } catch { /* freed */ }
      const ms = Math.round(performance.now() - t0);
      building = {ms, at: performance.now()};
      log('kws', `command spotter: ${phrases.length} phrases in ${ms}ms (the page was blocked this long)`);
      return ms;
    },
    commandsReady: () => !!cmd,
    /** Feeds the command spotter (command mode only); returns the tags heard. */
    feedCommands(samples) {
      if (!cmd) return [];
      const x = lastX ?? samples, hits = pump(cmd, cmdStream, x);
      if (cmdAlt) { if (performance.now() > cmdAltUntil) { try { cmdAlt.free(); } catch { /* freed */ } cmdAlt = null; } else hits.push(...pump(cmd, cmdAlt, x)); }
      return hits;
    },
    /** Clears the command stream's audio history (call when command mode opens, so earlier speech cannot complete a phrase). */
    resetCommands() { if (cmd) { try { cmdStream.free(); } catch { /* freed */ } cmdStream = cmd.createStream(); } },
    /** Feeds 16 kHz mono float samples; returns the keywords heard (`ATTENTION`, `TOMATO`). */
    feed(samples, ownSound = false) {
      const gap = gaps.tick(performance.now());
      if (gap) log('kws', `late audio frames: ${gap} ms since the previous batch${building && performance.now() - building.at < gap + 100 ? ` (a command spotter rebuild blocked the page ${building.ms} ms)` : ''}`);
      if (!kws) return [];
      const x = lastX = agc(samples, agcState, ownSound);
      const joined = new Float32Array(Math.min(RING_SAMPLES, ring.length + x.length)); joined.set(ring.subarray(Math.max(0, ring.length + x.length - RING_SAMPLES)), 0); joined.set(x, joined.length - x.length); ring = joined;
      const hits = pump(kws, stream, x);
      if (alt) { if (performance.now() > altUntil) { try { alt.free(); } catch { /* freed */ } alt = null; } else hits.push(...pump(kws, alt, x)); }
      return hits;
    },
    /**
     * A second stream primed with the last `prerollS` seconds: a keyword after a pause is found reliably only when the stream starts at (just before) the speech
     * (study: an isolated word after 1 s of silence was heard 38% of the time, after a restart 100%). Call when speech starts; returns the hits from the replay.
     */
    restart(prerollS = 0.6) {
      if (!kws) return [];
      const age = alt ? performance.now() - altStart : 0; prerollS = restartPreroll(prerollS, age);
      try { alt?.free(); } catch { /* freed */ }
      alt = kws.createStream(); altStart = performance.now(); altUntil = altStart + 4000;   // runs beside the continuous stream for 4 s: the continuous one answers sooner, this one catches what it misses
      const tail = ring.subarray(Math.max(0, ring.length - Math.round(prerollS * 16000)));
      return tail.length ? pump(kws, alt, tail) : [];
    },
    restartCommands(prerollS = 0.6) {
      if (!cmd) return [];
      const age = cmdAlt ? performance.now() - cmdAltStart : 0; prerollS = restartPreroll(prerollS, age);
      try { cmdAlt?.free(); } catch { /* freed */ }
      cmdAlt = cmd.createStream(); cmdAltStart = performance.now(); cmdAltUntil = cmdAltStart + 4000;
      const tail = ring.subarray(Math.max(0, ring.length - Math.round(prerollS * 16000)));
      return tail.length ? pump(cmd, cmdAlt, tail) : [];
    },
    /** Frees the model (voice control off). */
    unload() { try { cmdAlt?.free(); alt?.free(); cmdStream?.free(); cmd?.free(); stream?.free(); kws?.free(); } catch { /* already freed */ } kws = stream = loading = cmd = cmdStream = wasm = bpe = alt = cmdAlt = null; cmdKey = ''; status = 'off'; detail = ''; },
  };
}
