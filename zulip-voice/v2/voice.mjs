/** Client of the voice service (`service/protocol.md`): STT, TTS, ping through the relay channel. Results arrive via `onMessage`. */

import {t} from './i18n.mjs';
import {clipSeconds} from './recorder.mjs';
const LOG_ENCODED_MAX = 8500;   // the encoded text of one part: the request message around it must stay under Zulip's 10000 characters
const LOG_PART_CHARS = 9000, LOG_MAX_CHARS = 18000;   // the newest two parts: a whole log was 6 posts, and the voice command "send log" can be said several times
const URL_TTL_MS = 50000;
const PREPARED_TTL_MS = 6 * 3600000;
const newId = prefix => prefix + '_' + Array.from(crypto.getRandomValues(new Uint8Array(9)), b => b.toString(16).padStart(2, '0')).join('');

const MAX_PARTS_SENT = 30;   // the relay's own cap is 40 parts per `send` and it answers a request over it with nothing (a longer reply stayed "Sending..." for ever)
/** At most `MAX_PARTS_SENT` parts: finished transcripts next to each other become one text piece (clips still to transcribe stay apart, they are the relay's to join in order). */
export function packParts(items) {
  if (items.length <= MAX_PARTS_SENT) return items;
  const out = [];
  for (const item of items) {
    const last = out.at(-1);
    if (last && typeof last.text === 'string' && typeof item.text === 'string') out[out.length - 1] = {text: (last.text.trimEnd() + ' ' + item.text.trimStart()).trim()};
    else out.push(item);
  }
  return out;
}

