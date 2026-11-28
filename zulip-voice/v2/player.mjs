/**
 * Clip queue on two always-reused `<audio>` elements, alternating. Clips and their URLs are prepared ahead, but the next element is
 * loaded only after the current clip ends: loading a second element while one plays stalls playback in WebKit (measured 1.2 s).
 * iOS lets an element play without a gesture only after it has played once from a gesture, so `unlock()` primes both
 * and nothing else ever creates an element. Cross-origin clips need real media elements (no CORS for fetch/WebAudio).
 *
 * Status: `idle` (nothing queued), `loading` (waiting for audio data), `playing`, `paused`, `blocked` (needs a tap), `error` (will retry).
 */
import {speechLang} from './i18n.mjs';
const SILENCE = 'data:audio/wav;base64,UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YQAAAAA=';
const AHEAD = 2;
const URL_FRESH_MS = 25000;
const PRERENDER_WAIT_MS = 2500;
const BATCH_CHUNKS = 12, BATCH_CHUNKS_TIGHT = 20;   // 🧑 "you should dynamically adjust. And. Produce larger pieces as suitable": chunks per on-demand request; the most the service accepts when the request budget is tight
const STALL_MS = 7000;
const RETRY_CAP_MS = 8000;
const N_SLOTS = 6;      // audio elements, each holding one downloaded bundle: the client's audio cache (bytes themselves cannot be read cross-origin)
const WARM_AHEAD = 3;
const HEARD_FRACTION = 0.8;
const RESUME_BACKUP_MS = 2000;

/**
 * `mayPlay()`: false while the human is in an input session, dictating or speaking: playback never starts, resumes or retries then (it waits as `paused` and `resume()` continues).
 * `budgetTight()`: true when Zulip calls are scarce (rate limited, or many this minute): on-demand speech is requested in the largest batches.
 */
