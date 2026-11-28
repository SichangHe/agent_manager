/**
 * Keyword spotting in the browser (sherpa-onnx streaming zipformer, WebAssembly) for the four default control words of the interface language (English: attention, potato, tomato, tornado; Chinese: see `MODELS`).
 * Loaded lazily when voice control turns on; assets live in the hashed `kws-<hash>/` directory written by `build.mjs` (`en/` and `zh/` model folders).
 * Downloaded model files are kept in IndexedDB under stable per-model names, so a new build never downloads them again.
 * The detector hears the microphone directly, so a start word pauses playback with no upload and no server round trip.
 */
import {parseBpe, encodeBpe} from './bpe.mjs';
const KWS_BASE = './kws/';   // build.mjs rewrites this to the hashed asset directory
/**
 * Per interface language: the model (`id` names its stored files; `files` are in the build's `<lang>/` folder), the default words as keyword lines, and the detection threshold.
 * English: POTATO is the command word, TORNADO the cancel word (🧑 picked 2026-11-23); threshold tuned in research-kws: 41/42 clips, no false hit in 35 minutes of agent speech.
 * Chinese (research-kws/zh/candidates.md, set A): pinyin tokens of 启动口令 发布指令 发射完毕 全部作废, threshold 0.15 boost 2.0 as measured; the tags stay ATTENTION POTATO TOMATO TORNADO (the roles).
 */
const MODELS = {
  en: {id: 'gigaspeech-3.3M-2024-01-01', files: ['encoder.int8.onnx', 'decoder.int8.onnx', 'joiner.int8.onnx', 'tokens.txt', 'bpe.model'], threshold: 0.25,
    keywords: '▁AT T ENT ION @ATTENTION\n▁TO MA T O @TOMATO\n▁PO T AT O #0.15 :2.0 @POTATO\n▁TO R N AD O @TORNADO'},
  zh: {id: 'wenetspeech-3.3M-2024-01-01', files: ['encoder.int8.onnx', 'decoder.int8.onnx', 'joiner.int8.onnx', 'tokens.txt'], threshold: 0.15,
    keywords: 'q ǐ d òng k ǒu l ìng :2.0 @ATTENTION\nf ā b ù zh ǐ l ìng :2.0 @POTATO\nf ā sh è w án b ì :2.0 @TOMATO\nq uán b ù z uò f èi :2.0 @TORNADO'},
};
const modelKey = (lang, name) => `${MODELS[lang].id}/${name}`;
/** Runs `use(objectStore)` in one transaction of the IndexedDB `kws-models` (the Cache API is not kept across reloads by every WebKit) and returns its request's result. */
async function inStore(mode, use) {
  const db = await new Promise((resolve, reject) => { const o = indexedDB.open('kws-models', 1); o.onupgradeneeded = () => o.result.createObjectStore('files'); o.onsuccess = () => resolve(o.result); o.onerror = () => reject(o.error); });
  try { return await new Promise((resolve, reject) => { const tx = db.transaction('files', mode), req = use(tx.objectStore('files')); tx.oncomplete = () => resolve(req.result); tx.onerror = tx.onabort = () => reject(tx.error); }); } finally { db.close(); }
}

/** Bytes of each language's model kept on this device: `{en, zh}`. */
export async function modelSizes() {
  const sizes = {en: 0, zh: 0};
  try { for (const lang of Object.keys(MODELS)) for (const name of MODELS[lang].files) sizes[lang] += (await inStore('readonly', s => s.get(modelKey(lang, name))))?.byteLength ?? 0; } catch { /* no IndexedDB */ }
  return sizes;
}
/** Removes every downloaded model from this device. */
export async function deleteModels() { try { await inStore('readwrite', s => s.clear()); } catch { /* no IndexedDB */ } }

