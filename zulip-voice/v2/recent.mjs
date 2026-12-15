/**
 * Recent voice (setting "Keep recent voice"): a rolling recording of the open microphone, so a sent log comes with the last few minutes of audio
 * and the human can hear what the app heard. 🧑 2026-12-15 "a rolling record, which drops older stuff. Do not take too much disk space ... at least five minutes."
 * The page records independent segments (a MediaRecorder restarted every SEGMENT_MS, each playable alone) while the microphone is open; how many
 * of the oldest to drop, and whether a log uploads them (not on cellular), are the core's (`../core/src/recent.rs`, `rc_*`). Segments live in memory only.
 */
export const SEGMENT_MS = 20000;
const BITS_PER_S = 24000;   // Opus speech: about 3 KB/s, so the core's 4 MiB budget holds about 20 minutes

/** The network as the core's `rc_upload` takes it: 0 unknown, 1 unmetered, 2 cellular, 3 data saver. */
export function netKind(connection = globalThis.navigator?.connection) {
  if (!connection) return 0;
  if (connection.saveData) return 3;
  if (connection.type === 'cellular') return 2;
  return ['wifi', 'ethernet'].includes(connection.type) ? 1 : 0;
}

/** `HHMMSS.mmmZ`: a segment's name, its UTC start, the same clock as the log's lines. */
export const segName = ms => new Date(ms).toISOString().slice(11, 23).replace(/:/g, '') + 'Z';

const pad = (n, w = 2) => String(n).padStart(w, '0');
const offset = ms => `+${Math.floor(ms / 60000)}:${pad(Math.floor(ms / 1000) % 60)}.${Math.floor(ms / 100) % 10}`;

/**
 * What was heard when: each log line (`{t, cat, msg}`) from the oldest kept segment on, with the segment holding it (`locate(t)`: index, or NaN) and
 * the offset into it, so a line points at the moment to play. Lines from the segment still recording say `(recording)`.
 */
export function timeline(lines, segs, locate) {
  if (!segs.length) return '';
  return lines.filter(l => l.t >= segs[0].start).map(l => {
    const i = locate(l.t);
    const where = Number.isNaN(i) ? '(gap)' : i >= segs.length ? '(recording)' : `${segs[i].name} ${offset(l.t - segs[i].start)}`;
    return `${new Date(l.t).toISOString().slice(11, 23)}  ${where.padEnd(26)} ${l.cat.padEnd(6)} ${l.msg}`;
  }).join('\n') + '\n';
}

/** A POSIX tar (ustar) of `[{name, bytes: Uint8Array}]`: one upload for all segments; the relay unpacks it with `tar -xf`. */
export function tar(files) {
  const enc = new TextEncoder(), parts = [];
  for (const {name, bytes} of files) {
    const h = new Uint8Array(512);
    const put = (s, at) => h.set(enc.encode(s), at);
    put(name.slice(0, 99), 0); put('0000600\0', 100); put('0000000\0', 108); put('0000000\0', 116);
    put(bytes.length.toString(8).padStart(11, '0') + '\0', 124); put(Math.floor(Date.now() / 1000).toString(8).padStart(11, '0') + '\0', 136);
    put('        ', 148); put('0', 156); put('ustar\0', 257); put('00', 263);
    put(h.reduce((a, b) => a + b, 0).toString(8).padStart(6, '0') + '\0 ', 148);
    parts.push(h, bytes, new Uint8Array((512 - bytes.length % 512) % 512));
  }
  parts.push(new Uint8Array(1024));
  return new Blob(parts, {type: 'application/x-tar'});
}

/**
 * The rolling recorder. `core`: the WASM exports; `stream()`: the open microphone stream or null; `enabled()`: the setting.
 * Returns `{tick, flush, segments, decide, bundle, locate, stop}`; `tick` runs every second (starts or ends recording as the microphone and setting change).
 */
export function createRecent({core, log, stream, enabled, now = Date.now, Recorder = globalThis.MediaRecorder}) {
  const h = core.rc_new(NaN, NaN);
  const segs = [];   // {start, end, name, blob, ext}, oldest first, as the core keeps them
  let rec = null, recStart = 0, recStream = null, closing = null;

  const mime = () => ['audio/webm;codecs=opus', 'audio/ogg;codecs=opus', 'audio/mp4'].find(m => Recorder?.isTypeSupported?.(m));
  function keep(start, end, blob, ext) {
    const drop = core.rc_add(h, start, end, blob.size);
    if (blob.size) segs.push({start, end, name: `${segName(start)}.${ext}`, blob, ext});
    if (drop) { segs.splice(0, drop); log('recent', `dropped ${drop} oldest segment(s); kept ${segs.length}, ${Math.round(core.rc_bytes(h) / 1024)} KB`); }
  }
  function begin(s) {
    const type = mime();
    if (!type) { log('recent', 'no MediaRecorder for audio here: recent voice is not recorded'); return; }
    const ext = type.includes('mp4') ? 'm4a' : type.includes('ogg') ? 'ogg' : 'webm';
    const r = new Recorder(s, {mimeType: type, audioBitsPerSecond: BITS_PER_S});
    const chunks = [], start = now();
    r.ondataavailable = e => { if (e.data?.size) chunks.push(e.data); };
    closing = null;
    const done = new Promise(resolve => { r.onstop = () => { keep(start, now(), new Blob(chunks, {type}), ext); resolve(); }; });
    r.done = done;
    try { r.start(); } catch (error) { log('recent', 'recorder failed: ' + error.message); return; }
    rec = r; recStart = start; recStream = s;
  }
  /** Ends the segment being recorded (it is kept); resolves once it is. */
  function end() {
    if (!rec) return closing ?? Promise.resolve();
    const r = rec;
    rec = null;
    closing = r.done;
    try { if (r.state !== 'inactive') r.stop(); } catch { /* already stopped */ }
    return closing;
  }
  function tick() {
    const s = enabled() ? stream() : null;
    if (rec && (!s || s !== recStream || !s.active || rec.state === 'inactive' || now() - recStart >= SEGMENT_MS)) end();
    if (!rec && s?.active) begin(s);
    if (!enabled() && segs.length) { segs.length = 0; core.rc_clear(h); log('recent', 'setting off: recent voice cleared'); }
  }
  const locate = t => core.rc_locate(h, t);
  return {
    tick,
    /** Ends the current segment so everything up to now is kept, then recording goes on at the next tick. */
    flush: end,
    segments: () => segs,
    locate,
    /** `rc_upload`: 0 upload, 1 setting off, 2 nothing recorded, 3 metered network. */
    decide: () => core.rc_upload(enabled() ? 1 : 0, segs.length, netKind()),
    /** The tar of every kept segment and `timeline.txt` (the log lines against the segments). */
    async bundle(lines) {
      const files = await Promise.all(segs.map(async s => ({name: s.name, bytes: new Uint8Array(await s.blob.arrayBuffer())})));
      files.push({name: 'timeline.txt', bytes: new TextEncoder().encode(timeline(lines, segs, locate))});
      return tar(files);
    },
    stop() { end(); },
  };
}