export function createPlayer({log, voice, onItemStart, onItemEnd, onIdle, onStatus, onInterrupt, mayPlay = () => true, budgetTight = () => false}) {
  const variantId = part => part.id;
  const slots = Array.from({length: N_SLOTS}, () => ({used: 0, el: Object.assign(new Audio(), {preload: 'auto', playsInline: true}), index: -1, ready: false, bundleId: null, chunk: null}));
  for (const slot of slots) { slot.el.setAttribute('playsinline', ''); slot.el.hidden = true; document.body.append(slot.el); }
  let items = [], index = -1, active = null, status = 'idle', gen = 0, unlocked = false, error = '';
  const sayEl = Object.assign(new Audio(), {preload: 'auto', playsInline: true});
  const earEl = Object.assign(new Audio(), {preload: 'auto', playsInline: true});
  const ambientEl = Object.assign(new Audio(), {loop: true, playsInline: true, volume: 0});   // the waiting sound (generated locally on first use)
  let ambientUrl = '', ambientOn = false, ambientFade = 0;
  let rate = 1, lastTimeMs = 0, lastProgressMs = 0;
  const clips = new Map();
  try { navigator.audioSession.type = 'playback'; } catch { /* unsupported */ }

  const setStatus = next => { if (next !== status) { log('audio', `${status} -> ${next}${index >= 0 ? ' item ' + index : ''}${next === 'error' ? ' ' + error : ''}`); status = next; } onStatus?.({status, index, error}); };

  let sayGen = 0;
  const localParts = new Map();   // bundles this client asked for on demand: `${msgId}:${firstIdx}` -> part

  /** `{part, startMs, endMs}`: the bundle holding item `it` (from the service's pre-render or an on-demand batch) and its time range. */
  function bundleOf(it) {
    const part = voice.bundleFor(it.msgId, it.idx, it.text) ?? [...localParts.values()].find(p => p.messageId === it.msgId && it.idx >= p.firstIdx && it.idx < p.firstIdx + p.texts.length);
    const k = part ? voice.chunkIndex(part, it.msgId, it.idx) : -1;
    if (k < 0 || part.texts[k] !== it.text) return null;
    return {part, startMs: part.offsetsMs[k], endMs: part.offsetsMs[k + 1] ?? part.durationMs};
  }

  /** Waits briefly for the service's pre-rendered bundle, then asks for the next few chunks of this message in one batch request. */
  // 🧑 log 2026-11-21 "can't access property "msgId", it is undefined": a new message replaced `items` during the awaits below, so items[i] was gone. The item is held from the start.
  async function ensureBundle(i) {
    const first = items[i], list = items;
    if (!first) return null;
    for (let waited = 0; !bundleOf(first) && waited < PRERENDER_WAIT_MS; waited += 250) await new Promise(r => setTimeout(r, 250));
    if (bundleOf(first) || list !== items) return null;
    const flying = batches.find(b => b.msgId === first.msgId && first.idx >= b.from && first.idx <= b.to);   // prefetching the next chunks must not post a request of its own: the batch in flight covers them
    if (flying) return flying.done;
    const group = [], max = budgetTight() ? BATCH_CHUNKS_TIGHT : BATCH_CHUNKS;
    for (let j = i; j < list.length && group.length < max && list[j].msgId === first.msgId && list[j].idx === first.idx + group.length && !bundleOf(list[j]); j++) group.push(list[j]);
    const batch = {msgId: first.msgId, from: first.idx, to: first.idx + group.length - 1};
    batch.done = (async () => {
      const r = await voice.ttsBatch(group.map(g => g.text));
      if (!r.ok) return r;
      localParts.set(`${first.msgId}:${first.idx}`, {...r.clip, id: r.clip.id, messageId: first.msgId, firstIdx: first.idx});
      return null;
    })().finally(() => batches.splice(batches.indexOf(batch), 1));
    batches.push(batch);
    return batch.done;
  }
  const batches = [];   // on-demand speech requests in flight

  /** Starts (or reuses) the preparation of `i`'s audio: `entry.url` resolves to `{ok, url, bundle}` or `{ok: false, error}`. */
  function clipFor(i) {
    if (!items[i]) return null;
    let entry = clips.get(i);
    if (!entry) {
      // 🧑 logs 2026-11-22 20:31/22:40 "null is not an object (evaluating 'bundle.part')": when the queue was replaced during ensureBundle's wait, no bundle existed and this threw;
      // the rejected promise left playback 'loading' forever. The item is held from the start and a missing bundle is an ordinary failure (playIndex retries).
      const item = items[i];
      entry = {url: (async () => {
        const fail = await ensureBundle(i);
        if (fail) return fail;
        let bundle = bundleOf(item);
        if (!bundle) return {ok: false, error: 'no audio for this chunk yet'};
        let r = await voice.clipUrl(bundle.part, URL_FRESH_MS);
        if (!r.ok) {   // the upload is gone: the service bundle was dropped; render this message's chunks fresh
          const retry = await ensureBundle(i);
          if (retry) return retry;
          bundle = bundleOf(item);
          if (!bundle) return {ok: false, error: 'no audio for this chunk yet'};
          r = await voice.clipUrl(bundle.part, URL_FRESH_MS);
        }
        return r.ok ? {...r, bundle} : r;
      })().catch(e => ({ok: false, error: String(e?.message ?? e)}))};
      clips.set(i, entry);
      entry.url.then(r => log('audio', `clip ${i} ${r.ok ? 'bundle ' + r.bundle.part.id.slice(-18) : 'failed ' + r.error}`));
    }
    return entry;
  }
  const prefetch = from => { for (let i = from; i < Math.min(items.length, from + AHEAD); i++) clipFor(i); };

  /** Least recently used slot that is not playing. */
  const victim = () => slots.filter(s => s !== active).sort((a, b) => (a.ready ? 1 : 0) - (b.ready ? 1 : 0) || a.used - b.used)[0];

  /** Loads `url` into `slot` and resolves true once it can play. */
  async function load(slot, url) {
    slot.ready = false; slot.bundleId = null; slot.loadingUrl = url;
    slot.el.src = url;
    slot.el.playbackRate = rate;
    slot.el.load();
    return new Promise(resolve => {
      const done = ok => { if (!ok && slot.loadingUrl === url) slot.loadingUrl = null; slot.el.removeEventListener('canplay', onOk); slot.el.removeEventListener('error', onErr); clearTimeout(timer); resolve(ok); };
      const onOk = () => done(true), onErr = () => { log('audio', `load error code=${slot.el.error?.code} msg=${slot.el.error?.message} src=${String(url).slice(-40)}`); done(false); };
      const timer = setTimeout(() => done(false), 15000);
      slot.el.addEventListener('canplay', onOk); slot.el.addEventListener('error', onErr);
      if (slot.el.readyState >= 3) done(true);
    });
  }

  /** Resolves `{slot, seekMs, bundle}` for item `i`, reusing a slot that already holds its bundle, or `{error}`. */
  async function attach(i, myGen) {
    const known = bundleOf(items[i]);
    const held = known && slots.find(s => s.bundleId === variantId(known.part) && s.ready);
    if (held) { held.used = Date.now(); return {slot: held, seekMs: known.startMs, bundle: known}; }
    const r = await clipFor(i).url;
    if (myGen !== gen) return {stale: true};
    if (!r.ok) { clips.delete(i); return {error: r.error}; }
    const slot = victim();
    const loaded = await load(slot, r.url);
    if (myGen !== gen) return {stale: true};
    if (!loaded) { clips.delete(i); localParts.delete(`${r.bundle.part.messageId ?? items[i]?.msgId}:${r.bundle.part.firstIdx}`); voice.dropPart?.(r.bundle.part); return {error: 'audio failed to load'}; }
    slot.ready = true; slot.bundleId = variantId(r.bundle.part); slot.used = Date.now();
    return {slot, seekMs: r.bundle.startMs, bundle: r.bundle};
  }

  /** Once the playing bundle is fully buffered, loads the next bundle into the idle slot so the hand-over is instant and survives a dead network. */
  let warming = false, pausedMs = null, pausedDone = false;
  async function warmNext() {
    if (warming || !active || status !== 'playing') return;
    const el = active.el;
    if (!(el.duration > 0) || !el.buffered.length || el.buffered.end(el.buffered.length - 1) < el.duration - 0.2) return;
    const seen = new Set([bundleOf(items[index])?.part.id]);
    warming = true;
    for (let i = index + 1; i < items.length && seen.size <= WARM_AHEAD; i++) {
      const bundle = bundleOf(items[i]);
      if (!bundle || seen.has(bundle.part.id)) continue;
      seen.add(bundle.part.id);
      if (slots.some(s => s.bundleId === variantId(bundle.part) && s.ready)) continue;
      // 🧑 "The speech now. Repeats the first half of agent messages. And then ... it just cuts off": pre-loading picked its slot before an await, and playback could load another
      // bundle into the same slot meanwhile; pre-loading then labelled the slot with its own bundle, so playback later seeked inside the wrong audio. It now picks the slot after the
      // wait, skips slots mid-load, and labels the slot only if its own URL is still the one loaded there.
      const r = await clipFor(i).url;
      const idle = slots.filter(s => s !== active && !(s.loadingUrl && !s.ready)).sort((a, b) => (a.ready ? 1 : 0) - (b.ready ? 1 : 0) || a.used - b.used)[0];
      // 🧑 log 2026-11-22 21:14 (same complaint): clipFor(i) is cached, so r.url can be an older bundle (a local batch) while bundleOf(items[i]) is now the service's newer one; the slot was
      // labelled with the newer bundle but held the older audio, so playback seeked with the wrong timeline. The label now always comes from the bundle whose URL was loaded.
      if (!r.ok || slots.some(s => s.bundleId === variantId(r.bundle.part) && s.ready)) continue;
      if (idle && await load(idle, r.url) && idle.loadingUrl === r.url && idle !== active) { idle.ready = true; idle.bundleId = variantId(r.bundle.part); idle.used = Date.now(); log('audio', `warmed ${r.bundle.part.id.slice(-18)}`); }
    }
    warming = false;
  }

  async function playIndex(i, attempt = 0, auto = false) {
    const myGen = ++gen;
    index = i;
    const item = items[i];
    if (!item) { active = null; setStatus('idle'); onIdle?.(); return; }
    if (status !== 'paused') setStatus('loading');
    prefetch(i);
    const r = await attach(i, myGen);
    if (r.stale) return;
    if (r.error) {
      error = r.error;
      if (!mayPlay()) { log('audio', `load failed during an input session (${error}): holding, no retry`); setStatus('paused'); return; }
      onInterrupt?.('load-error');
      setStatus('error');
      await new Promise(res => setTimeout(res, Math.min(1000 * 2 ** attempt, RETRY_CAP_MS)));
      if (myGen !== gen) return;
      if (!mayPlay()) { log('audio', 'retry held: input session open'); setStatus('paused'); return; }
      playIndex(i, attempt + 1);
      return;
    }
    if (status === 'paused') { active = r.slot; r.slot.el.currentTime = r.seekMs / 1000; r.slot.chunk = {endMs: r.bundle.endMs}; return; }
    start(r.slot, myGen, r.seekMs, r.bundle, auto);
  }

  function start(slot, myGen, seekMs, bundle, auto = false) {
    if (!mayPlay()) {   // 🧑 "playing your reply in the middle of my input": the one place that starts an element refuses while the human is in a session
      log('audio', 'start held: input session open'); active = slot; if (seekMs !== undefined) slot.el.currentTime = seekMs / 1000; slot.chunk = bundle ? {endMs: bundle.endMs} : null; slot.el.pause(); setStatus('paused'); return;
    }
    if (bundle === undefined && items[index]) {   // resume/unlock of the loaded slot: keep the chunk boundary, else the highlight freezes while the bundle plays on
      const b = bundleOf(items[index]);
      if (b && slot.bundleId === variantId(b.part)) bundle = b;
    }
    if (auto && bundle && !slot.el.paused && pausedMs === null) {   // chunk-to-chunk inside one playing bundle: the audio clock decides, never the timer (a starved timer must not replay or desync)
      const cur = slot.el.currentTime * 1000;
      if (cur >= bundle.endMs - 25 && items[index + 1]) {   // the timer was late and the audio already passed this whole chunk: it was heard, move on
        const done = index, before = gen; log('audio', `late: chunk ${items[done]?.key} already passed (${Math.round(cur - bundle.endMs)}ms ago)`);
        clips.delete(done); onItemStart?.(items[done], done); onItemEnd?.(items[done], done);
        if (gen === before) playIndex(done + 1, 0, true);
        return;
      }
      if (cur >= seekMs - 120 && cur < bundle.endMs - 25) seekMs = cur;   // already inside this chunk: keep playing, do not jump back
    }
    if (pausedMs !== null && seekMs !== undefined && (!bundle || pausedMs - RESUME_BACKUP_MS < bundle.endMs)) { seekMs = Math.max(seekMs, pausedMs - RESUME_BACKUP_MS); }
    pausedMs = null;
    for (const s of slots) if (s !== slot) { s.appPause = true; s.el.pause(); }
    active = slot;
    slot.chunk = bundle ? {endMs: bundle.endMs} : null;
    if (seekMs !== undefined && Math.abs(slot.el.currentTime * 1000 - seekMs) > 120) slot.el.currentTime = seekMs / 1000;
    slot.el.playbackRate = rate;
    const promise = slot.el.play();
    lastProgressMs = performance.now(); lastTimeMs = 0; starting = myGen;
    promise.then(() => {
      if (starting === myGen) starting = 0;
      if (myGen !== gen) return;
      setStatus('playing');
      onItemStart?.(items[index], index);
      prefetch(index + 1);
    }, err => {
      if (myGen !== gen) return;
      log('audio', `play() rejected: ${err.name}`);
      if (err.name === 'NotAllowedError') setStatus('blocked'); else { error = err.name; onInterrupt?.('play-rejected'); setStatus('error'); }
    });
  }

  /** The current item finished (its audio ended, or playback crossed its chunk boundary inside a bundle). */
  function itemEnded() {
    const done = index;
    log('audio', `ended ${items[done]?.key}`);
    clips.delete(done);
    const before = gen;
    onItemEnd?.(items[done], done);
    if (gen !== before) return; // `onItemEnd` replaced the queue
    playIndex(done + 1, 0, true);
  }

  for (const slot of slots) {
    slot.el.addEventListener('ended', () => {
      if (slot !== active) return;
      slot.chunk = null; slot.ready = false; slot.bundleId = null;
      itemEnded();
    });
    slot.el.addEventListener('pause', () => {
      const app = slot.appPause; slot.appPause = false;
      if (app || slot !== active || status !== 'playing' || slot.el.ended) return;
      log('audio', `external pause at t=${slot.el.currentTime.toFixed(2)}: resuming in place`);   // e.g. iOS interrupting for the microphone or a notification
      slot.el.play().catch(err => log('audio', `external pause resume failed: ${err.name}`));
    });
    slot.el.addEventListener('error', () => { if (slot === active && status === 'playing') lastProgressMs = -1e9; });   // the element itself failed: reload at the next 1 s tick, do not wait out the 7 s stall timer
    for (const name of ['waiting', 'stalled', 'error', 'suspend', 'emptied']) slot.el.addEventListener(name, () => { if (slot === active) log('audio', `el ${name} t=${slot.el.currentTime.toFixed(2)} rs=${slot.el.readyState}`); });
  }

  setInterval(() => {   // chunk boundaries inside a bundle
    if (status !== 'playing' || !active?.chunk || active.el.paused) return;
    if (active.el.currentTime * 1000 >= active.chunk.endMs - 25) {
      const next = items[index + 1], nb = next && bundleOf(next);
      if (!nb || active.bundleId !== variantId(nb.part) || Math.abs(nb.startMs - active.chunk.endMs) > 60) { active.appPause = true; active.el.pause(); }   // the next chunk is not the audio that follows: never let the old bundle play on under the next highlight
      active.chunk = null; itemEnded();
    } else warmNext();
  }, 40);

  // 🧑 "trying to skip to the previous message" (test replay): after a skip, play() on an element still waiting for data can hang; status stayed 'loading' and the stall check
  // below only ran while 'playing', so nothing ever retried. A start that has not begun playing after STALL_MS is reloaded the same way.
  let starting = 0;
  setInterval(() => {
    if (status === 'loading' && active && starting === gen && performance.now() - lastProgressMs > STALL_MS) {
      log('audio', `start hung ${STALL_MS}ms at item ${index} (rs=${active.el.readyState}); reloading`); starting = 0; onInterrupt?.('stall');
      active.appPause = true; active.el.pause(); clips.delete(index); active.index = -1; active.ready = false; active.bundleId = null; playIndex(index); return;
    }
    if (status !== 'playing' || !active) return;
    const t = active.el.currentTime;
    if (t !== lastTimeMs) { lastTimeMs = t; lastProgressMs = performance.now(); }
    else if (performance.now() - lastProgressMs > STALL_MS) { log('audio', `stalled ${STALL_MS}ms at item ${index}; reloading`); onInterrupt?.('stall'); pausedMs = t * 1000;   // reload continues near where it stopped, not from the chunk start
 clips.delete(index); active.index = -1; active.ready = false; active.bundleId = null; playIndex(index); }
  }, 1000);

  return {
    /** Call inside a user gesture. */
    unlock() {
      if (!unlocked) {
        unlocked = true;
        for (const e of [sayEl, earEl]) { e.src = SILENCE; e.play().then(() => e.pause(), () => {}); }
        for (const slot of slots) if (slot !== active && !slot.ready) { slot.el.src = SILENCE; slot.el.play().then(() => { if (slot.el.src === SILENCE) slot.el.pause(); }, err => { if (err.name === 'NotAllowedError') unlocked = false; }); }
        log('audio', 'unlocked by gesture');
      }
      if (status === 'blocked') start(active, gen);
    },
    isUnlocked: () => unlocked,
    /** Faint relaxing music (soft bell-like pentatonic notes), made locally; `ambient(true)` fades it in over 2 s where volume works, `ambient(false)` stops it at once. */
    ambient(on) {
      if (on === ambientOn) return;
      ambientOn = on; clearInterval(ambientFade);
      if (on) {
        if (!unlocked) { ambientOn = false; return; }
        if (!ambientUrl) {
          const hz = 16000, secs = 20, n = hz * secs, pcm = new Int16Array(n), buf = new Float32Array(n);   // slow bell-like pentatonic notes, 2 s apart, each ringing out for ~4 s; the tail wraps round so the loop is seamless
          const tune = [523, 659, 784, 659, 587, 784, 880, 659, 523, 587];
          tune.forEach((f, k) => { const start = Math.round(k * 2 * hz); for (let i = 0; i < hz * 4.5; i++) { const t = i / hz, env = Math.min(1, t / 0.05) * Math.exp(-t * 1.1), v = (Math.sin(2 * Math.PI * f * t) + 0.25 * Math.sin(4 * Math.PI * f * t) * Math.exp(-t * 2)) * env; buf[(start + i) % n] += v; } });
          for (let i = 0; i < n; i++) pcm[i] = Math.round(Math.max(-1, Math.min(1, buf[i] * 0.09)) * 32767);
          const head = new DataView(new ArrayBuffer(44)), w = (o, t) => [...t].forEach((c, i) => head.setUint8(o + i, c.charCodeAt(0)));
          w(0, 'RIFF'); head.setUint32(4, 36 + pcm.byteLength, true); w(8, 'WAVEfmt '); head.setUint32(16, 16, true); head.setUint16(20, 1, true); head.setUint16(22, 1, true); head.setUint32(24, hz, true); head.setUint32(28, hz * 2, true); head.setUint16(32, 2, true); head.setUint16(34, 16, true); w(36, 'data'); head.setUint32(40, pcm.byteLength, true);
          ambientUrl = URL.createObjectURL(new Blob([head, pcm], {type: 'audio/wav'}));
        }
        if (!ambientEl.src) ambientEl.src = ambientUrl;
        ambientEl.volume = 0; ambientEl.play().catch(() => {});
        ambientFade = setInterval(() => { ambientEl.volume = Math.min(1, ambientEl.volume + 0.05); if (ambientEl.volume >= 1) clearInterval(ambientFade); }, 100);   // iOS ignores volume: the pad is already quiet
      } else {
        // iOS ignores `volume` (it stays 1), so a fade-out can never reach 0 and stop the pad: pause at once
        ambientEl.volume = 0; ambientEl.pause();
      }
    },
    ambientOn: () => ambientOn,
    /** iOS can pause the pad on its own (audio session change, notification): restart it while it is meant to be on. Returns true if it had to. */
    ambientKeep() { if (!ambientOn || !ambientEl.paused) return false; ambientEl.volume = 1; ambientEl.play().catch(() => {}); return true; },
    /** Plays a short synthesized earcon on the speech element (no AudioContext): same output path and level as speech, about -13 LUFS like the clips. */
    earcon(notes, noteS, volume = 0.45) {
      const hz = 24000, gain = volume, n = Math.round(noteS * hz), pcm = new Int16Array(n * notes.length);
      notes.forEach((f, k) => { for (let i = 0; i < n; i++) { const env = Math.min(1, i / (hz * 0.01), (n - i) / (hz * 0.03)); pcm[k * n + i] = Math.round(Math.sin(2 * Math.PI * f * i / hz) * env * gain * 32767); } });
      const head = new DataView(new ArrayBuffer(44)), w = (o, t) => [...t].forEach((c, i) => head.setUint8(o + i, c.charCodeAt(0)));
      w(0, 'RIFF'); head.setUint32(4, 36 + pcm.byteLength, true); w(8, 'WAVEfmt '); head.setUint32(16, 16, true); head.setUint16(20, 1, true); head.setUint16(22, 1, true); head.setUint32(24, hz, true); head.setUint32(28, hz * 2, true); head.setUint16(32, 2, true); head.setUint16(34, 16, true); w(36, 'data'); head.setUint32(40, pcm.byteLength, true);
      const url = URL.createObjectURL(new Blob([head, pcm], {type: 'audio/wav'}));
      earEl.src = url; earEl.play().catch(() => {}); earEl.onended = () => URL.revokeObjectURL(url);
    },
    /** Speaks `text` (a short prompt) on its own element, without touching the queue. Resolves with the spoken duration in ms (0 on failure). */
    stopSay() { sayGen++; sayEl.pause(); try { globalThis.speechSynthesis?.cancel(); } catch { /* ignore */ } },
    async say(text) {
      const myGen = ++sayGen;
      const spoken = text.replace(/[_-]/g, ' ');
      const local = () => {   // no connection: the phone's own voice, so prompts and confirmations are never silent
        try { if (!globalThis.speechSynthesis) return 0; speechSynthesis.cancel(); const u = new SpeechSynthesisUtterance(spoken); u.lang = speechLang(); u.rate = 1.05; speechSynthesis.speak(u); log('audio', `spoken on the phone (no connection): ${spoken}`); return 800 + spoken.length * 70; } catch { return 0; }
      };
      if (navigator.onLine === false) return local();
      const r = await voice.ttsBatch([spoken]);
      if (!r.ok) return local();
      const u = await voice.clipUrl(r.clip, URL_FRESH_MS);
      if (!u.ok) return local();
      if (myGen !== sayGen) return 0;   // interrupted while it was being made
      sayEl.src = u.url;
      await sayEl.play().catch(() => {});
      return r.clip.durationMs ?? 2000;
    },
    /** Replaces the queue and plays `startIndex`. */
    play(newItems, startIndex = 0) { items = newItems; clips.clear(); if (status === 'paused') status = 'idle'; playIndex(startIndex); },
    /** Adds items; if the queue had drained, plays the first new one. */
    /** Drops the queued (not yet playing) items of a message that no longer exists. */
    removeFuture(msgId) { items = items.filter((it, i) => i <= index || it.msgId !== msgId); for (const k of [...clips.keys()]) if (k > index) clips.delete(k); },
    append(more) { const wasIdle = status === 'idle' && index >= items.length - 1; items = items.concat(more); if (wasIdle && more.length) playIndex(items.length - more.length); else if (status === 'playing') prefetch(index + 1); },
    /** Remembers where in the chunk it stopped; a chunk that was mostly heard counts as heard on resume. */
    pause() {
      if (status !== 'playing' && status !== 'loading' && status !== 'blocked' && status !== 'error') return;
      const b = status === 'playing' && items[index] ? bundleOf(items[index]) : null;
      pausedMs = b && active ? active.el.currentTime * 1000 : null;
      pausedDone = !!b && pausedMs >= b.startMs + HEARD_FRACTION * (b.endMs - b.startMs) && pausedMs < b.endMs - 25;   // past the chunk's end: resume plays on from the audio clock and the boundary timer catches up
      if (active) { active.appPause = true; active.el.pause(); }
      setStatus('paused');
    },
    resume() { if (!mayPlay()) return; if (status === 'paused') { if (pausedDone) { pausedDone = false; pausedMs = null; if (active) active.chunk = null; setStatus('loading'); itemEnded(); return; } if (active?.ready) { setStatus('loading'); const myGen = ++gen; start(active, myGen); } else playIndex(index); } else if (status === 'error') playIndex(index); },
    retry() { if (mayPlay() && (status === 'error' || status === 'blocked')) playIndex(index); },
    stop() { gen++; for (const s of slots) { s.appPause = true; s.el.pause(); s.index = -1; s.ready = false; s.bundleId = null; s.chunk = null; } clips.clear(); items = []; index = -1; active = null; setStatus('idle'); },
    /** Quiets playback while the user may be speaking (no effect where the platform ignores element volume, e.g. iOS). */
    setRate(value) { rate = value; for (const s of slots) { s.el.playbackRate = value; s.el.defaultPlaybackRate = value; } },
    currentTime: () => (status === 'playing' || status === 'paused') && active ? active.el.currentTime : 0,
    position: () => ({index, status, queued: items.length}),
    /** Key of the chunk the audio clock is in right now (null when not playing from a known bundle). */
    audible() {
      if (status !== 'playing' || !active || active.el.paused) return null;
      const t = active.el.currentTime * 1000;
      for (let j = Math.max(0, index - 2); j < Math.min(items.length, index + 4); j++) { const b = bundleOf(items[j]); if (b && active.bundleId === variantId(b.part) && t >= b.startMs - 1 && t < b.endMs) return items[j].key; }
      return null;
    },
    snapshot: () => ({status, index, queued: items.length, rate, unlocked, slots: slots.map(s => ({bundle: s.bundleId?.slice(-12), ready: s.ready, paused: s.el.paused, t: +s.el.currentTime.toFixed(1), rs: s.el.readyState})), clips: clips.size}),
  };
}
