/**
 * Hands-free voice control, web shell. Every decision (modes, sessions, what is sent, what plays, which sound comes when) is made by the Rust core
 * (`../core/src/voice.rs`, see `../core/DESIGN.md`); this file owns the microphone (recorder), the on-device keyword spotter, the speech-to-text calls,
 * the speaker, the draft box and timers: it turns what happens into core events and carries out the actions that come back.
 *
 * What the core needs from this shell (DESIGN.md, "What each shell must provide for command capture"):
 * - a keyword is reported with the time its word ended; the recorder keeps `REPLY_PREROLL_MS` of audio in reply mode, so the command clip that follows the command word
 *   holds everything said right after it (`CaptureFrom` is logged; the clip is the recorder's pre-roll, which starts before the word ended)
 * - every utterance has an id (`uttOf`): `Onset` when speech starts, `Partial`/`Final` per transcript, `Failed` when the transcript did not come
 */
import {createRecorder, joinWavs, EARCON_NOTES, EARCON_NOTE_S} from './recorder.mjs';
import {createKeywordSpotter} from './kws.mjs';
import {DOMAIN_PROMPT, DOMAIN_PROMPT_ZH, ROLE_TOKEN, ZH_DEFAULTS, hasHan} from './text.mjs';
import {t as tr, getLang, onLangChange} from './i18n.mjs';
import {$, toast} from './chrome.mjs';
import {normalize, commandPhrases, ZH_COMMAND_PROMPT, LONG_SILENCE_DEFAULT_S} from './grammar.mjs';
import {createVoiceCore, TAG, KW, CONN, STATE, appPolicy} from './vcore.mjs';

const EARCON_GAIN = {cancel: 0.85, command: 0.75, empty: 0.7, pulseInput: 0.35, pulseCommand: 0.35, disconnected: 0.7};   // the quiet pulses were the ones the human could not hear
const MODE_BANNER_MS = 3500;   // 🧑 "You should. Show the indicator for still listening when you play that beat": the bar stays this long after a beat
const LATE_HIT_WAIT_MS = 600;   // the on-device spotter can report a start word up to ~0.5 s after the clip ended; a clip is never judged keyword-less before that
const PIECE_MAX_CALLS_PER_MIN = 30, PIECE_TIGHT_CALLS_PER_MIN = 15;   // live refreshes of the growing piece stop when Zulip calls this minute pass this
const UPLOADS_PER_MIN = 8, EMPTY_RUN_BACKOFF = 3, BACKOFF_MS = 60000;
const NOISE_SNIPPET_MAX_MS = 5000;
const EN_HINT = 'The speaker is talking in English.';   // names no control word, so noise cannot echo one back
const EARCON_KIND = {ready: 'ready', command: 'command', done: 'done', cancel: 'cancel', empty: 'empty', tick: 'tick', pulse_input: 'pulseInput', pulse_command: 'pulseCommand', error: 'error', nothing: 'nothing', updated: 'updated', interrupted: 'interrupted', disconnected: 'disconnected', limited: 'limited', notice: 'notice', reload: 'reload', end: 'end'};
const COMMAND_TAGS = {POSITIVE: 'positive', NEGATIVE: 'negative', NUMBER_ONE: 'number one', NUMBER_TWO: 'number two', NUMBER_THREE: 'number three', CANCEL: 'cancel', SKIP_FORWARD: 'skip forward', SKIP_BACKWARD: 'skip backward'};

/**
 * ctx: {core (WASM exports), store, log, lat, player, zulip, voice, model, current(), topicOf(key), draft (textarea), autosize(), saveDraft(), dictating(),
 *       autoplay(), maybeAutoplay(), resumeAfterPause(), holdPlayback(on), switchTopic(topic, confirmed), switchBack(), switchNextUnread(), navigate(nav), sendLocal(text, items), sendLog(label), onClip, onLevel}
 */
