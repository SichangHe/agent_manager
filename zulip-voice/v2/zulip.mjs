/** Zulip REST client and a self-healing event-queue loop. All failures are returned, never thrown. */

import {t} from './i18n.mjs';
import {createGate} from './gate.mjs';
export const PAGE_CALLS_PER_MIN = 100;   // Never reaching the rate limit: the page's hard share of the human key's 200/min (relay 20, Neovim and others the rest)
const sleepMs = ms => new Promise(resolve => setTimeout(resolve, ms));

/** Waits until the Rust core's call cap (`ratecap.rs`, Verus-checked) grants a start. */
async function take(core, h) {
  for (;;) {
    const retryAt = core.rate_take(h, Date.now(), 0);
    if (Number.isNaN(retryAt)) return;
    await sleepMs(Math.max(10, retryAt - Date.now()));
  }
}

/** `call` resolves to `{ok: true, data}` or `{ok: false, kind: 'network'|'timeout'|'aborted'|'http', status, code, error, uncertain}`. */
export function createZulip({site, email, key}, log, fetchFn = (...a) => fetch(...a)) {
  const authorization = 'Basic ' + btoa(String.fromCharCode(...new TextEncoder().encode(email + ':' + key)));
  const gate = createGate();
  const rate = loadCore().then(core => ({core, h: core.rate_new(PAGE_CALLS_PER_MIN, PAGE_CALLS_PER_MIN / 2, 60000)}));   // every call waits for a slot: the page alone never starts more than PAGE_CALLS_PER_MIN per minute   // the one place that knows about a 429; calls made while it is closed never leave the page
  let totalCalls = 0, remaining = null, remainingAtMs = 0;   // X-RateLimit-Remaining of the last answer (when the browser lets the page read it)
  let down = false, downCtl = new AbortController();   // An outage must not freeze the app: while the event loop is down, calls fail at once and in-flight ones are cut
  const callTimes = [];   // start times of API calls in the last minute, for the budget display and tests
  async function call(method, path, fields = {}, {timeoutMs = 15000, signal} = {}) {
    const started = performance.now();
    const label = `${method} ${path.split('?')[0]}`;
    const loop = path === 'events' || path === 'register';
    const offline = () => ({ok: false, kind: 'offline', status: 0, code: 'OFFLINE', error: `${label}: ${t('conn.offline')}`, uncertain: false});
    if (down && !loop) return offline();
    if (gate.leftMs()) return {ok: false, kind: 'http', status: 429, code: 'RATE_LIMIT', error: `${label}: ${t('err.rateLimited')}`, uncertain: false};
    { const r = await rate; await take(r.core, r.h); }
    if (down && !loop) return offline();
    if (gate.leftMs()) return {ok: false, kind: 'http', status: 429, code: 'RATE_LIMIT', error: `${label}: ${t('err.rateLimited')}`, uncertain: false};
    if (path !== 'events') { totalCalls++; callTimes.push(Date.now()); while (callTimes[0] < Date.now() - 60000) callTimes.shift(); }
    const body = fields instanceof FormData ? fields : new URLSearchParams(Object.entries(fields).map(([k, v]) => [k, typeof v === 'string' ? v : JSON.stringify(v)]));
    const timeout = AbortSignal.timeout(timeoutMs);
    const cut = loop ? null : downCtl.signal;
    const merged = AbortSignal.any([timeout, ...(signal ? [signal] : []), ...(cut ? [cut] : [])]);
    let response;
    try {
      // Else the app stays stuck after a network change until a reload: iOS Safari left a fetch on the dead Wi-Fi socket pending for minutes
      // despite abort(), so the poll loop never moved on. The race rejects as soon as the signal fires; the abandoned fetch is ignored.
      const aborted = new Promise((_, reject) => { if (merged.aborted) reject(merged.reason); else merged.addEventListener('abort', () => reject(merged.reason), {once: true}); });
      response = await Promise.race([fetchFn(`${site}/api/v1/${path}${method === 'GET' && [...body].length ? '?' + body : ''}`, {method, headers: {Authorization: authorization}, body: method === 'GET' ? undefined : body, signal: merged, redirect: 'error'}), aborted]);
    } catch (error) {
      if (cut?.aborted) { log('http', `${label} cut: connection lost`); return {...offline(), uncertain: method !== 'GET'}; }
      const kind = timeout.aborted ? 'timeout' : signal?.aborted ? 'aborted' : 'network';
      const result = {ok: false, kind, status: 0, code: kind, error: `${label}: ${kind}`, uncertain: method !== 'GET'};
      if (kind !== 'aborted') log('http', `${result.error} after ${Math.round(performance.now() - started)}ms (${error.name})`);
      return result;
    }
    let data;
    try { data = await response.json(); } catch { data = {}; }
    const ms = Math.round(performance.now() - started);
    { const h = response.headers.get('x-ratelimit-remaining'), n = h === null ? NaN : Number(h); if (Number.isFinite(n)) { remaining = n; remainingAtMs = Date.now(); } }
    if (response.status === 429) {
      const reset = Number(response.headers.get('x-ratelimit-reset')) || 0, resetS = reset > 1e9 ? reset - Date.now() / 1000 : reset;   // seconds until the limit resets (or a Unix time)
      gate.hit(Number(data['retry-after'] ?? response.headers.get('retry-after')) || Math.max(0, Math.ceil(resetS)) || 0);
      log('http', `${label} 429 rate limited until +${Math.round(gate.leftMs() / 1000)}s`);
    }
    if (!response.ok || data.result !== 'success') {
      const result = {ok: false, kind: 'http', status: response.status, code: data.code ?? 'ERROR', error: `${label}: HTTP ${response.status} ${data.msg ?? response.statusText}`, uncertain: response.status >= 500};
      if (path !== 'events') log('http', `${result.error} ${ms}ms`);
      return result;
    }
    if (path !== 'events') log('http', `${label} ok ${ms}ms`);
    return {ok: true, data, ms};
  }
  /** The event loop's view of the connection: `false` fails new calls at once; `cut` (offline, not a one-poll blip) also ends those in flight. */
  function setOnline(on, cut = false) { down = !on; if (!on && cut) { downCtl.abort(); downCtl = new AbortController(); } }
  return {site, call, setOnline, isOnline: () => !down, callsLastMinute: () => { while (callTimes[0] < Date.now() - 60000) callTimes.shift(); return callTimes.length; }, totalCalls: () => totalCalls, rateLimitedForMs: gate.leftMs, gateClear: () => gate.clear(), callLog: callTimes,
    /** Few calls left this minute (by the server's own count when readable, else by ours): optional calls such as live previews should wait. */
    lowBudget: () => (remaining !== null && Date.now() - remainingAtMs < 15000 && remaining < 40) || (() => { while (callTimes[0] < Date.now() - 60000) callTimes.shift(); return callTimes.length > 70; })()};
}

