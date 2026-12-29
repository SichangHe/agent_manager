import {readFileSync} from 'node:fs';
/**
 * A fake Zulip + voice relay for the scenario tests: in-process, no network. It answers exactly the endpoints the page calls
 * (`handle(method, path, params)` returns `{status, body}`, `{abort: true}` or a promise for a long poll),
 * and has a script API to push events and inject faults. Unread state follows real Zulip: a message not flagged `read` is unread,
 * and `register` lists unread messages per topic WITHOUT `sender_ids` (the human's own messages included).
 */
export const IDS = {HUMAN: 1, BOT: 2, RELAY_BOT: 3, AMH: 10, RELAY: 11, URGENT: 12};
const {HUMAN, BOT, RELAY_BOT, AMH, RELAY} = IDS;
const RAW = new Set(['content', 'topic', 'to', 'type', 'anchor', 'op', 'flag', 'queue_id']);   // everything else is JSON when it parses (`narrow`, `messages`, numbers)
export const parseValue = (k, v) => { if (RAW.has(k)) return v; try { return JSON.parse(v); } catch { return v; } };

const KEYWORDS = JSON.parse(readFileSync(new URL('./keywords.json', import.meta.url), 'utf8'));   // `amh keywords --json` (amh 77bf4c2)

/** `keywords`: the relay's `keywords` answer (`[]` = a guest's relay; `null` = an older relay that never answers). */
let worlds = 0;
/** World -> its links up to this number are dead (`expireLinks`); `serve` refuses them. */
export const deadLinks = new Map();
export function createFake({ttsMsPerChunk = 1500, maxSendParts = 40, audioUrl, keywords = KEYWORDS} = {}) {
  const messages = [], events = [], calls = [], polls = [];   // polls: every `events` request {at, queue}   // calls: every API call except events: {at, method, path}
  const pollers = new Set();
  const routing = {priorities: {}, closed: []};
  const links = 'w' + ++worlds; let minted = 0, origin = 'http://127.0.0.1/';
  audioUrl ??= ms => `/_audio/${ms}.wav?world=${links}&n=${++minted}`;
  let sttText = 'hello';   // what every speech-to-text request answers (`setStt`)
  const held = [];   // relay answers kept back while `holdRelay(true)`
  const queues = new Set();   // one per tab or page load
  let holding = false, nextMsgId = 100, nextEventId = 1, queueSeq = 0, fault = null, faultTimer = null;

  const push = event => {
    const e = {id: nextEventId++, ...event};
    events.push(e);
    for (const p of [...pollers]) if (e.id > p.lastEventId) { pollers.delete(p); p.resolve(); }
  };
  const byId = id => messages.find(m => m.id === id);
  /** Posts a message and delivers its `message` event. `unread`: leave it unread (real Zulip does for API posts without `read_by_sender`). */
  function post({sender = BOT, stream = AMH, topic, content, unread = sender !== HUMAN, daysAgo = 0}) {
    const m = {id: nextMsgId++, type: 'stream', stream_id: stream, subject: topic, sender_id: sender, content, timestamp: Math.floor(Date.now() / 1000 - daysAgo * 86400), flags: unread ? [] : ['read']};
    messages.push(m);
    push({type: 'message', message: m, flags: m.flags});
    return m.id;
  }
  /** Sets or clears the read flag as another client would; the event reaches the page. */
  function setRead(ids, read = true) {
    const changed = ids.filter(id => { const m = byId(id); if (!m || read === m.flags.includes('read')) return false; m.flags = read ? [...m.flags, 'read'] : m.flags.filter(f => f !== 'read'); return true; });
    if (changed.length) push({type: 'update_message_flags', op: read ? 'add' : 'remove', flag: 'read', messages: changed, all: false, ...(read ? {} : {message_details: Object.fromEntries(changed.map(id => [id, {type: 'stream', stream_id: byId(id).stream_id, topic: byId(id).subject}]))})});
  }
  const edit = (id, content) => { byId(id).content = content; push({type: 'update_message', message_id: id, content}); };
  const remove = id => { messages.splice(messages.indexOf(byId(id)), 1); push({type: 'delete_message', message_id: id}); };

  function select(narrow = [], {anchor = 'newest', num_before = 0, num_after = 0, include_anchor = true} = {}) {
    const list = messages.filter(m => narrow.every(({operator, operand}) =>
      operator === 'stream' ? m.stream_id === Number(operand) : operator === 'topic' ? m.subject === operand : operator === 'sender' ? m.sender_id === Number(operand) : operator === 'is' && operand === 'unread' ? !m.flags.includes('read') : true));
    if (anchor === 'newest') return list.slice(-num_before);
    const a = Number(anchor);
    return [...(num_before > 0 ? list.filter(m => m.id < a).slice(-num_before) : []), ...list.filter(m => m.id === a && include_anchor), ...list.filter(m => m.id > a).slice(0, num_after)];
  }

  /** The relay's answer to a request message (`service/protocol.md`), posted as a message in the relay channel like the real service does. */
  const relayRequests = [];   // every request message the relay answered: {op, ...}
  function relayAnswer(req) {
    relayRequests.push(req);
    if (req.op === 'send' && req.items.length > maxSendParts) return;   // the real relay ignores a request that fails validation (seen with over 50 parts: no answer)
    const reply = fields => post({sender: RELAY_BOT, stream: RELAY, topic: 'result', content: JSON.stringify({voice: 1, op: 'result', id: req.id, timings: {queueMs: 1, workMs: 1}, ...fields}), unread: false});
    if (req.op === 'tts') {
      const durationMs = req.texts.length * ttsMsPerChunk;
      reply({texts: req.texts, offsetsMs: req.texts.map((_, i) => i * ttsMsPerChunk), durationMs, audioURL: audioUrl(durationMs), uri: `/user_uploads/fake/tts-${durationMs}.wav`});
    } else if (req.op === 'ping') reply({workers: {stt: 'up', tts: 'up'}, active: 0, uptimeS: 1, priorities: routing.priorities, closed: routing.closed, closedMore: routing.more});
    else if (req.op === 'send') reply({messageId: post({sender: HUMAN, topic: req.topic, content: req.items.map(i => i.text ?? '').join(' ').trim() || '(voice)', unread: false})});
    else if (req.op === 'keywords') { if (keywords) reply({keywords}); }
    else if (req.op === 'stt' && sttText === null) reply({error: 'the recognizer is down'});
    else if (req.op === 'stt') reply(req.noise ? {text: '', noise: true} : {text: typeof sttText === 'function' ? sttText(req) : sttText});
    else reply({});
  }

  const ok = body => ({status: 200, body: {result: 'success', msg: '', ...body}});
  const err = (status, code, msg, extra = {}) => ({status, body: {result: 'error', code, msg, ...extra}});
  function unreadMsgs() {
    const by = new Map();
    for (const x of messages) if (!x.flags.includes('read')) { const k = x.stream_id + '\0' + x.subject; if (!by.has(k)) by.set(k, {stream_id: x.stream_id, topic: x.subject, unread_message_ids: []}); by.get(k).unread_message_ids.push(x.id); }
    return {streams: [...by.values()], count: 0};   // no sender_ids, as in real Zulip
  }
  function longPoll(p) {
    if (!queues.has(p.queue_id)) return err(400, 'BAD_EVENT_QUEUE_ID', 'Bad event queue id: ' + p.queue_id);
    const ready = () => events.filter(e => e.id > p.last_event_id);
    if (ready().length || p.dont_block === true) return ok({events: ready()});
    return new Promise(resolve => {
      const timer = setTimeout(() => { pollers.delete(entry); resolve(ok({events: [{id: p.last_event_id, type: 'heartbeat'}]})); }, 4000);   // real Zulip sends a heartbeat after ~50 s
      if (stallNext && stallNext(p)) { stallNext = null; clearTimeout(timer); return; }
      const entry = {lastEventId: p.last_event_id, stall: () => clearTimeout(timer), resolve: () => { clearTimeout(timer); resolve(ok({events: ready()})); }, abort: () => { clearTimeout(timer); resolve({abort: true}); }};
      pollers.add(entry);
    });
  }

  let uploadSeq = 0, stallNext = null;
  let answerMs = 0;   // every answer takes this long (`setAnswerMs`), as on a phone
  const holds = [];   // {pred, after, gate}: `hold()`
  /** One API call from the page. `p` holds the decoded fields. A held call waits for its release: before it is handled (`after: false`), or handled now and answered on release (`after: true`: a stale answer). */
  async function handle(method, path, p) {
    if (answerMs && path !== 'events') await new Promise(res => setTimeout(res, answerMs));
    const h = holds.find(x => x.pred(method, path, p));
    if (h) return h.after ? (r => h.gate.then(() => r))(answer(method, path, p)) : h.gate.then(() => answer(method, path, p));
    return answer(method, path, p);
  }
  function answer(method, path, p) {
    if (path !== 'events') calls.push({at: Date.now(), method, path}); else polls.push({at: Date.now(), queue: p.queue_id});
    if (fault?.kind === 'down') return {abort: true};
    if (fault?.kind === 'limit') return err(429, 'RATE_LIMIT_HIT', 'API usage exceeded rate limit', {'retry-after': Math.max(1, Math.ceil((fault.until - Date.now()) / 1000))});
    const one = /^messages\/(\d+)$/.exec(path), topicsOf = /^users\/me\/(\d+)\/topics$/.exec(path);
    if (method === 'POST' && path === 'register') { const id = 'q' + ++queueSeq; queues.add(id); return ok({queue_id: id, last_event_id: nextEventId - 1, unread_msgs: unreadMsgs()}); }
    if (method === 'GET' && path === 'events') return longPoll(p);
    if (method === 'GET' && path === 'messages') {
      const list = select(p.narrow, p), all = select(p.narrow, {num_before: 1e9});
      return ok({messages: list, found_oldest: !list.length || list[0].id === all[0].id, found_anchor: true, found_newest: true});
    }
    if (method === 'GET' && one) return byId(Number(one[1])) ? ok({message: byId(Number(one[1]))}) : err(404, 'BAD_REQUEST', 'No such message');
    if (method === 'POST' && path === 'messages') {
      if (String(p.content ?? '').length > 10000) return {status: 400, body: {result: 'error', msg: 'Message length exceeds maximum', code: 'BAD_REQUEST'}};   // Zulip's limit
      const toRelay = Number(p.to) === RELAY;
      const id = post({sender: HUMAN, stream: Number(p.to), topic: p.topic, content: p.content, unread: !toRelay && p.read_by_sender !== 'true'});
      if (toRelay) { const req = JSON.parse(p.content); if (holding && (typeof holding !== 'function' || holding(req))) held.push(req); else setTimeout(() => relayAnswer(req), 10); }
      return ok({id});
    }
    if (method === 'POST' && path === 'messages/flags') { setRead(p.messages, p.op === 'add'); return ok({messages: p.messages}); }
    if (method === 'POST' && path === 'messages/flags/narrow') { const ids = select(p.narrow, p).map(x => x.id); setRead(ids, p.op === 'add'); return ok({processed_count: ids.length, updated_count: ids.length, first_processed_id: ids[0] ?? null, last_processed_id: ids.at(-1) ?? null, found_oldest: true, found_newest: true}); }
    if (method === 'GET' && path === 'users/me') return ok({user_id: HUMAN, is_bot: false, email: 'human@test'});
    if (method === 'GET' && path === 'users/me/subscriptions') {
      const off = {push_notifications: false, desktop_notifications: false, audible_notifications: false, email_notifications: false, wildcard_mentions_notify: false};
      return ok({subscriptions: [{stream_id: AMH, name: 'AMH', is_muted: false}, {stream_id: RELAY, name: 'voice-relay', is_muted: true, ...off}, {stream_id: IDS.URGENT, name: 'urgent', is_muted: false}]});
    }
    if (method === 'GET' && topicsOf) { const newest = new Map(); for (const x of messages) if (x.stream_id === Number(topicsOf[1])) newest.set(x.subject, x.id); return ok({topics: [...newest].map(([name, max_id]) => ({name, max_id}))}); }
    if (method === 'POST' && (path === 'user_topics' || path === 'users/me/subscriptions/properties')) return ok({});
    const clip = /^user_uploads\/fake\/tts-(\d+)\.wav$/.exec(path);   // a new link to a clip: links live `linkMs`, about a minute on the real server
    if (method === 'GET' && clip) return ok({url: new URL(audioUrl(Number(clip[1])), origin).href});
    if (method === 'POST' && path === 'user_uploads') return ok({uri: `/user_uploads/fake/${++uploadSeq}/upload.bin`});
    return err(404, 'BAD_REQUEST', `fake zulip: unhandled ${method} ${path}`);
  }

  /** Injects a fault until `clearFault()` (or `ms`): `down` (requests fail at once, polls in flight are cut) or `limit` (429 with Retry-After). */
  function setFault(kind, ms) {
    clearTimeout(faultTimer);
    fault = {kind, until: Date.now() + (ms ?? 0)};
    if (kind === 'down') for (const p of [...pollers]) { pollers.delete(p); p.abort(); }
    if (ms !== undefined) faultTimer = setTimeout(() => { fault = null; }, ms);
  }
  const clearFault = () => { clearTimeout(faultTimer); fault = null; };

  /** Runs a recorded sequence `[{at: ms, do: 'post'|'read'|'fault'|'clear'|'edit'|'delete', ...args}]`, e.g. written from a debug-log session. Resolves after the last step. */
  async function replay(steps) {
    const start = Date.now();
    for (const s of [...steps].sort((a, b) => a.at - b.at)) {
      await new Promise(r => setTimeout(r, Math.max(0, s.at - (Date.now() - start))));
      if (s.do === 'post') post(s); else if (s.do === 'read') setRead(s.ids, s.read ?? true); else if (s.do === 'fault') setFault(s.kind, s.ms);
      else if (s.do === 'clear') clearFault(); else if (s.do === 'edit') edit(s.id, s.content); else if (s.do === 'delete') remove(s.id);
      else throw Error('replay: unknown step ' + JSON.stringify(s));
    }
  }

  return {
    relayRequests,
    /** Holds the calls `pred(method, path, params)` picks until the returned `release()`; see `handle`. */
    hold(pred, {after = false} = {}) { let release; const h = {pred, after, gate: new Promise(r => { release = r; })}; holds.push(h); return () => { holds.splice(holds.indexOf(h), 1); release(); }; },
    handle, post, setRead, edit, remove, setFault, clearFault, replay, messages, calls, polls,
    /** While held, the relay answers no request (a slow or dead relay); `holdRelay(req => bool)` holds only the requests it picks; `holdRelay(false)` delivers the kept answers. */
    setStt: text => { sttText = text; },
    /** The relay's own speech for message `messageId`, made without a request (`proactive`): chunks `texts` from `firstIdx` on. */
    postPrepared: (messageId, texts, firstIdx = 0) => post({sender: RELAY_BOT, stream: RELAY, topic: 'tts', unread: false, content: JSON.stringify({voice: 1, op: 'result', id: `proactive_${messageId}_${nextMsgId}`, proactive: true, bundle: true, messageId, firstIdx, texts,
      offsetsMs: texts.map((_, i) => i * ttsMsPerChunk), durationMs: texts.length * ttsMsPerChunk, audioURL: audioUrl(texts.length * ttsMsPerChunk), uri: '/user_uploads/fake/prepared.wav', timings: {queueMs: 1, workMs: 1}})}),
    holdRelay: on => { holding = on; if (!on) for (const req of held.splice(0)) relayAnswer(req); },
    /** Where the clips are served (`serve`): a renewed link is resolved against Zulip's address by the page, so it must be whole. */
    setOrigin: url => { origin = url; },
    /** Every link to a clip given so far is dead (the real server's live about a minute); a new one can be asked for. */
    expireLinks: () => { deadLinks.set(links, minted); },
    expireQueue: () => { queues.clear(); },
    /** The polls open now never answer (the network dropped them without a word); later ones work. */
    /** The open polls never answer any more; returns how many there were. */
    stallPolls: () => { const n = pollers.size; for (const p of pollers) p.stall(); pollers.clear(); return n; },
    /** The next poll for which `pred` is true, once its events are up to date, never answers. */
    stallPollWhen: pred => { stallNext = pred; },
    setAnswerMs: ms => { answerMs = ms; },
    /** Closed threads told in further messages: `lists` of names, one message each. */
    setClosedMore: lists => { routing.more = lists.map(names => post({sender: RELAY_BOT, stream: RELAY, topic: 'amh-state', content: JSON.stringify({closed_more: names}), unread: false})); return routing.more; },
    setPriorities: (priorities, closed = []) => { routing.priorities = priorities; routing.closed = closed; },
    isRead: id => byId(id).flags.includes('read'),
    /** Greatest number of non-event calls started within any 60 s window. */
    maxCallsPerMinute: () => calls.reduce((best, c, i) => Math.max(best, calls.slice(i).filter(x => x.at - c.at < 60000).length), 0),
  };
}
