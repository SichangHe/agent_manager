/**
 * Microphone capture cut into independent 16 kHz mono WAV clips at pauses in speech (or at `MAX_CLIP_S`).
 * Raw PCM through an AudioWorklet avoids MediaRecorder, whose chunks are not independently decodable and which is flaky on iOS.
 * Clips without speech are dropped.
 */
import {t} from './i18n.mjs';
const TARGET_HZ = 16000;
const MAX_CLIP_S = 10;
const PAUSE_MS = 700;
const REPLY_PAUSE_MS = 1100, REPLY_MAX_CLIP_S = 30;   // a spoken reply (voice control) is cut into fewer, longer clips: fewer uploads and transcriptions
// 🧑 2026-12-25 "Latency for switching agents is too high": a command clip waits REPLY_PAUSE_MS for more speech; its transcription starts after this much silence already, so the wait and the recognizer overlap
const COMMAND_EARLY_MS = 450;
const LISTEN_PAUSE_MS = 250;   // a start-word clip ends sooner: the command is one short word
// Input mode (a spoken reply) keeps ONE growing piece instead of cutting at every pause: the recognizer does better with long context.
// The wait after the end word is the time to transcribe the open piece (whole piece, re-sent each time), so the piece length is set by processing time: pieceSchedule(msPerAudioS) gives the longest piece that
// transcribes within PIECE_TARGET_MS (measured from the relay's stt work times; 0.1 s per second of speech measured 2026-11-26 gives 10 s), clamped to 6..20 s. The piece ends at the first pause after 80% of it (`pieceEnds`).
// Refreshes only keep the displayed text live and cost Zulip calls (about 3 per send): one per half piece, a pause also sends it after at least one such gap.
export const PIECE_TARGET_MS = 1000, PIECE_MIN_S = 6, PIECE_MAX_CAP_S = 20, PIECE_SILENCE_KEEP_MS = 1500, PIECE_PAUSE_MS = 700;
export function pieceSchedule(msPerAudioS = 100, tight = false) {
  const maxS = tight ? PIECE_MAX_CAP_S : Math.min(PIECE_MAX_CAP_S, Math.max(PIECE_MIN_S, Math.round(PIECE_TARGET_MS / Math.max(1, msPerAudioS))));   // 🧑 "grow pieces": when Zulip calls are scarce, pieces are the longest allowed and refreshed half as often
  return {maxS, softS: Math.round(maxS * 0.8), refreshMs: Math.max(5000, maxS * 500) * (tight ? 2 : 1)};
}
/** Whether the open piece ends now. Web log 2026-12-22 17:28, 23:21: with a slow recognizer (`maxS` 6) pieces were cut at 6016 ms mid-sentence, and the recognizer ends each piece
 * with a full stop ("closed when the post?" "Starts"). Only a pause ends a piece; speech without one is cut at the cap. */
/** Clips made by `resampleToWav` (a 46-byte header, then one byte per sample) as one recording. */
export async function joinWavs(blobs) {
  const bufs = await Promise.all(blobs.map(b => b.arrayBuffer())), size = bufs.reduce((n, b) => n + b.byteLength - 46, 0);
  const head = new DataView(bufs[0].slice(0, 46)); head.setUint32(4, 38 + size, true); head.setUint32(42, size, true);
  return new Blob([head, ...bufs.map(b => b.slice(46))], {type: 'audio/wav'});
}
export const pieceEnds = (sched, clipMs, silentMs) => clipMs >= PIECE_MAX_CAP_S * 1000 || (clipMs >= sched.softS * 1000 && silentMs >= PIECE_PAUSE_MS);
const MIN_SPEECH_MS = 250;
const PREROLL_MS = 300;
// 🧑 2026-12-03 (iPhone log 00:17: 1623 of 2396 near misses ended at a level of 0.004-0.008 with the noise floor at 0.000): iOS voice processing leaves speech this quiet, and a floor of 0.008 cut it off.
const MIN_LEVEL = 0.004;     // lowered from 0.012 and the margin from 3x to 2.5x: a false trigger is harmless now (the start word gates everything)
const NOISE_MARGIN = 2.5;
const BACKOFF_MARGIN = 5;   // after repeated empty results the room is noisy: only clearly louder speech may start a clip
const BARGE_MS = 180;
const EARLY_ONSET_MS = 60;   // speech this long restarts the keyword spotters (cheap; no clip)
const LISTEN_PREROLL_MS = 1200;
const ANSWER_PREROLL_MS = 6000, ANSWER_MIN_MS = 250;   // speech over the question "Which agent?"
const REPLY_PREROLL_MS = 2500;   // 🧑 2026-11-30 'switch back' heard as 'back': "potato, switch back" said straight through the chime; its first word was over 1.2 s before the clip began
export const EARCON_NOTE_S = 0.1;   // 🧑 2026-12-23 "notification sounds should be as fast as possible to not mask. Things I would say." (0.14 before; the same in nvim_zulip)
const BACKOFF_BARGE_MS = 300;
const REPLY_BARGE_MS = 100;        // while a spoken reply is open, a short word like "over" must still become a clip
const REPLY_MIN_SPEECH_MS = 100;

