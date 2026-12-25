/**
 * The voice-control core (`../core/src/voice.rs`, WASM) behind one function: `step(tag, text, a, b, c, d)` -> the actions it returns.
 * Event tags and action fields are documented at `vs_step` in `../core/src/ffi.rs`. Text crosses as UTF-8 in the core's memory.
 */
const RS = '\x1e', US = '\x1f', GS = '\x1d';
const enc = new TextEncoder(), dec = new TextDecoder();

export const TAG = {config: 0, topics: 1, voiceOn: 2, dictating: 3, keyword: 4, onset: 5, partial: 6, final: 7, failed: 8, chunkStarted: 9, chunkEnded: 10, message: 11, thread: 12, tap: 13, timer: 14, soundDone: 15, urgent: 16, segment: 17, threads: 18, logDone: 19, cue: 20, waiting: 21, announce: 22, clipEnd: 23, deleted: 26, loading: 27, connection: 28, queueEnd: 29, here: 30, joined: 31};
export const CONN = {live: 0, retrying: 1, offline: 2};
export const KW = {ATTENTION: 0, POTATO: 1, TORNADO: 2, TOMATO: 3};
export const TIMERS = ['empty', 'end', 'command', 'choice', 'verify', 'pulse', 'play_ack', 'replace', 'loading'];   // by id (`timer_of` in ffi.rs); the shell runs any id it is given
export const STATE = {session: 1, command: 2, suspended: 4, choice: 8, held: 16, sound: 32, replacing: 64, tail: 128};

/** A prompt as `{key, args}` from its wire form `key GS arg GS arg ...`. */
const prompt = field => { const [key, ...args] = field.split(GS); return key === 'many' ? {key, args: args.join(GS).split('\x1c').map(prompt)} : {key, args}; };

/** The actions in the core's wire form (`vs_step`) as `[{kind, ...}]`. */
function parse(out) {
  return out.split(RS).map(rec => {
      const f = rec.split(US);
      switch (f[0]) {
        case 'sound': return {kind: 'sound', id: Number(f[1]), earcon: f[2] === 'earcon' ? f[3] : null, say: f[2] === 'say' ? prompt(f[3]) : null, announce: f[2] === 'announce' ? f[3] : null, waiting: f[2] === 'waiting', urgent: f[2] === 'urgent' ? {topic: f[3], speak: f[4] === '1'} : null};
        case 'send': return {kind: 'send', text: f[1], thread: f[2] ?? ''};   // the thread the reply goes to (empty: the one shown)
        case 'draft': case 'heard': case 'switch': case 'switch_next': case 'log': return {kind: f[0], text: f[1]};
        case 'navigate': return {kind: 'navigate', nav: {dir: Number(f[1]), count: Number(f[2]), whole: f[3] === '1', unread: f[4] === '1', restart: f[5] === '1', end: f[6] === '1'}};
        case 'warm': return {kind: 'warm', names: f.slice(1)};
        case 'read_from': return {kind: 'read_from', id: Number(f[1]), chunk: Number(f[2])};
        case 'notify': return {kind: 'notify', prompt: prompt(f[1])};
        case 'start_timer': return {kind: 'start_timer', timer: Number(f[1]), ms: Number(f[2])};
        case 'cancel_timer': return {kind: 'cancel_timer', timer: Number(f[1])};
        case 'capture_from': return {kind: 'capture_from', ms: Number(f[1])};
        default: return {kind: f[0]};
      }
    });
}

