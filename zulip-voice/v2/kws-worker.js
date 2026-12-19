// The on-device keyword spotter's thread (a classic worker; kws.mjs is its only client). sherpa-onnx WebAssembly compile, model load, stream creation, rebuilds and decoding all run here,
// so the page never blocks on them (Firefox froze ~4.5 s on the main thread). The page sends audio frames and receives keyword hits; keyword lines arrive already tokenised.
// Messages in: init {base, wasmBinary, files}, build {which: 'kw'|'cmd', lines, threshold, key}, feed {id, samples, own, cmd}, restart {id, which, preroll}, resetCommands. Messages out: ready, built {which, key, ms}, hits {id, words, tags}, error {message}.
let wasm = null, kws = null, stream = null, cmd = null, cmdStream = null, ring = new Float32Array(0), alt = null, altUntil = 0, altStart = 0, cmdAlt = null, cmdAltUntil = 0, cmdAltStart = 0, lastX = null, raw = new Float32Array(0), frames = [], altPeak = 0, cmdAltPeak = 0;
const agcState = {peak: 0}, RING_SAMPLES = 16000;
const free = o => { try { o?.free(); } catch { /* freed */ } };
function makeKws(keywords, threshold) {
  return new (Function('return Kws')())({
    featConfig: {samplingRate: 16000, featureDim: 80},
    modelConfig: {transducer: {encoder: './encoder.onnx', decoder: './decoder.onnx', joiner: './joiner.onnx'}, tokens: './tokens.txt', provider: 'cpu', modelType: '', numThreads: 1, debug: 0, modelingUnit: 'bpe', bpeVocab: ''},
    maxActivePaths: 4, numTrailingBlanks: 1, keywordsScore: 1.0, keywordsThreshold: threshold, keywords,
  }, wasm);
}
/** Gain that brings quiet microphones up to a level the model was trained on (a phone held at arm's length peaks around 0.03): follows the peak of the last few seconds, at most 12x. */
function agc(samples, ownSound) {
  let p = 0; for (let i = 0; i < samples.length; i++) { const a = Math.abs(samples[i]); if (a > p) p = a; }
  // 🧑 2026-11-30 "Keywords don't. Really get detected": the mode beat now plays while the user speaks; its echo set the peak, cutting the gain for ~4 s. Our own sounds leave the peak as it was.
  // 🧑 Dec 14 "keyword detection is garbage in echoey or quiet rooms": the peak decayed in silence too, so after a long pause (minutes) the gain sat at 12x and dropped to 1x inside the
  // first syllable of the next word (a level step the model was not trained on). The peak now decays only while speech goes on (a frame above a quarter of it): after a pause
  // the gain is the one the last speech needed. Kept clips (research-kws/agc-hold.md): attention 89 -> 94%, potato 62 -> 64% at the clips' level.
  if (!ownSound) agcState.peak = p > agcState.peak ? p : p > 0.25 * agcState.peak ? agcState.peak * 0.9985 : agcState.peak;   // half-life ~40 s of speech at 12 chunks a second
  return amplify(samples, gainFor(agcState.peak));
}
const peakOf = x => { let p = 0; for (let i = 0; i < x.length; i++) { const a = Math.abs(x[i]); if (a > p) p = a; } return p; };
const gainFor = peak => Math.max(1, Math.min(12, 0.3 / Math.max(peak, 0.01)));
function amplify(samples, gain) {
  if (gain === 1) return samples;
  const out = new Float32Array(samples.length); for (let i = 0; i < samples.length; i++) out[i] = Math.max(-1, Math.min(1, samples[i] * gain));
  return out;
}
/** Feeds `samples` to `s` of spotter `k` and returns the keywords it reports. */
function pump(k, s, samples) {
  s.acceptWaveform(16000, samples);
  const hits = [];
  while (k.isReady(s)) { k.decode(s); const r = k.getResult(s); if (r.keyword) { hits.push(r.keyword); k.reset(s); } }
  return hits;
}
// 🧑 Dec 19 "on the phone, you need to yell to make it recognize the starting keywords": the held gain is set by the loudest recent input (dictation, a yell, a tap on the phone)
// and falls only while speech at least a quarter as loud goes on, so a normal "Attention" seconds later was not amplified at all (eval at a 0.02 peak after a 0.5 peak:
// attention 91 -> 76%, potato 60 -> 37%, tomato 94 -> 78%, the same as no gain; research-kws/agc-hold.md). A primed stream starts at the speech, so it takes its gain from
// the raw audio it replays (the onset of this very utterance) and only lowers it as the word gets louder; the continuous stream keeps the held gain.
const pushRing = (r, x) => { const j = new Float32Array(Math.min(RING_SAMPLES, r.length + x.length)); j.set(r.subarray(Math.max(0, r.length + x.length - RING_SAMPLES)), 0); j.set(x, j.length - x.length); return j; };
/**
 * The last `seconds` of the ring for a primed stream and the peak its gain follows: the microphone's own frames at the onset's gain, frames of our own sounds
 * (chime, prompt) as the held gain left them and never counted in the peak (their echo amplified 12x could fire a keyword our prompt says).
 */