const WORKLET = `registerProcessor('cap', class extends AudioWorkletProcessor {
  constructor() { super(); this.buf = new Float32Array(2048); this.n = 0; }
  process(inputs) {
    const ch = inputs[0][0];
    if (!ch) return true;
    for (let i = 0; i < ch.length; i++) { this.buf[this.n++] = ch[i]; if (this.n === this.buf.length) { this.port.postMessage(this.buf.slice()); this.n = 0; } }
    return true;
  }
});`;

/** G.711 mu-law byte of a sample in [-1, 1]. */
function mulaw(x) {
  const sign = x < 0 ? 0x80 : 0;
  const magnitude = Math.min(32635, Math.round(Math.abs(x) * 32767)) + 132;
  let exponent = 7;
  for (let mask = 0x4000; (magnitude & mask) === 0 && exponent > 0; mask >>= 1) exponent--;
  return ~(sign | (exponent << 4) | ((magnitude >> (exponent + 3)) & 0x0f)) & 0xff;
}

/** Seconds of audio in a clip made by `resampleToWav`: a 46-byte header, then one mu-law byte per sample. */
export const clipSeconds = blob => (blob.size - 46) / TARGET_HZ;
export function resampleToWav(frames, fromHz) {
  const total = frames.reduce((n, f) => n + f.length, 0);
  const flat = new Float32Array(total);
  let at = 0;
  for (const f of frames) { flat.set(f, at); at += f.length; }
  const outLen = Math.floor(total * TARGET_HZ / fromHz);
  // 8-bit mu-law (WAVE format 7) halves the upload against 16-bit PCM; speech recognition is unaffected at 16 kHz.
  const view = new DataView(new ArrayBuffer(46 + outLen));
  const ascii = (o, str) => { for (let i = 0; i < str.length; i++) view.setUint8(o + i, str.charCodeAt(i)); };
  ascii(0, 'RIFF'); view.setUint32(4, 38 + outLen, true); ascii(8, 'WAVEfmt '); view.setUint32(16, 18, true);
  view.setUint16(20, 7, true); view.setUint16(22, 1, true); view.setUint32(24, TARGET_HZ, true); view.setUint32(28, TARGET_HZ, true);
  view.setUint16(32, 1, true); view.setUint16(34, 8, true); view.setUint16(36, 0, true); ascii(38, 'data'); view.setUint32(42, outLen, true);
  const ratio = fromHz / TARGET_HZ;
  // 🧑 2026-12-06 a quiet start word (level 0.008-0.011 on the phone) reached the server as 'Oh.': quiet clips are brought up to a level the recognizer is used to (at most 8x)
  let peak = 0; for (let i = 0; i < total; i++) { const a = Math.abs(flat[i]); if (a > peak) peak = a; }
  const gain = peak > 0 ? Math.min(8, Math.max(1, 0.3 / peak)) : 1;
  for (let i = 0; i < outLen; i++) {
    const from = Math.floor(i * ratio), to = Math.min(total, Math.max(from + 1, Math.floor((i + 1) * ratio)));
    let sum = 0;
    for (let j = from; j < to; j++) sum += flat[j];
    view.setUint8(46 + i, mulaw(Math.max(-1, Math.min(1, gain * sum / (to - from)))));
  }
  const blob = new Blob([view], {type: 'audio/wav'}); blob.peak = peak * gain;   // for the log
  return blob;
}