/** A model file's bytes: from the device when downloaded before, else fetched from the build and kept. */
async function modelBytes(base, lang, name) {
  try { const kept = await inStore('readonly', s => s.get(modelKey(lang, name))); if (kept) return kept; } catch { /* no IndexedDB */ }
  const bytes = new Uint8Array(await (await fetch(`${base}${lang}/${name}`)).arrayBuffer());
  try { await inStore('readwrite', s => s.put(bytes, modelKey(lang, name))); } catch { /* quota: loads again next time */ }
  return bytes;
}

// 🧑 "I did not get any indicators": loading the spotter again after unload re-ran these scripts, which threw "Can't create duplicate variable: 'Stream'" and left the on-device words off. Each script now loads once per page.
const loadedScripts = new Map();
const loadScript = src => { if (!loadedScripts.has(src)) loadedScripts.set(src, loadScriptOnce(src).catch(e => { loadedScripts.delete(src); throw e; })); return loadedScripts.get(src); };
const loadScriptOnce = src => new Promise((resolve, reject) => { const el = document.createElement('script'); el.src = src; el.onload = resolve; el.onerror = () => reject(Error('failed to load ' + src)); document.head.append(el); });

/** A spotter over the loaded model with `keywords` (one `PIECES [:boost] [#threshold] @TAG` per line). */
function makeKws(keywords, threshold, module) {   // keywords are pre-tokenised, so both models use the `bpe` unit with no vocabulary
  return new (Function('return Kws')())({   // a top-level class of a classic script is a global binding, not a window property
    featConfig: {samplingRate: 16000, featureDim: 80},
    modelConfig: {transducer: {encoder: './encoder.onnx', decoder: './decoder.onnx', joiner: './joiner.onnx'}, tokens: './tokens.txt', provider: 'cpu', modelType: '', numThreads: 1, debug: 0, modelingUnit: 'bpe', bpeVocab: ''},
    maxActivePaths: 4, numTrailingBlanks: 1, keywordsScore: 1.0, keywordsThreshold: threshold, keywords,
  }, module);
}

