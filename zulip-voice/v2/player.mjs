/**
 * Clip queue on two always-reused `<audio>` elements, alternating. Clips and their URLs are prepared ahead, but the next element is
 * loaded only after the current clip ends: loading a second element while one plays stalls playback in WebKit (measured 1.2 s).
 * iOS lets an element play without a gesture only after it has played once from a gesture, so `unlock()` primes both
 * and nothing else ever creates an element. Cross-origin clips need real media elements (no CORS for fetch/WebAudio).
 *
 * Status: `idle` (nothing queued), `loading` (waiting for audio data), `playing`, `paused`, `blocked` (needs a tap), `error` (will retry).
 */
import {speechLang} from './i18n.mjs';
import {pace as createPace} from './vcore.mjs';
import {createPlayWait, formatWait, formatTts} from './playwait.mjs';
const SILENCE = 'data:audio/wav;base64,UklGRiQAAABXQVZFZm10IBAAAAABAAEAQB8AAEAfAAABAAgAZGF0YQAAAAA=';
const URL_FRESH_MS = 25000;
const N_SLOTS = 6;      // audio elements, each holding one downloaded bundle: the client's audio cache (bytes themselves cannot be read cross-origin)

/**
 * `core`: the Rust core (WASM, `../core/src/play.rs`, Verus-checked) that makes every playback decision; this file does the audio I/O.
 * `mayPlay()`: false while the human is in an input session, dictating or speaking: playback never starts, resumes or retries then (it waits as `paused` and `resume()` continues).
 * `budgetTight()`: true when Zulip calls are scarce (rate limited, or many this minute): on-demand speech is requested in the largest batches.
 */
