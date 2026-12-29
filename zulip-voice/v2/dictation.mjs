/** Manual dictation from the composer's microphone button: clips are transcribed into the draft; "send" goes at once (unfinished clips as audio). */
import {DOMAIN_PROMPT, DOMAIN_PROMPT_ZH} from './text.mjs';
import {t, getLang} from './i18n.mjs';
import {$, toast, showBanner, hideBanner} from './chrome.mjs';

/** ctx: {policy (`../core/src/app.rs`: the draft text, when it is finished, what follows, the retry delay), log, player, voice, recorder(), draft, autosize(), saveDraft(), voiceDown(), isLive(), resumeAfterPause(), maybeAutoplay(), send(), sendLocal(text, items)} */
export function createDictation(ctx) {
  const {log, player, voice, draft} = ctx;
  let dict = null;   // `{base, parts, stopping, sendAfter, cancelled, wasPlaying, sentAway}`

  function sync() {
    draft.value = ctx.policy.draft(dict.base, dict.parts);
    ctx.autosize();
    draft.scrollTop = draft.scrollHeight;
  }
  function setRecordingUi(on) {
    $('composer').classList.toggle('rec', on); $('cancel-rec').hidden = !on; $('level').hidden = !on;
    draft.readOnly = on; $('mic').setAttribute('aria-label', on ? t('dictate.stop') : t('dictate')); $('send').setAttribute('aria-label', on ? t('send.finish') : t('send'));
  }

  /** The UI flips to recording on the tap itself; microphone setup finishes in the background and a failure reverts it. */
  async function start() {
    if (dict) return;
    player.unlock(); ctx.turn.take();
    if (ctx.voiceDown()) toast(t('dict.voiceDown'));
    const wasPlaying = ['playing', 'loading'].includes(player.position().status);
    const mine = dict = {base: draft.value, parts: [], stopping: false, sendAfter: false, cancelled: false, wasPlaying};
    if (wasPlaying) player.pause();
    setRecordingUi(true); $('send').disabled = false;
    $('composer').classList.add('warming'); draft.placeholder = t('dict.starting');   // not ready yet: the first moments of speech would be cut off
    const r = await ctx.recorder().start();
    if (mine.handedOver) return;   // swapped out while the microphone was starting: the next version records and owns the page now (else this one sees a failed start and switches the recording display off)
    if (r.ok && dict === mine) {
      const flowing = await ctx.recorder().whenFlowing();
      if (mine.handedOver) return;
      if (dict === mine) { $('composer').classList.remove('warming'); draft.placeholder = t('message'); if (flowing) ctx.recorder().beep('ready'); else toast(t('dict.slowMic')); log('mic', `dictation mic ${flowing ? 'ready' : 'not delivering audio after 3 s'}`); }
    }
    if (dict !== mine || !r.ok) { $('composer').classList.remove('warming'); draft.placeholder = t('message'); }
    if (r.ok || dict !== mine) return;   // started, or the user already stopped it
    mine.stopping = true; mine.cancelled = true;
    if (r.error) toast(r.error);
    maybeFinish();
  }

  function onClip(blob, meta = {}) {
    if (!dict || dict.cancelled) return;
    const part = {state: 'pending', text: '', blob, speechMs: meta.speechMs};
    dict.parts.push(part);
    transcribe(part, dict);
    sync();
  }

  /** Transcribes `part`, retrying with backoff while the network is bad; the clip stays pending (shown as `…`) meanwhile. */
  function transcribe(part, owner) {
    part.state = 'pending';
    (async () => {
      let r;
      for (let failed = 1; ; failed++) {
        r = await voice.stt(part.blob, getLang() === 'zh' ? DOMAIN_PROMPT_ZH : (part.speechMs ?? 9e9) >= 1500 ? DOMAIN_PROMPT : undefined, false, {lang: getLang() === 'zh' ? undefined : 'en'});   // domain words bias reply dictation only
        if (r.ok) break;
        log('stt', `clip attempt ${failed} failed: ${r.error}`);
        const wait = ctx.policy.clipRetryMs(failed);
        if (wait === null) break;
        for (let waited = 0; waited < 20000 && !ctx.isLive(); waited += 500) await new Promise(res => setTimeout(res, 500));
        await new Promise(res => setTimeout(res, wait));
      }
      return r;
    })().then(r => {
      if (owner.sentAway) return;
      part.state = r.ok ? 'done' : 'failed';
      part.text = r.ok ? r.text : '';
      if (!r.ok) log('stt', `clip failed: ${r.error}`);
      if (owner === dict) { sync(); maybeFinish(); } else if (r.ok) { draft.value = joinText(draft.value, [r.text]); ctx.autosize(); ctx.saveDraft(); }
      showFailedClips(owner);
    });
  }

  function showFailedClips(owner) {
    const failed = owner.parts.filter(p => p.state === 'failed');
    if (failed.length) showBanner(t('dict.failedClips', {n: failed.length}), 'warn', () => { for (const p of failed) transcribe(p, owner); hideBanner(); });
  }

  function stop({send, cancel}) {
    if (!dict || dict.stopping) return;
    dict.stopping = true; dict.sendAfter = send; dict.cancelled = !!cancel;
    ctx.recorder().stop();
    if (cancel) draft.value = dict.base;
    if (send && !cancel) { sendNow(dict); return; }   // no waiting for transcripts
    maybeFinish();
  }
  /** What follows a dictation: reading goes on where it was paused, or autoplay looks again. */
  const follow = then => { if (then === 'resume') ctx.resumeAfterPause(); else if (then === 'autoplay') ctx.maybeAutoplay(); };
  /** Send now: finished transcripts go as text, unfinished clips as uploads for the service to transcribe; the UI is free at once. */
  function sendNow(finished) {
    finished.sentAway = true;
    const items = [];
    const prefix = finished.base.trim();
    if (prefix) items.push({text: prefix});
    for (const p of finished.parts) items.push(p.state === 'done' ? {text: p.text} : {blob: p.blob});
    const preview = [prefix, ...finished.parts.map(p => p.state === 'done' ? p.text : '…')].filter(Boolean).join(' ');
    setRecordingUi(false);
    dict = null; draft.value = ''; ctx.autosize(); ctx.saveDraft();
    const hasContent = items.some(i => i.blob || i.text.trim());
    if (hasContent) {
      const local = ctx.sendLocal(preview || '…', items);
      log('send', `voice send ${local.sendId}: ${items.length} parts, ${items.filter(i => i.blob).length} still to transcribe`);
    }
    follow(ctx.policy.sendNow(hasContent, finished.wasPlaying));
  }

  function maybeFinish() {
    const finish = dict && ctx.policy.finish(dict.parts, {stopping: dict.stopping, sendAfter: dict.sendAfter, draftHasText: !!draft.value.trim(), wasPlaying: dict.wasPlaying});
    if (!finish) return;
    const finished = dict;
    setRecordingUi(false);
    dict = null;
    ctx.autosize(); ctx.saveDraft();
    // The core decides: never send with a clip missing; a failed clip keeps the draft and offers a retry.
    if (finish.offerRetry) { showFailedClips(finished); finished.parts = finished.parts.filter(p => p.state === 'failed'); }
    if (finish.send) ctx.send();
    follow(finish.then);
  }

  /** For a live swap: what the next version resumes from. This version's pending transcripts are dropped (the next one redoes them from the clips). */
  function snapshot() {
    if (!dict) return null;
    dict.sentAway = dict.handedOver = true;
    const {base, parts, stopping, sendAfter, cancelled, wasPlaying} = dict;
    return {base, parts: parts.map(p => ({state: p.state === 'pending' ? 'pending' : p.state, text: p.text, blob: p.blob, speechMs: p.speechMs})), stopping, sendAfter, cancelled, wasPlaying};
  }
  /** A dictation carried over a swap: the recording goes on in the same microphone, finished clips keep their text, pending ones are transcribed again. */
  async function restore(s) {
    if (!s || dict) return;
    const mine = dict = {...s, sentAway: false};
    setRecordingUi(true); $('send').disabled = false;
    for (const p of mine.parts) if (p.state === 'pending' || p.state === 'failed') transcribe(p, mine);
    sync();
    if (!mine.stopping) { const r = await ctx.recorder().start(); if (dict === mine && !mine.handedOver) { $('composer').classList.remove('warming'); draft.placeholder = t('message'); } if (!r.ok && dict === mine && !mine.handedOver) { mine.stopping = true; maybeFinish(); } }
    else maybeFinish();
  }

  $('mic').onclick = () => { if (dict) stop({send: false}); else start(); };
  $('cancel-rec').onclick = () => stop({cancel: true});
  return {onClip, stop, snapshot, restore, active: () => !!dict, relocalize: () => { setRecordingUi(!!dict); if (!dict) draft.placeholder = t('message'); }};
}