export function createVoiceCore(core) {
  const h = core.vs_new();
  return {
    /** Feeds one event; returns the actions `[{kind, ...}]` in order. */
    step(tag, text = '', a = 0, b = 0, c = 0, d = 0, now = Date.now()) {
      const bytes = enc.encode(text);
      let ptr = 0;
      if (bytes.length) { ptr = core.vs_alloc(bytes.length); new Uint8Array(core.memory.buffer, ptr, bytes.length).set(bytes); }
      const n = core.vs_step(h, tag, ptr, bytes.length, a, b, c, d, now);
      if (bytes.length) core.vs_free(ptr, bytes.length);
      if (!n) return [];
      return parse(dec.decode(new Uint8Array(core.memory.buffer, core.vs_out(), n)));
    },
    /** The core's whole state as text, for the next build of the page (a live swap). */
    save() { const n = core.vs_save(h); return dec.decode(new Uint8Array(core.memory.buffer, core.vs_out(), n)); },
    /** Replaces the core's state by a `save` of any build; returns the actions to carry out (timers to start again), or null when the snapshot was refused (this core is unchanged). */
    load(text, now = Date.now()) {
      const bytes = enc.encode(text), ptr = core.vs_alloc(bytes.length);
      new Uint8Array(core.memory.buffer, ptr, bytes.length).set(bytes);
      const n = core.vs_load(h, ptr, bytes.length, now);
      core.vs_free(ptr, bytes.length);
      return n ? (n > 1 ? parse(dec.decode(new Uint8Array(core.memory.buffer, core.vs_out(), n - 1))) : []) : null;
    },
    /** Bits of `STATE`. */
    state: () => core.vs_state(h),
    /** The thread list in the core's order (after a `threads` event), names. */
    threads() { const n = core.vs_threads(h); return n ? dec.decode(new Uint8Array(core.memory.buffer, core.vs_out(), n)).split('\n') : []; },
    /** The id below which a thread's newest message makes it old (`../core/src/retire.rs`). `timeOf(id)`: when message `id` was sent, in seconds, or null; an error ends the search. */
    async retireBefore(ids, timeOf, nowS = Date.now() / 1000) {
      let text = ids.map(i => `I\t${i}`).join('\n');
      for (;;) {
        const bytes = enc.encode(text), ptr = core.vs_alloc(bytes.length);
        new Uint8Array(core.memory.buffer, ptr, bytes.length).set(bytes);
        const n = core.vs_retire(ptr, bytes.length, nowS);
        core.vs_free(ptr, bytes.length);
        const [what, id] = dec.decode(new Uint8Array(core.memory.buffer, core.vs_out(), n)).split('\t');
        if (what === 'B') return Number(id);
        text += `\nT\t${id}\t${await timeOf(Number(id)) ?? 'x'}`;
      }
    },
    /** Where opening `name` really goes (an urgent-channel thread redirects to the agent's thread), or null. */
    redirect(name) {
      const bytes = enc.encode(name), ptr = core.vs_alloc(bytes.length);
      new Uint8Array(core.memory.buffer, ptr, bytes.length).set(bytes);
      const n = core.vs_redirect(h, ptr, bytes.length);
      core.vs_free(ptr, bytes.length);
      return n ? dec.decode(new Uint8Array(core.memory.buffer, core.vs_out(), n)) : null;
    },
  };
}

/** The outgoing queue (`../core/src/send.rs`): `step(tag, fields, a, b)` -> `[{kind, id, ...}]`. Tags and actions are documented there. */
export function createSender(core) {
  const h = core.snd_new();
  return (tag, fields = [], a = 0, b = 0, now = Date.now()) => {
    const bytes = enc.encode(fields.join(US));
    let ptr = 0;
    if (bytes.length) { ptr = core.vs_alloc(bytes.length); new Uint8Array(core.memory.buffer, ptr, bytes.length).set(bytes); }
    const n = core.snd_step(h, tag, ptr, bytes.length, a, b, now);
    if (bytes.length) core.vs_free(ptr, bytes.length);
    if (!n) return [];
    return dec.decode(new Uint8Array(core.memory.buffer, core.snd_out(), n)).split(RS).map(rec => { const [kind, ...f] = rec.split(US); return {kind, f}; });
  };
}

/** Runs `fn(ptr, len)` on `text` copied into the core's memory. */
function withText(core, text, fn) {
  const bytes = enc.encode(text);
  const ptr = core.vs_alloc(bytes.length || 1);
  try { new Uint8Array(core.memory.buffer, ptr, bytes.length).set(bytes); return fn(ptr, bytes.length); } finally { core.vs_free(ptr, bytes.length || 1); }
}
const readOut = (core, out, n) => dec.decode(new Uint8Array(core.memory.buffer, out(), n));