export function createPlayer({core, kept, log, voice, onItemStart, onItemEnd, onIdle, onStatus, onInterrupt, onWait, mayPlay = () => true, budgetTight = () => false}) {
  const variantId = part => part.id;
  /** The `<audio>` elements live in `kept`: iOS unlocks an element by a tap, so an app swap must hand the same unlocked ones to the next player. */
  const audio = kept.audio ??= {slotEls: [], say: new Audio(), ear: new Audio(), ambient: new Audio(), unlocked: false};
  while (audio.slotEls.length < N_SLOTS) { const el = new Audio(); el.setAttribute('playsinline', ''); el.hidden = true; document.body.append(el); audio.slotEls.push(el); }
  for (const el of [...audio.slotEls, audio.say, audio.ear, audio.ambient]) Object.assign(el, {preload: 'auto', playsInline: true});
  const slots = audio.slotEls.slice(0, N_SLOTS).map(el => ({used: 0, el, index: -1, ready: false, bundleId: null, chunk: null}));
  let items = [], index = -1, active = null, status = 'idle', unlocked = audio.unlocked, error = '';
  const pace = createPace(core), {ahead: AHEAD, warmChunks: WARM_CHUNKS, warmKeep: WARM_KEEP, loadTimeoutMs: LOAD_TIMEOUT_MS} = pace;   // the core's numbers and rules (`../core/src/pace.rs`: batch sizes and split, which bundle, what counts as heard, where a resume seeks, how far ahead to prepare, the load timeout)
  const h = core.play_new();   // this player's state in the core
  const wait = createPlayWait({onDone: w => { log('lat', formatWait(w)); onWait?.(w); }});   // the wait for audio from a load to the start, split into its steps (`playwait.mjs`)
  // Command responses never overlap playback: the audio side is an actor with its own queue, which a cancel drains at once.
  // All sound is decided by the core; shells just carry it out and report each end. Its one queue (`../core/src/voice.rs`, `Act::Sound`) decides
  // when a prompt, chime or waiting sound plays and pauses reading around it, so a job here starts at once. A cancel (`stopSay`) stops every job running.
  const jobs = new Map();   // job id -> job
  let nextJob = 1, saying = 0, making = 0;   // `making`: prompts being rendered, not yet playing
  const sayCache = new Map();   // spoken text -> `{clip, url}`: prompts rendered ahead (the core's `Warm`), played with no round trip
  function enqueue(job) { job.id = nextJob++; const started = new Promise(r => { job.start = r; }); jobs.set(job.id, job); if (job.speech) saying++; runJob(job); return started; }
  async function runJob(job) {
    try { await job.play(); } catch { job.start(0); }
    if (job.speech) saying--;
    jobs.delete(job.id);
    releaseGateHold();
  }
  // A start that found the line taken (a prompt still on its element, a session) waits as `paused`; nothing else resumes it, since the "sound ended" the core
  // answers with Play is timed from the prompt's start and can come before the element's own end (Firefox, switchAutoplayOffPlaysNothing 1 in 3: "resume"
  // started the reading paused and it stayed paused). It goes on as soon as the line is free; a pause the human or the core asked for (`PAUSE`) is never undone here.
  let gateHeld = false;
  function releaseGateHold() { if (gateHeld && status === 'paused' && mayPlay() && !saying) { log('audio', 'hold over: resuming'); feed(RESUME); } }
  /** Logs what still runs while `el` stands still (`what`), measured over 0.5 s: only this element, every element, or the page's whole sound.
   * With the page hidden, a prompt may not advance and a clip may take about 10 s to `canplay`, both with their files there; this log tells which. */
  function logStall(what, el) {
    const ctx = kept.mic?.ctx, others = [audio.say, audio.ear, audio.ambient, ...audio.slotEls].filter(e => e !== el && !e.paused);
    const at = () => [performance.now() / 1000, el.currentTime, ctx?.currentTime ?? 0, ...others.map(e => e.currentTime)], before = at();
    setTimeout(() => {
      const [real, own, mic, ...rest] = at().map((t, i) => (t - before[i]).toFixed(2));
      log('audio', `stalled: ${what}: page ${document.visibilityState}, ready=${el.readyState} network=${el.networkState} paused=${el.paused}; in ${real}s it moved ${own}s, `
        + `microphone clock ${ctx ? `${ctx.state} ${mic}s` : 'none'}, other sounds ${others.map((e, i) => `${e === audio.ambient ? 'waiting ' : ''}${rest[i]}s`).join(' ') || 'none'}`);
    }, 500);
  }
  /** A source of `buf` whose `stop` fades it out: a tone cut at full level is a click in the speaker. */
  const FADE_OUT_S = 0.02;
  function fadingSource(ac, buf) {
    const src = ac.createBufferSource(), gain = ac.createGain();
    src.buffer = buf; src.connect(gain); gain.connect(ac.destination);
    let over = false;
    return {src, stop(t = ac.currentTime) { if (over) return; over = true; try { gain.gain.setValueAtTime(1, t); gain.gain.linearRampToValueAtTime(0, t + FADE_OUT_S); src.stop(t + FADE_OUT_S); } catch { /* ended */ } }};
  }
  const playingOn = new Map();   // element -> ends the sound now on it
  /** Plays `url` on `el`; resolves when it ends, is paused (cancel), fails, or overruns `ms` by 1.5 s. */
  const playToEnd = (el, url, ms, job) => new Promise(done => {
    playingOn.get(el)?.('replaced');   // a sound still on the element is over
    const began = performance.now(); let again = false;
    const fin = why => { const at = performance.now() - began; if (playingOn.get(el) === fin && at < ms / 2) log('audio', `sound of ${Math.round(ms)}ms over after ${Math.round(at)}ms: ${why ?? 'stopped'}`); if (playingOn.get(el) === fin) { playingOn.delete(el); el.onended = el.onerror = el.onpause = null; if (why === 'overrun') { log('audio', `sound of ${Math.round(ms)}ms not over after ${Math.round(at)}ms (at ${el.currentTime.toFixed(1)}s): stopped`); el.pause(); } } clearTimeout(t); done(); };
    // Else sounds can all play at once on unlocking the screen: an element whose sound the phone froze while locked was given up on but never stopped, so it could sound at the unlock over everything else
    const t = setTimeout(fin, ms + 1500, 'overrun');
    playingOn.set(el, fin); job.stop = fin;
    setTimeout(() => { if (playingOn.get(el) === fin && !el.currentTime) logStall(`sound of ${Math.round(ms)}ms not begun after 1 s`, el); }, 1000);
    // events come late: one of the sound before this on the element finds it playing, and is not this sound's end
    el.src = url; el.onended = el.onerror = el.onpause = e => {
      // now and then the browser itself pauses a sound as it starts (Chromium, 1 in 240 right after the first tap's silent clip): it goes on, once. A stop of ours ends the job first and never comes here
      if (e.type === 'pause' && el.paused && !el.ended && !el.error && !again && performance.now() - began < 300) { again = true; log('audio', 'a sound was paused by the browser as it started: goes on'); el.play().catch(e => fin(`play refused: ${e.name}: ${e.message}`)); return; }
      if (el.ended && playingOn.get(el) === fin) log('audio', `sound of ${Math.round(ms)}ms heard to its end after ${Math.round(performance.now() - began)}ms`);   // the core's "sound ended" is only a timer: this one is the element's
      if (el.ended || el.paused || el.error) fin(`${e.type} event, ${el.error ? 'error ' + el.error.code : el.ended ? 'ended' : 'paused'}`);
    };
    el.play().catch(e => fin(`play refused: ${e.name}: ${e.message}`)); job.start(ms);
  });
  const sayEl = audio.say, earEl = audio.ear, ambientEl = Object.assign(audio.ambient, {loop: true, volume: 0});   // the waiting sound (generated locally on first use)
  const AMBIENT_HZ = 16000; let ambientPcm = null;
  let ambientUrl = '', ambientSpans = [], ambientOn = false, ambientPlaying = false, ambientJob = null;
  // Only this player may start the loading sound: the looping element can be started by something else (the OS, media keys, an audio session change) with nothing logging or
  // stopping it. Only this player's own start counts; any other is logged and paused. A property, not a listener: the element is kept across a swap, the newest player owns it.
  ambientEl.onplay = () => { if (ambientPlaying) return; log('audio', 'waiting sound started by something else (OS, media keys): paused'); ambientEl.pause(); };
  let rate = 1, lastTimeMs = 0;
  const clips = new Map();
  try { navigator.audioSession.type = 'playback'; } catch { /* unsupported */ }


  let sayGen = 0;
  const localParts = new Map();   // bundles this client asked for on demand: `${msgId}:${firstIdx}` -> part

  /** Where item `it`'s audio comes from, the core's choice (`pace::source`): `{source: 'service'|'local'|'join'|'request', part}`. */
  function sourceOf(it) {
    const fits = p => { const k = p ? voice.chunkIndex(p, it.msgId, it.idx) : -1; return k >= 0 && p.texts[k] === it.text; };
    const svc = voice.bundleFor(it.msgId, it.idx, it.text), local = [...localParts.values()].find(p => p.messageId === it.msgId && it.idx >= p.firstIdx && it.idx < p.firstIdx + p.texts.length);
    const held = p => !!p && slots.some(s => s.ready && s.bundleId === variantId(p));
    // The service's own bundle can arrive while the on-demand one plays; the next chunk then belongs to a bundle the slot does not hold, has no end, and plays to the end of the audio:
    // a bundle that is loaded and holds the chunk keeps it (the core's rule).
    const inFlight = batches.some(b => b.msgId === it.msgId && it.idx >= b.from && it.idx <= b.to);
    const source = pace.source({serviceFits: fits(svc), serviceLoaded: held(svc), localFits: fits(local) && local !== svc, localLoaded: held(local), localEngine: false, inFlight});
    return {source, part: source === 'service' ? svc : source === 'local' ? local : null};
  }
  /** `{part, startMs, endMs}`: the bundle holding item `it` (from the service's pre-render or an on-demand batch) and its time range. */
  function bundleOf(it) {
    const {part} = sourceOf(it);
    if (!part) return null;
    const k = voice.chunkIndex(part, it.msgId, it.idx);
    return {part, startMs: part.offsetsMs[k], endMs: part.offsetsMs[k + 1] ?? part.durationMs};
  }

  /** Asks for the next few chunks of this message in one batch request. */
  // To keep the pause after the 'Now on X' notice short: no wait for the service's pre-render of a message no one has asked it to render.
  // the chunk is asked for at once, and the next batch right behind it; a chunk the core warmed ahead (`warmChunks`) or the service rendered is found by `bundleOf` and needs no request.
  // A new message replaced `items` during the awaits below, so items[i] was gone. The item is held from the start.
  async function ensureBundle(i) {
    const first = items[i], list = items, waited = i === index && status !== 'playing';   // the human waits for this item; every other one is look-ahead
    if (!first) return null;
    const {source} = sourceOf(first);
    if (source === 'service' || source === 'local' || list !== items) return null;
    if (source === 'join') {   // prefetching the next chunks must not post a request of its own: the batch in flight covers them
      wait.mark('tts-joined', `${first.msgId}:${first.idx}`);
      return orPrepared(first, firstDone(covering(first)));
    }
    // the chunks of this message that follow and have no audio yet, up to one being made: those behind it were asked for again (the relay got the same texts twice)
    const run = [];
    for (let j = i; j < list.length && list[j].msgId === first.msgId && list[j].idx === first.idx + run.length && !bundleOf(list[j]) && !(run.length && covering(list[j]).length); j++) run.push(list[j]);
    const group = run.slice(0, pace.batch(run.map(g => g.text.length), budgetTight() ? 1 : 0));   // Pieces grow as suits the moment: the core sizes the batch; so that playback does not get stuck, a batch stops at about 10 s of rendering
    // Keeps playback from taking very long to start: the relay renders a
    // request's chunks one after another and answers once, so the first sound waited for the whole batch. The chunk the human waits for now goes alone, the rest right behind it in a
    // second request (posted after it, so the relay starts on it first): first audio after one chunk's rendering, one extra request per cold start, nothing rendered twice.
    const parts = [];   // the core's split (`pace::first_request`)
    for (let at = 0; at < group.length; at += parts.at(-1).length) parts.push(group.slice(at, at + pace.first(group.length - at, at === 0 && waited, group[at].idx === 1)));
    // Two POSTs can race: the look-ahead reaches the relay first and is rendered whole before the chunk waited for, a long loading sound.
    // Look-ahead (the second part, anything asked for while the reading plays, and the items behind the one waited for) is marked so: the relay renders it after.
    const sent = parts.map((g, k) => sendBatch(g, k > 0 || !waited));
    return orPrepared(first, sent[0]);
  }
  /** `made` (a request's outcome), or null as soon as the service's own prepared audio for `it` arrives.
   * That audio can be ready soon after the wait begins, but if only the page's own request ends the wait, a delayed network makes it much longer. */
  const orPrepared = (it, made) => new Promise((res, rej) => {
    const off = voice.onPrepared?.(() => {
      if (sourceOf(it).source !== 'service') return;
      off(); log('audio', `chunk ${it.msgId}:${it.idx}: prepared speech arrived first`); res(null);
    });
    made.then(res, rej).finally(() => off?.());
  });
  const covering = it => batches.filter(b => b.msgId === it.msgId && it.idx >= b.from && it.idx <= b.to);
  /** Resolves null as soon as one of the requests `list` has its audio, else the last failure. */
  const firstDone = list => new Promise(res => { let left = list.length; for (const b of list) b.done.then(r => { if (!r || !--left) res(r); }); });
  // Keeps playback from taking very long to start: the chunk the human now waits
  // for was inside a look-ahead request still rendering, which answers only when all its chunks are made. The chunk is asked for alone as well: the relay renders
  // it before the rest of the look-ahead (or answers from its cache), and whichever answer comes first plays.
  function rush(i) {
    const it = items[i];
    if (!it || bundleOf(it)) return;
    const list = covering(it);
    if (!list.length || list.some(b => !b.ahead)) return;
    log('audio', `chunk ${it.msgId}:${it.idx} is waited for inside a look-ahead request: asked for alone`);
    sendBatch([it], false, ':now');
    clips.delete(i);   // the look-ahead's answer alone was awaited there
  }
  /** One on-demand request for the consecutive chunks `group` of one message; resolves null when its audio is in `localParts`, else the failure. */
  function sendBatch(group, ahead = false, keyTail = '') {
    const first = group[0];
    const batch = {msgId: first.msgId, from: first.idx, to: first.idx + group.length - 1, ahead};
    batch.done = (async () => {
      wait.mark('tts-sent', `${group.length} chunk(s)`);
      const r = await voice.ttsBatch(group.map(g => g.text), {ahead});
      wait.mark(r.ok ? 'tts-back' : 'tts-failed', formatTts(r.ok ? r.clip.req : r.req) + (r.ok ? '' : ' ' + r.error));
      if (!r.ok) return r;
      localParts.set(`${first.msgId}:${first.idx}${keyTail}`, {...r.clip, id: r.clip.id, messageId: first.msgId, firstIdx: first.idx});
      return null;
    })().finally(() => batches.splice(batches.indexOf(batch), 1));
    batches.push(batch);
    return batch.done;
  }
  const batches = [];   // on-demand speech requests in flight
  const warmQueue = [], warmedKeys = new Set(), warmed = [];   // chunk lists waiting to be rendered ahead; the `localParts` keys made ahead, oldest first
  let warmBusy = false, warmLock = Promise.resolve();
  const oneAtATime = fn => (warmLock = warmLock.then(fn, fn));   // proactive requests (prompts and chunks) go one by one
  async function pumpWarm() {
    if (warmBusy) return;
    warmBusy = true;
    try {
      while (warmQueue.length) {
        const ms = pace.warmWait({onDemand: batches.length > 0, makingPrompt: making > 0, promptPlaying: saying > 0, offline: navigator.onLine === false});   // proactive work yields to what the human waits for (the core's `pace::warm_wait`)
        if (ms) { await new Promise(r => setTimeout(r, ms)); continue; }
        const list = warmQueue.shift(), first = list[0], key = `${first.msgId}:${first.idx}`;
        if (bundleOf(first)) continue;
        const r = await oneAtATime(() => voice.ttsBatch(list.map(x => x.text), {warm: true}));
        if (!r.ok) { warmedKeys.delete(key); continue; }
        localParts.set(key, {...r.clip, messageId: first.msgId, firstIdx: first.idx});
        warmed.push(key);
        while (warmed.length > WARM_KEEP) { const old = warmed.shift(); localParts.delete(old); warmedKeys.delete(old); }
        log('audio', `warmed ${list.length} chunk(s) of message ${first.msgId} ahead`);
      }
    } finally { warmBusy = false; }
  }

  /** Starts (or reuses) the preparation of `i`'s audio: `entry.url` resolves to `{ok, url, bundle}` or `{ok: false, error}`. */
  function clipFor(i) {
    if (!items[i]) return null;
    let entry = clips.get(i);
    if (!entry) {
      // When the queue was replaced during ensureBundle's wait, no bundle existed and this threw;
      // the rejected promise left playback 'loading' forever. The item is held from the start and a missing bundle is an ordinary failure (the core retries).
      const item = items[i];
      entry = {url: (async () => {
        const fail = await ensureBundle(i);
        if (fail) return fail;
        let bundle = bundleOf(item);
        if (!bundle) return {ok: false, error: 'no audio for this chunk yet'};
        let r = await voice.clipUrl(bundle.part, URL_FRESH_MS);
        if (!r.ok) {   // the upload is gone: the service bundle was dropped; render this message's chunks fresh
          // Else an expired clip stays stuck: the dead part also sat in localParts, so every retry found it again
          for (const [k, p] of localParts) if (p === bundle.part) localParts.delete(k);
          const retry = await ensureBundle(i);
          if (retry) return retry;
          bundle = bundleOf(item);
          if (!bundle) return {ok: false, error: 'no audio for this chunk yet'};
          r = await voice.clipUrl(bundle.part, URL_FRESH_MS);
        }
        return r.ok ? {...r, bundle} : r;
      })().catch(e => ({ok: false, error: String(e?.message ?? e)}))};
      clips.set(i, entry);
      entry.url.then(r => {
        log('audio', `clip ${i} ${r.ok ? 'bundle ' + r.bundle.part.id.slice(-18) : 'failed ' + r.error}`);
        if (!r.ok && clips.get(i) === entry) clips.delete(i);   // a failure kept after a load timed out must not answer the retry
      });
    }
    return entry;
  }
  /** Bundle keys of the items from `from` on (0: none yet), as the core's `warm`/`askAhead` take them; a bounded look. */
  function keysFrom(from) {
    const ids = new Map();
    return items.slice(from, from + 64).map(it => { const id = bundleOf(it)?.part.id; if (!id) return 0; if (!ids.has(id)) ids.set(id, ids.size + 1); return ids.get(id); });
  }
  /** Asks for what follows item `at` (the one playing or loading): the core's pick (`pace::ahead_targets`), the first `AHEAD` chunks outside its bundle. */
  const prefetch = at => { if (!items[at]) return; for (const k of pace.askAhead(keysFrom(at))) clipFor(at + k); };

  /** Least recently used slot that is not playing. */
  const victim = () => slots.filter(s => s !== active).sort((a, b) => (a.ready ? 1 : 0) - (b.ready ? 1 : 0) || a.used - b.used)[0];

  /** `slot` holds nothing playable and is free for the next load. A `loadingUrl` left on it would mean "still loading", and `warmNext` would pass it over for good. */
  const vacate = slot => { slot.ready = false; slot.bundleId = null; slot.loadingUrl = null; };
  /** `slot` holds `bundle`, unless another load took it over since `url` was loaded there. */
  const fill = (slot, url, bundle) => { if (slot.loadingUrl !== url) return false; slot.ready = true; slot.bundleId = variantId(bundle.part); slot.used = Date.now(); return true; };

  /** Loads `url` into `slot` and resolves true once it can play. */
  async function load(slot, url, timeoutMs = LOAD_TIMEOUT_MS) {
    slot.ready = false; slot.bundleId = null; slot.loadingUrl = url;
    slot.el.src = url;
    slot.el.playbackRate = rate;
    slot.el.load();
    return new Promise(resolve => {
      // `ok`: true, false (failed) or 'timeout' (only too slow: the audio is kept)
      const done = ok => { if (ok !== true && slot.loadingUrl === url) slot.loadingUrl = null; slot.el.removeEventListener('canplay', onOk); slot.el.removeEventListener('error', onErr); clearTimeout(timer); clearTimeout(slow); resolve(ok); };
      const onOk = () => done(true), onErr = () => { log('audio', `load error code=${slot.el.error?.code} msg=${slot.el.error?.message} src=${String(url).slice(-40)}`); done(false); };
      const slow = setTimeout(() => logStall('clip not playable after 2.5 s', slot.el), 2500);
      const timer = setTimeout(() => done('timeout'), Math.max(0, timeoutMs));
      slot.el.addEventListener('canplay', onOk); slot.el.addEventListener('error', onErr);
      if (slot.el.readyState >= 3) done(true);
    });
  }

  /** Resolves `{slot, seekMs, bundle}` for item `i`, reusing a slot that already holds its bundle, or `{error}`. */
  async function attach(i, myGen) {
    const gen = () => core.pl_gen(h);
    const known = bundleOf(items[i]);
    const held = known && slots.find(s => s.bundleId === variantId(known.part) && s.ready);
    if (held) { held.used = Date.now(); wait.mark('in-slot'); return {slot: held, seekMs: known.startMs, bundle: known}; }
    // one budget for the whole load (speech made, URL, element playable), the core's `LOAD_TIMEOUT_MS`; nvim times its load the same. A timed-out request keeps running
    // (its clip stays cached), so the core's retry joins it instead of asking again.
    const deadline = Date.now() + LOAD_TIMEOUT_MS;
    const early = known && opening?.id === variantId(known.part) ? await Promise.race([opening.done, new Promise(r => setTimeout(r, LOAD_TIMEOUT_MS / 2, null))]) : null;   // its load goes on: a second one would start over
    if (myGen !== gen()) return {stale: true};
    if (early?.ready && early.bundleId === variantId(known.part)) { early.used = Date.now(); wait.mark('in-slot', 'loaded since the switch'); return {slot: early, seekMs: known.startMs, bundle: known}; }
    wait.mark('not-loaded-ahead', aheadNote);
    let timer;
    const r = await Promise.race([clipFor(i).url, new Promise(res => { timer = setTimeout(() => res({ok: false, timedOut: true, error: `no audio after ${LOAD_TIMEOUT_MS / 1000} s`}), deadline - Date.now()); })]).finally(() => clearTimeout(timer));
    if (myGen !== gen()) return {stale: true};
    if (!r.ok) { if (!r.timedOut) clips.delete(i); return {error: r.error}; }
    wait.mark('audio-url', r.bundle.part.id.slice(-18));
    // A link is as old as the clip's preparation and lives only about a minute: with an old one the load fails and the speech is made again.
    // An old link is renewed here; a fresh one costs nothing.
    const link = await voice.clipUrl(r.bundle.part, URL_FRESH_MS);
    if (myGen !== gen()) return {stale: true};
    if (!link.ok) { clips.delete(i); return {error: link.error}; }   // the retry looks again, and has the speech made if the clip is gone (`clipFor`)
    const slot = victim();
    const loaded = await load(slot, link.url, pace.audioLoadMs(deadline - Date.now()));   // a floor after a late render (`MIN_AUDIO_LOAD_MS`)
    if (loaded === true) fill(slot, link.url, r.bundle);   // also when no longer wanted: the slot is not left "loading"
    wait.mark(loaded === true ? 'canplay' : loaded === 'timeout' ? 'load-timeout' : 'load-failed');
    if (myGen !== gen()) return {stale: true};
    if (loaded === 'timeout') { clips.delete(i); return {error: 'audio load timed out'}; }   // the clip itself is fine: the retry loads it again, no new speech
    if (!loaded) { clips.delete(i); for (const [k, p] of localParts) if (p === r.bundle.part) localParts.delete(k); voice.dropPart?.(r.bundle.part); return {error: 'audio failed to load'}; }
    return {slot, seekMs: r.bundle.startMs, bundle: r.bundle};
  }

  let opening = null;   // `{id, done}`: the bundle loading for the first chunk after a switch, `done` its slot or null
  /** Loads the speech of `it` into an idle element while the agent's name is said, so that reading begins when the name ends, not after a download. One small file. */
  async function openAhead(it) {
    const bundle = bundleOf(it);
    if (!bundle || opening?.id === variantId(bundle.part) || slots.some(s => s.bundleId === variantId(bundle.part) && s.ready)) return;
    const mine = opening = {id: variantId(bundle.part), done: (async () => {
      const link = await voice.clipUrl(bundle.part, URL_FRESH_MS);
      const slot = link.ok ? slots.filter(s => s !== active && !(s.loadingUrl && !s.ready)).sort((a, b) => (a.ready ? 1 : 0) - (b.ready ? 1 : 0) || a.used - b.used)[0] : null;
      if (!slot || await load(slot, link.url) !== true || !fill(slot, link.url, bundle)) return null;
      log('audio', `loaded ${it.msgId}:${it.idx} before its turn`);
      return slot;
    })().catch(() => null)};
    await mine.done;
    if (opening === mine) opening = null;
  }

  /** Once the playing bundle is fully buffered, loads the next bundle into the idle slot so the hand-over is instant and survives a dead network. */
  let warming = false, pausedMs = null, aheadNote = '';   // `aheadNote`: how far the last look ahead got, for the wait line (else it cannot say why nothing was loaded ahead)
  const unloadable = new Set();   // bundles that failed to load ahead: not tried again at every tick (25 times a second), only when they are played
  async function warmNext() {
    if (warming || !active || status !== 'playing') return;
    const el = active.el;
    aheadNote = 'playing-not-buffered';
    if (!(el.duration > 0) || !el.buffered.length || el.buffered.end(el.buffered.length - 1) < el.duration - 0.2) return;
    const from = index;   // which bundles to load ahead is the core's (`pace::warm_targets`): the next `WARM_AHEAD` distinct ones
    warming = true; aheadNote = 'nothing-to-load';
    for (const at of pace.warm(keysFrom(from))) {
      const i = from + at, bundle = items[i] && bundleOf(items[i]);
      if (!bundle || unloadable.has(bundle.part.id) || slots.some(s => s.bundleId === variantId(bundle.part) && s.ready)) continue;
      // Else a message repeats its first half and cuts off: pre-loading picked its slot before an await, and playback could load another
      // bundle into the same slot meanwhile; pre-loading then labelled the slot with its own bundle, so playback later seeked inside the wrong audio. It now picks the slot after the
      // wait, skips slots mid-load, and labels the slot only if its own URL is still the one loaded there.
      aheadNote = 'getting-link';
      const made = await clipFor(i).url, link = made.ok ? await voice.clipUrl(made.bundle.part, URL_FRESH_MS) : made;   // the link may be older than it lives
      const r = link.ok ? {...made, url: link.url} : link;
      const idle = slots.filter(s => s !== active && !(s.loadingUrl && !s.ready)).sort((a, b) => (a.ready ? 1 : 0) - (b.ready ? 1 : 0) || a.used - b.used)[0];
      // For the same fault: clipFor(i) is cached, so r.url can be an older bundle (a local batch) while bundleOf(items[i]) is now the service's newer one; the slot was
      // labelled with the newer bundle but held the older audio, so playback seeked with the wrong timeline. The label now always comes from the bundle whose URL was loaded.
      if (!r.ok || slots.some(s => s.bundleId === variantId(r.bundle.part) && s.ready)) continue;
      aheadNote = idle ? 'loading' : 'no-free-slot';
      const loaded = idle ? await load(idle, r.url) : null;
      if (idle) aheadNote = `loaded=${loaded}`;
      if (loaded === false) { unloadable.add(r.bundle.part.id); if (unloadable.size > 50) unloadable.delete(unloadable.values().next().value); }
      if (loaded === true && idle !== active && fill(idle, r.url, r.bundle)) log('audio', `warmed ${r.bundle.part.id.slice(-18)}`);
    }
    warming = false;
  }

  const STATUSES = ['idle', 'loading', 'playing', 'paused', 'blocked', 'error'];
  const PLAY = 0, APPEND = 1, TRUNCATE = 2, PAUSE = 3, RESUME = 4, RETRY = 5, STOP = 6, LOADED = 7, STARTED = 8, BOUNDARY = 9, ENDED = 10, TICK = 11, BROKEN = 12;
  let seekNext;   // where the next start seeks (set by a load; undefined: keep the element's position)
  /** Pauses `s` if it plays. The `appPause` mark tells the `pause` listener it was the app; it is set only when a `pause` event will follow and clear it. */
  const pauseEl = s => { if (!s.el.paused) { s.appPause = true; s.el.pause(); } };
  const pauseAll = () => { for (const s of slots) pauseEl(s); };
  /** Feeds one event to the core and performs what it returns, in its order: pause, ended, started, request. */
  function feed(tag, a = 0, b = 0) {
    const may = mayPlay() && !saying ? 1 : 0;
    const req = core.play_step(h, tag, a, b, may, Date.now());
    const before = status, beforeIndex = index, gen = core.pl_gen(h), ended = core.pl_ended(), started = core.pl_started();
    status = STATUSES[core.pl_status(h)]; index = items.length ? core.pl_index(h) : -1;
    if (status !== 'paused' || tag === PAUSE || tag === STOP) gateHeld = false; else if (before !== 'paused' && !may) { gateHeld = true; log('audio', `held: ${saying ? 'a prompt is still playing' : 'the human is in a session or speaking'}`); }
    if (status === 'error' && before !== 'error' && tag === TICK) error = 'no audio after 45 s';   // the core's load stall (`LOAD_STALL_MS`); it printed the last error seen, e.g. an older 'tts timed out'
    if (status !== before) wait.status(status, items[index]?.key);
    if (status !== before) log('audio', `${before} -> ${status}${index >= 0 ? ' item ' + index : ''}${status === 'error' ? ' ' + error : ''}`);
    if (status !== before || index !== beforeIndex || tag !== TICK) onStatus?.({status, index, error, stopped: tag === STOP});   // `stopped`: the app stopped it (a switch, a skip past the end), it did not run out
    if (core.pl_pause_audio()) pauseAll();
    if (core.pl_interrupt()) {
      onInterrupt?.(tag === TICK ? 'stall' : tag === LOADED ? 'load-error' : tag === BROKEN ? 'stall' : 'play-rejected');
      if (req === 1 && active) {   // stall or broken element: reload near where it stopped
        if (active.el.currentTime > 0) pausedMs = active.el.currentTime * 1000;
        clips.delete(index); active.index = -1; vacate(active);
      }
    }
    if (!Number.isNaN(ended)) { log('audio', `ended ${items[ended]?.key}`); clips.delete(ended); onItemEnd?.(items[ended], ended); }
    if (core.pl_gen(h) !== gen) return;   // `onItemEnd` replaced the queue
    if (!Number.isNaN(started)) {
      const bundle = bundleOf(items[started]);
      if (active) active.chunk = bundle && active.bundleId === variantId(bundle.part) ? {endMs: bundle.endMs} : null;
      onItemStart?.(items[started], started);
      prefetch(started);
    }
    if (status === 'idle' && before !== 'idle' && tag !== STOP) { active = null; onIdle?.(); }
    if (req === 1) doLoad(gen, index);
    else if (req === 2) doStart(gen);
  }
  async function doLoad(gen, i) {
    if (!items[i]) { feed(LOADED, gen, 0); return; }
    rush(i); clipFor(i); prefetch(i);
    const r = await attach(i, gen);
    if (r.stale) return;
    if (r.error) { error = r.error; clips.delete(i); feed(LOADED, gen, 0); return; }
    if (active && active !== r.slot) pauseEl(active);
    active = r.slot; seekNext = r.seekMs; r.slot.chunk = {endMs: r.bundle.endMs};
    feed(LOADED, gen, 1);
  }
  function doStart(gen) {
    const slot = active, item = items[index];
    if (!slot || !item) { feed(STARTED, gen, 2); return; }
    const bundle = bundleOf(item);
    let seekMs = seekNext; seekNext = undefined;
    if (bundle && slot.bundleId === variantId(bundle.part)) {
      if (seekMs !== undefined && !slot.el.paused) { const cur = slot.el.currentTime * 1000; if (pace.keep(cur, seekMs, bundle.endMs)) seekMs = cur; }   // already inside this chunk: keep playing, do not jump back (`pace::keep_position`)
      if (pausedMs !== null && seekMs !== undefined) seekMs = pace.resumeSeek(seekMs, pausedMs, bundle.endMs);
      slot.chunk = {endMs: bundle.endMs};
    }
    pausedMs = null;
    for (const s of slots) if (s !== slot) pauseEl(s);
    if (seekMs !== undefined && pace.mustSeek(slot.el.currentTime * 1000, seekMs)) slot.el.currentTime = seekMs / 1000;
    slot.el.playbackRate = rate;
    lastTimeMs = 0;
    wait.mark('play()');
    slot.appPause = false;   // a mark left by a `pause` event that never came (a `load()` drops queued media events)
    slot.el.play().then(() => feed(STARTED, gen, 0), err => {
      if (core.pl_gen(h) !== gen) return;
      log('audio', `play() rejected: ${err.name}`);
      if (err.name !== 'NotAllowedError') error = err.name;
      feed(STARTED, gen, err.name === 'NotAllowedError' ? 1 : 2);
    });
  }

  for (const slot of slots) {
    slot.el.addEventListener('ended', () => {
      if (slot !== active) return;
      slot.chunk = null; vacate(slot);
      feed(ENDED);
    });
    slot.el.addEventListener('pause', () => {
      const app = slot.appPause; slot.appPause = false;
      if (app || slot !== active || status !== 'playing' || slot.el.ended || !mayPlay() || saying) return;
      log('audio', `external pause at t=${slot.el.currentTime.toFixed(2)}: resuming in place`);   // e.g. iOS interrupting for the microphone or a notification
      slot.el.play().catch(err => log('audio', `external pause resume failed: ${err.name}`));
    });
    slot.el.addEventListener('error', () => { if (slot === active && status === 'playing') feed(BROKEN); });   // the element itself failed: reload now, do not wait out the 7 s stall check
    for (const name of ['waiting', 'stalled', 'error', 'suspend', 'emptied']) slot.el.addEventListener(name, () => { if (slot === active) log('audio', `el ${name} t=${slot.el.currentTime.toFixed(2)} rs=${slot.el.readyState}`); });
  }

  setInterval(() => {   // chunk boundaries inside a bundle
    if (status !== 'playing' || !active?.chunk || active.el.paused) return;
    const next = items[index + 1], nb = next && bundleOf(next);
    const crossed = pace.boundary(active.el.currentTime * 1000, active.chunk.endMs, nb && active.bundleId === variantId(nb.part) ? nb.startMs : NaN);   // the core's (`pace::boundary`): 2 pauses, the old bundle never plays on under the next highlight
    if (crossed) { active.chunk = null; feed(BOUNDARY, crossed === 1 ? 1 : 0); } else warmNext();
  }, 40);

  // stalls (the audio clock stopped, or a start never began), error retries, and holding while an input session is open
  setInterval(() => {
    if (status === 'idle') return;   // nothing to watch (and the app's `mayPlay` may not be ready yet)
    if (gateHeld) { releaseGateHold(); if (status !== 'paused') return; }
    const t = active?.el.currentTime ?? 0, progressed = status === 'playing' && t !== lastTimeMs;
    lastTimeMs = t;
    feed(TICK, progressed ? 1 : 0);
  }, 1000);

  const api = {
    /** Call inside a user gesture. */
    unlock() {
      if (!unlocked) {
        unlocked = audio.unlocked = true;
        for (const e of [sayEl, earEl]) { e.src = SILENCE; e.play().then(() => { if (e.src === SILENCE) e.pause(); }, () => {}); }   // not a sound that has started on it since
        for (const slot of slots) if (slot !== active && !slot.ready) { slot.el.src = SILENCE; slot.el.play().then(() => { if (slot.el.src === SILENCE) slot.el.pause(); }, err => { if (err.name === 'NotAllowedError') unlocked = false; }); }
        log('audio', 'unlocked by gesture');
      }
      if (status === 'blocked') feed(RETRY);
    },
    isUnlocked: () => unlocked,
    /** An app swap: silences this player's elements (they stay in `kept`) without telling the core or the app. */
    detach() { sayGen++; for (const over of [...playingOn.values()]) over('swapped'); ambientJob?.stop?.(); ambientJob = null; ambientPlaying = false; ambientEl.onplay = null; for (const el of [...slots.map(s => s.el), sayEl, earEl, ambientEl]) el.pause(); ambientOn = false; if (ambientSpans.length) ambientSpans.at(-1)[1] = Math.min(ambientSpans.at(-1)[1], Date.now()); },
    /** The waiting sound: a quiet phone ringback, made locally, played through the audio actor; `ambient(true)` starts it at once (after any sound playing), `ambient(false)` stops it at once. */
    ambient(on) {
      if (on === ambientOn) return;
      ambientOn = on;
      if (on) { ambientSpans.push([Date.now(), Infinity]); if (ambientSpans.length > 20) ambientSpans.shift(); } else if (ambientSpans.length) ambientSpans.at(-1)[1] = Date.now();
      if (!on) { ambientJob?.stop?.(); ambientJob = null; return; }   // stopped at once; still queued: it never starts
      if (!unlocked) { ambientOn = false; ambientSpans.pop(); return; }
      if (!ambientUrl) {
        // It must sound clearly like loading: the familiar phone ringback (440 + 480 Hz, 2 s on, 4 s off), quiet
        const hz = AMBIENT_HZ, secs = 6, n = hz * secs, pcm = ambientPcm = new Int16Array(n), buf = new Float32Array(n);
        for (let i = 0; i < 2 * hz; i++) { const t = i / hz, env = Math.min(1, t / 0.03, (2 - t) / 0.03); buf[i] = env * 0.5 * (Math.sin(2 * Math.PI * 440 * t) + Math.sin(2 * Math.PI * 480 * t)); }
        for (let i = 0; i < n; i++) pcm[i] = Math.round(Math.max(-1, Math.min(1, buf[i] * 0.12)) * 32767);
        const head = new DataView(new ArrayBuffer(44)), w = (o, t) => [...t].forEach((c, i) => head.setUint8(o + i, c.charCodeAt(0)));
        w(0, 'RIFF'); head.setUint32(4, 36 + pcm.byteLength, true); w(8, 'WAVEfmt '); head.setUint32(16, 16, true); head.setUint16(20, 1, true); head.setUint16(22, 1, true); head.setUint32(24, hz, true); head.setUint32(28, hz * 2, true); head.setUint16(32, 2, true); head.setUint16(34, 16, true); w(36, 'data'); head.setUint32(40, pcm.byteLength, true);
        ambientUrl = URL.createObjectURL(new Blob([head, pcm], {type: 'audio/wav'}));
      }
      // The loading sound starts at once: a job in the audio actor (never over speech), at full (already quiet) volume from the first sample, no fade-in
      const job = ambientJob = {speech: false, play: () => new Promise(done => {
        if (ambientJob !== job) { job.start(0); return done(); }   // switched off while queued
        const ac = kept?.mic?.ctx;
        if (ac?.state === 'running') {   // an element can only be cut, in the middle of the tone; here it fades out
          const buf = ac.createBuffer(1, ambientPcm.length, AMBIENT_HZ), ch = buf.getChannelData(0); for (let i = 0; i < ambientPcm.length; i++) ch[i] = ambientPcm[i] / 32768;
          const sound = fadingSource(ac, buf); sound.src.loop = true; sound.src.start();
          job.stop = () => { sound.stop(); done(); };
          job.start(0); return;
        }
        if (!ambientEl.src) ambientEl.src = ambientUrl;
        ambientEl.volume = 1; ambientPlaying = true; ambientEl.currentTime = 0; ambientEl.play().catch(() => {});
        job.stop = () => { ambientPlaying = false; ambientEl.pause(); done(); };
        job.start(0);
      })};
      enqueue(job);
    },
    ambientOn: () => ambientOn, fadingSource,
    /** The waiting sound was on at some time in [t0, t1] (Date.now() ms): a clip's speech stops it at its onset and it starts again after the clip, so "on now" says nothing about the clip. */
    ambientWithin: (t0, t1) => ambientSpans.some(([a, b]) => a <= t1 && b >= t0),
    /** iOS can pause the pad on its own (audio session change, notification): restart it while it is meant to be on. Returns true if it had to. */
    ambientKeep() { if (!ambientPlaying || !ambientEl.paused) return false; ambientEl.volume = 1; ambientEl.play().catch(() => {}); return true; },
    /** Plays a short synthesized earcon on the speech element (no AudioContext): same output path and level as speech, about -13 LUFS like the clips. */
    earcon(notes, noteS, volume = 0.45) {
      const hz = 24000, gain = volume, n = Math.round(noteS * hz), pcm = new Int16Array(n * notes.length);
      // a note given as [from, to] glides continuously between the two (disconnection: one continuous falling tone)
      let phase = 0;
      notes.forEach((f, k) => { const [a, b] = Array.isArray(f) ? f : [f, f]; for (let i = 0; i < n; i++) { const env = Math.min(1, i / (hz * 0.01), (n - i) / (hz * 0.03)); phase += 2 * Math.PI * (a + (b - a) * i / n) / hz; pcm[k * n + i] = Math.round(Math.sin(phase) * env * gain * 32767); } });
      const head = new DataView(new ArrayBuffer(44)), w = (o, t) => [...t].forEach((c, i) => head.setUint8(o + i, c.charCodeAt(0)));
      w(0, 'RIFF'); head.setUint32(4, 36 + pcm.byteLength, true); w(8, 'WAVEfmt '); head.setUint32(16, 16, true); head.setUint16(20, 1, true); head.setUint16(22, 1, true); head.setUint32(24, hz, true); head.setUint32(28, hz * 2, true); head.setUint16(32, 2, true); head.setUint16(34, 16, true); w(36, 'data'); head.setUint32(40, pcm.byteLength, true);
      // The command-mode beep must come with the visual change, with almost no latency:
      // an <audio> element decodes a new file first; the microphone's running audio context plays a buffer at once. The element is the fallback (no microphone open).
      const ac = kept?.mic?.ctx, ms = noteS * notes.length * 1000;
      if (ac && ac.state === 'running') {
        const job = {speech: false, play: () => new Promise(done => {
          const buf = ac.createBuffer(1, pcm.length, hz), ch = buf.getChannelData(0); for (let i = 0; i < pcm.length; i++) ch[i] = pcm[i] / 32768;
          const sound = fadingSource(ac, buf);
          const t = setTimeout(() => { sound.stop(); done(); }, ms + 300); sound.src.onended = () => { clearTimeout(t); done(); };
          sound.src.start(); job.start(ms); job.stop = sound.stop;
        })};
        enqueue(job); return;
      }
      const url = URL.createObjectURL(new Blob([head, pcm], {type: 'audio/wav'}));
      const job = {speech: false, play: () => playToEnd(earEl, url, ms, job).then(() => URL.revokeObjectURL(url))};
      enqueue(job);
    },
    /** Speaks `text` (a short prompt) on its own element, without touching the queue. Resolves with the spoken duration in ms (0 on failure). */
    stopSay() { sayGen++; for (const job of [...jobs.values()]) job.stop?.(); sayEl.pause(); earEl.pause(); try { globalThis.speechSynthesis?.cancel(); } catch { /* ignore */ } },
    /** `onMade`: told once when its speech is there, also when the prompt was stopped meanwhile (it is then kept for the next time). */
    async say(text, onMade = () => {}) {
      const myGen = ++sayGen;
      const spoken = text.replace(/[_-]/g, ' ');
      const local = () => {   // no connection: the phone's own voice, so prompts and confirmations are never silent
        try { if (!globalThis.speechSynthesis) return 0; speechSynthesis.cancel(); const u = new SpeechSynthesisUtterance(spoken); u.lang = speechLang(); u.rate = 1.05; speechSynthesis.speak(u); log('audio', `spoken on the phone (no connection): ${spoken}`); return 800 + spoken.length * 70; } catch { return 0; }
      };
      if (navigator.onLine === false) return local();
      making++;
      let r, u;
      try {
        const hit = sayCache.get(spoken);
        r = hit ? {ok: true, clip: hit} : await voice.ttsBatch([spoken], {prompt: true});
        if (!r.ok) return local();
        u = await voice.clipUrl(r.clip, URL_FRESH_MS);
      } finally { making--; }
      if (!u.ok) return local();
      if (myGen !== sayGen) { sayCache.set(spoken, r.clip); onMade(); return 0; }   // cancelled while it was being made
      onMade();
      const job = {speech: true, play: () => playToEnd(sayEl, u.url, (r.clip.durationMs ?? 2000) / Math.max(0.5, sayEl.playbackRate || 1), job)};
      return enqueue(job);   // resolves when it starts playing (0 if cancelled first)
    },
    /** True while a prompt is being made, queued or spoken: no message audio may start. */
    saying: () => saying > 0 || making > 0,
    /** Renders prompts ahead in one low-priority request and keeps them in memory (the core's `Warm`). */
    async warmSay(texts) {
      for (const t of texts.map(x => x.replace(/[_-]/g, ' '))) {
        if (sayCache.has(t) || navigator.onLine === false) continue;
        const r = await oneAtATime(() => voice.ttsBatch([t], {warm: true, prompt: true}));
        if (r.ok) sayCache.set(t, r.clip);
      }
    },
    /** Renders the first chunks of threads the core expects the human to switch to (its `Warm`), kept in memory: one request at a time, only while no on-demand request is in flight. `lists`: arrays of `{msgId, idx, text}`. */
    warmChunks(lists) {
      for (const l of lists) { const first = l[0]; if (first && !warmedKeys.has(`${first.msgId}:${first.idx}`)) { warmedKeys.add(`${first.msgId}:${first.idx}`); warmQueue.push(l.slice(0, WARM_CHUNKS)); } }
      pumpWarm();
    },
    /** Asks for the audio of `it`, which will be waited for in a moment; `play` finds it, or joins the request. */
    async prepare(it) {
      if (!it || navigator.onLine === false) return;
      if (!['service', 'local', 'join'].includes(sourceOf(it).source)) { log('audio', `chunk ${it.msgId}:${it.idx} asked for before its turn`); await sendBatch([it]); }
      else await batches.find(b => b.msgId === it.msgId && it.idx >= b.from && it.idx <= b.to)?.done;
      await openAhead(it);
    },
    /** Replaces the queue and plays `startIndex`. */
    play(newItems, startIndex = 0) { items = newItems; clips.clear(); pausedMs = null; feed(PLAY, items.length, startIndex); },
    /** Adds items; if the queue had drained, plays the first new one. */
    /** Drops the queued (not yet playing) items of a message that no longer exists. */
    /** Message ids still ahead in the queue (including the one playing). */
    queuedMsgIds: () => items.slice(Math.max(0, index)).map(it => it.msgId),
    removeFuture(msgId) { items = items.filter((it, i) => i <= index || it.msgId !== msgId); for (const k of [...clips.keys()]) if (k > index) clips.delete(k); feed(TRUNCATE, items.length); },
    append(more) { items = items.concat(more); feed(APPEND, more.length); if (status === 'playing') prefetch(index); },
    /** Remembers where in the chunk it stopped; a chunk that was mostly heard counts as heard on resume. */
    pause() {
      if (status !== 'playing' && status !== 'loading' && status !== 'blocked' && status !== 'error') return;
      const b = status === 'playing' && items[index] ? bundleOf(items[index]) : null;
      pausedMs = b && active ? active.el.currentTime * 1000 : null;
      const done = !!b && pace.heardDone(pausedMs, b.startMs, b.endMs);   // past the chunk's end: resume plays on from the audio clock and the boundary timer catches up
      feed(PAUSE, done ? 1 : 0);
    },
    resume() { if (core.pl_paused_done(h)) { pausedMs = null; if (active) active.chunk = null; } feed(RESUME); },
    retry() { feed(RETRY); },
    stop() { for (const s of slots) { pauseEl(s); s.index = -1; vacate(s); s.chunk = null; } clips.clear(); items = []; active = null; feed(STOP); index = -1; },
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
  return api;
}
