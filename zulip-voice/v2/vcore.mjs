/**
 * The voice-control core (`../core/src/voice.rs`, WASM) behind one function: `step(tag, text, a, b, c, d)` -> the actions it returns.
 * Event tags and action fields are documented at `vs_step` in `../core/src/ffi.rs`. Text crosses as UTF-8 in the core's memory.
 */
const RS = '\x1e', US = '\x1f', GS = '\x1d';
const enc = new TextEncoder(), dec = new TextDecoder();

export const TAG = {config: 0, topics: 1, voiceOn: 2, dictating: 3, keyword: 4, onset: 5, partial: 6, final: 7, failed: 8, chunkStarted: 9, chunkEnded: 10, message: 11, thread: 12, tap: 13, timer: 14, soundDone: 15, urgent: 16, segment: 17, threads: 18, logDone: 19, cue: 20, waiting: 21, announce: 22, clipEnd: 23, deleted: 26};
export const KW = {ATTENTION: 0, POTATO: 1, TORNADO: 2, TOMATO: 3};
export const TIMERS = ['empty', 'end', 'command', 'choice', 'verify', 'pulse'];
export const STATE = {session: 1, command: 2, suspended: 4, choice: 8, held: 16, sound: 32, replacing: 64};

/** A prompt as `{key, args}` from its wire form `key GS arg GS arg ...`. */
const prompt = field => { const [key, ...args] = field.split(GS); return key === 'many' ? {key, args: args.join(GS).split('\x1c').map(prompt)} : {key, args}; };

/** The actions in the core's wire form (`vs_step`) as `[{kind, ...}]`. */
function parse(out) {
  return out.split(RS).map(rec => {
      const f = rec.split(US);
      switch (f[0]) {
        case 'sound': return {kind: 'sound', id: Number(f[1]), earcon: f[2] === 'earcon' ? f[3] : null, say: f[2] === 'say' ? prompt(f[3]) : null, announce: f[2] === 'announce' ? f[3] : null, waiting: f[2] === 'waiting', urgent: f[2] === 'urgent' ? {topic: f[3], speak: f[4] === '1'} : null};
        case 'draft': case 'send': case 'switch': case 'switch_next': case 'log': return {kind: f[0], text: f[1]};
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

/** The mark-read policy (`../core/src/reads.rs`): `(tag, {id, thread, read, at, text})` -> the ids to flag read. Tags are documented at `rd_step` in `../core/src/ffi.rs`. */
export const READ = {known: 0, arrived: 1, deleted: 2, heard: 3, past: 4, hand: 5, sent: 6, remote: 7, unmarked: 8};
export function createReadPolicy(core) {
  const h = core.rd_new();
  return (tag, {id = 0, thread = 0, read = false, at = 0, text = ''} = {}) => {
    const bytes = enc.encode(text);
    let ptr = 0;
    if (bytes.length) { ptr = core.vs_alloc(bytes.length); new Uint8Array(core.memory.buffer, ptr, bytes.length).set(bytes); }
    const n = core.rd_step(h, tag, ptr, bytes.length, id, thread, read ? 1 : 0, at);
    if (bytes.length) core.vs_free(ptr, bytes.length);
    return n ? dec.decode(new Uint8Array(core.memory.buffer, core.rd_out(), n)).split(' ').map(Number) : [];
  };
}