/** Which message plays next (`../core/src/plan.rs`): `msgs` is `[{id, mine, read, chunks}]` of the thread shown. */
export function createPlan(core) {
  const run = (head, msgs) => withText(core, [head, ...msgs.map(m => `${m.id} ${m.mine ? 1 : 0} ${m.read ? 1 : 0} ${m.chunks}`)].join('\n'), (p, n) => readOut(core, core.plan_out, core.plan_step(p, n)));
  const at = a => a ? `${a.msgId} ${a.idx}` : '- -', num = x => x ?? '-';
  const pairs = (text, tag = '') => text.split('\n').filter(l => l.startsWith(tag) && /\d$/.test(l)).map(l => l.slice(tag.length).split(' ').map(Number)).map(([msgId, idx]) => ({msgId, idx}));
  return {
    /** The queue starting at chunk `idx` of message `id`: `[{msgId, idx}]`, one per message, the first from `idx`. */
    queue: (msgs, id, idx = 0, unreadOnly = false) => pairs(run(`Q ${id} ${idx} ${unreadOnly ? 1 : 0}`, msgs)),
    /** What autoplay does idle: `{queue, markHand, markHeard, clearPos, resumed}`. `pos`, `wm`: `{msgId, idx}` or null. */
    autoplay(msgs, pos, posHere, posRead, wm) {
      const out = run(`A ${at(pos)} ${posHere ? 1 : 0} ${posRead ? 1 : 0} ${at(wm)}`, msgs), line = tag => (out.split('\n').find(l => l.startsWith(tag + ' ')) ?? '').slice(2).split(' ').filter(Boolean).map(Number);
      return {queue: pairs(out, 'Q '), markHand: line('H'), markHeard: line('D'), clearPos: /^C$/m.test(out), resumed: /^R$/m.test(out)};
    },
    /** A skip: `{kind: 'to', msgId, idx} | 'end' | 'noEarlier' | 'nothing'`. */
    jump(msgs, {whole = false, dir = 1, playedMs = 0, from = null, burst = false, noRestart = false, heard = null, anchor = null}) {
      const out = run(`J ${whole ? 1 : 0} ${dir} ${Math.round(playedMs)} ${at(from)} ${burst ? 1 : 0} ${noRestart ? 1 : 0} ${at(heard)} ${num(anchor)}`, msgs), f = out.split(' ');
      return f[0] === 'To' ? {kind: 'to', msgId: +f[1], idx: +f[2]} : {kind: {End: 'end', NoEarlier: 'noEarlier'}[f[0]] ?? 'nothing'};
    },
  };
}

/** The core's saved lines (`nav_step` `W`) from what a build before it stored: `voice2-pos`, `voice2-last` (`{topic, msgId, idx}`), `voice2-wm:<topic>` (`{msgId, idx}` by topic). */
export function navFromLegacy(pos, last, wmByTopic = {}) {
  const esc = k => k.replace(/[% \t\r\n]/g, c => '%' + c.charCodeAt(0).toString(16).toUpperCase().padStart(2, '0')) || '%';
  const at = p => p && Number.isFinite(p.msgId) ? `${p.msgId} ${p.idx ?? 0}` : '- -';
  const topics = new Set([pos?.topic, last?.topic, ...Object.keys(wmByTopic)].filter(Boolean));
  return [...topics].map(t => { const p = pos?.topic === t ? pos : null; return `${esc(t)} ${at(p)} 0 ${at(p)} ${at(last?.topic === t ? last : null)} ${at(wmByTopic[t])}\n`; }).join('');
}

/**
 * Playback position and next target (`../core/src/nav.rs`): the core keeps where listening stopped in each thread (the resume chunk and ms, the chunk heard last,
 * the forward-only watermark, a skip burst); the app reports what the audio does and asks what to play. `key` is the thread.
 * Answers: `{play: {seekMs, queue: [{msgId, idx}]}, target: {msgId, idx, ms}, end, noEarlier, nothing, hand: ids, heard: ids, persist: text|null}`.
 */
