/**
 * Voice service: speech (STT, TTS) for any Zulip client of the human, passed through a private muted channel.
 * Protocol: `protocol.md`. Importing this module never starts the worker.
 */
import {mkdir, readFile, writeFile, rename, appendFile, stat, readdir} from 'node:fs/promises';
import {resolve} from 'node:path';
import {spawn} from 'node:child_process';
import {tmpdir} from 'node:os';
import {unlink, rm} from 'node:fs/promises';
import {pathToFileURL} from 'node:url';
import {createRateCap} from '../v2/ratecap.mjs';
import {ensureNodeCore, canonZh, speechPieces, assembleReply, removeControlWords, stripTrailingControl, leadingControlCount, DOMAIN_PROMPT, DOMAIN_PROMPT_ZH} from './text.mjs';

const MAX_TEXT_CHARS = 10000;
const MAX_MESSAGE_CHARS = 9900;   // Zulip refuses a message over 10000
const MAX_CLOSED_MORE = 20;
const MAX_BATCH = 20;
const MAX_TAIL_BATCH = 60;       // chunks in one pre-rendered tail bundle (about 4 minutes of speech)
const SHORT_MESSAGE_CHUNKS = 3;
const FIRST_TAIL_CHUNKS = 1;     // the first tail bundle after the head, which is short (about 5 s of sound); later ones double  // messages up to this many chunks are rendered as a single bundle
const STT_TIMEOUT_MS = 45000;    // both tries together: the client waits 60 s, and Zulip, the clip's download and the queue need some of it
/** `call(signal)`, once more if the connection drops: the single-threaded speech service can drop one under load. Never again after the timeout: the service still finishes the first job, so a second would wait behind it and double the load. */
export async function sttWithRetry(call, timeoutMs = STT_TIMEOUT_MS) {
  const signal = AbortSignal.timeout(timeoutMs);
  return call(signal).catch(error => { if (signal.aborted) throw error; return call(signal); });
}
const SEND_DEADLINE_MS = 6000;   // `send` posts what is transcribed by now; slower clips are added by an edit
const COALESCE_MS = 3000;        // messages arriving within this window of the first share one tail bundle
const ORPHAN_SWEEP_MS = 1000 * Number(process.env.VOICE_ORPHAN_SWEEP_S || 300);   // listing 500 messages and attachments costs 3+ calls; deletes are capped below
const MAX_DELETES_PER_SWEEP = 40;
const CLEANUP_RESERVE_CALLS = 100;   // Zulip calls kept for live traffic (stt, send, ping); cleanup waits below this
const AHEAD_GRACE_MS = 400;      // a look-ahead TTS request starts this much later, for the request it was sent with
// A page asks again for speech that took over 25 s or whose answer the network lost. The first request's audio was dropped at its end, so the repeat made it all again and the look-ahead
// queue grew by itself (requests then waited many times longer than their work took).
const ASKED_KEEP_MS = 120_000, ASKED_KEEP_MAX = 60;   // chunks, about 1 MB each at most
const PROACTIVE_KEEP_MS = 5000;  // a prepared chunk's audio is kept this long after it was made: encoding, upload and the message to the page take 1-2 s
const KEEP_MS = 7 * 86400000;   // kept STT clips and noise snippets
const SWEEP_INTERVAL_MS = 3600000;   // cleanup runs once an hour: at about 100 KB per clip even 500 clips an hour stay far below the 100 MB cap, and deletes are the main Zulip API cost
const EARLY_SWEEP_FRACTION = 0.8;    // ...unless the stored clips pass this share of the cap
const HUMAN_CLEANUP_PER_MIN = 5;   // the human key is shared with the phone (200 calls/min): cleanup may use only a trickle of it, per relay
const HUMAN_RESERVE = 120;         // and none at all once fewer calls than this are left in the window
const ID_PATTERN = /^[a-zA-Z0-9_-]{8,100}$/;
const OPS = ['stt', 'tts', 'ack', 'ping', 'log', 'send', 'keywords'];
const MAX_SEND_ITEMS = 1000;   // a long dictation is many clips: 54 at 40 was dropped silently and the client resent it forever
const MAX_LOG_REQUEST_CHARS = 9500;
const LOG_ROTATE_BYTES = 100 * 1024 * 1024;
const LOG_MAX_AGE_MS = 14 * 86400000;
const RECENT_KEEP = 10;   // recent-voice uploads kept per user (each a few MB at most), next to `client.log` in `recent/`; older ones and any past LOG_MAX_AGE_MS are deleted
const GUEST_MAX_INFLIGHT = 20;   // one guest cannot fill the queue of the human's requests
const GUEST_LOG_ROTATE_BYTES = 1024 * 1024;
const GUEST_PRIORITY_PENALTY = 0.5;   // the human's explicit requests run before a guest's, a guest's before the human's pre-rendering

/** The validated request in a channel message; null when it is not a request from the human; with `invalid` (the reason) when its fields fail validation. */
export function parseRequest(message, humanId, streamId) {
  if (message.type !== 'stream' || message.stream_id !== streamId || message.sender_id !== humanId) return null;
  let request;
  try { request = JSON.parse(message.content); } catch { return null; }
  if (request?.voice !== 1 || !ID_PATTERN.test(request.id) || !OPS.includes(request.op) || message.subject !== request.op) return null;
  const invalid = {...request, invalid: `invalid ${request.op} request`};   // a request whose fields fail validation gets an error result, never silence
  if (request.op === 'send' && Array.isArray(request.items) && request.items.length > MAX_SEND_ITEMS) return {...invalid, invalid: `send has ${request.items.length} items; at most ${MAX_SEND_ITEMS}`};
  if (request.op === 'tts' && request.texts !== undefined) {
    if (!Array.isArray(request.texts) || !request.texts.length || request.texts.length > (request.proactive ? MAX_TAIL_BATCH : MAX_BATCH) || request.texts.some(t => typeof t !== 'string' || !t.trim()) || request.texts.join('').length > (request.proactive ? 4 * MAX_TEXT_CHARS : MAX_TEXT_CHARS)) return invalid;
  } else if (request.op === 'tts' && (typeof request.text !== 'string' || !request.text.trim() || request.text.length > MAX_TEXT_CHARS)) return invalid;
  if (request.op === 'tts' && [request.ahead, request.warm].some(x => x !== undefined && typeof x !== 'boolean')) return invalid;
  if (request.op === 'stt' && (typeof request.uri !== 'string' || (request.prompt !== undefined && (typeof request.prompt !== 'string' || request.prompt.length > 200)) || (request.kws !== undefined && typeof request.kws !== 'boolean') || (request.noise !== undefined && typeof request.noise !== 'boolean') || (request.background !== undefined && typeof request.background !== 'boolean') || (request.preview !== undefined && typeof request.preview !== 'boolean') || (request.lang !== undefined && !['en', 'zh'].includes(request.lang)))) return invalid;
  if (request.op === 'send' && (typeof request.topic !== 'string' || !request.topic || request.topic.length > 200 || !Array.isArray(request.items) || !request.items.length || request.items.length > MAX_SEND_ITEMS || request.items.some(i => typeof i?.text !== 'string' && typeof i?.uri !== 'string'))) return invalid;
  if (request.op === 'send' && ['cancelWord', 'commandWord'].some(k => request[k] !== undefined && (typeof request[k] !== 'string' || request[k].length > 40 || !/^[a-z]+$/.test(request[k])))) return invalid;
  if (request.op === 'send' && request.zhWords !== undefined && (typeof request.zhWords !== 'object' || request.zhWords === null || Object.entries(request.zhWords).some(([k, v]) => !['start', 'command', 'end', 'cancel'].includes(k) || typeof v !== 'string' || v.length > 20))) return invalid;
  if (request.op === 'log' && (typeof request.text !== 'string' || request.text.length > MAX_LOG_REQUEST_CHARS || (request.audio !== undefined && (typeof request.audio !== 'string' || !request.audio.startsWith('/user_uploads/'))))) return invalid;
  if (request.op === 'ack' && !(request.ids ?? [request.id]).every(id => typeof id === 'string')) return invalid;
  return request;
}