/** `start()` resolves to `{ok: true}` or `{ok: false, error}`. `onClip(blob, {ms})` per clip, `onLevel(0..1)` ~23 times a second. */
export const EARCON_NOTES = {disconnected: [[880, 220]], ready: [880, 1320], done: [1320, 880], cancel: [1319, 1047, 784], command: [740, 0, 740], tick: [1568], updated: [988, 740, 988], interrupted: [1000, 850, 720, 620], empty: [1100, 0, 1100], error: [1400, 1000, 1400, 1000], limited: [1568, 0, 1568, 0, 1568], pulseInput: [220, 0, 330], pulseCommand: [220, 0, 220], nothing: [587, 440], end: [587, 440], notice: [1047, 1319, 1568], reload: [784, 1047, 0, 1568]};   // every note is 600-1600 Hz: phone speakers play lower tones too quietly

export function createRecorder({kept, log, partialReady = () => true, pieceMsPerAudioS = () => 100, pieceTight = () => false, onClip, onLevel, onBarge, onCommandClip, onEarcon, onKwsAudio, onSpeechOnset, onDropped}) {
  /** Every change of the iOS audio session type goes through here and is logged (`route ...`): changes make the output volume jump. */
  const setSession = type => { try { if (navigator.audioSession.type !== type) { navigator.audioSession.type = type; log('route', `audioSession.type -> ${type}`); } } catch { /* unsupported */ } };
  let epoch = 0, ctx = null, stream = null, node = null, sourceNode = null, warm = null, capturing = false, listening = false, replyMode = false, backoff = false, earconUntilMs = 0, speechMuteUntilMs = 0, overPromptFired = false, answering = false, overPromptMs = 0, earlyOnset = false, sustainMs = 0, idleTimer = 0;
  let flowWaiters = [], framesSeen = 0;
  let lastSpeechAt = 0;
  let frames = [], preroll = [], speechMs = 0, silentMs = 0, clipMs = 0, noise = 0.004, clipsOut = 0;
  let pieceMode = false, pieceId = 0, pieceSeq = 0, emittedSpeechMs = 0, sinceEmitMs = 0, lastEmitSettled = false, earlySpeechMs = 0, clipId = 1;

  /** Input mode: sends the piece so far (`final`: it is complete, the next speech starts a new piece). */
  function emitPiece(final) {
    const settled = final || silentMs >= PIECE_PAUSE_MS, seq = ++pieceSeq;
    const blob = resampleToWav(frames, ctx.sampleRate);
    log('mic', `piece ${pieceId} #${seq}${final ? ' final' : settled ? ' settled' : ''}: ${Math.round(clipMs)}ms audio, ${Math.round(speechMs)}ms speech, ${blob.size}B`);
    onCommandClip(blob, {ms: clipMs, speechMs, piece: {id: pieceId, seq}, final, settled});
    emittedSpeechMs = speechMs; sinceEmitMs = 0; lastEmitSettled = settled;
    if (final) { frames = []; speechMs = silentMs = clipMs = 0; emittedSpeechMs = 0; pieceId++; pieceSeq = 0; lastEmitSettled = false; }
  }

  function cut(final) {
    if (pieceMode && !capturing) {
      if (speechMs >= REPLY_MIN_SPEECH_MS) emitPiece(true); else { frames = []; speechMs = silentMs = clipMs = 0; emittedSpeechMs = 0; onDropped?.(); }
      return;
    }
    if (speechMs >= (replyMode ? REPLY_MIN_SPEECH_MS : MIN_SPEECH_MS)) {
      const blob = resampleToWav(frames, ctx.sampleRate);
      clipsOut++;
      log('mic', `clip ${clipsOut}: ${Math.round(clipMs)}ms audio, ${Math.round(speechMs)}ms speech, peak ${blob.peak.toFixed(2)}, ${blob.size}B${final ? ' (final)' : ''}`);
      (capturing ? onClip : onCommandClip)(blob, {ms: clipMs, speechMs, clip: clipId++});
    } else if (!capturing) onDropped?.();   // 🧑 2026-12-10 no loading sound: the onset was reported (barge-in) and nothing else ever followed; the speech is over
    frames = []; speechMs = 0; silentMs = 0; clipMs = 0; earlySpeechMs = 0;
  }

  /** 16 kHz copy of `frame` by box averaging, for the in-browser keyword spotter. */
  function toKwsRate(frame) {
    const ratio = ctx.sampleRate / 16000, n = Math.floor(frame.length / ratio), out = new Float32Array(n);
    for (let i = 0; i < n; i++) { const from = Math.floor(i * ratio), to = Math.max(from + 1, Math.floor((i + 1) * ratio)); let sum = 0; for (let j = from; j < to; j++) sum += frame[j]; out[i] = sum / (to - from); }
    return out;
  }

  function onFrame(frame) {
    if (!ctx || (!capturing && !listening)) return;   // frames after stop(), or while idle in the grace period
    if (listening && !capturing && onKwsAudio) onKwsAudio(toKwsRate(frame), performance.now() < earconUntilMs, performance.now() < speechMuteUntilMs);   // muted frames only fill the spotter's ring (no decoding): a word said just after our chime is replayed when speech is heard (it used to be lost: the spotter was deaf for the chime + 250 ms)
    const ms = frame.length / ctx.sampleRate * 1000;
    if (capturing && flowWaiters.length && (framesSeen++ >= 2 || frame.some(x => x !== 0))) { const w = flowWaiters.splice(0); w.forEach(f => f(true)); }   // the microphone really delivers audio now (some start with a silent gap)
    let sum = 0;
    for (let i = 0; i < frame.length; i++) sum += frame[i] * frame[i];
    const level = Math.sqrt(sum / frame.length);
    const speaking = level > Math.max(MIN_LEVEL, noise * (backoff && !replyMode ? BACKOFF_MARGIN : NOISE_MARGIN));
    if (!speaking) noise = noise * 0.98 + level * 0.02; else lastSpeechAt = performance.now();
    onLevel?.(Math.min(1, level * 8));
    if (!capturing && !frames.length) {   // voice control: only sustained speech (not echo blips) barges in
      if (performance.now() < earconUntilMs) {   // our own chime or prompt must not count as speech: no barge-in, no clip
        if (performance.now() >= speechMuteUntilMs && speaking) { sustainMs += ms; if (sustainMs >= BARGE_MS && !overPromptFired) { overPromptFired = true; log('mic', 'speech over our own prompt: spotters restarted'); onSpeechOnset?.(1); } } else { sustainMs = 0; if (!speaking) overPromptFired = false; }   // but the keyword spotters still restart on a start word spoken over it
        // 🧑 "the command mode. Not really worked well. It keeps saying 'command not recognized.' ... As soon as the command mode start word ends, whatever it is. After it, should be considered the command."
        // Inside a session the audio is kept (not heard as speech yet, not dropped): "potato switch to ..." is said straight through the 0.7 s command chime, and its first words used to vanish.
        if (answering) { preroll.push(frame); if (speaking) overPromptMs += ms; while (preroll.length * ms > ANSWER_PREROLL_MS) preroll.shift(); }
        else if (replyMode) { preroll.push(frame); while (preroll.length * ms > REPLY_PREROLL_MS) preroll.shift(); } else preroll = [];
        return;
      }
      // 🧑 2026-12-25 "it says which agent, and then even if I say something, it doesn't do anything": an answer said over the question is taken as soon as the question is over
      if (answering && overPromptMs >= ANSWER_MIN_MS) {
        log('mic', `an answer over the question: ${Math.round(overPromptMs)}ms of speech`); overPromptMs = sustainMs = 0; onBarge?.();
        frames = [...preroll, frame]; preroll = []; clipMs = frames.length * ms; speechMs = ANSWER_MIN_MS; silentMs = 0;
        return;
      }
      if (!speaking && sustainMs >= 80 && sustainMs < BARGE_MS) log('mic', `near miss: speech ${Math.round(sustainMs)}ms < ${BARGE_MS}ms (level ${level.toFixed(3)}, floor ${noise.toFixed(3)})`);
      sustainMs = speaking ? sustainMs + ms : 0;
      // 🧑 2026-11-30 "The problem with the command start word is that I need to say it actually loud": a quiet word rarely lasts the 180 ms barge-in, so the spotters (found reliable only when restarted at the speech) never restarted. Any 60 ms of speech restarts them now.
      if (!sustainMs) earlyOnset = false; else if (!earlyOnset && sustainMs >= EARLY_ONSET_MS) { earlyOnset = true; onSpeechOnset?.(); }
      preroll.push(frame); while (preroll.length * ms > (replyMode ? REPLY_PREROLL_MS : LISTEN_PREROLL_MS)) preroll.shift();   // ring buffer: speech before the decision is kept
      if (sustainMs < (replyMode ? REPLY_BARGE_MS : backoff ? BACKOFF_BARGE_MS : BARGE_MS)) return;
      sustainMs = 0; log('mic', `barge-in: speech sustained ${replyMode ? REPLY_BARGE_MS : BARGE_MS}ms (level ${level.toFixed(3)}, floor ${noise.toFixed(3)})`); onBarge?.(); onSpeechOnset?.();
      frames = preroll; preroll = []; clipMs = frames.length * ms; speechMs = replyMode ? REPLY_BARGE_MS : BARGE_MS; silentMs = 0;
      return;
    }
    if (!frames.length && !speaking) { preroll.push(frame); while (preroll.length * ms > PREROLL_MS) preroll.shift(); return; }
    if (!frames.length) { frames = preroll; preroll = []; clipMs = frames.length * ms; }
    if (speaking) { speechMs += ms; silentMs = 0; if (speechMs - emittedSpeechMs > 0) lastEmitSettled = false; } else silentMs += ms;
    if (pieceMode && !capturing) {   // one growing piece: a pause does not end it
      if (speaking || silentMs <= PIECE_SILENCE_KEEP_MS) { frames.push(frame); clipMs += ms; }   // a long silence inside a piece is not kept
      sinceEmitMs += ms;
      const sched = pieceSchedule(pieceMsPerAudioS(), pieceTight());
      if (pieceEnds(sched, clipMs, silentMs)) { log('mic', `piece ends: ${silentMs >= PIECE_PAUSE_MS ? 'pause' : 'cap'} (target ${sched.maxS} s, recognizer ${Math.round(pieceMsPerAudioS() ?? 100)} ms per s)`); cut(false); return; }
      const grown = speechMs - emittedSpeechMs, pausedNow = silentMs >= PIECE_PAUSE_MS && !lastEmitSettled && speechMs > 0;
      if (speechMs >= MIN_SPEECH_MS && partialReady() && ((grown >= 300 && sinceEmitMs >= sched.refreshMs) || (pausedNow && sinceEmitMs >= sched.refreshMs))) emitPiece(false);
      return;
    }
    frames.push(frame); clipMs += ms;
    if (replyMode && !capturing && silentMs >= COMMAND_EARLY_MS && silentMs < REPLY_PAUSE_MS && speechMs >= REPLY_MIN_SPEECH_MS && speechMs !== earlySpeechMs && partialReady()) {
      earlySpeechMs = speechMs;
      onCommandClip(resampleToWav(frames, ctx.sampleRate), {ms: clipMs, speechMs, clip: clipId, early: true});
    }
    if (silentMs >= (replyMode && !capturing ? REPLY_PAUSE_MS : capturing || replyMode ? PAUSE_MS : LISTEN_PAUSE_MS) || clipMs >= (replyMode && !capturing ? REPLY_MAX_CLIP_S : MAX_CLIP_S) * 1000) cut(false);
  }

  /** Builds the context, stream and worklet once; released by `teardown` as soon as neither dictation nor voice control needs it. */
  async function build() {
    const mine = ++epoch;
    const cancelled = () => epoch !== mine;
    setSession('play-and-record');
    const held = kept.mic?.ctx.state !== 'closed' && kept.mic?.stream.active ? kept.mic : null;   // an app swap leaves the open microphone in `kept`: no new permission is needed
    const c = held?.ctx ?? new (window.AudioContext || window.webkitAudioContext)();
    let s = held?.stream ?? null;
    const abandon = () => { s?.getTracks().forEach(t => t.stop()); c.close().catch(() => {}); throw Error('cancelled'); };   // `teardown` ran while this build was still waiting
    try {
      if (held) { log('mic', 'taking over the open microphone'); if (cancelled()) throw Error('cancelled'); }
      else {
        const resumed = c.resume();
        s = await navigator.mediaDevices.getUserMedia({audio: {echoCancellation: true, noiseSuppression: false, autoGainControl: true}});
        if (cancelled()) abandon();
        await Promise.race([resumed, new Promise(r => setTimeout(r, 400))]);   // stays suspended until a gesture on iOS; a later tap resumes it
        if (cancelled()) abandon();
        const url = URL.createObjectURL(new Blob([WORKLET], {type: 'text/javascript'}));
        await c.audioWorklet.addModule(url);
        URL.revokeObjectURL(url);
        if (cancelled()) abandon();
        for (const t of s.getTracks()) for (const ev of ['mute', 'unmute', 'ended']) t.addEventListener(ev, () => log('route', `mic track ${ev}`));
      }
    } catch (error) { if (error.message !== 'cancelled' && !held) { s?.getTracks().forEach(t => t.stop()); c.close().catch(() => {}); } throw error; }
    ctx = c; stream = s; kept.mic = {ctx, stream};
    c.addEventListener('statechange', () => log('route', `audio context ${c.state}`));
    sourceNode = ctx.createMediaStreamSource(stream);
    node = new AudioWorkletNode(ctx, 'cap');
    node.connect(ctx.destination);
    node.port.onmessage = event => onFrame(event.data);
    sourceNode.connect(node);
    log('mic', `ready at ${ctx.sampleRate}Hz`);
  }

  /** One in-flight `build`; a failure forgets it, and a cancelled one (superseded by `teardown`) leaves the newer build alone. */
  function built() {
    const p = build().catch(error => { if (warm === p) warm = null; if (error.message !== 'cancelled') teardown(); throw error; });
    return p;
  }

  function teardown() {
    epoch++;   // abandons a build that is still in flight
    node?.disconnect(); sourceNode?.disconnect();
    stream?.getTracks().forEach(track => track.stop());
    ctx?.close().catch(() => {});
    if (kept.mic?.ctx === ctx) kept.mic = null;
    setSession('playback');
    ctx = stream = node = sourceNode = warm = null;
    log('mic', 'released');
  }

  return {
    /** Starts capturing at once; the first call also pays the one-time setup. Safe to call repeatedly or during startup. */
    /** Voice control on/off: keeps the warm microphone open and watches for sustained speech. `{ok}` or `{ok: false, error}`. */
    async listen(on) {
      listening = on; sustainMs = 0; clearTimeout(idleTimer);
      if (!on) { if (!capturing) teardown(); return {ok: true}; }
      try {
        warm ??= built();
        await warm;
        if (ctx?.state === 'suspended') await Promise.race([ctx.resume(), new Promise(r => setTimeout(r, 400))]);   // without a gesture iOS may keep it suspended
        return {ok: true, running: ctx?.state === 'running'};
      }
      catch (error) { log('mic', `listen failed: ${error.name} ${error.message}`); listening = false; return {ok: false, error: error.name === 'NotAllowedError' ? t('err.micDenied') : t('err.micUnavailable', {name: error.name})}; }
    },
    async start() {
      if (capturing) return {ok: true};
      capturing = true; framesSeen = 0;
      frames = []; preroll = []; speechMs = silentMs = clipMs = 0; clipsOut = 0; sustainMs = 0;
      try {
        warm ??= built();
        await warm;
        if (ctx?.state === 'suspended') await ctx.resume();
        return capturing ? {ok: true} : {ok: false, cancelled: true};
      } catch (error) {
        if (error.message === 'cancelled') return {ok: false, cancelled: true};   // stop() superseded this start; a newer start owns `capturing`
        capturing = false;
        log('mic', `start failed: ${error.name} ${error.message}`);
        return {ok: false, error: error.name === 'NotAllowedError' ? t('err.micDeniedSafari') : t('err.micUnavailable', {name: error.name})};
      }
    },
    /** Resolves true when audio frames are really arriving while capturing; false after `timeoutMs`. */
    whenFlowing(timeoutMs = 3000) { return new Promise(res => { flowWaiters.push(res); setTimeout(() => { const i = flowWaiters.indexOf(res); if (i >= 0) { flowWaiters.splice(i, 1); res(false); } }, timeoutMs); }); },
    /** Emits the last partial clip and stops capturing; the microphone is released after the grace period. Also cancels a startup in progress. */
    stop() {
      if (capturing && ctx && frames.length) cut(true);
      capturing = false;
      onLevel?.(0);
      sustainMs = 0; frames = []; preroll = [];
      if (!capturing && !listening) teardown();
    },
    /** Short quiet chime on the warm audio context: one of EARCON_NOTES. Voice detection ignores it while it plays. */
    beep(kind) {
      const notes = EARCON_NOTES[kind];
      onEarcon?.(kind);   // played by the app on an <audio> element: no extra AudioContext, same output path and level as speech
      earconUntilMs = performance.now() + notes.length * EARCON_NOTE_S * 1000 + 250;
    },
    /** Milliseconds until the chime in progress has finished (0 if none): playback must not start over it. */
    earconLeftMs: () => Math.max(0, earconUntilMs - 250 - performance.now()),
    /** Ignore the microphone for `ms` (our own speech or chime is playing). */
    muteFor(ms, keepSpotting = false) { earconUntilMs = performance.now() + ms + 250; if (!keepSpotting) speechMuteUntilMs = earconUntilMs; },   // keepSpotting: our own prompt is playing but start words may still interrupt it
    unmute() { earconUntilMs = speechMuteUntilMs = 0; },
    /** Cuts the clip in progress right now and hands it over (a spotted end word does not wait for a pause in speech). */
    flush() { if (listening && !capturing && frames.length) { speechMs = Math.max(speechMs, replyMode ? REPLY_MIN_SPEECH_MS : MIN_SPEECH_MS); cut(true); } },
    /** The command word was spotted in the clip in progress: it goes on, so what is said right after the word is whole; only what is older than `ms` goes. */
    keepRecent(ms) {
      if (!listening || capturing || !frames.length) return;
      const each = frames[0].length / ctx.sampleRate * 1000, drop = Math.max(0, frames.length - Math.ceil(ms / each));
      frames.splice(0, drop); clipMs -= drop * each; speechMs = Math.max(Math.min(speechMs, clipMs), REPLY_MIN_SPEECH_MS); emittedSpeechMs = 0;
    },
    /** Reply mode lowers the speech thresholds so short words are never dropped. */
    setReplyMode(on) { replyMode = on; if (!on) pieceMode = false; },
    /** Input mode: one growing piece (see PIECE_MAX_S). Off in command mode, where each phrase is its own clip. */
    setPieceMode(on) { pieceMode = on && replyMode; },
    /** The open piece: `{open, id, speechMs}`. */
    pieceInfo: () => ({open: pieceMode && frames.length > 0, id: pieceId, speechMs}),
    /** Throws away the open piece without sending it (its text is already known). */
    drop() { frames = []; speechMs = silentMs = clipMs = 0; emittedSpeechMs = 0; lastEmitSettled = false; },
    /** Noisy-room mode: higher level and longer duration needed to start a start-word clip. */
    // 🧑 2026-12-10 "it randomly got rid of my input": echo of our own playback set the noisy-room backoff, the stricter detection then missed the human's reply and the
    // empty session timed out. The backoff only guards standby (start-word clips); an open session always listens at the normal margin.
    setBackoff(on) { backoff = on; },
    /** The app asks "Which agent?": what is said over the question is kept as the answer. Not over a question that says thread names, which the microphone could hear as the answer. */
    setAnswering(on) { if (on === answering) return; answering = on; overPromptMs = 0; },
    /** True while an utterance is being recorded (speech since the last clip cut): the user is talking right now. */
    /** A clip is open and had speech within `ms`: an empty session must not close over it (a pause in a piece is not the end of speech). */
    spokeWithin: ms => frames.length > 0 && silentMs < ms,
    inUtterance: () => frames.length > 0 && (!pieceMode || silentMs < PIECE_PAUSE_MS),   // a piece stays open through pauses: only recent speech counts
    /** ms since the microphone last heard speech (Infinity when the mic is off): playback starts only after a quiet spell. */
    quietMs: () => (!ctx || (!capturing && !listening)) ? Infinity : performance.now() - lastSpeechAt,
    active: () => capturing,
    /** An app swap: lets go of the capture nodes but leaves the microphone open in `kept` for the next version. */
    detach() {
      epoch++; capturing = listening = false;
      if (node) node.port.onmessage = null;
      node?.disconnect(); sourceNode?.disconnect();
      ctx = stream = node = sourceNode = warm = null;
    },
    /** True while the microphone stream is open (dictation or voice control). */
    micOpen: () => !!ctx,
  };
}