/** How much of the clip in progress is kept when the command word is spotted: the word itself (about 0.6 s, spotted up to 1 s late), so that its transcript confirms it. */
const COMMAND_WORD_KEEP_MS = 2500;
/** Clips kept for a reply they may have to go with as audio (a clip is about 0.3 MB at most). */
const KEPT_CLIPS = 40;
export function createVoiceControl(ctx) {
  const {store, log, player, zulip, voice, model, draft} = ctx;
  const kwsSpotter = createKeywordSpotter({log, onHits: ({words, tags}) => { for (const w of words) onKwsHit(w); for (const tag of tags) if (bits() & (STATE.command | STATE.choice)) onCommandHit(tag); }});
  const vcore = createVoiceCore(ctx.core);

  // ---- settings: one word per role; blank means the current language's default (🧑 "One keyword setting per role, not separate English/Chinese configs") ----
  const kwsEnabled = () => store.get('voice2-kws', null) ?? true;
  const ROLE_KEY = {start: 'voice2-start-word', command: 'voice2-cmd-word', end: 'voice2-resume-phrase', cancel: 'voice2-cancel-word'};
  const OLD_DEFAULTS = {start: ['pause'], command: ['katana'], end: ['over', 'kangaroo', 'rule'], cancel: ['bamboo', 'macaroni']};
  const roleDefault = role => getLang() === 'zh' ? ZH_DEFAULTS[role] : ROLE_TOKEN[role];
  const savedWord = role => { const v = String(store.get(ROLE_KEY[role], '') ?? '').trim(), low = v.toLowerCase(); return !v || low === ROLE_TOKEN[role] || v === ZH_DEFAULTS[role] || OLD_DEFAULTS[role].includes(low) ? '' : v; };
  const chosenWord = role => savedWord(role) || roleDefault(role);
  // one word cannot be both (a saved "potato" from before the swap of 2026-12-23, or only one of the two changed back yet): the defaults then
  const shownWord = role => ['command', 'cancel'].includes(role) && chosenWord('command').toLowerCase() === chosenWord('cancel').toLowerCase() ? roleDefault(role) : chosenWord(role);
  const internalWord = role => { const w = shownWord(role); return hasHan(w) ? ROLE_TOKEN[role] : normalize(w) || ROLE_TOKEN[role]; };
  const zhWords = () => Object.fromEntries(Object.keys(ROLE_KEY).map(r => [r, shownWord(r)]).filter(([, w]) => hasHan(w)));
  const commandWord = () => internalWord('command');
  const cancelWord = () => internalWord('cancel');
  const pushConfig = () => vs(TAG.config, ['start', 'command', 'end', 'cancel'].map(r => `${r}=${internalWord(r)}`).concat([
    `zh=${Object.entries(zhWords()).map(([r, w]) => `${ROLE_TOKEN[r]}:${w}`).join(';')}`, `chinese_ui=${getLang() === 'zh' ? 1 : 0}`, `autoplay=${ctx.autoplay() ? 1 : 0}`,   // 🧑 "switching threads would play some of the message even when autoplay is off": always 1 made the core's settle play after every switch
    `switch_confirm=${store.get('voice2-switch-confirm', false) ? 1 : 0}`, `long_silence_ms=${Number(store.get('voice2-long-silence-s', LONG_SILENCE_DEFAULT_S)) * 1000}`]).join('\n'));

  // ---- state kept here: I/O only ----
  let voiceControl = store.get('voice2-vc', false), voiceListening = false;   // a saved "on" needs one tap after load before the microphone may open
  let utteranceCount = 0, lastOnsetUtt = null, utterancePending = false, utteranceTimer = 0, clipsInFlight = 0, pieceBusy = false;
  const pieceUtt = new Map();   // recorder piece id -> utterance id
  const timers = new Map(), blobs = new Map();   // core timer -> JS timer; utterance id -> its audio, until its transcript is there (a reply it could not be transcribed for takes the audio)
  let unheard = [], base = '', lastText = '', held = false, shown = 0;
  /** The thread `base` is the draft of, and the drafts of threads the open reply was dictated in before a switch (a reply bound there by its end word goes there with that draft: `send`). */
  let baseThread = null, basesLeft = {};
  /** 🧑 2026-12-19 "It's eating my input": utterances whose speech began in an open reply; their clips are the reply's even when it was sent (by hand) before they were transcribed. */
  const replyUtts = new Set();
  let lastHitAt = 0, lastLocalCommandMs = 0, localPhrases = new Map(), prebuildTimer = 0, bannerUntil = 0;
  let lastLocalText = '', startWordUploads = [], emptyRun = 0, backoffUntil = 0;
  const serverChecks = [];
  let currentSound = null;

  const bits = () => vcore.state();
  const sessionOpen = () => !!(bits() & STATE.session);
  /** A session that holds the reading: not one that only waits for the transcript of a reply already said. */
  const holdsReading = () => (bits() & (STATE.session | STATE.tail)) === STATE.session;
  const suspended = () => !!(bits() & STATE.suspended);
  const choiceOpen = () => !!(bits() & STATE.choice);
  /** One gate: manual dictation, an open session, an utterance being captured or transcribed, a sound, an open question, a pause. No playback starts while it is true. */
  const userSpeaking = () => ctx.dictating() || (utterancePending && !(bits() & STATE.tail)) || holdsReading() || !!(bits() & (STATE.choice | STATE.suspended | STATE.sound));
  /** The words of the open reply, saved beside the drafts: a reload of the page (or the phone ending the app) puts them in the box again (playtest 2026-12-23 `page_reload_during_input`). */
  const saveOpen = () => store.set('voice2-open-reply', lastText && sessionOpen() ? {topic: baseThread ?? ctx.current?.(), text: joined(base, lastText)} : null);
  const setDraft = text => { draft.value = text; ctx.autosize(); };
  // 🧑 2026-12-22 "the text appears in the input box for perhaps five seconds before it. Closes that and shows that it's sent": the reply waits for the transcript of its last clip
  // (2-4 s, 13 s on a slow network). From the end word on it is shown as a message being sent, and the box is free: what is typed there meanwhile is not the reply's.
  let closing = false;
  const joined = (...parts) => parts.map(p => (p ?? '').trim()).filter(Boolean).join(' ');
  const showClosing = () => ctx.showClosing?.(joined(base, lastText) || '…');
  const endClosing = () => { closing = false; ctx.showClosing?.(null); };

  // ---- the core: events in, actions out ----
  let dictatingSent = false, hereSent = false, performing = 0;
  /** Events raised while the actions of a step are carried out (the player reports at once, e.g. loading): handled after all of that step's actions. */
  const raised = [];
  function vs(tag, text = '', a = 0, b = 0, c = 0, d = 0) {
    // 🧑 2026-12-22 "random. Playing loading sound ... It's just idle": a nested step's `stop_sound` was carried out before the outer step's waiting sound was started,
    // so that sound then played on, stopped by nothing. The core's actions run in its order; an event they raise waits for the rest of them.
    if (performing) { raised.push([tag, text, a, b, c, d]); return; }
    // the core learns the thread shown at start (it hears of every switch after): a reply's end word binds the reply to it (`send`)
    if (!hereSent && tag !== TAG.here) { let cur = null; try { cur = ctx.current?.(); } catch { /* the app is still starting */ } if (cur) { hereSent = true; vs(TAG.here, cur); } }
    // the core learns of typing or dictation by hand before any other event: an urgent notice arriving between two polls was spoken over it (WebKit, full run)
    if (tag !== TAG.dictating) { let d = dictatingSent; try { d = !!ctx.dictating(); } catch { /* the app is still starting */ } if (d !== dictatingSent) { dictatingSent = d; vs(TAG.dictating, '', d ? 1 : 0); } }
    const before = bits();
    if (!(before & STATE.session)) { base = draft.value; baseThread = ctx.current?.() ?? null; basesLeft = {}; }
    performing++;
    try { for (const act of vcore.step(tag, text, a, b, c, d)) perform(act); } finally { performing--; }
    if (restoreBase) { restoreBase = false; setDraft(closing ? joined(base, draft.value) : base); if (closing) { endClosing(); for (const [t, b] of Object.entries(basesLeft)) ctx.store.set('voice2-draft:' + t, joined(b, ctx.store.get('voice2-draft:' + t, ''))); } ctx.saveDraft(); }
    syncAfter(before);
    while (!performing && raised.length) vs(...raised.shift());
  }
  /** Reads what is unread while the reply only waits for its transcript, once the done tone and any speech after it are over. */
  function readOn() { if (!(bits() & STATE.tail)) return; if (userSpeaking()) setTimeout(readOn, 100); else ctx.maybeAutoplay(); }
  /** What follows any change of the core's state: the shell's own state (hold, local commands, recorder modes, UI) follows the bits. `before`: the bits before the change. */
  function syncAfter(before) {
    const after = bits();
    if ((before ^ after) & STATE.held) { held = !!(after & STATE.held); ctx.holdPlayback?.(held); }
    if (!(before & (STATE.command | STATE.choice)) && (after & (STATE.command | STATE.choice))) armLocalCommands();
    if (!(before & STATE.command) && (after & STATE.command)) {
      // 🧑 2026-12-25 "optimize it such that the things after the start keyword is very accurately preserved": the clip was cut here, in the middle of a command said straight through the word
      recorder.setPieceMode(false); recorder.keepRecent(COMMAND_WORD_KEEP_MS);
    }
    // the reply is said: what waits unread is read now, also when nothing had been read before it (the core then knows of nothing to resume)
    if (!(before & STATE.tail) && (after & STATE.tail)) setTimeout(readOn, 0);
    // once the reply is said the recorder listens as outside a session: the rest of the end word ("-to", 0.1 s) stayed open for 1.1 s as a new part of the reply and held the reading
    const taking = b => (b & STATE.session) && !(b & STATE.tail);
    recorder.setReplyMode(!!taking(after)); if (!taking(after) || (after & STATE.command)) recorder.setPieceMode(false); else if (!taking(before)) recorder.setPieceMode(true);
    if (!(after & STATE.session)) { pieceUtt.clear(); if (closing) endClosing(); if (before & STATE.session) { lastText = ''; saveOpen(); } }
    if (!(after & STATE.choice)) recorder.setAnswering(false);
    vcUi();
    // speech that goes on from before the start word, whose onset went with an earlier clip (cut at 10 s): the core learns that the reply has words coming, else the end word found nothing
    // said and the reply went, or was dropped, without waiting for them
    if (taking(after) && !taking(before) && !(after & STATE.command) && lastOnsetUtt === null && recorder.inUtterance()) { lastOnsetUtt = ++utteranceCount; replyUtts.add(lastOnsetUtt); vs(TAG.onset, '', lastOnsetUtt); }
  }
  const sendWithFailedAudio = (text, topic, b = base) => {
    const items = [];
    if (b.trim()) items.push({text: b.trim()});
    if (text) items.push({text});
    // 🧑 2026-12-26 "never let this happen again": the core says whose audio goes with this reply; the list kept here mixed replies, and a clip that failed after the reply had ended was gone
    for (const u of unheard) { if (blobs.has(u)) items.push({blob: blobs.get(u)}); else log('vc', `the audio of speech ${u} is not here any more`); blobs.delete(u); }
    unheard = [];
    if (!items.length) return;
    ctx.sendLocal(text || '…', items, topic);
  };
  let restoreBase = false;
  function perform(act) {
    switch (act.kind) {
      case 'play': ctx.resumeAfterPause(true); setTimeout(() => { if (!['playing', 'loading'].includes(player.position().status)) vs(TAG.chunkEnded, '', 1); }, 600); break;
      case 'read_from': ctx.readFrom(act.id, act.chunk); break;
      case 'pause': if (['playing', 'loading'].includes(player.position().status)) player.pause(); break;
      case 'sound': playSound(act); break;
      case 'stop_sound': if (currentSound) log('audio', `sound ${currentSound} stopped by the core`); player.stopSay(); if (player.ambientOn()) log('audio', 'waiting sound off'); player.ambient(false); recorder.unmute(); if (currentSound) { const id = currentSound; currentSound = null; setTimeout(() => vs(TAG.soundDone, '', id)); } break;
      case 'warm': log('vc', `warm ahead: ${act.names.join(', ')}`); player.warmSay(act.names.map(n => tr('say.nowOn', {name: readable(n)}))); player.warmChunks(act.names.map(n => ctx.warmItems?.(n) ?? [])); break;
      case 'flush': recorder.flush(); if (bits() & STATE.command) { log('vc', 'end word in command mode: the clip is cut now'); break; } if (!closing) { closing = true; setDraft(''); showClosing(); } break;
      case 'capture_from': log('vc', `command clip starts where the command word ended (${act.ms}); the clip in progress goes on`); break;
      case 'draft': if (act.text) { lastText = act.text; if (closing) showClosing(); else setDraft([base.trim(), act.text].filter(Boolean).join(' ')); saveOpen(); } else { lastText = ''; restoreBase = true; saveOpen(); } break;
      case 'heard': { const el = document.getElementById('heard'); if (el) { el.textContent = '\u200e' + act.text.slice(-200); clearTimeout(el._t); el._t = setTimeout(() => { el.textContent = ''; }, 8000); } break; }
      case 'unheard': unheard = act.utts; log('vc', `could not be transcribed: the audio of speech ${unheard.join(', ')} goes with the reply`); break;
      case 'send': {
        // 🧑 2026-12-19 "things get sent to the wrong thread": a reply whose end word was heard in another thread (the human clicked away while it was transcribed) goes there,
        // with the draft that thread had; the box shown now is not touched
        const typed = closing;   // the box holds only what was typed since the end word: it stays
        if (closing) endClosing();
        const to = act.thread && act.thread !== ctx.current?.() ? act.thread : null;
        if (to) { const b = to === baseThread ? base : (basesLeft[to] ?? ''); delete basesLeft[to]; if (!typed) ctx.store.set('voice2-draft:' + to, ''); log('vc', `reply sent to ${to}, where it was dictated`); sendWithFailedAudio(act.text, to, b); break; }
        restoreBase = false; if (!typed) setDraft(''); ctx.saveDraft(); sendWithFailedAudio(act.text); break;
      }
      case 'switch': ctx.switchTopic(act.text, true); break;
      case 'switch_back': ctx.switchBack(); break;
      case 'switch_next': ctx.switchNextUnread(act.text); break;
      case 'navigate': ctx.navigate(act.nav); break;
      case 'upload_log': ctx.sendLog('voice command').then(r => vs(TAG.logDone, '', r?.ok ? 1 : 0)); break;   // a failure is said by the core, in its one sound queue
      case 'notify': { const t = act.prompt.key === 'ignored' ? tr('vc.ignored', {heard: act.prompt.args[0]}) : act.prompt.key === 'unrecognized' ? tr('vc.unrecognizedToast', {heard: act.prompt.args[0]}) : act.prompt.key === 'no_conn' ? tr('vc.noConnToast') : ''; if (t) toast(t); break; }
      case 'start_timer': clearTimeout(timers.get(act.timer)); timers.set(act.timer, setTimeout(() => vs(TAG.timer, '', act.timer), act.ms)); break;
      case 'cancel_timer': clearTimeout(timers.get(act.timer)); break;
      case 'log': log('vc', act.text); if (act.text === 'empty session timed out') emptyClosedAt = Date.now(); break;
      default: log('vc', `unknown core action ${act.kind}`);
    }
  }

  const navWord = nav => `${nav.unread ? tr('nav.unread') : nav.end ? tr('nav.end') : nav.restart ? tr('nav.restart') : nav.dir === 0 ? tr('nav.again') : nav.whole ? (nav.dir > 0 ? tr('nav.nextMsg') : tr('nav.backMsg')) : nav.dir > 0 ? tr('nav.next') : tr('nav.back')}${nav.count > 1 ? ' ' + nav.count : ''}`;
  const readable = n => n.replace(/[_-]/g, ' ');
  /** The words of a core prompt, in the interface language. */
  function promptText({key, args}) {
    switch (key) {
      case 'no_conn': return tr('say.noConnCmd');
      case 'did_you_mean': return tr('say.didYouMean', {cmd: readable(args[0])});
      case 'try_help': return tr('say.tryHelp');
      case 'help': return args[0];   // the core's text, generated from its command table in the interface language
      case 'not_command': return tr('say.notCommand');
      case 'which': return tr('say.which');
      case 'switch_to': return tr('say.switchTo', {name: readable(args[0])});
      case 'choices': return args.map((n, i) => tr('say.choice', {n: i + 1, name: readable(n)})).join(' ');
      case 'no_agent': return tr('say.noAgent', {name: args[0]});
      case 'paused': return tr('say.paused');
      case 'playing': return tr('say.playing');
      case 'sending_log': return tr('say.sendingLog');
      case 'log_failed': return tr('say.logFailed');
      case 'nav': return navWord({dir: Number(args[0]), count: Number(args[1]), whole: args[2] === '1', unread: args[3] === '1', restart: args[4] === '1', end: args[5] === '1'});
      case 'many': return args.map(promptText).join(tr('sep'));
      default: return '';
    }
  }
  /** One sound at a time (the core serializes them); the microphone ignores speech while it plays, a keyword still interrupts it. */
  function playSound({id, earcon, say: prompt, announce, urgent, waiting}) {
    currentSound = id;
    recorder.setAnswering(prompt?.key === 'which' || !!(prompt?.key === 'many' && prompt.args.some(p => p.key === 'which')));
    // 🧑 2026-12-13 "it doesn't play. starting indicator sound some of the times": every sound is logged when the core asks for it and when it ends, so a missing one shows
    log('audio', `sound ${id}: ${waiting ? 'waiting' : earcon ? 'earcon ' + earcon : urgent ? 'urgent ' + urgent.topic : announce ? 'announce ' + announce : 'say ' + (prompt?.key ?? '')}`);
    if (waiting) { log('audio', 'waiting sound on'); player.ambient(true); return; }   // plays until the core's `stop_sound`
    const done = ms => setTimeout(() => { if (currentSound === id) { currentSound = null; log('audio', `sound ${id} ended`); vs(TAG.soundDone, '', id); } }, ms);
    if (urgent) {   // 🧑 2026-12-02 "the urgent notice plays over my own speech": the core releases it only in standby while the human is silent; this only plays it (three high beeps, then the topic when voice control is on)
      const beeps = EARCON_NOTES.limited.length * EARCON_NOTE_S * 1000;
      player.earcon(EARCON_NOTES.limited, EARCON_NOTE_S);
      if (!urgent.speak) { done(beeps + 700); return; }
      setTimeout(() => { if (currentSound !== id) return; recorder.muteFor(2500, true); player.say(tr('urgent.say', {topic: readable(urgent.topic)})).then(ms => { recorder.muteFor(ms || 0, true); done((ms || 0) + 150); }, () => done(0)); }, beeps + 700);
      return;
    }
    if (earcon) {
      const kind = EARCON_KIND[earcon], notes = EARCON_NOTES[kind] ?? EARCON_NOTES.tick;
      if (kind === 'pulseInput' || kind === 'pulseCommand') showModeBanner(true);
      recorder.beep(kind); done(notes.length * EARCON_NOTE_S * 1000 + 150); return;
    }
    const text = announce ? tr('say.nowOn', {name: announce}) : promptText(prompt);
    // 🧑 indicator sounds "sometimes disappear": speech that could not be made or played falls back to the notice tone, so a notice is never silent
    const tone = () => { if (currentSound !== id) return; log('audio', `spoken ${prompt?.key ?? 'announce'} not played: notice tone instead`); recorder.beep('notice'); done(EARCON_NOTES.notice.length * EARCON_NOTE_S * 1000 + 150); };
    if (!text) { tone(); return; }
    recorder.muteFor(2500 + text.length * 70, true);
    player.say(text).then(ms => { if (!ms) { tone(); return; } recorder.muteFor(ms, true); done(ms + 150); }, tone);
  }
  const say = text => { if (text) player.say(text); };

  // ---- UI: the listening button and the mode bar follow the core's state ----
  function showModeBanner(flash = false) {
    const el = $('mode-banner'); if (!el) return;
    const b = bits(), mode = b & STATE.session ? (b & STATE.command ? 'command' : 'input') : null;
    if (flash) bannerUntil = Date.now() + MODE_BANNER_MS;
    el.hidden = !mode || Date.now() > bannerUntil; if (el.hidden) return;
    el.dataset.mode = mode;
    $('mode-name').textContent = mode === 'command' ? tr('mode.commandTitle') : tr('mode.inputTitle');
    $('mode-hint').textContent = tr(mode === 'command' ? 'mode.commandHint' : 'mode.inputHint', {resume: shownWord('end'), cancel: shownWord('cancel')});
  }
  let vcShown = ['off', 'off'];
  const setVcState = (state, key) => { vcShown = [state, key]; showModeBanner(); const label = tr('vc.' + key); $('listen').dataset.state = state; $('listen-label').textContent = label; $('listen').title = tr('vc.aria', {label}); $('listen').setAttribute('aria-label', tr('vc.aria', {label})); };
  function vcUi() {
    if (!voiceControl) { setVcState('off', 'off'); return; }
    const b = bits();
    if (b & STATE.suspended) setVcState('paused', 'suspended');
    else if (b & STATE.command) setVcState('command', 'command');
    else if (b & STATE.session) setVcState('dictating', lastText ? 'dictating' : 'sayReply');
    else if (utterancePending) setVcState('heard', 'hearing');
    else { const playing = ['playing', 'loading'].includes(player.position().status); setVcState(playing ? 'listening' : 'on', playing ? 'listening' : 'paused'); }
  }

  const recorder = createRecorder({
    kept: ctx.kept,
    pieceMsPerAudioS: () => voice.sttMsPerAudioS(),
    log, pieceTight: () => zulip.lowBudget() || zulip.callsLastMinute() > PIECE_TIGHT_CALLS_PER_MIN, partialReady: () => !pieceBusy && !zulip.rateLimitedForMs() && !zulip.lowBudget() && zulip.callsLastMinute() < PIECE_MAX_CALLS_PER_MIN, onClip: ctx.onClip, onLevel: ctx.onLevel, onBarge, onCommandClip, onDropped,
    onSpeechOnset: (prerollS = 0.6) => { if (!kwsSpotter.ready()) return; kwsSpotter.restart(prerollS); if (bits() & (STATE.command | STATE.choice)) kwsSpotter.restartCommands(prerollS); },
    onKwsAudio: (samples, ownSound, muted) => { kwsSpotter.feed(samples, ownSound, !!(bits() & (STATE.command | STATE.choice)), muted); },
    onEarcon: kind => { if (suspended() && kind !== 'command' && kind !== 'tick') return; player.earcon(EARCON_NOTES[kind], EARCON_NOTE_S, EARCON_GAIN[kind] ?? 0.45); try { navigator.vibrate?.(kind === 'cancel' ? [60, 40, 60] : 0); } catch { /* unsupported (iOS) */ } if (lastHitAt && Date.now() - lastHitAt < 1500) log('lat', `local hit -> ${kind} sound started in ${Date.now() - lastHitAt}ms`); },
  });

  // ---- on-device keywords and commands ----
  function onKwsHit(word) {
    if (!voiceControl || !kwsEnabled() || ctx.dictating()) return;
    lastHitAt = Date.now();
    log('vc', `on-device keyword: ${word}`);
    vs(TAG.keyword, '', KW[word] ?? 3, Date.now());
  }
  function onCommandHit(tag) {
    lastHitAt = Date.now();
    const text = localPhrases.get(tag) ?? COMMAND_TAGS[tag] ?? tag.toLowerCase().replace(/_/g, ' ');
    log('vc', `on-device command: ${text}`);
    lastLocalCommandMs = Date.now(); lastLocalText = text.toLowerCase().replace(/[^a-z0-9 ]/g, '').trim();
    finalText(++utteranceCount, text, 800, 0, 0);
  }
  function setCommands() { const phrases = commandPhrases(model.topics().slice(0, 40).map(t => ctx.topicOf(t.name))); localPhrases = new Map(phrases.map(p => [p.tag, p.say ?? p.text])); kwsSpotter.setCommands(phrases); }
  /** Rebuilds the command spotter ahead of time (in the spotter worker) whenever the agent list changes, so opening command mode never waits for it. */
  // The rebuild runs in the worker (the page is not blocked) but delays the audio behind it, so it waits for a quiet moment (nobody speaking, no session or command mode) and only runs when the phrase list changed.
  function prebuildCommands() {
    clearTimeout(prebuildTimer);
    prebuildTimer = setTimeout(function again() {
      if (!kwsSpotter.ready() || !kwsEnabled() || sessionOpen()) return;
      if (userSpeaking() || bits() & STATE.command || recorder.quietMs() < 1500) { prebuildTimer = setTimeout(again, 1000); return; }
      setCommands();
    }, 2500);
  }
  function armLocalCommands() { if (!kwsSpotter.ready() || !kwsEnabled()) return; setCommands(); kwsSpotter.resetCommands(); }

  // ---- speech: onset, clips, transcripts ----
  function onBarge() {
    if (ctx.dictating() || (suspended() && !sessionOpen())) return;
    lastOnsetUtt = ++utteranceCount;
    if ((bits() & STATE.session) && !(bits() & STATE.command)) { replyUtts.add(lastOnsetUtt); if (replyUtts.size > 50) replyUtts.delete(replyUtts.values().next().value); }
    log('vc', `speech detected while ${player.position().status}${sessionOpen() ? ' (session open)' : ''}; on-device spotter ${kwsSpotter.ready() ? 'ready' : kwsSpotter.state().status}`);
    utterancePending = true; clearTimeout(utteranceTimer); utteranceTimer = setTimeout(utteranceDone, 6000);
    talking = lastOnsetUtt; talkingSince = Date.now(); planJoin();
    vs(TAG.onset, '', lastOnsetUtt);
  }
  /** The recorder dropped the clip of the speech just reported (under 250 ms of speech): the core hears that it is over, else it counts the human as speaking (no waiting sound, reading held). */
  function onDropped() {
    if (lastOnsetUtt === null || lastOnsetUtt === undefined || holdsReading() || (bits() & STATE.choice)) return;
    const utt = lastOnsetUtt; lastOnsetUtt = null;
    log('vc', `speech ${utt} was too short for a clip: over`);
    vs(TAG.failed, '', utt); utteranceDone();
  }
  const utteranceDone = () => { utterancePending = false; clearTimeout(utteranceTimer); vcUi(); if (!userSpeaking()) ctx.maybeAutoplay(); };
  /** A command clip transcribed ahead (`meta.early`, the silence after it not over yet): its utterance, and the answer, which is the final one when no more was said. */
  let clipUtt = null, early = null;
  /** The utterance a clip or growing piece belongs to: the onset it follows, or a new one. */
  function uttOf(meta) {
    if (meta.clip !== undefined && clipUtt?.clip === meta.clip) return clipUtt.utt;
    if (meta.piece && pieceUtt.has(meta.piece.id)) return pieceUtt.get(meta.piece.id);
    const utt = lastOnsetUtt ?? ++utteranceCount; lastOnsetUtt = null;
    if (meta.piece) pieceUtt.set(meta.piece.id, utt);
    if (meta.early) clipUtt = {clip: meta.clip, utt};
    return utt;
  }
  const threadLines = () => model.threads().map(t => [t.name, t.maxId, t.unread, t.prio ?? '', +t.closed, +t.urgent].join('\t')).join('\n');   // the core orders and filters them
  function finalText(utt, text, speechMs, noSpeech, logprob) { vs(TAG.threads, threadLines()); vs(TAG.final, text, utt, speechMs, noSpeech, logprob); }

  /** Every start-word clip costs a Zulip upload plus messages: cap them, and back off in a noisy room instead of exhausting the rate limit. */
  /** 🧑 "the web app uploads short (<=5 s) background-noise snippets when the noisy-room detector fires". Off with `voice2-noise-keep` false; the relay keeps them 7 days for the noise-suppression evaluation, never transcribes them. */
  function keepNoise(blob, ms = 0) {
    if (!blob || ms > NOISE_SNIPPET_MAX_MS || (store.get('voice2-noise-keep', null) ?? true) === false) return;
    voice.stt(blob, undefined, false, {noise: true}).then(r => log('vc', r.ok ? 'noise snippet kept by the relay' : `noise snippet not kept: ${r.error}`));
  }
  function noteStartResult(useful, blob, ms) {
    emptyRun = useful ? 0 : emptyRun + 1;
    if (emptyRun >= EMPTY_RUN_BACKOFF && Date.now() > backoffUntil) { backoffUntil = Date.now() + BACKOFF_MS; recorder.setBackoff(true); keepNoise(blob, ms); log('vc', `noisy room: ${emptyRun} useless clips in a row, stricter detection for 60 s`); setTimeout(() => { recorder.setBackoff(false); emptyRun = 0; }, BACKOFF_MS); }
  }
  let startPolicy = null;
  /** 🧑 full stops in the middle of dictated sentences: a reply is cut into pieces at pauses, and the recognizer ends each with a full stop. While the human still talks, the pieces
   * behind the open one are transcribed again as one recording (at most JOIN_MAX_MS); the core takes the new text only where it says the same (`rejoin`).
   * Wrong stops at pauses inside sentences fall from 15 of 18 to 3 of 17 (real hesitations). It takes the recognizer about 5 s, and as a normal job it made the last 2 s of a reply wait
   * 3.7 s longer (M1, 2026-12-24): so it is a background job, which lets every other clip go first (wstt with `--background`), and starts once the human has talked on for JOIN_AFTER_MS.
   * Measured again there with that: a 2 s clip takes 0.89 s behind a join, 0.88 s alone, so it is on; `voice2-join` false turns it off. */
  const JOIN_MAX_MS = 20000, JOIN_AFTER_MS = 1000, JOIN_RETRY_MS = 300;
  let joinTimer = 0, joinDue = false, talkingSince = 0, talking = null;   // `talking`: the utterance now spoken, null once its clip is there
  let joinedPart = null, joining = false;   // {first, last, blobs, ms}: the final pieces up to the newest, as far as they go in one recording
  function rejoin(blob, meta, utt) {
    if (store.get('voice2-join', true) === false || !sessionOpen() || (bits() & STATE.command)) return;
    const prev = joinedPart && joinedPart.last === utt - 1 && joinedPart.ms + meta.ms <= JOIN_MAX_MS ? joinedPart : null;
    joinedPart = prev ? {first: prev.first, last: utt, blobs: [...prev.blobs, blob], ms: prev.ms + meta.ms} : {first: utt, last: utt, blobs: [blob], ms: meta.ms};
    joinDue = !!prev; planJoin();
  }
  /** Joins when the human has talked on long enough; asked when a part is final and when speech starts, whichever is later. */
  function planJoin(waitMs = JOIN_AFTER_MS - (Date.now() - talkingSince)) {
    clearTimeout(joinTimer);
    if (joinDue && talking !== null && talking > joinedPart.last) joinTimer = setTimeout(() => joinParts().catch(error => log('vc', `joining parts failed: ${error.message}`)), Math.max(0, waitMs));
  }
  async function joinParts() {
    if (talking === null || closing || !sessionOpen() || (bits() & STATE.command)) return;   // the next part takes these along
    if (joining || pieceBusy) { planJoin(JOIN_RETRY_MS); return; }
    if (zulip.rateLimitedForMs() || zulip.lowBudget() || zulip.callsLastMinute() >= PIECE_MAX_CALLS_PER_MIN) return;
    const {first, last, blobs: parts, ms} = joinedPart, t = Date.now(); joining = true; joinDue = false;
    try {
      const r = await voice.stt(await joinWavs(parts), getLang() === 'zh' ? DOMAIN_PROMPT_ZH : DOMAIN_PROMPT, false, {lang: sttLang(), background: true});
      log('vc', `parts ${first}-${last} (${Math.round(ms)}ms) heard again as one in ${Date.now() - t}ms: ${r.ok ? `"${r.text}"` : r.error}`);
      if (r.ok && sessionOpen()) vs(TAG.joined, r.text, first, last);
    } finally { joining = false; }
  }
  async function onCommandClip(blob, meta = {}) {
    if (ctx.dictating() || (suspended() && !sessionOpen())) return;
    meta = {...meta, endAt: Date.now()};   // the clip's window, for whether the waiting sound played during it (it may start again while we wait below)
    // the utterance is bound before any wait: an onset during the wait below is the next speech's, and taking it gave this clip that speech's id
    // (its `failed` ended the next speech in the core, whose reply piece then came under an id with no onset: the end word sent before its transcript, which was lost)
    const utt = uttOf(meta), final = !meta.early && (!meta.piece || !!meta.final);
    if (meta.early) { transcribeEarly(blob, meta, utt).catch(error => log('vc', `early transcript failed: ${error.message}`)); return; }
    const standby = !(bits() & (STATE.session | STATE.choice)) && !replyUtts.has(utt);
    if (standby && kwsSpotter.ready() && kwsEnabled() && Date.now() - lastHitAt > (meta.ms ?? 0) + 1500) { await new Promise(r => setTimeout(r, LATE_HIT_WAIT_MS)); if (ctx.dictating()) { vs(TAG.failed, '', utt); return; } }   // 🧑 2026-11-26 a start word's hit arrived 0.1 s after its clip was dropped as keyword-less
    if (final && talking !== null && utt >= talking) talking = null;
    blobs.set(utt, blob); if (blobs.size > KEPT_CLIPS) blobs.delete(blobs.keys().next().value);
    clipsInFlight++; if (meta.piece && !final) pieceBusy = true;
    try { await transcribe(blob, meta, utt, final); }
    finally { clipsInFlight--; if (meta.piece) pieceBusy = false; utteranceDone(); }
  }
  /** The words of a command before the silence that ends its clip is over: the core acts on a whole command at once, else waits for the clip. */
  async function transcribeEarly(blob, meta, utt) {
    const answer = voice.stt(blob, getLang() === 'zh' ? ZH_COMMAND_PROMPT : EN_HINT, false, {patient: true, lang: sttLang()});
    early = {clip: meta.clip, speechMs: meta.speechMs, answer};
    const r = await answer;
    if (!r.ok || !(bits() & STATE.command)) return;
    log('vc', `heard early "${r.text}" (${Math.round(meta.ms)}ms)`);
    vs(TAG.threads, threadLines()); vs(TAG.partial, r.text, utt);
  }
  /** Uploads one clip and gives the core its transcript; the core decides what it means. */
  async function transcribe(blob, meta, utt, final) {
    // speech that began in the reply is the reply's even when the reply was sent by hand before its clip ended: never the start-word path (where a clip may be dropped unheard)
    const inReply = replyUtts.has(utt);
    if (final) replyUtts.delete(utt);
    const standby = !(bits() & (STATE.session | STATE.choice)) && !inReply;
    if (final) vs(TAG.clipEnd, '', utt);   // 🧑 2026-12-06 the speech is over; the transcript comes later and must not hold reading meanwhile
    log('vc', `clip ${Math.round(meta.ms ?? 0)}ms (${Math.round(meta.speechMs ?? 0)}ms speech) ${sessionOpen() ? 'in reply' : choiceOpen() ? 'for the question' : 'for the start word'}`);
    const ahead = final && meta.clip !== undefined && early?.clip === meta.clip && early.speechMs === meta.speechMs ? await early.answer : null;   // nothing was said since: the answer is there or on its way
    if (ahead?.ok) {
      log('vc', `heard "${ahead.text}" (transcribed ahead)`);
      vs(TAG.threads, threadLines()); vs(TAG.final, ahead.text, utt, meta.speechMs ?? 0, ahead.noSpeechProb ?? 0, ahead.avgLogprob ?? 0);
      return;
    }
    if (standby) {
      // 🧑 "it's very difficult to trigger command mode": during playback the spotter often misses the keyword; a short clip then still goes to the server (at most 6 a minute).
      const playing = ['playing', 'loading'].includes(player.position().status), noHit = kwsSpotter.ready() && kwsEnabled() && Date.now() - lastHitAt > (meta.ms ?? 0) + 1500;
      while (serverChecks.length && serverChecks[0] < Date.now() - 60000) serverChecks.shift();
      // the core decides (`app.rs` `start_clip`): never a server check for a clip recorded over our own waiting sound (its echo spent the checks: 🧑 2026-12-10 "It randomly got rid of my input")
      // 🧑 2026-12-18 "I keep getting cut off": read at decision time, the flag saw the waiting sound that started again after the clip, and every clip over it was dropped (log 03:08Z);
      // now it is whether it played during the clip, and the core lets the human's (loud or long) clips through, dropping only the echo's quiet short ones
      const end = meta.endAt ?? Date.now(), waiting = player.ambientWithin ? player.ambientWithin(end - (meta.ms ?? 0), end) : player.ambientOn();
      const what = (startPolicy ??= appPolicy(ctx.core)).startClip({noHit, waiting, emptyGrace: emptyGrace(), peak: blob?.peak ?? 0}, meta.speechMs ?? 0, serverChecks.length);
      if (what === 'check') { serverChecks.push(Date.now()); log('vc', `start-word clip with no local keyword${waiting ? ' over the waiting sound' : playing ? ' during playback' : ''}: checking on the server`); }   // 🧑 2026-12-02 "command mode often doesn't trigger": a short clip is checked on the server also when nothing plays
      else if (what === 'drop') { log('vc', `start-word clip with no local keyword${waiting ? ' over the waiting sound (its echo: quiet and short)' : ''}: not uploaded`); vs(TAG.failed, '', utt); return; }
      startWordUploads = startWordUploads.filter(t => Date.now() - t < 60000);
      if (startWordUploads.length >= UPLOADS_PER_MIN || zulip.rateLimitedForMs() > 0) { log('vc', `dropped a clip without uploading (${startWordUploads.length} uploads this minute)`); vs(TAG.failed, '', utt); return; }
      startWordUploads.push(Date.now());
    }
    const b = bits(), command = !!(b & STATE.command) || !!(b & STATE.choice), reply = (!!(b & STATE.session) && !(b & STATE.command)) || inReply;
    const prompt = getLang() === 'zh' ? (command ? ZH_COMMAND_PROMPT : DOMAIN_PROMPT_ZH) : reply && (meta.speechMs ?? 0) >= 1500 ? DOMAIN_PROMPT : EN_HINT;   // names no control word: the model echoes it on noise
    let r = await voice.stt(blob, prompt, !(b & (STATE.session | STATE.choice)), {patient: !!meta.final || (!meta.piece && sessionOpen()), lang: sttLang(), preview: !final});
    // 🧑 "if the front end. Detects something like the start words. But confidence is low. Then. We should request the backend to do it again. And confirm."
    if (r.ok && standby && (r.noSpeechProb > 0.6 || r.avgLogprob < -1.0) && Date.now() - lastHitAt < 3000) { log('vc', 'local start-word hit with low server confidence; retrying backend transcription'); const retry = await voice.stt(blob, undefined, true, {lang: sttLang()}); if (retry.ok) r = retry; }
    // 🧑 2026-12-13 "The web app currently eats my input": a network blip on the upload dropped a reply clip (log 03:23:38); retry a final clip twice before giving up
    for (let i = 0; !r.ok && final && i < 2; i++) { log('vc', `stt failed: ${r.error}; retry ${i + 1}`); await new Promise(res => setTimeout(res, 1500 * (i + 1))); r = await voice.stt(blob, prompt, !(b & (STATE.session | STATE.choice)), {patient: true, lang: sttLang()}); }
    if (!r.ok) { log('vc', `stt failed: ${r.error}`); if (final) vs(TAG.unheard, '', utt); return; }   // a failed refresh is only a missed preview
    if (meta.piece && meta.piece.seq <= 1 && !final && (meta.speechMs ?? 0) < 1000 && r.text.trim().length <= 4) { log('vc', `dropped a short first preview "${r.text.trim()}"`); return; }   // noise before the words
    // An on-device phrase only speeds a command up: the whole clip is always transcribed, and only a transcript that is just that phrase again is not run twice.
    if (!meta.piece && lastLocalCommandMs && Date.now() - lastLocalCommandMs < (meta.ms ?? 0) + 800 && lastLocalText && r.text.toLowerCase().replace(/[^a-z0-9 ]/g, '').trim() === lastLocalText) {
      log('vc', `clip "${r.text}" is the on-device command ${lastLocalText} again: not run twice`); vs(TAG.failed, '', utt); return;
    }
    log('vc', `heard "${r.text}" (speech ${Math.round(meta.speechMs ?? 0)}ms, no_speech ${r.noSpeechProb?.toFixed(2)}, logprob ${r.avgLogprob?.toFixed(2)})`);
    vs(TAG.threads, threadLines());
    const before = bits();
    if (final) blobs.delete(utt);
    vs(final ? TAG.final : TAG.partial, r.text, utt, meta.speechMs ?? 0, r.noSpeechProb ?? 0, r.avgLogprob ?? 0);
    if (final && meta.piece && reply) rejoin(blob, meta, utt);
    if (standby) noteStartResult(!!(bits() & (STATE.session | STATE.choice)) || !!(before ^ bits()), blob, meta.ms);
  }
  /** Speech within 3 s after an empty session closed is uploaded as the reply even without a hit (the core decides). */
  let emptyClosedAt = 0;
  const emptyGrace = () => Date.now() - emptyClosedAt < 3000;

  // ---- on/off ----
  // 🧑 2026-12-20 "when I chose language to be English. The keyword detection should expect English": English interface: every transcript is English (replies too); Chinese interface: detected
  const sttLang = () => getLang() === 'zh' ? undefined : 'en';
  const kwsConfig = () => ({lang: getLang() === 'zh' ? 'zh' : 'en', words: Object.fromEntries(Object.keys(ROLE_KEY).map(r => [r, shownWord(r)]))});
  function reloadKwsForWords() { if (kwsSpotter.ready() || kwsSpotter.state().status === 'loading') { kwsSpotter.unload(); if (voiceControl && kwsEnabled()) loadKws(); } }
  async function loadKws(retry = true) {
    const r = await kwsSpotter.load(kwsConfig());
    if (r.ok) setCommands();   // the only build: the phrase list is fixed (no agent names), made while the model loads
    if (!r.ok && retry && voiceControl && kwsEnabled()) { setTimeout(() => { if (voiceControl && kwsEnabled() && !kwsSpotter.ready()) loadKws(false); }, 8000); }
    if (!r.ok && voiceControl) { toast(tr('vc.kwsFailed')); setTimeout(() => $('set-kws').checked = kwsEnabled(), 0); }
  }
  async function setVoiceControl(on, save = true) {
    if (on) ctx.turn.take();
    voiceControl = on; voiceListening = on; if (save) store.set('voice2-vc', on); vs(TAG.voiceOn, '', on ? 1 : 0);
    $('set-voice').checked = on; vcUi();
    if (!on) { recorder.listen(false); kwsSpotter.unload(); return; }
    if (kwsEnabled()) loadKws(); else log('kws', 'on-device start word is OFF in Settings: start words take the server path (slower)');
    const r = await recorder.listen(true);
    if (r.ok && !r.running) { voiceListening = false; setVcState('waiting', 'tap'); log('vc', 'armed, waiting for a tap'); return; }
    if (!r.ok) { toast(r.error); player.say(tr('say.micStopped')); voiceControl = false; store.set('voice2-vc', false); $('set-voice').checked = false; vs(TAG.voiceOn, '', 0); }
    log('vc', `voice control ${r.ok ? 'on' : 'failed'}`);
    if (r.ok && r.running) recorder.beep('ready');
  }
  pushConfig();
  vs(TAG.voiceOn, '', voiceControl ? 1 : 0);
  setInterval(() => showModeBanner(), 500);   // hides the bar after MODE_BANNER_MS or when the session ends
  setInterval(() => { if (ctx.dictating() !== dictatingSent) { dictatingSent = ctx.dictating(); vs(TAG.dictating, '', dictatingSent ? 1 : 0); } }, 200);

  // ---- settings sheet ----
  const ROLE_FIELD = {start: 'set-start', command: 'set-cmd', end: 'set-phrase', cancel: 'set-cancel'};
  const renderWordFields = () => { for (const [role, id] of Object.entries(ROLE_FIELD)) { $(id).value = savedWord(role); $(id).placeholder = roleDefault(role); } };
  for (const [role, id] of Object.entries(ROLE_FIELD)) $(id).onchange = e => { const v = e.target.value.trim(); store.set(ROLE_KEY[role], hasHan(v) ? v : v.toLowerCase()); renderWordFields(); pushConfig(); reloadKwsForWords(); };
  renderWordFields();
  onLangChange(() => { renderWordFields(); pushConfig(); reloadKwsForWords(); });
  $('set-silence').value = store.get('voice2-long-silence-s', LONG_SILENCE_DEFAULT_S);
  $('set-silence').onchange = e => { store.set('voice2-long-silence-s', Math.max(0, Number(e.target.value) || 0)); pushConfig(); };
  $('set-kws').checked = kwsEnabled();
  { const box = $('set-switch-confirm'); if (box) { box.checked = store.get('voice2-switch-confirm', false); box.onchange = e => { store.set('voice2-switch-confirm', e.target.checked); pushConfig(); }; } }
  $('set-kws').onchange = e => { store.set('voice2-kws', e.target.checked); if (e.target.checked && voiceControl) loadKws(); else if (!e.target.checked) kwsSpotter.unload(); };
  $('set-voice').onchange = e => setVoiceControl(e.target.checked);
  $('listen').onclick = e => { e.stopPropagation(); setVoiceControl(!voiceControl); toast(voiceControl ? tr('vc.on') : tr('vc.offToast')); };

  return {
    recorder, kws: kwsSpotter, userSpeaking, prebuildCommands, cancelWord, commandWord, zhWords, shownWord,
    /** Where opening `name` goes (urgent-channel threads redirect to the agent's thread): the core's answer, or null. */
    redirect(name) { vs(TAG.threads, threadLines()); return vcore.redirect(name); },
    /** A switch happened (any way): the core clicks or says "Now on X", then reading follows. */
    // 🧑 2026-12-18 "Switching agent does not play any notification sound that says. Now, at something something agent anymore. This is a regression": since 32317e0 the core
    // announces a voice switch itself, and a switch by hand only when the shell tells it (tag 22, as nvim does); the web never did. It tells it for every switch, after the change:
    // the core says "Now on X" once (a voice switch's own announce is the same one)
    /** The shown thread is about to change (before the app saves its box): the thread left keeps only the draft it had before the reply; the reply's text is the core's. */
    leavingThread() { if (!closing && sessionOpen() && !(bits() & STATE.command)) setDraft(base); },
    announceSwitch(topic) {
      // the box now shown is the new thread's: the open reply is drawn after its draft (the core draws it again), the draft left behind is kept for a reply bound there
      if (sessionOpen() && !(bits() & STATE.command) && baseThread !== topic) { if (baseThread) basesLeft[baseThread] = base; base = draft.value; baseThread = topic; } vs(TAG.threads, threadLines()); vs(TAG.thread, topic, model.unreadAgentMessages(topic).length ? 1 : 0); vs(TAG.announce, topic); },   // any unread, also one with nothing to say (an amh footer): the core then asks for autoplay, which marks it read (🧑 2026-12-14)
    /** The player's status changed: reading progress for the core. */
    playback(status) { if (status === 'playing' || status === 'loading') vs(TAG.chunkStarted); else vs(TAG.chunkEnded, '', 1); },
    /** An app swap: this version lets go of the microphone without closing it (the next one takes it from `kept`) and frees the spotter. */
    detach() { recorder.detach(); kwsSpotter.unload(); },
    enabled: () => voiceControl,
    /** Words or audio of a reply are still on the way: a swap now would lose them. */
    unfinished: () => !!(bits() & STATE.unfinished),
    suspended,
    /** For tests and the debug page: what the device or the transcript would deliver. */
    hear: {clip: onCommandClip, speech: onBarge, keyword: onKwsHit, commands: text => finalText(++utteranceCount, text, 800, 0, 0), on: () => { if (voiceControl) return; ctx.turn.take(); voiceControl = true; vs(TAG.voiceOn, '', 1); }, onset: utt => vs(TAG.onset, '', utt), failed: utt => vs(TAG.failed, '', utt)},
    sessionOpen, holdsReading,
    /** 🧑 2026-12-06 "the core owns every sound": the app asks for an earcon (`updated`, `interrupted`, `disconnected`, `limited`, `nothing`, `error`, `tick`, ...) and the core queues, drops or plays it. */
    cue: kind => vs(TAG.cue, kind),   // spoken by the core: `upload_failed`, `transcribe_failed`, `no_previous`, `no_other`, `nothing`, `updated`, `limited`, ...; `interrupted` throttled by the core; `error` plays nothing
    /** The reading's audio is loading or retrying (or no longer): the core starts the waiting sound after 150 ms, never offline, in a session, while dictating or over speech. */
    loading: on => vs(TAG.loading, '', on ? 1 : 0),
    /** The connection is `live`, `retrying` or `offline`: the core says "Connection lost." once (then silence) and "Reconnected." */
    conn: state => vs(TAG.connection, '', CONN[state] ?? CONN.retrying),
    /** The reading ran out by itself: the core plays the end beep (not in a session). */
    queueEnd: () => vs(TAG.queueEnd),
    /** Autoplay was switched: the core's own resume after a switch follows it (a voice "play" still plays). */
    autoplayChanged: () => pushConfig(),
    /** An agent message arrived in the thread shown: the core knows by its ids whether it replaces a deleted one (then it answers `read_from`). */
    messageArrived: m => vs(TAG.message, '', 1, m.id, m.sender_id),
    /** 🧑 "Playback cuts off mid-message while reading an agent's reply.": message `id` of `sender` was deleted while its chunk `chunk` was read; the app stopped its speech. The core waits for a replacement, then reads it from that chunk or reads on. */
    messageDeleted: (id, sender, chunk) => vs(TAG.deleted, '', id, sender, chunk),
    /** A deleted message's replacement is awaited or about to be read: the app starts no reading of its own. */
    replacing: () => !!(bits() & STATE.replacing),
    /** An urgent message arrived in `topic`: the core says when it may be heard. */
    urgent: topic => vs(TAG.urgent, topic),
    /** For a live swap: the core's whole state (`core`, see `Core::save`) and what the shell keeps beside it. */
    snapshot: () => ({session: sessionOpen(), command: !!(bits() & STATE.command), core: vcore.save(), base, lastText}),
    /** The next version reopens what was open: the core is new, so the keyword that opens it is replayed (the draft is read back from the store). */
    resume(s) {
      if (!s) return;
      const before = bits(), acts = s.core ? vcore.load(s.core) : null;
      if (!acts) { if (voiceControl && (s.session || s.command)) { vs(TAG.voiceOn, '', 1); vs(TAG.keyword, '', s.session ? KW.ATTENTION : KW[commandWord().toUpperCase()] ?? KW.TORNADO, Date.now()); } return; }   // a snapshot of another version or none: the open mode is opened again by its word
      ({base = '', lastText = ''} = {base: s.base, lastText: s.lastText});
      pushConfig();   // the state brings the settings of the version it was saved in: the words of this one count (2026-12-23, the swapped defaults)
      for (const act of acts) perform(act);   // the timers that were pending go on with what remained of them
      syncAfter(before);
      if (voiceControl) vs(TAG.voiceOn, '', 1);   // utterance numbers start again in this version; an open session stays open
      log('vc', `voice core restored from the previous version${sessionOpen() ? ' (session open)' : ''}`);
    },
    micQuietMs: () => recorder.quietMs(),
    /** A saved "on" re-arms after reload: try at once, else on the first tap anywhere. */
    relocalize() { setVcState(...vcShown); },
    async start() {
      if (!voiceControl) return;
      $('set-voice').checked = true; setVcState('waiting', 'tap');
      if (await ctx.turn.ask()) setVoiceControl(true); else { setVoiceControl(false, false); toast(tr('toast.otherTabHas')); }   // another tab listens or reads: this one waits until it is asked to
    },
    /** Another tab took the turn: this one stops listening; the saved setting stays. */
    yield() { if (voiceControl) setVoiceControl(false, false); },
    onGesture() { if (voiceControl && !recorder.active() && !voiceListening) setVoiceControl(true); },
    soundLeftMs: () => recorder.earconLeftMs(),
    /** The draft was sent by hand: a later timer must not send it again. */
    closeForManualSend() { if (sessionOpen() && !closing) { vs(TAG.tap, '', 0); log('vc', 'draft sent by hand: voice session closed'); } },
    debugLine: () => `${suspended() ? 'SUSPENDED by pause (command word + resume to continue); ' : ''}on-device start word: setting ${kwsEnabled() ? 'on' : 'OFF'}, ${kwsSpotter.state().status}${kwsSpotter.state().detail ? ' (' + kwsSpotter.state().detail + ')' : ''}`,
  };
}