export function attachmentURL(uri, site) {
  const url = new URL(uri, site);
  if (url.origin !== new URL(site).origin || !/^\/user_uploads\/[^?#]+$/.test(url.pathname) || url.search || url.hash) throw Error('Invalid attachment URL');
  return url;
}

async function limitedBytes(response, maxBytes = 12 * 1024 * 1024) {
  if (!response.ok) throw Error('Audio request failed: HTTP ' + response.status);
  if (Number(response.headers.get('content-length')) > maxBytes) throw Error('Audio exceeds size limit');
  const chunks = [];
  let size = 0;
  for await (const chunk of response.body) {
    size += chunk.length;
    if (size > maxBytes) throw Error('Audio exceeds size limit');
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

/** Duration of 16-bit PCM WAV `bytes` in ms, or null. */
export function wavDurationMs(bytes) {
  if (bytes.length < 44 || bytes.toString('latin1', 0, 4) !== 'RIFF') return null;
  const byteRate = bytes.readUInt32LE(28);
  const dataAt = bytes.indexOf('data', 12, 'latin1');
  return byteRate && dataAt > 0 ? Math.round(bytes.readUInt32LE(dataAt + 4) / byteRate * 1000) : null;
}

/** `{header, pcm, byteRate}` of a 16-bit PCM WAV, or null. */
function wavParts(bytes) {
  if (bytes.length < 44 || bytes.toString('latin1', 0, 4) !== 'RIFF') return null;
  const dataAt = bytes.indexOf('data', 12, 'latin1');
  if (dataAt < 0) return null;
  const len = Math.min(bytes.readUInt32LE(dataAt + 4), bytes.length - dataAt - 8);
  return {header: bytes.subarray(0, dataAt), pcm: bytes.subarray(dataAt + 8, dataAt + 8 + len), byteRate: bytes.readUInt32LE(28)};
}

/** A 16-bit WAV without the silence after its last sound, but for `keepMs`: the speech engine ends every text with about 0.5 s of it, and what follows a prompt (the message after a name) waits for the end. */
export function trimEnd(wav, keepMs = 120) {
  const p = wavParts(wav);
  if (!p || p.header.readUInt16LE(34) !== 16) return wav;
  const frame = p.header.readUInt16LE(32);
  let end = p.pcm.length - p.pcm.length % 2;
  while (end > 0 && Math.abs(p.pcm.readInt16LE(end - 2)) < 50) end -= 2;   // -56 dBFS: under the quietest end of a word
  if (!end) return wav;
  const keep = Math.ceil(end / frame) * frame + Math.round(keepMs / 1000 * p.byteRate / frame) * frame;
  if (keep >= p.pcm.length) return wav;
  const head = Buffer.from(p.header), data = Buffer.alloc(8);
  head.writeUInt32LE(36 + keep, 4); data.write('data', 0, 'latin1'); data.writeUInt32LE(keep, 4);
  return Buffer.concat([head, data, p.pcm.subarray(0, keep)]);
}

/** One WAV from several, plus each one's start offset in ms: one fetch gets a whole message and chunks stay seekable. */
export function bundleWavs(wavs) {
  const parts = wavs.map(wavParts);
  if (parts.some(p => !p)) throw Error('Unexpected audio format');
  const offsetsMs = [];
  let at = 0;
  for (const p of parts) { offsetsMs.push(Math.round(at / parts[0].byteRate * 1000)); at += p.pcm.length; }
  const pcm = Buffer.concat(parts.map(p => p.pcm));
  const header = Buffer.from(parts[0].header);
  header.writeUInt32LE(36 + pcm.length, 4);
  const data = Buffer.alloc(8);
  data.write('data', 0, 'latin1'); data.writeUInt32LE(pcm.length, 4);
  return {bytes: Buffer.concat([header, data, pcm]), offsetsMs, durationMs: Math.round(pcm.length / parts[0].byteRate * 1000)};
}

/** Kokoro output is about -26 LUFS, too quiet on a phone: a gentle 2:1 compressor with slow attack, +5 dB and a soft limiter give about -16 LUFS, true peak under -1.5 dBFS, crest factor about 6 dB. Heavier chains sounded blown out. */
const LOUDNESS_FILTER = 'acompressor=threshold=0.1:ratio=2:attack=20:release=250:makeup=2,volume=5dB,alimiter=limit=0.84:attack=5:release=100:level=disabled';
const CHAIN = 'gentle-v1';   // bump to re-render clips made with an older chain (a few per sweep)

/** AAC-LC mono m4a (moov first, so playback starts before the download ends) from WAV bytes; about 10x smaller than 16-bit WAV. */
export async function measureTruePeak(m4a) {
  const path = resolve(tmpdir(), `voice-tp-${process.pid}-${Math.random().toString(36).slice(2)}.m4a`);
  await writeFile(path, m4a);
  try {
    const out = await new Promise((done, fail) => { const ff = spawn('ffmpeg', ['-nostdin', '-i', path, '-af', 'ebur128=peak=true', '-f', 'null', '-'], {stdio: ['ignore', 'ignore', 'pipe']}); let e = ''; ff.stderr.on('data', d => { e += d; }); ff.on('error', fail); ff.on('close', () => done(e)); });
    const m = [...out.matchAll(/Peak:\s+(-?[\d.]+) dBFS/g)].at(-1);
    return m ? Number(m[1]) : null;
  } finally { await unlink(path).catch(() => {}); }
}

/** `filter` applied, then attenuated until the encoded true peak is at most `targetDb` (at most three encodes; AAC overshoot can add 2 dB). */
export async function encodeToPeak(wav, filter, targetDb) {
  let extra = 0, out = null;
  for (let i = 0; i < 3; i++) {
    out = await encodeAac(wav, '32k', filter + (extra ? `,volume=${extra}dB` : ''));
    const tp = await measureTruePeak(out);
    if (tp === null || tp <= targetDb + 0.2) break;
    extra -= tp - targetDb + 0.2;
  }
  return out;
}
export const encodeNormal = wav => encodeToPeak(wav, LOUDNESS_FILTER, -1.5);

export async function encodeAac(wav, bitrate = '32k', filter = LOUDNESS_FILTER) {
  const path = resolve(tmpdir(), `voice-enc-${process.pid}-${Math.random().toString(36).slice(2)}.m4a`);
  await new Promise((done, fail) => {
    const ff = spawn('ffmpeg', ['-nostdin', '-v', 'error', '-f', 'wav', '-i', 'pipe:0', '-af', filter, '-c:a', 'aac', '-b:a', bitrate, '-ac', '1', '-movflags', '+faststart', '-f', 'mp4', '-y', path], {stdio: ['pipe', 'ignore', 'pipe']});
    let err = '';
    ff.stderr.on('data', d => { err += d; });
    ff.on('error', fail);
    ff.on('close', code => code ? fail(Error('ffmpeg: ' + err.slice(0, 200))) : done());
    ff.stdin.on('error', () => {});
    ff.stdin.end(wav);
  });
  try { return await readFile(path); } finally { await unlink(path).catch(() => {}); }
}

/** Zulip calls that wait out HTTP 429 instead of failing the request. */
export function createAPI({site, email, key, fetchImpl = fetch, cap = 120, lowCap = Math.floor(cap / 2)}) {
  const rate = createRateCap({cap, lowCap});   // hard per-key cap below Zulip's 200/min; DELETEs (cleanup) only get half of it
  site = new URL(site).origin;
  if (!site.startsWith('https://')) throw Error('Zulip must use HTTPS');
  const authorization = 'Basic ' + Buffer.from(email + ':' + key).toString('base64');
  const calls = {};
  let remainingCalls = Infinity;   // from the X-RateLimit-Remaining header of the latest response
  async function call(method, path, fields = {}, attempt = 0) {
    await rate.take(method === 'DELETE');
    calls[method] = (calls[method] ?? 0) + 1;
    const form = fields instanceof FormData ? fields : new URLSearchParams(Object.entries(fields).map(([k, v]) => [k, typeof v === 'string' ? v : JSON.stringify(v)]));
    const response = await fetchImpl(site + '/api/v1/' + path + (method === 'GET' ? '?' + form : ''), {method, headers: {Authorization: authorization}, body: method === 'GET' ? undefined : form, signal: AbortSignal.timeout(path === 'events' ? 90000 : 20000), redirect: 'error'});
    const left = Number(response.headers.get('x-ratelimit-remaining')); if (Number.isFinite(left) && response.headers.has('x-ratelimit-remaining')) remainingCalls = left;
    const data = await response.json();
    if (response.status === 429 && attempt < 3) {
      const waitS = Number(data['retry-after'] ?? response.headers.get('retry-after')) || 5;
      console.log(`zulip 429 on ${method} ${path}; waiting ${waitS}s`);
      rate.pause(waitS * 1000);
      return call(method, path, fields, attempt + 1);
    }
    if (!response.ok || data.result !== 'success') {
      if (method === 'DELETE' && /^(messages|attachments)\/\d+$/.test(path) && (response.status === 404 || (data.code === 'BAD_REQUEST' && /^Invalid (message\(s\)|message|attachment)\.?$/.test(data.msg)))) return {result: 'success'};
      throw Error(`Zulip ${method} ${path.split('?')[0]} ${response.status} ${data.code ?? ''}`);
    }
    return data;
  }
  async function download(uri) {
    let url = attachmentURL(uri, site);
    const signal = AbortSignal.timeout(20000);
    for (let redirects = 0; redirects <= 4; redirects++) {
      if (url.origin === site) await rate.take();
      const response = await fetchImpl(url, {headers: url.origin === site ? {Authorization: authorization} : {}, redirect: 'manual', signal});
      if (![301, 302, 303, 307, 308].includes(response.status)) return limitedBytes(response);
      const location = response.headers.get('location');
      await response.body?.cancel();
      if (!location) throw Error('Missing audio redirect');
      url = new URL(location, url);
      if (url.protocol !== 'https:' || url.username || url.password) throw Error('Invalid audio redirect');
    }
    throw Error('Too many audio redirects');
  }
  /** API calls made since the last read, by method. */
  const takeCalls = () => { const c = {...calls}; for (const k of Object.keys(calls)) delete calls[k]; return c; };
  return {site, call, download, takeCalls, remaining: () => remainingCalls, rate};
}

/** Runs async jobs with at most `limit` at once, lowest `priority` first. */
function createPool(limit) {
  const waiting = [];
  let running = 0;
  const pump = () => {
    while (running < limit && waiting.length) {
      waiting.sort((a, b) => a.priority - b.priority || a.seq - b.seq);
      const job = waiting.shift();
      running++;
      job.fn().catch(() => {}).finally(() => { running--; pump(); });
    }
  };
  let seq = 0;
  return {add(priority, fn) { waiting.push({priority, fn, seq: seq++}); pump(); }, stats: () => ({running, waiting: waiting.length})};
}

/** Whether the core at `wasm` was built before the newest of its sources in `src`: it is not in Git, so a `git pull` leaves the old one. */
export async function coreIsStale(wasm, src) {
  const built = (await stat(wasm)).mtimeMs;
  const times = await Promise.all((await readdir(src)).filter(n => n.endsWith('.rs')).map(async n => (await stat(new URL(n, src))).mtimeMs));
  return times.some(t => t > built);
}

export async function createRelay({api, humanId, botId, agentBotId = botId, streamId, taskStreamId = 0, extraStreamIds = [], stateDir, workers = {stt: 'http://127.0.0.1:8771', tts: 'http://127.0.0.1:8770'}, fetchImpl = fetch, now = Date.now, ttlMs = 30 * 86400000, maxActive = 200, maxUploadBytes = 100 * 1024 * 1024, humanApi = null, orphanTtlMs = 120000, guests = []}) {
  await ensureNodeCore();   // message chunking is the core's (WASM): `core/target/wasm32-unknown-unknown/release/voice_core.wasm`
  if (!Number.isSafeInteger(streamId) || streamId <= 0) throw Error('Relay channel required');
  await mkdir(stateDir, {recursive: true, mode: 0o700});
  const statePath = resolve(stateDir, 'requests.json');
  let records = {};
  try { records = JSON.parse(await readFile(statePath, 'utf8')); } catch (error) { if (error.code !== 'ENOENT') throw error; }
  for (const record of Object.values(records)) if (record.status === 'working') record.status = 'done';
  /**
   * Tenants: the human (relay channel `streamId`, agent channel `taskStreamId`, Zulip identity `humanId`, state files unchanged) and each guest
   * (own private relay channel, own private agent channel, own Zulip identity and key). Everything a request touches is chosen by the tenant of the
   * relay channel it arrived in, never by a field of the request: results go to that relay channel, a guest's `send` goes to that guest's channel,
   * uploads are fetched with that guest's key, records, logs and `ack` are per tenant, and `ping` shows a guest nothing of the human.
   */
  const human = {name: '', userId: humanId, relayId: streamId, channelId: taskStreamId, api: humanApi, human: true, dir: stateDir, maxInflight: maxActive + 50, logRotate: LOG_ROTATE_BYTES};
  const tenants = [human];
  for (const g of guests) {
    const ids = [g.userId, g.relayId, g.channelId];
    if (!/^[a-z0-9_-]{1,40}$/.test(g.name) || ids.some(n => !Number.isSafeInteger(n) || n <= 0) || !g.api) throw Error('Invalid guest ' + g.name);
    if (tenants.some(t => t.name === g.name || t.userId === g.userId || t.relayId === g.relayId || t.channelId === g.relayId || t.relayId === g.channelId || (t.channelId === g.channelId && t.channelId))) throw Error('Guest overlaps another tenant: ' + g.name);
    tenants.push({name: g.name, userId: g.userId, relayId: g.relayId, channelId: g.channelId, api: g.api, human: false, dir: resolve(stateDir, 'guests', g.name), maxInflight: GUEST_MAX_INFLIGHT, logRotate: GUEST_LOG_ROTATE_BYTES, disabled: false});
  }
  const keyOf = (tenant, id) => tenant.human ? id : tenant.name + ':' + id;
  const tenantNamed = name => tenants.find(t => t.name === (name ?? '')) ?? human;
  let saving = Promise.resolve();
  const save = () => { saving = saving.catch(() => {}).then(async () => { await writeFile(statePath + '.tmp', JSON.stringify(records), {mode: 0o600}); await rename(statePath + '.tmp', statePath); }); return saving; };
  const pools = {stt: createPool(2), sttPreview: createPool(1), sttBg: createPool(1), tts: createPool(Number(globalThis.process.env.VOICE_TTS_CONCURRENCY || 3)), ttsAhead: createPool(1), ttsWarm: createPool(1), ttsBg: createPool(1)};   // TTS a human waits for and proactive renders have separate pools: a long proactive bundle never holds the slot an explicit request needs
  // `preview`: the growing piece while the human still talks. Its final version used to be transcribed beside or behind it, and a short clip waited seconds for a place:
  // a preview has its own place here, and the worker lets every other clip go first (`X-Background`).
  const sttBusy = () => [pools.stt, pools.sttPreview].some(p => p.stats().running + p.stats().waiting > 0);
  /** Explicit (non-proactive) TTS requests accepted and not yet finished: proactive renders pause at the next piece boundary while any exist. */
  let explicitTts = 0;
  /** Look-ahead TTS requests (`ahead`: chunks a page asks for before it needs them) accepted and not yet finished: they yield to `explicitTts`, proactive renders yield to them. */
  let aheadTts = 0;
  /** Those of them for what may be played later (`warm`: other threads, prompts): they yield to look-ahead of what plays now, else its next piece waits behind them and is missing when its turn comes. */
  let warmTts = 0;
  /** Rendered WAVs of short texts by normalized text (topic names said at a switch, prompts): a repeat needs no worker call. Bounded, oldest dropped first. */
  const wavCache = new Map();
  const WAV_CACHE_MAX = 300, WAV_CACHE_CHARS = 80;
  const cacheKey = text => text.toLowerCase().replace(/[_-]/g, ' ').replace(/\s+/g, ' ').replace(/[.!?。！？]+$/u, '').trim();
  const cachePut = (text, wav) => { if (text.length > WAV_CACHE_CHARS) return; wavCache.delete(cacheKey(text)); wavCache.set(cacheKey(text), wav); while (wavCache.size > WAV_CACHE_MAX) wavCache.delete(wavCache.keys().next().value); };
  /** Resolves once no STT job runs or waits: proactive TTS yields to dictation (on a Mac both share the CPU). */
  const sttIdle = async () => { while (sttBusy()) await new Promise(r => setTimeout(r, 50)); };
  /** Proactive work waits here before each worker call: STT and explicit TTS (what a human waits for) always go first, then look-ahead (`rank` 2), then `warm` (1), then the rest (0). */
  const humanIdle = async (rank = 0, key = null) => { while (!wanted.has(key) && (explicitTts > 0 || (rank < 2 && aheadTts > 0) || (rank < 1 && warmTts > 0) || sttBusy())) await new Promise(r => setTimeout(r, 25)); };
  /** Texts (cache keys) rendered as proactive work that a page asked for meanwhile: they no longer yield, the page waits for that very render. */
  const wanted = new Set();
  /** A proactive text cut into worker calls of whole sentences, about `max` chars each, so a waiting explicit request starts within one piece's render time (well under 1 s for 200 chars). A trailing U+2029 paragraph mark stays on the last piece. */
  const proactivePieces = (text, max = 200) => {
    if (text.length <= max) return [text];
    const sentences = text.match(/[^.!?。！？]*[.!?。！？]+["')\]”’]*\s*|[^.!?。！？]+$/gu) ?? [text];
    const pieces = [];
    for (const s of sentences) { if (pieces.length && (pieces.at(-1) + s).length <= max) pieces[pieces.length - 1] += s; else pieces.push(s); }
    return pieces.map(p => p.trimEnd()).filter(p => p.trim());
  };
  /** One worker call. */
  const renderOne = async text => {
    const response = await fetchImpl(workers.tts + '/tts', {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({text}), signal: AbortSignal.timeout(Number(globalThis.process.env.VOICE_TTS_TIMEOUT_MS || 15000))});
    return limitedBytes(response);
  };
  const startedMs = now();
  const sttSamples = [];   // transcription times (ms) since the last per-minute summary
  const bursts = new Map();   // topic -> messages arriving close together, rendered as one tail bundle
  let lastPruneMs = 0, lastOrphanMs = 0, lastSweepMs = now();
  const cleanups = new Map();   // key-owner api -> times of its recent cleanup calls
  /** Whether a cleanup call with the human's key may go out now (rate: HUMAN_CLEANUP_PER_MIN, reserve: HUMAN_RESERVE); counts it when it may. */
  function humanMayClean(owner) {
    if (owner === api) return true;
    const recent = (cleanups.get(owner) ?? []).filter(t => t > now() - 60000);
    cleanups.set(owner, recent);
    if (recent.length >= HUMAN_CLEANUP_PER_MIN || (owner.remaining?.() ?? Infinity) < HUMAN_RESERVE) return false;
    recent.push(now());
    return true;
  }

  async function transcribe(request, result, tenant = human) {
    const audio = await (tenant.human ? api : tenant.api).download(request.uri);   // a guest's clip is fetched with the guest's own key: Zulip refuses any upload that guest cannot see
    // Noise-suppression data: the human's clips are kept KEEP_MS in keep/clips; a `noise: true` request (the web app's noisy-room
    // detector, at most 5 s of noise only) goes to keep/noise and is not transcribed.
    if (tenant.human && !request.background) {   // a background clip is made of clips already kept
      const kind = request.noise ? 'noise' : 'clips';
      await keepClip(kind, request.id, audio).catch(error => console.log(`keep ${kind} failed: ${error.message}`));
      if (request.noise) { result.text = ''; result.noise = true; return `noise kept bytes=${audio.length}`; }
    }
    const t = now();
    const response = await sttWithRetry(signal => fetchImpl(workers.stt + '/stt', {method: 'POST', body: audio, headers: {...(request.prompt ? {'X-Prompt': encodeURIComponent(request.prompt)} : {}), ...(request.lang === 'en' || request.lang === 'zh' ? {'X-Lang': request.lang} : {}), ...(request.kws ? {'X-Kws': '1'} : {}), ...(request.background || request.preview ? {'X-Background': '1'} : {})}, signal}));
    if (!response.ok) throw Error('Transcription failed: HTTP ' + response.status);
    const data = await response.json();
    if (typeof data.text !== 'string') throw Error('Invalid transcript');
    if (!request.background) sttSamples.push(now() - t);
    const flat = t => t.toLowerCase().replace(/[^a-z0-9 ]+/g, ' ').replace(/\s+/g, ' ').trim();
    if (request.prompt && flat(data.text) && (flat(data.text).includes(flat(request.prompt)) || (flat(data.text).split(' ').length >= 2 && flat(data.text).split(' ').every(w => flat(request.prompt).split(' ').includes(w))))) data.text = '';   // the model echoed its prompt back: that is noise
    result.text = data.text;
    result.kws = data.kws;
    result.noSpeechProb = data.no_speech_prob;
    result.avgLogprob = data.avg_logprob;
    return `bytes=${audio.length} stt=${now() - t}ms`;
  }

  // A chunk asked for alone while a look-ahead request holds it is made once: `rendering` has the renders going on (cache key -> promise), `aheadMade` the finished
  // chunks for a while (most are too long for `wavCache`), so a page that asks again gets them at once.
  const rendering = new Map(), aheadMade = new Map();
  const madeWav = text => wavCache.get(cacheKey(text)) ?? aheadMade.get(cacheKey(text));
  /** Keeps a chunk made for `keepMs`, the newest `ASKED_KEEP_MAX` at most. */
  function keepMade(key, wav, keepMs) {
    aheadMade.delete(key); aheadMade.set(key, wav);
    while (aheadMade.size > ASKED_KEEP_MAX) aheadMade.delete(aheadMade.keys().next().value);
    setTimeout(() => { if (aheadMade.get(key) === wav) aheadMade.delete(key); }, keepMs).unref();
  }
  function renderShared(text) {
    const key = cacheKey(text);
    let job = rendering.get(key);
    if (job) wanted.add(key);
    else { job = renderOne(text).then(wav => { cachePut(text, wav); return wav; }).finally(() => { rendering.delete(key); wanted.delete(key); }); rendering.set(key, job); }
    return job;
  }

  /** Renders `texts` with the GPU worker into one WAV bundle and uploads it: `result` gets `offsetsMs`, `durationMs`, `texts`, upload links. */
  async function synthesize(request, result, record) {
    const t = now();
    const texts = request.texts ?? [request.text];
    const wavs = [];
    let cached = 0;
    for (const text of texts) {
      if (!request.proactive) {
        const hit = madeWav(text);
        if (hit) { wavs.push(hit); cached++; continue; }
        // A look-ahead request that reached the relay first must not hold the one render slot for all its chunks while the chunk the human
        // waits for queues behind it (a long loading sound). Look-ahead renders text by text, each after what a human waits for.
        if (request.ahead) await humanIdle(request.warm ? 1 : 2);
        const wav = madeWav(text) ?? await renderShared(text);   // looked up again: the wait above may have been for this very text
        keepMade(cacheKey(text), wav, ASKED_KEEP_MS);
        wavs.push(wav);
        continue;
      }
      // proactive: piece by piece, yielding to every request a human waits for, unless that request is for this very text (else it is made twice and the page waits for the second)
      const key = cacheKey(text);
      let job = rendering.get(key);
      if (!job) {
        job = (async () => {
          const parts = [];
          for (const piece of proactivePieces(text)) { await humanIdle(0, key); parts.push(await renderOne(piece)); }
          return parts.length === 1 ? parts[0] : bundleWavs(parts).bytes;
        })().finally(() => { rendering.delete(key); wanted.delete(key); });
        rendering.set(key, job);
      }
      const wav = await job;
      wavs.push(wav);
      if (!aheadMade.has(key)) keepMade(key, wav, PROACTIVE_KEEP_MS);   // until the page has the prepared clip
    }
    const gpuMs = now() - t;
    result.synthMs = gpuMs;   // the rendering part of `timings.workMs` (the rest is encoding and upload): a client's slow-playback report tells GPU time from the rest
    const bundle = bundleWavs(request.prompt === true ? wavs.map(w => trimEnd(w)) : wavs);
    Object.assign(result, {texts, offsetsMs: bundle.offsetsMs, durationMs: bundle.durationMs});
    const encoded = await encodeNormal(bundle.bytes);
    await upload(encoded, request.id, result, record);
    return `chunks=${texts.length}${cached ? ` cached=${cached}` : ''} tts=${gpuMs}ms enc+upload=${now() - t - gpuMs}ms wav=${bundle.bytes.length}B aac=${encoded.length}B (${Math.round(encoded.length / bundle.durationMs * 1000)}B/s)`;
  }

  /** Uploads `bytes` and fills `result.uri/attachment/audioURL`. */
  async function upload(bytes, id, result, record) {
    record.bytes = bytes.length;
    record.chain = CHAIN;   // older clips are re-rendered, see `expire`
    const form = new FormData();
    form.append('file', new Blob([bytes], {type: 'audio/mp4'}), 'voice-' + id + '.m4a');
    const uploaded = await api.call('POST', 'user_uploads', form);
    attachmentURL(uploaded.uri, api.site);
    record.uri = uploaded.uri;
    await save();
    result.uri = uploaded.uri;
    result.attachment = '[audio](' + uploaded.uri + ')';
    const temporary = await api.call('GET', uploaded.uri.slice(1));
    const audioURL = new URL(temporary.url, api.site);
    if (audioURL.origin !== api.site || !audioURL.pathname.startsWith('/user_uploads/temporary/') || audioURL.username || audioURL.password) throw Error('Invalid temporary audio URL');
    result.audioURL = audioURL.href;
    result.audioURLExpiresAt = now() + 55000;
  }

  /** Trailing end word ("tomato", matched by sound; repeats allowed; also "over") removed from `text`. */
  function stripEndWord(text) { return removeControlWords(stripTrailingControl(text.trim().split(/\s+/).filter(Boolean), 'tomato', ['over'])).join(' '); }

  /** Leading start word(s) ("attention", matched by sound) removed: a clip recorded around the on-device detection still contains it. */
  function stripStartWord(text) { const w = text.trim().split(/\s+/).filter(Boolean); { const m = /^([A-Za-z'.,!?;:\-\u3000-\u303f\uff00-\uffef]*)([\u3400-\u9fff].*)$/su.exec(w[0] ?? ''); if (m && m[1]) w.splice(0, 1, m[1], m[2]); }   // "Attention，这是…" (as v2/grammar.mjs afterStartWord)
    return w.slice(leadingControlCount('attention', w)).join(' '); }

  /** `send`: joins the client's typed/transcribed text with the transcripts of its not-yet-transcribed clips, in order, and posts it to the topic as the human. */
  async function sendMessage(request, result, tenant = human) {
    const poster = tenant.api;   // posts as the tenant's own Zulip identity
    if (!poster) throw Error('no key for this user on the server');
    // Every clip starts transcribing at once. Whatever is done by the deadline is posted; a slower clip's text is added to the message by an edit.
    const texts = request.items.map(item => typeof item.text === 'string' ? item.text : null);
    const jobs = request.items.map(async (item, i) => { if (texts[i] === null) { const piece = {}; await transcribe({uri: item.uri, prompt: request.lang === 'zh' ? DOMAIN_PROMPT_ZH : DOMAIN_PROMPT}, piece, tenant); texts[i] = piece.text ?? ''; } });
    const settled = Promise.allSettled(jobs);
    const timedOut = await Promise.race([settled.then(() => false), new Promise(r => setTimeout(() => r(true), SEND_DEADLINE_MS))]);
    let discarded = null;
    const compose = () => { const r = assembleReply(texts.map(t => stripStartWord(canonZh(t ?? '', request.zhWords, {command: request.commandWord, cancel: request.cancelWord}))), {cancelWord: request.cancelWord, commandWord: request.commandWord}); if (r.discard) discarded = r.why; return r.text; };
    const text = compose();
    // A discarded reply's words go back to the client (`kept`), which puts them in the compose box: never lost
    if (discarded) { result.empty = true; result.discarded = discarded; result.kept = texts.map(t => t ?? '').join(' ').trim(); return `discarded (${discarded}), nothing posted, words returned`; }
    if (!text && !timedOut) { result.empty = true; return 'empty message, nothing posted'; }
    if (!text) await settled;   // nothing to post yet: wait for the first text
    const first = compose();
    if (discarded) { result.empty = true; result.discarded = discarded; result.kept = texts.map(t => t ?? '').join(' ').trim(); return `discarded (${discarded}), nothing posted, words returned`; }
    if (!first) { result.empty = true; return 'empty message, nothing posted'; }
    const sent = await poster.call('POST', 'messages', {type: 'stream', to: !tenant.human ? tenant.channelId : [taskStreamId, ...extraStreamIds].includes(request.streamId) ? request.streamId : taskStreamId, topic: request.topic, content: first, read_by_sender: true});
    result.messageId = sent.id; result.text = first;
    if (timedOut) settled.then(async () => { const full = compose(); if (full && full !== first) await poster.call('PATCH', 'messages/' + sent.id, {content: full}).then(() => console.log(`send ${request.id}: late clips added by edit`), error => console.log('late edit failed: ' + error.message)); });
    const parts = texts;
    const textFinal = first;
    return `posted ${sent.id} (${textFinal.length} chars from ${parts.length} parts${timedOut ? ', deadline hit' : ''})`;
  }

  /** Does the work for an accepted request, then posts the result message; never throws. */
  async function process(request, record, queuedMs, eventLagMs = null, tenant = human) {
    const t = now();
    const result = {voice: 1, id: request.id, op: 'result', of: request.op};
    if (request.op === 'tts' && request.proactive) Object.assign(result, {proactive: true, bundle: true, messageId: request.messageId, firstIdx: request.firstIdx, ...(request.spans ? {spans: request.spans} : {})});
    let detail = '';
    try {
      detail = request.op === 'stt' ? await transcribe(request, result, tenant) : request.op === 'send' ? await sendMessage(request, result, tenant) : await synthesize(request, result, record);
    } catch (error) {
      result.error = 'Speech processing failed. Try a new request.';
      detail = 'error=' + error.message;
    }
    result.timings = {queueMs: queuedMs, workMs: now() - t, eventLagMs};   // eventLagMs: Zulip server time of the request to this service seeing it
    record.status = 'sending';
    if (request.op === 'send') record.resultBody = JSON.stringify(result);
    await save();
    try {
      const sent = await api.call('POST', 'messages', {type: 'stream', to: tenant.relayId, topic: request.op, content: JSON.stringify(result)});
      record.responseId = sent.id;
      record.status = 'sent';
    } catch (error) { detail += ' post=' + error.message; }
    await save();
    console.log(`${request.op} id=${request.id.slice(0, 24)}${request.proactive ? ' proactive' : ''} lag=${eventLagMs}ms queued=${queuedMs}ms work=${now() - t}ms total_here=${now() - t + queuedMs}ms ${detail}`);
  }

  /** Appends a client's debug text to `client.log`; at 1 MiB the file rotates to `client.log.1` (older data is dropped), so disk use stays under 2 MiB. */
  async function writeLog(request, tenant = human) {
    await mkdir(tenant.dir, {recursive: true, mode: 0o700});
    const path = resolve(tenant.dir, 'client.log');
    const size = await stat(path).then(s => s.size, () => 0);
    if (size > tenant.logRotate) await rename(path, path + '.1');   // two files of at most 100 MiB: about 200 MiB in all
    let text = request.text;
    if (request.audio) text += '\n' + await keepRecent(request, tenant).catch(error => `recent voice: not kept (${error.message})`);
    await appendFile(path, `=== ${new Date(now()).toISOString()} ${String(request.label ?? '').slice(0, 80)}\n${text}\n`, {mode: 0o600});
    const result = {voice: 1, id: request.id, op: 'result', of: 'log', bytes: request.text.length};
    const sent = await api.call('POST', 'messages', {type: 'stream', to: tenant.relayId, topic: 'log', content: JSON.stringify(result)});
    records[keyOf(tenant, request.id)] = {created: now(), status: 'sent', responseId: sent.id, acked: true, tenant: tenant.name};
    await save();
    console.log(`log id=${request.id.slice(0, 24)} ${request.label} bytes=${request.text.length}`);
  }

  /**
   * A log may carry the client's rolling recording (`audio`: one tar upload of independent
   * segments named by their UTC start `HHMMSS.mmmZ.<ext>` plus `timeline.txt`, what was heard when). It is unpacked into `recent/<time>_<id>/` beside
   * `client.log`, with `all.m4a` (every segment joined) when ffmpeg can make it; returns the line that goes in the log.
   */
  async function keepRecent(request, tenant) {
    const bytes = await (tenant.human ? api : tenant.api).download(request.audio);
    const dir = resolve(tenant.dir, 'recent', `${new Date(now()).toISOString().replace(/:/g, '')}_${String(request.id).replace(/[^\w-]/g, '')}`);
    await mkdir(dir, {recursive: true, mode: 0o700});
    const tar = resolve(dir, 'voice.tar');
    await writeFile(tar, bytes, {mode: 0o600});
    const exec = (cmd, args) => new Promise((done, fail) => { const p = spawn(cmd, args, {cwd: dir, stdio: ['ignore', 'ignore', 'pipe']}); let e = ''; p.stderr.on('data', d => { e += d; }); p.on('error', fail); p.on('close', code => code ? fail(Error(`${cmd} exit ${code}: ${e.slice(-200)}`)) : done()); });
    await exec('tar', ['-xf', 'voice.tar']);
    await unlink(tar);
    const names = (await readdir(dir)).filter(n => /^[\w.-]+$/.test(n) && /^\d{6}\.\d{3}Z\.(webm|ogg|m4a|mp4|wav)$/.test(n)).sort();
    for (const n of await readdir(dir)) if (!names.includes(n) && n !== 'timeline.txt') await unlink(resolve(dir, n)).catch(() => {});   // only the expected files stay
    let joined = '';
    if (names.length) {
      const args = ['-nostdin', '-v', 'error', ...names.flatMap(n => ['-i', n]), '-filter_complex', `${names.map((_, i) => `[${i}:a]`).join('')}concat=n=${names.length}:v=0:a=1`, '-c:a', 'aac', '-b:a', '32k', '-ac', '1', '-movflags', '+faststart', '-y', 'all.m4a'];
      joined = await exec('ffmpeg', args).then(() => ', all.m4a', error => { console.log('recent voice join failed: ' + error.message); return ''; });
    }
    const all = (await readdir(resolve(tenant.dir, 'recent'))).sort();
    for (const old of all.slice(0, Math.max(0, all.length - RECENT_KEEP))) await rm(resolve(tenant.dir, 'recent', old), {recursive: true, force: true});
    console.log(`recent voice kept: ${dir} (${names.length} segments, ${bytes.length} bytes)`);
    return `recent voice: ${dir} (${names.length} segments${joined}, timeline.txt; ${bytes.length} bytes)`;
  }

  /** Drops client-log entries older than 14 days or at/before the watermark in `client.log.analyzed` (see `mark-analyzed.mjs`). */
  /** Saves one clip as keep/<kind>/<ISO time>_<id> (mode 600); `pruneKept` deletes it after KEEP_MS. */
  async function keepClip(kind, id, bytes) {
    const dir = resolve(stateDir, 'keep', kind);
    await mkdir(dir, {recursive: true, mode: 0o700});
    await writeFile(resolve(dir, `${new Date(now()).toISOString().replace(/:/g, '')}_${String(id).replace(/[^\w-]/g, '')}`), bytes, {mode: 0o600});
  }

  async function pruneKept() {
    for (const kind of ['clips', 'noise']) {
      const dir = resolve(stateDir, 'keep', kind);
      for (const name of await readdir(dir).catch(() => [])) {
        const path = resolve(dir, name);
        if (now() - (await stat(path).then(s => s.mtimeMs, () => now())) > KEEP_MS) await unlink(path).catch(() => {});
      }
    }
  }

  async function pruneRecent() {
    for (const t of tenants) {
      const base = resolve(t.dir, 'recent');
      for (const name of await readdir(base).catch(() => [])) if (now() - (await stat(resolve(base, name)).then(s => s.mtimeMs, () => now())) > LOG_MAX_AGE_MS) await rm(resolve(base, name), {recursive: true, force: true});
    }
  }

  async function pruneLogs() {
    const mark = Date.parse(await readFile(resolve(stateDir, 'client.log.analyzed'), 'utf8').catch(() => '')) || 0;
    for (const [dir, name] of tenants.flatMap(t => ['client.log', 'client.log.1'].map(n => [t.dir, n]))) {
      const path = resolve(dir, name);
      const text = await readFile(path, 'utf8').catch(() => null);
      if (!text) continue;
      const entries = text.split(/^(?==== )/m);
      const kept = entries.filter(e => { const t = Date.parse(e.slice(4, 28)); return !(t <= mark || now() - t > LOG_MAX_AGE_MS); });
      if (kept.length !== entries.length) { await writeFile(path + '.tmp', kept.join(''), {mode: 0o600}); await rename(path + '.tmp', path); console.log(`pruned ${entries.length - kept.length} log entries from ${name}`); }
    }
  }

  /** Task priorities (topic -> number) and closed task topics, which amhd keeps current in one message of the relay channel, topic `amh-state`
   * (JSON {priorities, closed, more}; `more`: ids of further messages {closed_more: [names]}, which the clients read themselves, see `pingResult`). Without them threads vanished from the lists: the relay ran `amh task priorities` and read the work logs, which exist only on the
   * main machine; on another machine both came back empty, so quiet open tasks fell out of the clients' thread lists. Cached 30 s; the last good value is kept on failure. */
  let amhState = {at: 0, value: {priorities: {}, closed: [], more: []}};
  async function readAmhState() {
    if (now() - amhState.at < 30000) return amhState.value;
    amhState.at = now();
    const r = await api.call('GET', 'messages', {narrow: [{operator: 'stream', operand: streamId}, {operator: 'topic', operand: 'amh-state'}], anchor: 'newest', num_before: MAX_CLOSED_MORE + 5, num_after: 0, apply_markdown: false}).catch(() => null);
    try {
      const v = r.messages.map(m => { try { return JSON.parse(m.content); } catch { return null; } }).findLast(x => x?.priorities);   // a `closed_more` message posted just before the next state may be the newest
      amhState.value = {priorities: v.priorities && typeof v.priorities === 'object' ? v.priorities : {}, closed: Array.isArray(v.closed) ? v.closed : [], more: Array.isArray(v.more) ? v.more.filter(id => Number.isSafeInteger(id) && id > 0).slice(0, MAX_CLOSED_MORE) : []};
    } catch {}
    return amhState.value;
  }
  const priorities = async () => (await readAmhState()).priorities;
  /** A ping's answer as JSON for the human: `fields` with the task state. It is 1 Zulip message as well, so the closed names that `amh-state` keeps in further messages are only pointed to
   * (`closedMore`: their ids), and names that do not fit are left out: an answer over the limit is refused, and the clients then take the relay for dead. */
  async function pingResult(fields) {
    const {priorities, closed, more} = await readAmhState();
    // unset priorities are left out: with every active task named, the reply passed Zulip's 10000-character message limit and pings went unanswered
    const result = {...fields, priorities: Object.fromEntries(Object.entries(priorities).filter(([, n]) => typeof n === 'number')), closed: [...closed], ...(more.length && {closedMore: more})};
    let n = 0;
    while (JSON.stringify(result).length > MAX_MESSAGE_CHARS && result.closed.length) { result.closed.pop(); n++; }
    if (n) console.log(`ping: ${n} closed thread(s) left out, the answer was too long`);
    return JSON.stringify(result);
  }
  /** Pre-renders the spoken name of every open topic into `wavCache` (background, yielding to humans), so a switch announce needs no worker call.
   * On with VOICE_PRERENDER_ANNOUNCE=1; repeats every 10 minutes for new topics. The text matches the web client's announce (`say.nowOn`: the name, `_`/`-` read as spaces). */
  async function prerenderAnnounces() {
    for (const topic of Object.keys(await priorities().catch(() => ({})))) {
      const text = topic.replace(/[_-]/g, ' ');
      if (wavCache.has(cacheKey(text))) continue;
      await new Promise(done => pools.ttsBg.add(2, async () => { try { await humanIdle(); cachePut(text, await renderOne(text)); } catch { /* next round */ } done(); }));
    }
  }
  if (globalThis.process.env.VOICE_PRERENDER_ANNOUNCE === '1') {
    setTimeout(() => prerenderAnnounces().then(() => console.log(`announce cache: ${wavCache.size} texts`)), 5000).unref?.();
    setInterval(() => prerenderAnnounces(), 600000).unref?.();
  }
  /** Agent-control keywords (interrupt, status, replace, terminate, for_manager) for the web app's panel and help: the output of
   * `amh keywords --json` on this host (AMH_BIN overrides the path), cached 10 minutes. For the human only: a guest gets `keywords: []`. */
  let keywordCache = {at: 0, list: null};
  async function amhKeywords() {
    if (keywordCache.list && now() - keywordCache.at < 600000) return keywordCache.list;
    const out = await new Promise((done, fail) => {
      const p = spawn(globalThis.process.env.AMH_BIN || 'amh', ['keywords', '--json'], {stdio: ['ignore', 'pipe', 'pipe']});
      let o = '', e = ''; p.stdout.on('data', d => { o += d; }); p.stderr.on('data', d => { e += d; });
      const timer = setTimeout(() => p.kill(), 10000);
      p.on('error', error => { clearTimeout(timer); fail(error); }); p.on('close', code => { clearTimeout(timer); code ? fail(Error(`amh keywords exit ${code}: ${e.slice(-200)}`)) : done(o); });
    });
    const list = JSON.parse(out);
    if (!Array.isArray(list)) throw Error('amh keywords: not a list');
    keywordCache = {at: now(), list};
    return list;
  }
  async function keywords(request, tenant = human) {
    const result = {voice: 1, id: request.id, op: 'result', of: 'keywords', keywords: []};
    if (tenant.human) { try { result.keywords = await amhKeywords(); } catch (error) { result.error = 'keyword list unavailable: ' + error.message.slice(0, 200); } }
    const sent = await api.call('POST', 'messages', {type: 'stream', to: tenant.relayId, topic: 'keywords', content: JSON.stringify(result)});
    records[keyOf(tenant, request.id)] = {created: now(), status: 'sent', responseId: sent.id, tenant: tenant.name};
    await save();
  }

  async function ping(request, tenant = human) {
    const health = {};
    for (const [kind, base] of Object.entries(workers)) health[kind] = await fetchImpl(base + '/health', {signal: AbortSignal.timeout(2000)}).then(r => r.ok ? 'ok' : 'http ' + r.status, () => 'down');
    const result = {voice: 1, id: request.id, op: 'result', of: 'ping', t: request.t, relayMs: now(), uptimeS: Math.round((now() - startedMs) / 1000), workers: health, queue: tenant.human ? {stt: pools.stt.stats(), tts: pools.tts.stats(), ttsBg: pools.ttsBg.stats()} : {stt: {running: 0, waiting: 0}, tts: {running: 0, waiting: 0}}, active: Object.values(records).filter(r => r.status !== 'done' && (r.tenant ?? '') === tenant.name).length};
    const sent = await api.call('POST', 'messages', {type: 'stream', to: tenant.relayId, topic: 'ping', content: tenant.human ? await pingResult(result) : JSON.stringify(result)});
    records[keyOf(tenant, request.id)] = {created: now(), status: 'sent', responseId: sent.id, tenant: tenant.name};
    await save();
  }

  /** Deletes finished results and uploads: result messages one by one, uploads after one attachment listing. */
  // An unbounded cleanup sends hundreds of DELETEs within minutes and rate-limits the bot, so stt/send/ping stall: bound it.
  // Cleanup now spends at most MAX_DELETES_PER_SWEEP calls per sweep and stops while Zulip reports few calls left; the rest waits for the next sweep.
  let deleteBudget = MAX_DELETES_PER_SWEEP;
  const mayDelete = () => deleteBudget > 0 && api.remaining() > CLEANUP_RESERVE_CALLS;
  async function cleanup(due) {
    const uris = [];
    for (const record of due) {
      if (!mayDelete()) break;
      if (record.responseId) { deleteBudget--; try { await api.call('DELETE', 'messages/' + record.responseId); delete record.responseId; } catch { continue; } }
      if (record.uri) uris.push(record);
      else record.status = 'done';
    }
    if (uris.length) {
      const {attachments} = await api.call('GET', 'attachments');
      for (const record of uris) {
        try {
          for (const key of ['uri']) {
            const item = record[key] && attachments.find(a => '/user_uploads/' + a.path_id === record[key]);
            if (item) { if (!mayDelete()) throw Error('cleanup budget spent');   // kept for the next sweep
              deleteBudget--; await api.call('DELETE', 'attachments/' + item.id); }
            delete record[key];
          }
          record.status = 'done';
        } catch { /* retried at the next sweep */ }
      }
    }
    await save();
  }

  return {
    tenants: () => tenants,
    /** The api to read a message of agent channel `id` with: the guest's own for a guest's channel, else the human's. */
    readerFor: id => tenants.find(t => !t.human && t.channelId === id)?.api ?? humanApi,
    /**
     * Second line of defence behind Zulip's own channel privacy: a guest is served only while its Zulip account is a guest (role 600: cannot read public channels)
     * and is subscribed to nothing but its own two channels. Anything else disables that guest until the next audit passes. Returns the problems found.
     */
    async auditGuests() {
      const problems = [];
      for (const t of tenants.filter(t => !t.human)) {
        let why = null;
        try {
          const me = await t.api.call('GET', 'users/me');
          const subs = (await t.api.call('GET', 'users/me/subscriptions')).subscriptions.map(x => x.stream_id);
          if (me.user_id !== t.userId) why = 'key belongs to user ' + me.user_id;
          else if (me.role !== 600) why = 'not a guest account (role ' + me.role + ')';
          else if (me.is_bot && me.bot_owner_id === humanId) why = 'bot owned by the human: Zulip lets it post in every channel the human is in';
          else if (subs.some(id => id !== t.channelId && id !== t.relayId)) why = 'subscribed to other channels: ' + subs.filter(id => id !== t.channelId && id !== t.relayId).join(',');
          else if (!subs.includes(t.channelId) || !subs.includes(t.relayId)) why = 'missing its own channel subscription (served anyway: nothing leaks)';
        } catch (error) { why = 'audit failed: ' + error.message; t.disabled = true; problems.push(`${t.name}: ${why}`); continue; }
        t.disabled = !!why && !/served anyway/.test(why);
        if (why) problems.push(`${t.name}: ${why}`);
      }
      return problems;
    },
    /** `internal`: the message was made by `prepare`, not read from Zulip (only those may be `proactive`). */
    async handle(message, internal = false) {
      const tenant = tenants.find(t => t.relayId === message.stream_id);   // the relay channel decides whose request it is
      if (!tenant || tenant.disabled) return;
      const request = parseRequest(message, tenant.userId, tenant.relayId);
      if (!request) return;
      if (request.invalid) {
        console.log(`${request.op} id=${request.id} rejected: ${request.invalid}`);
        if (request.op !== 'ack') await api.call('POST', 'messages', {type: 'stream', to: tenant.relayId, topic: request.op, content: JSON.stringify({voice: 1, id: request.id, op: 'result', of: request.op, error: 'Rejected: ' + request.invalid})}).catch(error => console.log('reject reply failed: ' + error.message));
        return;
      }
      if (!tenant.human && !internal && (request.proactive || request.messageId !== undefined || request.messageIds !== undefined || request.spans !== undefined)) return;
      const rid = keyOf(tenant, request.id);
      if (request.op === 'ack') {
        const acked = (request.ids ?? [request.id]).map(id => records[keyOf(tenant, id)]).filter(r => r && !r.proactive && r.status !== 'done' && (r.tenant ?? '') === tenant.name);
        for (const record of acked) record.acked = true;
        await save();
        records[rid] ??= {created: now(), status: 'done', ack: true, tenant: tenant.name};
        return;
      }
      if (records[rid]) {   // a retried `send` gets the stored result again instead of being posted twice
        if (request.op === 'send' && records[rid].resultBody) await api.call('POST', 'messages', {type: 'stream', to: tenant.relayId, topic: 'send', content: records[rid].resultBody}).catch(() => {});
        return;
      }
      if (request.op === 'log') { await writeLog(request, tenant).catch(error => console.log('log failed: ' + error.message)); return; }
      if (request.op === 'ping') { await ping(request, tenant).catch(error => console.log('ping failed: ' + error.message)); return; }
      if (request.op === 'keywords') { await keywords(request, tenant).catch(error => console.log('keywords failed: ' + error.message)); return; }
      const inflight = Object.values(records).filter(r => (r.status === 'working' || r.status === 'sending') && (r.tenant ?? '') === tenant.name).length;
      if (inflight >= (tenant.human ? maxActive + (request.proactive ? 0 : 50) : tenant.maxInflight)) return;
      const record = records[rid] = {created: now(), status: 'working', tenant: tenant.name, proactive: !!request.proactive, messageId: request.messageId, ...(request.messageIds ? {messageIds: request.messageIds} : {})};
      await save();
      const enqueuedMs = now();
      const eventLagMs = message.timestamp ? Math.max(0, now() - message.timestamp * 1000) : null;
      const ahead = request.op === 'tts' && !request.proactive && request.ahead === true, warm = ahead && request.warm === true, explicit = request.op === 'tts' && !request.proactive && !ahead;
      if (explicit) explicitTts++;
      if (warm) warmTts++; else if (ahead) aheadTts++;
      // The page sends the chunk it waits for and the look-ahead behind it
      // together, and the look-ahead got here up to 0.1 s earlier, so its first chunk was rendered first. It starts a moment later: what a page waits for is then known.
      // A single chunk is the second of a message, needed about 5 s after the first: longer look-ahead requests wait once more as long, for it.
      const start = () => (request.op === 'stt' && request.background ? pools.sttBg : request.op === 'stt' && request.preview ? pools.sttPreview : request.op === 'tts' && request.proactive ? pools.ttsBg : warm ? pools.ttsWarm : ahead ? pools.ttsAhead : pools[request.op] ?? pools.stt).add((request.proactive ? 1 : 0) + (tenant.human ? 0 : GUEST_PRIORITY_PENALTY), () => process(request, record, now() - enqueuedMs, eventLagMs, tenant).finally(() => { if (explicit) explicitTts--; if (warm) warmTts--; else if (ahead) aheadTts--; }));
      if (ahead) setTimeout(start, request.texts?.length > 1 ? 2 * AHEAD_GRACE_MS : AHEAD_GRACE_MS); else start();
    },
    /**
     * Pre-renders speech for new agent messages so playback starts instantly. Policy: the first message of a burst gets a one-chunk head bundle at once
     * (fast start); everything else that arrives within COALESCE_MS, plus the rest of the first message, goes into ONE tail bundle with a `spans` index
     * (message id, first chunk, count) so the client can find every chunk. A lone message costs the same as before (head + tail); a backlog of N messages
     * costs 2 bundles instead of 2N (3 Zulip calls per bundle: upload, temporary URL, result post).
     */
    async prepare(message, taskStreamId) {
      if (message.type !== 'stream' || message.sender_id !== agentBotId) return;
      const tenant = tenants.find(t => !t.human && t.channelId === message.stream_id) ?? ([taskStreamId, ...extraStreamIds].includes(message.stream_id) ? human : null);   // a guest's channel is rendered for that guest only
      if (!tenant || tenant.disabled) return;
      const pieces = speechPieces(message.content);
      if (!pieces.length) return;
      const ver = message.last_edit_timestamp ? 'e' + message.last_edit_timestamp : '';   // an edited message gets fresh ids, so clients accept the new audio
      const topic = 'all:' + tenant.name;   // one burst across all threads: messages of different topics that arrive together share one tail bundle (spans index them)
      let burst = bursts.get(topic);
      if (!burst && pieces.length <= SHORT_MESSAGE_CHUNKS) {   // short: one bundle, no separate head (saves 3 Zulip calls; rendering it whole is already quick)
        await this.handle({type: 'stream', stream_id: tenant.relayId, subject: 'tts', sender_id: tenant.userId, content: JSON.stringify({voice: 1, id: `proactive_${message.id}${ver}_0`, op: 'tts', texts: pieces, proactive: true, messageId: message.id, firstIdx: 0})}, true);
        return;
      }
      if (!burst) {
        burst = {spans: [], texts: [], firstId: message.id, ver, tenant};
        bursts.set(topic, burst);
        burst.spans.push({messageId: message.id, firstIdx: 1, n: pieces.length - 1}); burst.texts.push(...pieces.slice(1));
        burst.timer = setTimeout(() => { bursts.delete(topic); this.renderTails(burst).catch(error => console.log('tail render failed: ' + error.message)); }, COALESCE_MS);
        await this.handle({type: 'stream', stream_id: tenant.relayId, subject: 'tts', sender_id: tenant.userId, content: JSON.stringify({voice: 1, id: `proactive_${message.id}${ver}_0`, op: 'tts', texts: pieces.slice(0, 1), proactive: true, messageId: message.id, firstIdx: 0})}, true);
      } else { burst.spans.push({messageId: message.id, firstIdx: 0, n: pieces.length}); burst.texts.push(...pieces); }
    },
    /** Renders a burst's tail as bundles of at most MAX_TAIL_BATCH chunks (normally one). */
    async renderTails(burst) {
      const tenant = burst.tenant, spans = burst.spans.filter(sp => sp.n > 0);
      let n = 0;
      // With the whole tail in one bundle, playback played the first chunk and then waited for every other chunk. Bundles now grow 1, 2, 4, ... chunks:
      // each is ready before the one before it finishes playing.
      let cap = FIRST_TAIL_CHUNKS;
      while (spans.length) {
        const group = []; let count = 0;
        const limit = Math.min(cap, MAX_TAIL_BATCH); cap *= 2;
        while (spans.length && count < limit) {
          const sp = spans[0], take = Math.min(sp.n, limit - count);
          group.push({messageId: sp.messageId, firstIdx: sp.firstIdx, n: take}); count += take;
          if (take === sp.n) spans.shift(); else { sp.firstIdx += take; sp.n -= take; }
        }
        const flat = burst.flatTexts ??= [...burst.texts];
        const part = flat.splice(0, count);
        const single = group.length === 1 && group[0].messageId === burst.firstId;   // the first message's own tail keeps its old id
        await this.handle({type: 'stream', stream_id: tenant.relayId, subject: 'tts', sender_id: tenant.userId, content: JSON.stringify({voice: 1, id: `proactive_${burst.firstId}${burst.ver ?? ''}_${single ? group[0].firstIdx : 't' + n}`.slice(0, 100), op: 'tts', texts: part, proactive: true, messageId: group[0].messageId, firstIdx: group[0].firstIdx, ...(single ? {} : {spans: group}), messageIds: group.map(g => g.messageId)})}, true);
        n++;
      }
    },
    /**
     * Deletes anything in the relay channel (and relay-named uploads) that outlived its owner's cleanup, e.g. a client that vanished.
     * Requests and results go after `orphanTtlMs`, pre-rendered speech after `ttlMs`; each message is deleted with its sender's key.
     */
    async sweepOrphans() {
      let n = 0, u = 0;
      for (const tenant of tenants) {
        if (tenant.disabled) continue;
        const recent = await api.call('GET', 'messages', {narrow: [{operator: 'stream', operand: tenant.relayId}], anchor: 'newest', num_before: 500, num_after: 0, apply_markdown: false});
        for (const m of recent.messages ?? []) {
          let proactive = false;
          try { proactive = !!JSON.parse(m.content).proactive || String(JSON.parse(m.content).id).startsWith('proactive_'); } catch { /* not JSON */ }
          const age = now() - m.timestamp * 1000;
          if (age < (proactive ? ttlMs : orphanTtlMs)) continue;
          const owner = m.sender_id === botId ? api : m.sender_id === tenant.userId ? tenant.api : null;
          if (n >= MAX_DELETES_PER_SWEEP) break;
          if (owner && humanMayClean(owner) && await owner.call('DELETE', 'messages/' + m.id).then(() => true, () => false)) n++;
        }
      }
      for (const [owner, prefix] of [[api, 'voice-'], ...tenants.filter(t => !t.disabled).map(t => [t.api, 'dictation-'])]) {   // each tenant's own recordings, deleted with that tenant's key
        if (!owner) continue;
        const {attachments} = await owner.call('GET', 'attachments');
        for (const a of attachments) {
          if (u >= MAX_DELETES_PER_SWEEP) break;   // the human key is shared with the phone: never burn its rate limit on cleanup
          if (a.name.startsWith(prefix) && now() - a.create_time * 1000 > (prefix === 'voice-' ? ttlMs : orphanTtlMs) && humanMayClean(owner) && await owner.call('DELETE', 'attachments/' + a.id).then(() => true, () => false)) u++;
        }
      }
      if (n || u) console.log(`swept ${n} orphan messages and ${u} uploads`);
    },
    /** Records which agent messages the human has read, so their clips are evicted first. */
    /** p50/p90 of transcription time since the last call (one log line a minute); warns above 1.5 s: the GPU is contended. */
    sttSummary() { if (!sttSamples.length) return; const a = sttSamples.splice(0).sort((x, y) => x - y), q = k => a[Math.min(a.length - 1, Math.floor(a.length * k))]; console.log(`stt last minute: n=${a.length} p50=${q(0.5)}ms p90=${q(0.9)}ms${q(0.5) > 1500 ? ' WARNING: slow, GPU contended' : ''}`); },
    /** A message was deleted or edited: its pre-rendered audio is stale. Records covering only that message are dropped (upload and result deleted); a shared bundle just stops matching on the client. Returns the number dropped. */
    async messageGone(id) {
      const stale = Object.values(records).filter(r => r.proactive && r.status === 'sent' && (r.messageIds ?? [r.messageId]).length === 1 && r.messageId === id);
      if (stale.length) await cleanup(stale);
      for (const [key, r] of Object.entries(records)) if (stale.includes(r) && r.status === 'done') delete records[key];
      return stale.length;
    },
    markRead(ids) { for (const r of Object.values(records)) if (r.messageId && (r.messageIds ?? [r.messageId]).every(m => ids.includes(m))) r.read = true; },
    syncUnread(unreadIds) { for (const r of Object.values(records)) if (r.messageId) r.read = !(r.messageIds ?? [r.messageId]).some(m => unreadIds.has(m)); },
    /** Reconciles interrupted posts, then deletes acked or expired items. */
    async expire() {
      for (const [id, record] of Object.entries(records)) {
        if (record.status === 'done' && now() - record.created > 86400000) delete records[id];
        else if (record.status === 'sending') {
          const owner = tenantNamed(record.tenant);
          const recent = await api.call('GET', 'messages', {narrow: [{operator: 'stream', operand: owner.relayId}], anchor: 'newest', num_before: 100, num_after: 0, apply_markdown: false});
          const sent = (recent.messages || []).find(m => { try { const body = JSON.parse(m.content); return m.sender_id === botId && keyOf(owner, body.id) === id && body.op === 'result'; } catch { return false; } });
          if (sent) { record.responseId = sent.id; record.status = 'sent'; } else if (now() - record.created > 60000) record.status = 'done';
        }
      }
      // Clips rendered with an older loudness chain are dropped (a few per sweep); the next unread render makes fresh ones.
      deleteBudget = MAX_DELETES_PER_SWEEP;
      const quiet = Object.entries(records).filter(([, r]) => r.proactive && r.status === 'sent' && r.uri && r.chain !== CHAIN).slice(0, MAX_DELETES_PER_SWEEP);
      if (quiet.length) { await cleanup(quiet.map(([, r]) => r)); for (const [id, r] of quiet) if (r.status === 'done') delete records[id]; console.log(`replaced ${quiet.length} quiet legacy clips`); }
      const stored = Object.values(records).filter(r => r.status === 'sent' && r.uri).reduce((n, r) => n + (r.bytes ?? 0), 0);
      const sweepDue = now() - lastSweepMs >= SWEEP_INTERVAL_MS || stored > EARLY_SWEEP_FRACTION * maxUploadBytes;
      if (!sweepDue) { await save(); return; }
      lastSweepMs = now();
      const sent = Object.values(records).filter(r => r.status === 'sent');
      const age = r => now() - r.created;
      const full = new Set(sent.filter(r => (r.acked && !r.proactive) || age(r) > ttlMs || (!r.uri && age(r) > orphanTtlMs)));
      // Over the size cap: keep unread clips first (newest first), then read ones; evict the rest.
      let total = 0;
      for (const r of sent.filter(r => r.uri && !full.has(r)).sort((a, b) => (a.read ? 1 : 0) - (b.read ? 1 : 0) || b.created - a.created)) { total += (r.bytes ?? 0); if (total > maxUploadBytes) full.add(r); }
      await cleanup([...full]);
      // Results of explicit requests are only needed for a moment; their clips stay until acked, the size cap or the TTL.
      for (const r of sent.filter(r => r.uri && !r.proactive && r.responseId && !full.has(r) && age(r) > orphanTtlMs)) {
        if (!mayDelete()) break; deleteBudget--;
        if (await api.call('DELETE', 'messages/' + r.responseId).then(() => true, () => false)) delete r.responseId;
      }
      await save();
      lastOrphanMs = now(); await this.sweepOrphans();
      if (now() - lastPruneMs > 3600000) { lastPruneMs = now(); await pruneLogs().catch(error => console.log('log prune failed: ' + error.message)); await pruneKept().catch(error => console.log('keep prune failed: ' + error.message)); await pruneRecent().catch(error => console.log('recent prune failed: ' + error.message)); }
    },
  };
}

/** The human's own credentials (zuliprc, server-side only) let the sweep delete messages and uploads the human's clients left behind. */
async function readHumanApi(env) {
  const path = env.VOICE_HUMAN_ZULIPRC || (process.env.HOME + '/.config/zulip-voice/zuliprc');
  try {
    const ini = Object.fromEntries((await readFile(path, 'utf8')).split('\n').map(l => l.match(/^\s*(email|key|site)\s*=\s*(.+?)\s*$/)).filter(Boolean).map(m => [m[1], m[2]]));
    return createAPI({site: ini.site, email: ini.email, key: ini.key, cap: 20, lowCap: 5});   // the human's key is the phone's: the relay keeps to 20 calls/min of its 200
  } catch { return null; }
}

/**
 * The guests: one `*.zuliprc` per guest in `VOICE_GUESTS_DIR` (default ~/.config/zulip-voice/guests, outside git, mode 600), the file the guest pastes into the web app,
 * plus a `[voice]` section with `name`, `user_id`, `channel_id` (the guest's private agent channel) and `relay_stream_id` (the guest's private relay channel).
 */
export async function readGuests(env) {
  const dir = env.VOICE_GUESTS_DIR || (process.env.HOME + '/.config/zulip-voice/guests');
  const guests = [];
  for (const file of (await readdir(dir).catch(() => [])).filter(n => n.endsWith('.zuliprc')).sort()) {
    try {
      const mode = (await stat(resolve(dir, file))).mode & 0o077;
      if (mode) throw Error('file is accessible to others (chmod 600)');
      const ini = {}; let section = '';
      for (const line of (await readFile(resolve(dir, file), 'utf8')).split('\n')) {
        const h = line.match(/^\s*\[(\w+)\]\s*$/); if (h) { section = h[1]; continue; }
        const m = line.match(/^\s*(\w+)\s*=\s*(.+?)\s*$/); if (m) ini[section + '.' + m[1]] = m[2];
      }
      const g = {name: ini['voice.name'], userId: Number(ini['voice.user_id']), channelId: Number(ini['voice.channel_id']), relayId: Number(ini['voice.relay_stream_id'])};
      g.api = createAPI({site: ini['api.site'], email: ini['api.email'], key: ini['api.key'], cap: 40, lowCap: 10});
      guests.push(g);
    } catch (error) { console.log(`guest file ${file} ignored: ${error.message}`); }
  }
  return guests;
}

export async function run(env = process.env) {
  const core = new URL('../core/', import.meta.url);
  if (await coreIsStale(new URL('target/wasm32-unknown-unknown/release/voice_core.wasm', core), new URL('src/', core)).catch(() => false)) console.error('ERROR: the voice core is older than its sources: run `cargo build --release --target wasm32-unknown-unknown` in zulip-voice/core, then restart');
  const humanId = Number(env.VOICE_HUMAN_ID);
  if (!Number.isSafeInteger(humanId) || humanId <= 0 || !env.VOICE_RELAY_STATE) throw Error('Set VOICE_HUMAN_ID and VOICE_RELAY_STATE');
  const api = createAPI({site: env.ZULIP_SITE, email: env.ZULIP_BOT_EMAIL, key: env.ZULIP_BOT_API_KEY, cap: Number(env.VOICE_BOT_CAP || 150)});   // a bot only the relay uses (voice-relay-bot), so this cap is the whole load on it
  const me = await api.call('GET', 'users/me');
  if (!me.is_bot || me.user_id === humanId) throw Error('Expected separate bot identity');
  const agentBotId = Number(env.VOICE_AGENT_BOT_ID) || me.user_id;   // the agents' bot, whose messages get pre-rendered speech
  const streamId = Number(env.VOICE_RELAY_STREAM_ID);
  const taskStreamId = Number(env.VOICE_TASK_STREAM_ID);
  const extraStreamIds = (env.VOICE_EXTRA_STREAM_IDS || '').split(',').map(Number).filter(Boolean);   // more channels whose agent messages are pre-rendered: the human's subscribed, non-muted channels (refreshed below)
  async function refreshChannels() {
    if (env.VOICE_EXTRA_STREAM_IDS || !humanApi) return;
    const subs = await humanApi.call('GET', 'users/me/subscriptions');
    const ids = subs.subscriptions.filter(x => !x.is_muted && x.stream_id !== taskStreamId && x.stream_id !== streamId && !guests.some(g => g.channelId === x.stream_id || g.relayId === x.stream_id) && !/^(voice-|vtest)/i.test(x.name)).map(x => x.stream_id);   // guests' channels are rendered for the guests, not as the human's
    extraStreamIds.splice(0, extraStreamIds.length, ...ids);
    console.log(`extra channels: ${ids.join(', ') || 'none'}`);
  }
  const humanApi = await readHumanApi(env);
  const guests = await readGuests(env);
  console.log(humanApi ? 'human key loaded: orphan sweep covers client requests and recordings' : 'NO human key: client-owned messages and uploads are not swept');
  const relay = await createRelay({api, humanId, botId: me.user_id, agentBotId, streamId, taskStreamId, extraStreamIds, stateDir: env.VOICE_RELAY_STATE, humanApi, guests, ttlMs: 1000 * Number(env.VOICE_PROACTIVE_TTL_S || 6 * 3600), orphanTtlMs: 1000 * Number(env.VOICE_ORPHAN_TTL_S || 120), maxUploadBytes: 1048576 * Number(env.VOICE_MAX_UPLOAD_MB || 150)});
  await refreshChannels().catch(error => console.log('channel list failed: ' + error.message));
  const audit = async () => { for (const p of await relay.auditGuests()) console.log('guest audit: ' + p); };
  await audit().catch(error => console.log('guest audit failed: ' + error.message));
  setInterval(() => guard('guest audit', audit()), 10 * 60000);
  console.log('guests served: ' + (relay.tenants().filter(t => !t.human && !t.disabled).map(t => t.name).join(', ') || 'none'));
  const stats = {events: 0, errors: 0};
  let queue = null, backoffMs = 1000;
  const guard = (what, promise) => promise.catch(error => console.log(`${what} failed: ${error.message}`));
  /** Pre-renders every unread agent message (also the backlog after a restart); one listing call. */
  async function renderUnread() {
    await refreshChannels().catch(() => {});
    const mine = [];
    for (const t of relay.tenants().filter(t => !t.human && !t.disabled)) {   // a guest's unread agent messages, listed with the guest's own key
      const r = await t.api.call('GET', 'messages', {narrow: [{operator: 'stream', operand: t.channelId}, {operator: 'is', operand: 'unread'}], anchor: 'newest', num_before: 20, num_after: 0, apply_markdown: false}).catch(() => null);
      mine.push(...(r?.messages ?? []).filter(m => m.sender_id === agentBotId));
    }
    if (!humanApi) { relay.syncUnread(new Set(mine.map(m => m.id))); for (const m of mine) await relay.prepare(m, taskStreamId); return; }
    for (const [i, id] of [taskStreamId, ...extraStreamIds].entries()) {   // one listing per channel; the extra channels are news-like, so only their newest 20 unread are rendered ahead
      const r = await humanApi.call('GET', 'messages', {narrow: [{operator: 'stream', operand: id}, {operator: 'is', operand: 'unread'}], anchor: 'newest', num_before: i === 0 ? 100 : 20, num_after: 0, apply_markdown: false});
      mine.push(...(r.messages ?? []).filter(m => m.sender_id === agentBotId));
    }
    relay.syncUnread(new Set(mine.map(m => m.id)));
    for (const m of mine) await relay.prepare(m, taskStreamId);
  }
  guard('unread render', renderUnread());
  setInterval(() => guard('unread render', renderUnread()), 10 * 60000);
  setInterval(() => guard('sweep', relay.expire()), 60000);
  setInterval(() => relay.sttSummary(), 60000);
  setInterval(() => console.log(`api calls last 60s: bot=${JSON.stringify(api.takeCalls())} human=${JSON.stringify(humanApi?.takeCalls() ?? {})}`), 60000);
  console.log(`voice service up: bot=${me.user_id} human=${humanId} relay=${streamId} task=${taskStreamId}`);
  for (;;) {
    try {
      if (!queue) {
        queue = await api.call('POST', 'register', {event_types: ['message', 'update_message_flags', 'update_message', 'delete_message'], apply_markdown: false});
        for (const t of relay.tenants().filter(t => !t.disabled)) {
          const backlog = await api.call('GET', 'messages', {narrow: [{operator: 'stream', operand: t.relayId}], anchor: 'newest', num_before: 100, num_after: 0, apply_markdown: false});
          for (const message of backlog.messages || []) if (Date.now() - message.timestamp * 1000 < 3600000) await guard('backlog', relay.handle(message));
        }
        console.log(`registered queue ${queue.queue_id}`);
      }
      const data = await api.call('GET', 'events', {queue_id: queue.queue_id, last_event_id: queue.last_event_id, dont_block: false});
      for (const event of data.events) {
        queue.last_event_id = event.id;
        if (event.type === 'update_message_flags' && event.flag === 'read' && event.op === 'add') relay.markRead(event.messages ?? []);
        if (event.type === 'delete_message') { for (const id of event.message_ids ?? [event.message_id]) guard('gone', relay.messageGone(id)); continue; }
        if (event.type === 'update_message') {   // an edit: stale audio goes, the new text is rendered again
          if (event.content === undefined) continue;
          guard('edit', (async () => { await relay.messageGone(event.message_id); const r = await relay.readerFor(event.stream_id)?.call('GET', 'messages/' + event.message_id, {apply_markdown: false}); if (r?.message) await relay.prepare(r.message, taskStreamId); })());
          continue;
        }
        if (event.type !== 'message') continue;
        stats.events++;
        await guard('handle', relay.handle(event.message));
        guard('prepare', relay.prepare(event.message, taskStreamId));
      }
      backoffMs = 1000;
    } catch (error) {
      stats.errors++;
      console.log(`event loop failed; re-registering in ${backoffMs}ms: ${error.message}`);
      queue = null;
      await new Promise(r => setTimeout(r, backoffMs));
      backoffMs = Math.min(backoffMs * 2, 30000);
    }
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) run().catch(error => { console.error('Voice service startup failed: ' + error.message); process.exitCode = 1; });