export function createNav(core, now = () => performance.now()) {
  const h = core.nav_new();
  const run = (head, key = '', body = null) => withText(core, [head, key, ...(body === null ? [] : [body])].join('\n'), (p, n) => readOut(core, core.nav_out, core.nav_step(h, p, n, now())));
  const parse = text => {
    const o = {play: null, target: null, end: false, noEarlier: false, nothing: false, hand: [], heard: [], persist: null};
    const lines = text.split('\n');
    for (let i = 0; i < lines.length; i++) {
      const f = lines[i].split(' ');
      if (f[0] === 'Play') { o.play = {seekMs: +f[1], queue: []}; while (/^\d+ \d+$/.test(lines[i + 1] ?? '')) { const [msgId, idx] = lines[++i].split(' ').map(Number); o.play.queue.push({msgId, idx}); } }
      else if (f[0] === 'Target') o.target = {msgId: +f[1], idx: +f[2], ms: +f[3]};
      else if (f[0] === 'End') o.end = true;
      else if (f[0] === 'NoEarlier') o.noEarlier = true;
      else if (f[0] === 'Nothing') o.nothing = true;
      else if (f[0] === 'Hand' || f[0] === 'Heard') o[f[0].toLowerCase()] = f.slice(1).map(Number);
      else if (f[0] === 'Persist') { o.persist = lines.slice(i + 1).join('\n'); break; }
    }
    return o;
  };
  return {
    /** The thread's messages: `[{id, mine, read, chunks}]`. */
    msgs: (key, msgs) => run('M', key, msgs.map(m => `${m.id} ${m.mine ? 1 : 0} ${m.read ? 1 : 0} ${m.chunks}`).join('\n')),
    /** An event: `S id idx` started, `P ms`, `Z` paused, `X` moved, `E id idx` heard to its end, `Q` ran out, `H` stopped, `D id` deleted. */
    event: (key, head) => parse(run(head, key)),
    /** A request: `F id idx`, `N whole dir count restart anchor defer`, `L`, `G`, `U`, `A`, `C`. */
    ask: (key, head) => parse(run(head, key)),
    /** The chunk a reading of `key` was cut off in, its message unread (`{msgId, idx}` or null); changes nothing. */
    cut: key => { const m = /^Cut (\d+) (\d+)/.exec(run('I', key)); return m ? {msgId: +m[1], idx: +m[2]} : null; },
    dump: () => parse(run('W')).persist ?? '',
    restore: blob => { if (blob) run('R', '', blob); },
  };
}

/** The read state (`../core/src/read.rs`: which ids are read and when the flag request goes out, one owner). Tags are documented at `rs_step` in `../core/src/ffi.rs`.
 * `step(tag, {id, thread, read, at, text, ids, ok})` -> `{read, send, wakeMs, persist, anchor}`. */
export const READ = {known: 0, arrived: 1, deleted: 2, heard: 3, past: 4, hand: 5, sent: 6, remote: 7, unmarked: 8, own: 9, catchUp: 10, started: 11, tick: 12, flush: 13, answered: 14, forget: 15, restore: 16, vanished: 17};
export function createReadState(core) {
  const h = core.rs_new();
  const nums = t => t.split(' ').filter(Boolean).map(Number);
  return {
    step(tag, {id = 0, thread = 0, read = false, at = 0, text = '', ids = null, ok = false} = {}) {
      const n = withText(core, ids ? ids.join(' ') : text, (p, len) => core.rs_step(h, tag, p, len, id, thread, (read || ok) ? 1 : 0, at, Date.now()));
      const [r, send, wake, persist, anchor] = readOut(core, core.rs_out, n).split('\n');
      return {read: nums(r), send: nums(send), wakeMs: wake === '-' ? null : Number(wake), persist: nums(persist), anchor: anchor === '-' ? null : Number(anchor)};
    },
    ours: id => core.rs_ours(h, id, Date.now()) === 1,
    /** What a reload of a thread means (`reads::reload`): `prev` the ids had (null: first view), `got` the fetched ids, `from` the oldest id covered (null: only newer ones fetched). */
    reload(prev, got, from) {
      const n = withText(core, `${prev ? prev.join(' ') : '-'}\n${got.join(' ')}\n${from ?? '-'}`, (p, len) => core.rs_reload(p, len));
      const [vanished = '', arrived = ''] = readOut(core, core.rs_out, n).split('\n');
      return {vanished: nums(vanished), arrived: nums(arrived)};
    },
  };
}

/** The play/pause tap machine (`../core/src/tap.rs`): the human's hold, the play tap's override, what a tap or the connection coming back does. Tags and codes: `tap_step` in `../core/src/ffi.rs`. */
export const TAP = {tap: 0, feed: 1, mediaPause: 2, mediaPlay: 3, hold: 4, started: 5, inputOpen: 6, reconnected: 7, restore: 8};
export const TAP_ACT = ['nothing', 'heldByInput', 'pause', 'resume', 'resumeGated', 'retry', 'playThread', 'playTapped', 'seek', 'sayLoading', 'sayWaitConn', 'sayStillLoading'];
const TAP_STATUS = {idle: 0, loading: 1, playing: 2, paused: 3, error: 4, blocked: 5};
export function createTap(core) {
  const h = core.tap_new();
  return {
    /** `seen`: {status, inputOpen, online, browserOnline, pausedAcrossSwap, onSentence, sentenceIsNow, onMessage, on} -> the act's name. */
    step(tag, seen = {}) {
      const bits = ['inputOpen', 'online', 'browserOnline', 'pausedAcrossSwap', 'onSentence', 'sentenceIsNow', 'onMessage', 'on'].reduce((b, k, i) => b | (seen[k] ? 1 << i : 0), 0);
      return TAP_ACT[core.tap_step(h, tag, TAP_STATUS[seen.status] ?? 0, bits, Date.now())];
    },
    hold: () => core.tap_hold(h) === 1,
    force: () => core.tap_force(h) === 1,
  };
}