/** Gain that brings quiet microphones up to a level the model was trained on (a phone held at arm's length peaks around 0.03): follows the peak of the last few seconds, at most 12x. */
function agc(samples, state) {
  let p = 0; for (let i = 0; i < samples.length; i++) { const a = Math.abs(samples[i]); if (a > p) p = a; }
  state.peak = Math.max(p, state.peak * 0.9985);   // ~4 s memory at 12 chunks a second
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

export function createKeywordSpotter({log}) {
  const agcState = {peak: 0};
  let lastX = null;   // the gain-adjusted samples of the latest `feed`, which the command spotter shares
  let kws = null, stream = null, loading = null, loadedLang = null, status = 'off', detail = '', wasm = null, bpe = null, cmd = null, cmdStream = null, cmdKey = '', ring = new Float32Array(0), peak = 0, alt = null, altUntil = 0, cmdAlt = null, cmdAltUntil = 0;   // status: off | loading | ready | failed
  async function load(lang) {
    const t0 = performance.now(), base = new URL(KWS_BASE, import.meta.url).href;
    const stage = name => log('kws', `${name} +${Math.round(performance.now() - t0)}ms`);
    await loadScript(base + 'shim.js');
    await loadScript(base + 'sherpa-onnx-wasm-web.js');
    await loadScript(base + 'sherpa-onnx-kws.js');
    stage('scripts loaded');
    const wasmBinary = new Uint8Array(await (await fetch(base + 'sherpa-onnx-wasm.wasm')).arrayBuffer());
    stage('wasm fetched');
    const module = await window.Module({wasmBinary, locateFile: p => base + p, instantiateWasm: (imports, done) => { WebAssembly.instantiate(wasmBinary, imports).then(r => done(r.instance, r.module), error => log('kws', `wasm instantiate failed: ${error.message}`)); return {}; }});   // asynchronous compile: Chrome refuses a synchronous one for a module over 8 MB on the main thread (the loader is patched in build.mjs to await it)
    stage('wasm compiled');
    const model = MODELS[lang];
    for (const name of ['encoder', 'decoder', 'joiner']) module.FS.writeFile(`${name}.onnx`, await modelBytes(base, lang, `${name}.int8.onnx`));
    module.FS.writeFile('tokens.txt', await modelBytes(base, lang, 'tokens.txt'));
    bpe = model.files.includes('bpe.model') ? parseBpe(await modelBytes(base, lang, 'bpe.model')) : null;   // only the English model has phrases to tokenise at run time (command mode)
    stage('model files written');
    wasm = module; loadedLang = lang;
    kws = makeKws(model.keywords, model.threshold, module);
    stream = kws.createStream();
    status = 'ready'; detail = `${Math.round(performance.now() - t0)}ms`;
    log('kws', `ready in ${detail}`);
  }
  return {
    ready: () => !!kws,
    /** `{status, detail}` for the debug sheet. */
    state: () => ({status, detail}),
    /** Starts loading the model of `lang` (a loaded or loading model of another language is dropped first); resolves `{ok: true}` or `{ok: false, error}` (never throws). */
    async load(lang) {
      if (loadedLang !== null && loadedLang !== lang) { await loading; this.unload(); }
      if (!loading) { status = 'loading'; loadedLang = lang; log('kws', `loading the on-device model (${lang})`); }
      loading ??= Promise.race([load(lang), new Promise((_, reject) => setTimeout(() => reject(Error('timed out after 40 s')), 40000))]).then(() => ({ok: true}), error => { loading = null; loadedLang = null; status = 'failed'; detail = error.message; log('kws', `unavailable: ${error.message}`); return {ok: false, error: error.message}; });
      return loading;
    },
    /**
     * Command window: a second spotter listening for exactly `phrases` (`{tag, text, threshold?}`), tokenised in the browser. Rebuilt only when the list changes.
     * Returns the milliseconds the (re)build took.
     */
    setCommands(phrases) {
      if (!wasm || !bpe) return 0;
      const key = JSON.stringify(phrases.map(p => [p.tag, p.text, p.threshold ?? 0]));
      if (key === cmdKey && cmd) return 0;
      const t0 = performance.now();
      const lines = phrases.map(p => { const t = encodeBpe(bpe, p.text); return t.length ? `${t.join(' ')} ${p.threshold ? '#' + p.threshold + ' ' : ''}@${p.tag}` : null; }).filter(Boolean).join('\n');
      try { cmdStream?.free(); cmd?.free(); } catch { /* freed */ }
      cmd = lines ? makeKws(lines, 0.3, wasm) : null; cmdStream = cmd?.createStream() ?? null; cmdKey = key;
      const ms = Math.round(performance.now() - t0);
      log('kws', `command spotter: ${phrases.length} phrases in ${ms}ms`);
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
    feed(samples) {
      if (!kws) return [];
      const x = lastX = agc(samples, agcState);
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
      try { alt?.free(); } catch { /* freed */ }
      alt = kws.createStream(); altUntil = performance.now() + 4000;   // runs beside the continuous stream for 4 s: the continuous one answers sooner, this one catches what it misses
      const tail = ring.subarray(Math.max(0, ring.length - Math.round(prerollS * 16000)));
      return tail.length ? pump(kws, alt, tail) : [];
    },
    restartCommands(prerollS = 0.6) {
      if (!cmd) return [];
      try { cmdAlt?.free(); } catch { /* freed */ }
      cmdAlt = cmd.createStream(); cmdAltUntil = performance.now() + 4000;
      const tail = ring.subarray(Math.max(0, ring.length - Math.round(prerollS * 16000)));
      return tail.length ? pump(cmd, cmdAlt, tail) : [];
    },
    /** Frees the model (voice control off). */
    unload() { try { cmdAlt?.free(); alt?.free(); cmdStream?.free(); cmd?.free(); stream?.free(); kws?.free(); } catch { /* already freed */ } kws = stream = loading = cmd = cmdStream = wasm = bpe = alt = cmdAlt = loadedLang = null; cmdKey = ''; status = 'off'; detail = ''; },
  };
}