const compiled = {};
const compile = url => WebAssembly.compileStreaming(fetch(url)).catch(e => { delete compiled[url.href]; throw e; });
/** Loads the Rust core (`../core`, built to WASM by build.mjs); one instance per connection. */
export async function loadCore(url = new URL('./voice_core.wasm', import.meta.url)) {
  if (url.protocol === 'file:') {   // Node (unit tests): the cargo output that build.mjs makes
    const {readFile} = await import('node:fs/promises');
    return (await WebAssembly.instantiate(await readFile(new URL('../core/target/wasm32-unknown-unknown/release/voice_core.wasm', import.meta.url)))).instance.exports;
  }
  return (await WebAssembly.instantiate(await (compiled[url.href] ??= compile(url)))).exports;   // compiled once: the connection and the page each have an instance
}

/**
 * Long-polls one event queue; re-registers when it is lost. The decisions live in the Rust core (`conn.rs`, Verus-checked); this is the I/O around it.
 * `kick(reason)` restarts the poll right away (page resumed, network back); a timer also kicks after a frozen page.
 * `onInit(state, isResync)` runs after each registration; `onEvent(event)` per event; `onState(info)` on connection changes.
 */
export function createEvents({core, zulip, log, eventTypes, onInit, onEvent, onState, onEarly = () => false}) {
  const STATES = ['connecting', 'live', 'retrying', 'offline'];
  const h = core.conn_new();
  let queueId = null, registered = null, abort = null, timer = null, state = 'connecting', lastOkMs = 0, running = false, pollStartMs = 0, newestMessage = 0;   // `newestMessage`: the highest message id an event brought
  /** `loading`: the state behind the queue is still being loaded (`live` says only that events come). */
  const info = () => ({state, loading: nLoading > 0, failures: core.conn_failures(h), queueId: core.conn_has_queue(h) ? queueId : null, lastOkAgoMs: lastOkMs ? Date.now() - lastOkMs : null, pollAgeMs: pollStartMs ? Date.now() - pollStartMs : null});
  /** Feeds one event to the core and performs the action it returns. */
  function feed(tag, a = NaN) {
    if (!running) return;
    const action = core.conn_step(h, tag, a, Date.now());
    const next = STATES[core.conn_status(h)];
    if (next !== state) { log('conn', `${state} -> ${next}`); state = next; onState(info()); }
    if (action === 1) register();
    else if (action === 2) poll(core.out_a(), core.out_b() === 1);
    else if (action === 3) abort?.abort();
    else if (action === 4) { init(core.out_b() === 1); feed(0); return; }
    clearTimeout(timer);
    const w = core.conn_wait_until(h);
    if (!Number.isNaN(w)) timer = setTimeout(() => feed(0), Math.max(0, w - Date.now()));
  }
  async function register() {
    const r = await zulip.call('POST', 'register', {event_types: eventTypes, apply_markdown: false}, {timeoutMs: 20000});
    if (!r.ok) { feed(2); return; }
    queueId = r.data.queue_id; registered = r.data;
    log('conn', `registered queue ${queueId} after ${r.ms}ms`);
    feed(2, r.data.last_event_id);
  }
  /** Loads the state behind a new queue while its events are already asked for. Events change that state, so they wait for it, in order; `onEarly(event)` takes (true) those that do not.
   * Else the first poll waits for the history, and speech and keywords the relay had long answered are read many seconds late. */
  let loading = Promise.resolve(), nLoading = 0;
  const waiting = [];
  function init(resync) {
    const from = registered;
    registered = null; nLoading++;
    const askedMs = Date.now(), load = async () => {
      try { if (running) await onInit(from, resync); } finally {
        log('conn', `history loaded after ${Date.now() - askedMs}ms, ${waiting.length} events waited`);
        if (!--nLoading) for (const event of waiting.splice(0)) if (running) onEvent(event);
      }
    };
    loading = loading.then(load, load);
  }
  async function poll(lastEventId, quick) {
    abort = new AbortController();
    pollStartMs = Date.now();
    const r = await zulip.call('GET', 'events', {queue_id: queueId, last_event_id: lastEventId, dont_block: quick}, {timeoutMs: 65000, signal: abort.signal});
    pollStartMs = 0; abort = null;
    if (r.ok) {
      lastOkMs = Date.now();
      let maxId = NaN;
      for (const event of r.data.events) {
        if (event.id <= lastEventId) continue;
        maxId = Number.isNaN(maxId) ? event.id : Math.max(maxId, event.id);
        if (event.type === 'message') newestMessage = Math.max(newestMessage, event.message.id);
        if (event.type === 'heartbeat' || (nLoading && onEarly(event))) continue;
        if (nLoading) waiting.push(event); else onEvent(event);
      }
      if (r.data.events.length) log('event', `${r.data.events.length} events (${r.data.events.map(e => e.type).join(',')}) poll ${r.ms}ms`);
      feed(3, maxId);
      onState(info());
    } else if (r.kind === 'aborted') feed(4);
    else if (r.code === 'BAD_EVENT_QUEUE_ID') { log('conn', 'queue expired; re-registering'); feed(5); }
    else if (r.status === 429) { await zulip.gateClear(); feed(6, Date.now()); }   // rate limited: wait out the shared gate; not a connection failure
    else feed(7);
  }
  /** The page just posted message `id`, whose event must come by this connection: when it has not come `ECHO_MS` later, the poll is dead, and is asked again at once.
   * The event is looked for, not the poll that was open at the post: that one can end with another event, and the one after it die.
   * (the network can drop a poll silently; its timeout comes after about a minute, and until then transcripts are read back late.) */
  const ECHO_MS = 3000;
  function posted(id) {
    const queue = queueId;
    setTimeout(() => { if (running && queueId === queue && pollStartMs && newestMessage < id) kick(`no event for ${ECHO_MS / 1000}s after a post: the poll is dead`); }, ECHO_MS);
  }
  /** An answer the page waits for is late: a poll that has said nothing for `ECHO_MS` may be dead though the post's own event came by the one before. */
  function overdue(what) {
    if (running && pollStartMs && Date.now() - pollStartMs >= ECHO_MS) kick(`${what} is late: the poll may be dead`);
  }
  /** A post begun at `atMs` failed on the network: a poll open since before it probably died with it (else ready-made speech stays unseen longer). A living poll loses nothing by asking again. */
  function postFailed(atMs) {
    if (running && pollStartMs && pollStartMs <= atMs) kick('a post failed on the network: the poll may be dead');
  }
  function kick(reason) {
    log('conn', `kick: ${reason}`);
    feed(1);
  }

  let lastTickMs = Date.now();
  setInterval(() => {
    const now = Date.now();
    if (now - lastTickMs > 10000) kick(`page frozen ${Math.round((now - lastTickMs) / 1000)}s`);
    lastTickMs = now;
    feed(0);   // the core aborts a stalled poll
    onState(info());
  }, 3000);
  globalThis.addEventListener?.('online', () => kick('online'));
  globalThis.addEventListener?.('offline', () => log('conn', 'browser reports offline'));
  globalThis.addEventListener?.('pageshow', () => kick('pageshow'));
  globalThis.document?.addEventListener('visibilitychange', () => { log('app', `visibility ${document.visibilityState}`); if (document.visibilityState === 'visible') kick('visible'); });

  return {
    start() { if (!running) { running = true; feed(0); } },
    /** Ends this connection (an app swap): no poll or timer continues, the in-flight poll is cut. The next version registers a fresh queue. */
    stop() { running = false; clearTimeout(timer); abort?.abort(); },
    kick,
    posted,
    overdue,
    postFailed,
    info,
    queueId: () => core.conn_has_queue(h) ? queueId : null,
    sleepMs,
  };
}