/** Numbers of playback (`../core/src/pace.rs`). */
export const pace = core => ({
  /** How many of the chunks with these text lengths go into one request; `mode`: 0 service, 1 tight budget, 2 local, 3 local for the chunk played now. */
  batch: (lens, mode) => withText(core, lens.join(' '), (p, n) => core.pace_batch(p, n, mode)),
  heardDone: (pausedMs, startMs, endMs) => core.pace_heard_done(pausedMs, startMs, endMs) === 1,
  resumeSeek: (seekMs, pausedMs, endMs) => core.pace_resume_seek(seekMs, pausedMs, endMs),
  /** Of a batch of `total` chunks, how many go in the first request; `cold`: nothing plays and the human waits for the first (it goes alone, the rest right behind). */
  first: (total, cold) => core.pace_first(total, cold ? 1 : 0),
  /** Where a chunk's audio comes from: `seen` {serviceFits, serviceLoaded, localFits, localLoaded, localEngine, inFlight} -> 'service' | 'local' | 'join' | 'request'. */
  source: seen => ['service', 'local', 'join', 'request'][core.pace_source(SOURCE_BITS.reduce((b, k, i) => b | (seen[k] ? 1 << i : 0), 0))],
  /** What to load ahead: `keys[i]` names the bundle of the i-th chunk from the playing one on (0: none); the positions to load. */
  warm: keys => positions(core, core.pace_warm, keys),
  /** What to ask for ahead (same `keys`): the first `ahead` chunks outside the playing bundle. */
  askAhead: keys => positions(core, core.pace_ahead, keys),
  /** How long the audio element may load with `remainingMs` of the load budget left (a floor: audio that only missed the deadline is not thrown away). */
  audioLoadMs: remainingMs => Math.max(remainingMs, core.pace_const(5)),
  /** A chunk boundary: the clock at `posMs` in a chunk ending at `endMs`; `nextStartMs`: where the next chunk starts in the same audio (NaN: elsewhere). 0 not yet, 1 plays on into it, 2 crossed with the next elsewhere. */
  boundary: (posMs, endMs, nextStartMs) => core.pace_boundary(posMs, endMs, nextStartMs),
  /** A start of the chunk `seekMs..endMs` on audio playing at `curMs`: true when it plays on from there (already inside the chunk). */
  keep: (curMs, seekMs, endMs) => core.pace_keep(curMs, seekMs, endMs) === 1,
  /** Whether audio at `curMs` must be moved to `targetMs`. */
  mustSeek: (curMs, targetMs) => core.pace_must_seek(curMs, targetMs) === 1,
  /** Ms before chunks may be warmed ahead (0: now): `{onDemand, makingPrompt, promptPlaying, offline}`. */
  warmWait: b => core.pace_warm_wait(['onDemand', 'makingPrompt', 'promptPlaying', 'offline'].reduce((x, k, i) => x | (b[k] ? 1 << i : 0), 0)),
  ahead: core.pace_const(0), warmChunks: core.pace_const(1), warmKeep: core.pace_const(2), warmAhead: core.pace_const(3), loadTimeoutMs: core.pace_const(4),
});
const positions = (core, fn, keys) => { const n = withText(core, keys.join(' '), (p, len) => fn(p, len)); const t = readOut(core, core.pace_out, n); return t ? t.split(' ').map(Number) : []; };
const SOURCE_BITS = ['serviceFits', 'serviceLoaded', 'localFits', 'localLoaded', 'localEngine', 'inFlight'];
/** Playback and dictation policy (`../core/src/app.rs`). */
const GATE_BITS = ['userHold', 'sessionOpen', 'speaking', 'dictating', 'saying', 'tapForce', 'midMessage', 'replacing', 'autoplay', 'hasThread', 'idle', 'paused', 'pausedAcrossSwap'];
export const appPolicy = core => {
  const gate = (kind, c) => core.app_gate(kind, GATE_BITS.reduce((b, k, i) => b | (c[k] ? 1 << i : 0), 0), c.micQuietMs ?? 0, c.soundLeftMs ?? 0);
  return {
    mayPlay: c => gate(0, c) === 1,
    /** `-1` not now, `0` go, else look again after that many ms. */
    resumeGate: c => gate(1, c), autoplayGate: c => gate(2, c),
    holdOver: c => gate(3, c) === 1,
    /** `parts`: `[{state: 'pending' | 'done' | 'failed', text}]`. */
    draft: (base, parts) => withText(core, [base, ...parts.map(p => CLIP[p.state] + (p.text ?? ''))].join(US), (p, n) => readOut(core, core.app_out, core.dict_draft(p, n))),
    /** `null` to wait, else `{offerRetry, send, then: 'nothing' | 'resume' | 'autoplay'}`. */
    finish: (parts, {stopping, sendAfter, draftHasText, wasPlaying}) => {
      const r = withText(core, parts.map(p => CLIP[p.state]).join(''), (p, n) => core.dict_finish(p, n, (stopping ? 1 : 0) | (sendAfter ? 2 : 0) | (draftHasText ? 4 : 0) | (wasPlaying ? 8 : 0)));
      return r === 0 ? null : {offerRetry: !!(r & 2), send: !!(r & 4), then: THEN[r >> 3]};
    },
    /** A new agent message in the thread shown (`app_arrival`): 'nothing' | 'heard' | 'later' | 'banner' | 'append' | 'start'. */
    arrival: c => ARRIVAL[core.app_arrival(ARRIVAL_BITS.reduce((b, k, i) => b | (c[k] ? 1 << i : 0), 0))],
    /** A start-word clip with or without an on-device keyword: 'upload' | 'check' | 'drop' (`app_start_clip`). */
    startClip: ({noHit, waiting, emptyGrace, peak = 0}, speechMs, checksLastMin) => ['upload', 'check', 'drop'][core.app_start_clip((noHit ? 1 : 0) | (waiting ? 2 : 0) | (emptyGrace ? 4 : 0), speechMs, checksLastMin, peak)],
    sendNow: (hasContent, wasPlaying) => THEN[core.dict_send_now(hasContent ? 1 : 0, wasPlaying ? 1 : 0)],
    /** ms to wait before the next transcription try after `failed` failures (1, 2, ...); null: give up. */
    clipRetryMs: failed => { const ms = core.dict_retry_ms(failed); return ms < 0 ? null : ms; },
  };
};
const CLIP = {pending: '0', done: '1', failed: '2'}, THEN = ['nothing', 'resume', 'autoplay'];
const ARRIVAL_BITS = ['hasItems', 'speaking', 'blocked', 'autoplay', 'hereRunning', 'otherManual', 'unlocked'], ARRIVAL = ['nothing', 'heard', 'later', 'banner', 'append', 'start'];