export function createVoice({zulip, cfg, log, onDelay, onPosted, onPostFailed, onOverdue}) {
  const pending = new Map();
  const bundles = new Map();
  const preparedWatchers = new Set();   // called after each prepared bundle

  /** Feed every event message; consumes this service's results. */
  /** `arrivedMs` is the result's server time, so backfilled clips' expired signed URLs get re-minted. */
  function onMessage(message) {
    if (message.stream_id !== cfg.relayStreamId || message.sender_id === cfg.humanId) return;   // results come from whichever bot runs the relay
    let body;
    try { body = JSON.parse(message.content); } catch { return; }
    if (body?.voice !== 1 || body.op !== 'result') return;
    const waiter = pending.get(body.id);
    if (waiter) { pending.delete(body.id); waiter(body); }
    else if (body.proactive && body.bundle && body.audioURL) {
      const part = {...body, arrivedMs: Math.min(Date.now(), message.timestamp * 1000)};
      for (const id of new Set((body.spans ?? [{messageId: body.messageId}]).map(sp => sp.messageId))) {   // a bundle may hold the chunks of several messages (`spans`, in play order)
        const parts = bundles.get(id) ?? [];
        if (!parts.some(p => p.id === body.id)) parts.push(part);
        bundles.set(id, parts);
      }
      for (const [key, list] of bundles) if (Date.now() - list[0].arrivedMs > PREPARED_TTL_MS) bundles.delete(key);
      for (const f of [...preparedWatchers]) f();
    }
  }

  /** Loads clips the service pre-rendered while this client was not connected. */
  async function backfill() {
    const r = await zulip.call('GET', 'messages', {narrow: [{operator: 'stream', operand: cfg.relayStreamId}, {operator: 'topic', operand: 'tts'}], anchor: 'newest', num_before: 300, num_after: 0, apply_markdown: false});
    if (!r.ok) return;
    for (const m of r.data.messages) onMessage(m);
    log('relay', `backfilled ${bundles.size} prepared messages`);
  }

  /** Results this client missed (posted while its event queue was being re-registered, or an event that never came): reads the newest relay messages and hands them to `onMessage`.
   * Else a client re-sends the same log part over and over: the relay posts every result, and the client never sees them. */
  let catchingUp = null;
  function catchUp() {
    if (!pending.size || catchingUp) return catchingUp;
    catchingUp = zulip.call('GET', 'messages', {narrow: [{operator: 'stream', operand: cfg.relayStreamId}], anchor: 'newest', num_before: 60, num_after: 0, apply_markdown: false})
      .then(r => { if (r.ok) { const before = pending.size; for (const m of r.data.messages) onMessage(m); if (pending.size < before) log('relay', `caught up ${before - pending.size} missed result(s)`); } })
      .finally(() => { catchingUp = null; });
    return catchingUp;
  }

  /** Runs `fn` again after each Zulip 429, waiting for the time Zulip asked (Retry-After / X-RateLimit-Reset), for at most `maxMs`: a reply must never be dropped because of the rate limit. */
  async function patiently(fn, maxMs = 150000) {
    const started = Date.now();
    for (;;) {
      if (zulip.rateLimitedForMs()) { log('relay', `rate limited: waiting ${Math.round(zulip.rateLimitedForMs() / 1000)}s at the shared gate`); onDelay?.(zulip.rateLimitedForMs()); await zulip.gateClear(); }
      const r = await fn();
      if (r.ok || r.status !== 429 || Date.now() - started > maxMs) return r;
    }
  }

  /** A result not there this long after its request was posted: the event connection is asked again (cheap: one empty answer when it lives), then the newest messages are read.
   * Most speech is back before; what waits longer is heard as silence, so a lost event must not add many seconds. */
  const OVERDUE_MS = 4000, READ_BACK_MS = 6000;

  /** Posts a request and waits for its result: `{ok: true, result, totalMs, postMs}` or `{ok: false, error}`. `patient`: wait out a rate limit at the shared gate instead of failing. The timeout counts from the post.
   * `lateMs`: after a timeout the result is still taken for this long; the failure then carries `late`, a promise of the late result (`null` if none came). */
  async function request(op, fields, timeoutMs, id = newId(op), patient = false, lateMs = 0) {
    const sentMs = performance.now(), sentAtMs = Date.now();
    let giveUp; const waiting = new Promise(resolve => { giveUp = resolve; pending.set(id, resolve); });
    const post = () => zulip.call('POST', 'messages', {type: 'stream', to: cfg.relayStreamId, topic: op, content: JSON.stringify({voice: 1, id, op, ...fields})});
    const posted = await (patient ? patiently(post) : post());
    if (!posted.ok) { pending.delete(id); if (posted.kind === 'network' || posted.kind === 'timeout') onPostFailed?.(sentAtMs); return {ok: false, error: posted.error}; }
    onPosted?.(posted.data.id);
    setTimeout(() => { if (pending.has(id)) onOverdue?.(op); }, OVERDUE_MS);
    for (const at of [READ_BACK_MS, timeoutMs - 3000]) if (at > 0 && at < timeoutMs) setTimeout(() => { if (pending.has(id)) catchUp(); }, at);   // a missed result is read back before giving up
    setTimeout(() => { if (pending.delete(id)) giveUp(null); }, timeoutMs);
    const postedMs = performance.now() - sentMs;
    const done = (result, late) => {
      const totalMs = Math.round(performance.now() - sentMs);
      log('relay', `${op} ${id} ${result.error ? 'ERROR ' + result.error : 'ok'}${late ? ' LATE (after the timeout)' : ''} total=${totalMs}ms post=${Math.round(postedMs)}ms relay lag=${result.timings?.eventLagMs}ms queue=${result.timings?.queueMs}ms work=${result.timings?.workMs}ms`);
      return result.error ? {ok: false, error: result.error} : {ok: true, result, totalMs, postMs: Math.round(postedMs)};
    };
    const result = await waiting;
    if (result) return done(result, false);
    log('relay', `${op} ${id} timeout after ${Math.round(performance.now() - sentMs)}ms${lateMs ? `; a late result is still taken for ${Math.round(lateMs / 1000)} s` : ''}`);
    const failed = {ok: false, error: t('err.timeout', {op}), timedOut: true};
    if (!lateMs) return failed;
    // So that playback does not take very long: the relay's answer to a TTS request (20 s of contended GPU) reached the phone just after the 25 s timeout, was dropped,
    // and the same 5 chunks were rendered again from scratch (as long again). A late result is now still used.
    failed.late = new Promise(resolve => {
      pending.set(id, body => resolve(done(body, true)));
      setTimeout(() => { if (pending.has(id)) catchUp(); }, Math.min(5000, lateMs / 2));
      setTimeout(() => { if (pending.delete(id)) resolve(null); }, lateMs);
    });
    return failed;
  }

  /** The bundle (one upload holding several chunks) containing chunk `idx` of message `msgId`, if the service rendered it. */
  function bundleFor(msgId, idx, text) {
    return bundles.get(msgId)?.findLast(p => { const k = chunkIndex(p, msgId, idx); return k >= 0 && (text === undefined || p.texts[k] === text); });   // the newest bundle whose text still matches (an edit makes the old audio stale)
  }
  /** Position of chunk `idx` of message `msgId` inside bundle `p` (its audio and `texts` order), or -1. */
  function chunkIndex(p, msgId, idx) {
    if (!p.spans) return p.messageId === msgId && idx >= p.firstIdx && idx < p.firstIdx + p.texts.length ? idx - p.firstIdx : -1;
    let base = 0;
    for (const sp of p.spans) { if (sp.messageId === msgId && idx >= sp.firstIdx && idx < sp.firstIdx + sp.n) return base + idx - sp.firstIdx; base += sp.n; }
    return -1;
  }

  /** On-demand speech for several chunks in ONE request: `{ok: true, clip}` with `clip.texts`/`offsetsMs`; used when the service has no bundle.
   * `clip.req` (or `req` of a failure) says where the time went: `sentAt` (page clock), `attempts`, `late`, and the answering request's `roundTripMs`, `postMs` (posting the request),
   * the relay's `lagMs` (Zulip to relay), `queueMs`, `workMs` (rendering + encoding + upload; `synthMs` is the GPU part when the relay says) and `backMs` (the result's way back to this page).
   * `ahead`: look-ahead of what plays now; `warm`: of what may be played later (other threads, prompts), made after it; `prompt`: a name or short prompt, wanted without the silence at its end. */
  async function ttsBatch(texts, {ahead = false, warm = false, prompt = false} = {}) {
    const sentAt = performance.now(), TIMEOUT = cfg.ttsTimeoutMs ?? 25000;
    const req = (r, attempts, late) => {
      const tm = r.result?.timings ?? {}, known = [r.postMs, tm.eventLagMs, tm.queueMs, tm.workMs].map(x => Number.isFinite(x) ? x : 0);
      return {sentAt, attempts, late, totalMs: Math.round(performance.now() - sentAt), roundTripMs: r.totalMs, postMs: r.postMs, lagMs: tm.eventLagMs, queueMs: tm.queueMs, workMs: tm.workMs, synthMs: r.result?.synthMs,
        backMs: Number.isFinite(r.totalMs) ? Math.max(0, r.totalMs - known.reduce((a, b) => a + b, 0)) : undefined};
    };
    const ok = (r, attempts, late) => ({ok: true, clip: {...r.result, arrivedMs: Date.now(), req: req(r, attempts, late)}});
    const fields = {texts, ...(ahead || warm ? {ahead: true} : {}), ...(warm ? {warm: true} : {}), ...(prompt ? {prompt: true} : {})};
    const first = await request('tts', fields, TIMEOUT, undefined, true, cfg.ttsLateMs ?? 90000);   // patient: a rate limit is waited out at the shared gate, never retried clip by clip
    if (first.ok) return ok(first, 1, false);
    const retry = request('tts', fields, TIMEOUT, undefined, true);   // a second request, while the first's late answer is still taken: whichever comes first plays
    const never = new Promise(() => {});
    const lateOk = first.late ? first.late.then(r => r?.ok ? r : never) : never;
    const r = await Promise.race([lateOk.then(x => ({x, late: true})), retry.then(x => ({x, late: false}))]);
    if (r.x.ok) return ok(r.x, 2, r.late);
    const l = first.late ? await first.late : null;   // the retry failed: the first may still answer
    return l?.ok ? ok(l, 2, true) : {...r.x, req: {sentAt, attempts: 2, late: false, totalMs: Math.round(performance.now() - sentAt)}};
  }

  /**
   * Sends a voice reply without waiting for transcripts: uploads clips not yet transcribed (in parallel) and asks the service to join the pieces and post them.
   * `sendId` makes retries idempotent. `items`: `{text}` for finished transcripts, `{blob}` for the rest.
   */
  async function sendVoice({sendId, topic, streamId, items, cancelWord, commandWord, zhWords, lang}) {
    await Promise.all(items.filter(i => i.blob && !i.uri).map(async i => {
      const form = new FormData(); form.append('file', i.blob, `dictation-${Date.now()}.wav`);
      const up = await patiently(() => zulip.call('POST', 'user_uploads', form, {timeoutMs: 30000}));
      if (up.ok) i.uri = up.data.uri;
    }));
    if (items.some(i => i.blob && !i.uri)) return {ok: false, error: t('err.upload')};
    const wire = packParts(items).map(i => i.blob ? {uri: i.uri} : {text: i.text});
    const r = await request('send', {topic, ...(streamId ? {streamId} : {}), ...(cancelWord ? {cancelWord} : {}), ...(commandWord ? {commandWord} : {}), ...(zhWords && Object.keys(zhWords).length ? {zhWords} : {}), ...(lang === 'zh' ? {lang} : {}), items: wire, attachment: wire.filter(i => i.uri).map(i => `[audio](${i.uri})`).join(' ')}, 90000, sendId, true);
    return r.ok ? {ok: true, messageId: r.result.messageId, empty: !!r.result.empty, discarded: r.result.discarded, kept: r.result.kept} : r;
  }

  const sttTimes = [];   // recent clips: `{at, roundTrip, work}` (work = the relay's transcription time, i.e. GPU contention)
  /** Median and p90 of the last 5 minutes of speech-to-text, for the debug sheet. */
  function sttStats() {
    const xs = sttTimes.filter(t => Date.now() - t.at < 300000), q = (k, f) => { const a = xs.map(f).sort((p, r) => p - r); return a.length ? a[Math.min(a.length - 1, Math.floor(a.length * k))] : 0; };
    return {n: xs.length, p50: q(0.5, t => t.roundTrip), p90: q(0.9, t => t.roundTrip), workP50: q(0.5, t => t.work)};
  }
  /** The relay's median transcription time per second of audio (ms) over the last clips of 2 s or more; 100 (measured) until there are 3. Sizes the open reply piece. */
  function sttMsPerAudioS() {
    const xs = sttTimes.filter(t => t.audioS >= 2).slice(-8).map(t => t.work / t.audioS).sort((p, r) => p - r);
    return xs.length >= 3 ? Math.max(20, xs[xs.length >> 1]) : 100;
  }
  /** `{ok: true, text}` for a WAV blob. `noise`: the clip is a background-noise snippet for the relay to keep (7 days) instead of transcribing; the text is empty. `background`: every other clip goes first; `preview`: the same, for a clip whose final version follows. */
  async function stt(blob, prompt, kws, {patient = false, lang, noise = false, background = false, preview = false} = {}) {
    const form = new FormData();
    form.append('file', blob, `dictation-${Date.now()}.wav`);
    const upload = () => zulip.call('POST', 'user_uploads', form, {timeoutMs: 30000});
    const up = await (patient ? patiently(upload) : upload());
    if (!up.ok) return {ok: false, error: up.error};
    for (let attempt = 0; attempt < 3; attempt++) {
      const r = await request('stt', {uri: up.data.uri, attachment: `[audio](${up.data.uri})`, ...(prompt ? {prompt} : {}), ...(kws ? {kws: true} : {}), ...(lang ? {lang} : {}), ...(noise ? {noise: true} : {}), ...(background ? {background: true} : {}), ...(preview ? {preview: true} : {})}, 60000, undefined, patient);
      if (r.ok && !background && !preview) { sttTimes.push({at: Date.now(), roundTrip: r.totalMs, work: r.result.timings?.workMs ?? 0, audioS: clipSeconds(blob)}); if (sttTimes.length > 30) sttTimes.shift(); }
      if (r.ok) return {ok: true, text: r.result.text.trim(), timings: {...r.result.timings, roundTripMs: r.totalMs}, noSpeechProb: r.result.noSpeechProb, avgLogprob: r.result.avgLogprob, kws: r.result.kws};
      if (attempt === 2) return r;
    }
  }

  /** A playable URL for `clip`, minting a new one when the old one is about to expire; a deleted pre-rendered clip is forgotten so the next `tts` renders afresh. */
  async function clipUrl(clip, maxAgeMs = URL_TTL_MS) {
    if (Date.now() - clip.arrivedMs < maxAgeMs) return {ok: true, url: clip.audioURL};
    const r = await zulip.call('GET', clip.uri.slice(1));
    if (!r.ok) { for (const [key, list] of bundles) { const rest = list.filter(p => p !== clip); if (rest.length) bundles.set(key, rest); else bundles.delete(key); } return {ok: false, error: t('err.clipExpired')}; }
    Object.assign(clip, {audioURL: new URL(r.data.url, cfg.site).href, arrivedMs: Date.now()});
    return {ok: true, url: clip.audioURL};
  }

  /** Sends debug text (tail-truncated) to the service's bounded `client.log`, then removes the request message from Zulip. */
  let logInFlight = null;
  async function sendLog(label, text, from = 0) {
    if (zulip.rateLimitedForMs()) return {ok: false, error: t('err.rateLimited'), done: from};   // a log is the biggest request there is: never while limited
    if (logInFlight) return logInFlight;
    // Sending a log must work: a part of 9000 characters, JSON-escaped (every quote and newline doubles), went past Zulip's 10000-character
    // message limit, so every log failed. Parts are cut by their encoded size now.
    const tail = text.slice(-LOG_MAX_CHARS), parts = [];
    for (let at = 0; at < tail.length;) {
      let end = Math.min(tail.length, at + LOG_PART_CHARS);
      while (end - at > 100 && JSON.stringify(tail.slice(at, end)).length > LOG_ENCODED_MAX) end = at + Math.floor((end - at) * 0.9);
      parts.push(tail.slice(at, end)); at = end;
    }
    logInFlight = (async () => {
      // A client once sent the same 'unsent' part 1/3 many times: a failed log was re-sent from part 1 each time. `done` is the number of
      // parts delivered, so a retry resumes after them (`from`) and never re-sends a delivered part.
      for (let i = from; i < parts.length; i++) {   // numbered parts, appended by the service in order
        const r = await request('log', {label: parts.length > 1 ? `${label} part ${i + 1}/${parts.length}` : label, text: parts[i]}, 30000);
        if (!r.ok) return {...r, done: i};
      }
      return {ok: true, done: parts.length};
    })().finally(() => { logInFlight = null; });
    return logInFlight;
  }

  /** Records recent voice with a log: uploads `blob` (the tar of recent voice) and logs it with `text`; the relay keeps it beside `client.log`. */
  async function sendRecent(label, text, blob) {
    const form = new FormData(); form.append('file', blob, `recent-voice-${Date.now()}.tar`);
    const up = await zulip.call('POST', 'user_uploads', form, {timeoutMs: 60000});
    if (!up.ok) return {ok: false, error: up.error ?? t('err.upload')};
    return request('log', {label, text, audio: up.data.uri, attachment: `[voice](${up.data.uri})`}, 60000)   // Zulip lets the service fetch only an upload a message links (HTTP 403 without it);
  }

  const closedMore = new Map();   // message id -> the closed thread names in it; such a message never changes
  /** The names of closed threads in the messages `ids` (a ping's `closedMore`, `../service/protocol.md`): `{names, complete}`; each message is read once. */
  async function closedNames(ids = []) {
    await Promise.all(ids.filter(id => !closedMore.has(id)).map(async id => {
      const r = await zulip.call('GET', `messages/${id}`, {apply_markdown: false});
      try { const names = JSON.parse(r.data.message.content).closed_more; if (Array.isArray(names)) closedMore.set(id, names); } catch { log('relay', `closed threads in message ${id} not read: ${r.error ?? 'not a list'}`); }
    }));
    for (const id of closedMore.keys()) if (!ids.includes(id)) closedMore.delete(id);
    return {names: ids.flatMap(id => closedMore.get(id) ?? []), complete: ids.every(id => closedMore.has(id))};
  }
  async function ping() {
    const r = await request('ping', {t: Date.now()}, 15000);
    return r.ok ? {ok: true, ...r.result, totalMs: r.totalMs} : r;
  }

  /** The agent-control keywords (`amh keywords --json` on the relay host); a guest's relay answers `[]`. */
  async function keywords() {
    const r = await request('keywords', {}, 15000);
    return r.ok ? {ok: true, list: Array.isArray(r.result.keywords) ? r.result.keywords : []} : r;
  }

  return {closedNames, sttStats, sttMsPerAudioS, onMessage, backfill, catchUp, sendVoice, bundleFor, chunkIndex, ttsBatch, onPrepared: f => { preparedWatchers.add(f); return () => preparedWatchers.delete(f); }, preparedEntries: () => [...bundles.values()].flat(), sendLog, sendRecent, stt, clipUrl, ping, keywords, gateClear: () => zulip.gateClear(), limitedMs: () => zulip.rateLimitedForMs(), callsLastMinute: () => zulip.callsLastMinute(), preparedCount: () => bundles.size, pendingCount: () => pending.size};
}