function primedTail(seconds) {
  const len = Math.min(raw.length, Math.round(seconds * 16000)), own = new Uint8Array(len); let peak = 0;
  for (let i = frames.length - 1, end = len; i >= 0 && end > 0; end -= frames[i--].n) { if (frames[i].own) own.fill(1, Math.max(0, end - frames[i].n), end); else peak = Math.max(peak, frames[i].p); }
  const g = gainFor(peak), r = raw.subarray(raw.length - len), h = ring.subarray(ring.length - len), out = new Float32Array(len);
  for (let i = 0; i < len; i++) out[i] = own[i] ? h[i] : Math.max(-1, Math.min(1, r[i] * g));
  return {tail: out, peak};
}
const handlers = {
  async init({base, wasmBinary, files}) {
    importScripts(base + 'shim.js', base + 'sherpa-onnx-wasm-web.js', base + 'sherpa-onnx-kws.js');
    wasm = await self.Module({wasmBinary, locateFile: p => base + p, instantiateWasm: (imports, done) => { WebAssembly.instantiate(wasmBinary, imports).then(r => done(r.instance, r.module), error => postMessage({type: 'error', message: `wasm instantiate failed: ${error.message}`})); return {}; }});
    for (const [name, bytes] of Object.entries(files)) wasm.FS.writeFile(name, bytes);
    postMessage({type: 'wasm'});
  },
  build({which, lines, threshold, key}) {
    const t0 = performance.now();
    // the old spotter keeps listening until the new one exists (nothing is torn down before the build ends)
    const next = lines ? makeKws(lines, threshold) : null, nextStream = next?.createStream() ?? null;
    if (which === 'kw') { free(stream); free(kws); kws = next; stream = nextStream; }
    else { free(cmdStream); free(cmd); cmd = next; cmdStream = nextStream; }
    postMessage({type: 'built', which, key, ms: Math.round(performance.now() - t0)});
  },
  feed({id, samples, own, cmd: wantCmd, ringOnly}) {
    const words = [], tags = [];
    const x = lastX = agc(samples, own);   // every worker keeps the gain and the 1 s rings (held gain, raw), whichever spotters it holds
    ring = pushRing(ring, x); raw = pushRing(raw, samples); frames.push({n: samples.length, own, p: own ? 0 : peakOf(samples)});
    for (let n = frames.reduce((a, f) => a + f.n, 0); n - frames[0].n >= RING_SAMPLES; ) n -= frames.shift().n;
    if (ringOnly) return;   // muted (our chime): the audio waits in the ring for a restart to replay
    if (kws) {
      words.push(...pump(kws, stream, x));
      if (alt) { if (performance.now() > altUntil) { free(alt); alt = null; } else { if (!own) altPeak = Math.max(altPeak, peakOf(samples)); words.push(...pump(kws, alt, own ? x : amplify(samples, gainFor(altPeak)))); } }
    }
    if (wantCmd && cmd) {
      tags.push(...pump(cmd, cmdStream, x));
      if (cmdAlt) { if (performance.now() > cmdAltUntil) { free(cmdAlt); cmdAlt = null; } else { if (!own) cmdAltPeak = Math.max(cmdAltPeak, peakOf(samples)); tags.push(...pump(cmd, cmdAlt, own ? x : amplify(samples, gainFor(cmdAltPeak)))); } }
    }
    if (words.length || tags.length) postMessage({type: 'hits', id, words, tags});
  },
  restart({id, which, preroll}) {
    const words = [], tags = [], now = performance.now();
    if (which === 'kw' && kws) {
      free(alt); alt = kws.createStream(); altStart = now; altUntil = now + 4000;   // runs beside the continuous stream for 4 s: the continuous one answers sooner, this one catches what it misses
      const {tail, peak} = primedTail(preroll); altPeak = peak; if (tail.length) words.push(...pump(kws, alt, tail));
    } else if (which === 'cmd' && cmd) {
      free(cmdAlt); cmdAlt = cmd.createStream(); cmdAltStart = now; cmdAltUntil = now + 4000;
      const {tail, peak} = primedTail(preroll); cmdAltPeak = peak; if (tail.length) tags.push(...pump(cmd, cmdAlt, tail));
    }
    if (words.length || tags.length) postMessage({type: 'hits', id, words, tags});
  },
  resetCommands() { if (cmd) { free(cmdStream); cmdStream = cmd.createStream(); } },
};
// messages are handled one at a time, in order (an async handler holds the queue until it ends)
let chain = Promise.resolve();
onmessage = ({data}) => { chain = chain.then(() => handlers[data.type]?.(data)).catch(error => postMessage({type: 'error', message: error?.message ?? String(error)})); };