/** `[switch: TASK]` lines in agent messages (`../core/src/directive.rs`): when one fires and which ids already acted. Each call returns `{switch: {to, id} | null, persist: ids | null}`. */
export function createDirectives(core) {
  const h = core.dir_new();
  const run = (tag, id = 0, text = '', bits = 0) => {
    const [first, second] = withText(core, text, (p, n) => readOut(core, core.dir_out, core.dir_step(h, tag, id, p, n, bits))).split('\n');
    const tab = first.indexOf('\t');
    return {switch: tab < 0 ? null : {id: Number(first.slice(0, tab)), to: first.slice(tab + 1)}, persist: second === '-' || second === undefined ? null : second.split(' ').filter(Boolean).map(Number)};
  };
  return {
    arrived: (id, to, {items, read, idle}) => run(0, id, to ?? '', (items ? 1 : 0) | (read ? 2 : 0) | (idle ? 4 : 0)),
    ended: (id, to, wasUnread) => run(1, id, to ?? '', wasUnread ? 1 : 0),
    idle: read => run(2, 0, '', read ? 1 : 0),
    switched: () => run(3),
    restore: ids => run(4, 0, ids.join(' ')),
    /** the message a pending directive waits for, or null */
    waits: () => { const id = core.dir_waits(h); return id < 0 ? null : id; },
  };
}
