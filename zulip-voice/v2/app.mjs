/** Wires the model, Zulip events, voice service, player, voice control and DOM: feed, playback order, read state, switching, sending. Behavior is described in `design.md`. */
import {createLog} from './log.mjs';
import {createLatency} from './latency.mjs';
import {createZulip, createEvents, loadCore} from './zulip.mjs';
import {useCore} from './text.mjs';
import {createVoice} from './voice.mjs';
import {createSender, createNav, navFromLegacy, appPolicy, READ, createTap, TAP, createDirectives} from './vcore.mjs';
import {createPlayer} from './player.mjs';
import {createTurn} from './turn.mjs';
import {createModel, parsed, itemsOf} from './model.mjs';
import {createPhotos, dropped, isLocalPath} from './photos.mjs';
import {hideAllAttachments, agentEl, mineEl, setUnread, topicRow, oldRow, ago} from './view.mjs';
import {store} from './store.mjs';
import {ACCOUNT_KEY, login, completeAccount, ensureRelayMuted} from './account.mjs';
import {$, toast, showBanner, hideBanner, bannerKind, flash, drawLevel} from './chrome.mjs';
import {createReads} from './reads.mjs';
import {createVoiceControl} from './voicecontrol.mjs';
import {createDictation} from './dictation.mjs';
import {rankTopics} from './grammar.mjs';
import {createRecent, netKind} from './recent.mjs';
import {shouldReport, reportText} from './playwait.mjs';
import {t, applyStatic, onLangChange, setLang, getLang} from './i18n.mjs';
import {renderPanel as renderKwPanel, renderHelp as renderKwHelp, valid as validKeywords} from './keywords.mjs';

const BUILD = 'v2.0';
/**
 * One app version. `kept` holds the live resources of the page (microphone, audio elements, keyword scripts), `handoff` the previous version's state (null at first load),
 * `host` the stable shell (`boot.mjs`). Returns `{stop, idle}`: `stop()` tears this version down (the shell removes its timers and listeners) and returns the handoff.
 * The body is deliberately not indented: it was the module's top level.
 */
export async function start({kept, handoff, host}) {
applyStatic();   // the interface language (saved setting, else the browser's) before anything is shown
// the sign-in language switch works before anything else is loaded
const syncLangBtns = () => { for (const b of document.querySelectorAll('.langbtn')) b.setAttribute('aria-pressed', String(b.dataset.setlang === getLang())); };
for (const b of document.querySelectorAll('.langbtn')) b.onclick = () => setLang(b.dataset.setlang);
onLangChange(syncLangBtns); syncLangBtns();
const log = createLog();
const lat = createLatency(log);
addEventListener('error', e => log('err', `${e.message} @${e.filename?.split('/').pop()}:${e.lineno}`));
addEventListener('unhandledrejection', e => log('err', `unhandled: ${e.reason?.message ?? e.reason} @ ${String(e.reason?.stack ?? '').split('\n').slice(0, 3).join(' | ')}`));   // the stack says where, for the next report

// ---- boot ----
let cfg = store.get(ACCOUNT_KEY, null);
if (!cfg) { $('opening')?.remove(); cfg = await login(store, log); }
if (new URL(cfg.site).protocol !== 'https:') throw Error('Zulip must use HTTPS');
const zulip = createZulip(cfg, log);
const core = await loadCore();
useCore(core);   // message chunking and speech text are the core's
const snd = createSender(core);   // the Rust core (WASM): connection, outbox and playback decisions
$('app').hidden = false; $('opening')?.remove();
cfg = await completeAccount(cfg, zulip, store);

const model = createModel(cfg);
let lastDelayToastMs = 0;
const voice = createVoice({zulip, cfg, log, onPosted: id => events.posted(id), onOverdue: op => events.overdue(op), onPostFailed: atMs => events.postFailed(atMs), onDelay: ms => { if (Date.now() - lastDelayToastMs > 8000) { lastDelayToastMs = Date.now(); toast(t('toast.rateDelay', {s: Math.ceil(ms / 1000)})); } }});
let current = store.get('voice2-topic', null);
let autoplay = store.get('voice2-autoplay', true);
// A hideable left panel: wide screens dock the picker as a sidebar (non-modal dialog); the choice is per device
const SIDE_MIN_PX = 900;
const sideMq = window.matchMedia(`(min-width: ${SIDE_MIN_PX}px)`);
let sideOn = store.get('voice2-side', true), wasDocked = false;
const docked = () => sideMq.matches && sideOn;
let rate = store.get('voice2-rate', 1);
let follow = true, nowMsgId = null, nowIdx = -1, hasEarlier = false, voiceState = {ok: null, text: 'checking'};
/** `[switch: TASK]` directives are the core's (`directive.rs`): when one fires, and the ids acted on (persisted: each fires at most once ever). This page carries out its answer. */
const directives = createDirectives(core);
directives.restore(store.get('voice2-acted', []));
const locals = new Map();
const els = new Map();
const feed = $('feed');
const policy = appPolicy(core), nav = createNav(core);
// Where listening stopped and where a skip goes are the core's (`nav.rs`); it says when that changed, and the page keeps its text across reloads and swaps.
// once, from a build before the core kept positions: `voice2-pos` (resume and autoplay's position), `voice2-last`, `voice2-wm:<topic>`
if (store.get('voice2-nav', null) === null) {   // once, from a build before the core kept positions
  let wm = {};
  try { wm = Object.fromEntries(Object.keys(localStorage).filter(k => k.startsWith('voice2-wm:')).map(k => [k.slice(10), store.get(k, null)])); } catch { /* no storage */ }
  const blob = navFromLegacy(store.get('voice2-pos', null), store.get('voice2-last', null), wm);
  if (blob) store.set('voice2-nav', blob);
}
nav.restore(store.get('voice2-nav', ''));
const navKeep = o => { if (o.persist !== null) store.set('voice2-nav', o.persist); return o; };
const navEv = (head, topic = current) => topic ? navKeep(nav.event(topic, head)) : null;
const planMsgs = () => model.agentMessages(current).map(m => ({id: m.id, mine: false, read: !!m.flags?.includes('read'), chunks: itemsOf(m).length}));
/** Asks the core about the thread shown, its messages told first. */
let skipTarget = null, skipTimer;   // the target shown while taps go on (the core keeps it, `nav.rs`), and the timer that tells the core they stopped
/** The chunk a reading of the thread shown was cut off in, its message unread (the core's; nothing changes). */
const navCut = () => { if (!current) return null; nav.msgs(current, planMsgs()); return nav.cut(current); };
const navAsk = head => { nav.msgs(current, planMsgs()); return navKeep(nav.ask(current, head)); };
const itemsFor = queue => queue.flatMap(({msgId, idx}) => { const m = model.find(msgId); return m ? itemsOf(m, idx) : []; });
const reads = createReads({zulip, model, store, core, onChange: () => renderUnread()});
const tap = createTap(core);   // the human's hold and the play tap's override (`tap.rs`)   // the core owns the read state (`read.rs`)

// ---- channels: AMH plus the other subscribed channels the user includes (Settings). A non-AMH topic's key is "channel · topic". ----
const channelNames = new Map(Object.entries(store.get('voice2-subs', {})).map(([id, n]) => [Number(id), n]));   // stream id -> name, from the subscriptions (cached)
const keyInfo = new Map();   // topic key -> {streamId, topic}
const isOurChannel = id => id !== cfg.streamId && id !== cfg.relayStreamId && channelNames.has(id) && includedChannels().includes(id);
/** Subscribed channels offered by default: everything except AMH, the relay and test channels. */
const mutedChannels = new Set(store.get('voice2-muted-subs', []));
const defaultChannels = () => [...channelNames].filter(([id, n]) => !mutedChannels.has(id) && id !== cfg.streamId && id !== cfg.relayStreamId && !/^(voice-|vtest)/i.test(n)).map(([id]) => id);
const includedChannels = () => store.get('voice2-channels', null) ?? defaultChannels();   // no UI: only tests pin it; default: every subscribed, non-muted channel except the relay and test ones: all topics in one recency-sorted list
const keyFor = (streamId, topic) => { if (streamId === cfg.streamId) return topic; const key = `${channelNames.get(streamId)} · ${topic}`; keyInfo.set(key, {streamId, topic}); return key; };
/** A message with its topic replaced by the key (the model, caches and the UI only know keys). */
const ing = m => m.stream_id === cfg.streamId || m.t0 !== undefined ? m : {...m, t0: m.subject, subject: keyFor(m.stream_id, m.subject)};
const streamOf = key => keyInfo.get(key)?.streamId ?? cfg.streamId, topicOf = key => keyInfo.get(key)?.topic ?? key;

const cache = store.get('voice2-cache', null);
if (cache) {   // an older build cached channel-topic messages twice (also without their "channel · topic" key): drop the unkeyed copies and the rows they made
  const keyed = new Set();
  for (const list of Object.values(cache.msgs ?? {})) for (const m of list) if (m.t0 !== undefined) keyed.add(m.id);
  for (const [name, list] of Object.entries(cache.msgs ?? {})) {
    cache.msgs[name] = list.filter(m => m.t0 !== undefined || !keyed.has(m.id));
    if (!cache.msgs[name].length) { delete cache.msgs[name]; cache.topics = (cache.topics ?? []).filter(t => t.name !== name); }
  }
  for (const list of Object.values(cache.msgs ?? {})) for (const m of list) if (m.t0 !== undefined) keyInfo.set(m.subject, {streamId: m.stream_id, topic: m.t0}); model.restore(cache); current ??= cache.current; }

{ const r = store.get('voice2-routing', null); if (r) useRouting(r); }   // the order and the retired threads as last told: the list is right from the first draw

const turn = kept.turn ??= createTurn({log});   // one tab speaks or listens at a time
const player = createPlayer({core, kept,
  log, voice, mayPlay: () => policy.mayPlay({saying: player.saying(), sessionOpen: vctl.holdsReading(), dictating: dictation.active(), tapForce: tap.force(), midMessage, speaking: vctl.userSpeaking()}),   // the core decides (`app.rs`): no message audio starts while a prompt is being made or spoken; background speech holds back only a new message's start, never one being read; a play tap overrides it
  onItemStart(item) { tap.step(TAP.started); midMessage = !item.last; log('audio', `start ${item.key}`); lat.finish('play:' + item.msgId, 'ready+playing'); navEv(`S ${item.msgId} ${item.idx}`); if (skipTarget) return; reads.started(item.msgId); /* the core reads the earlier unread (was `markRead`, undefined since 667d15e) */ nowMsgId = item.msgId; nowIdx = item.idx; highlight(); if (follow) scrollToNow(); updateJump(); setMediaSession(item); },
  onItemEnd(item) {
    if (!item) return;   // Else a TypeError on `item.last`: the queue was replaced before the end of the old one was reported
    if (item.last) midMessage = false;
    if (item.last) nav.msgs(current, planMsgs());   // the core moves the position past the chunk heard: into the next message as listed now
    navEv(`E ${item.msgId} ${item.idx}`);
    if (!item.last) return;
    const played = model.find(item.msgId), wasUnread = played && !played.flags?.includes('read');
    log('read', `message ${item.msgId} finished${wasUnread ? '' : ' (was already read)'}`);
    const d = directives.ended(item.msgId, played ? parsed(played).switchTo : '', wasUnread);   // also for messages played from the backlog after a reload
    reads.mark(READ.heard, [item.msgId]);
    runSwitch(d);
  },
  onIdle() { navEv('Q'); nowMsgId = null; highlight(); $('jump').hidden = true; const w = directives.waits(); runSwitch(directives.idle(w !== null && !!model.find(w)?.flags?.includes('read'))); /* the core drops an unplayed message's directive */ maybeAutoplay(); },
  onStatus: renderTransport, onInterrupt: reason => interrupted(reason), onWait: w => reportSlowPlayback(w),
});
player.setRate(rate);

// ---- feed rendering ----
const atBottom = () => feed.scrollHeight - feed.scrollTop - feed.clientHeight < 140;

function renderFeed() {
  feed.replaceChildren();
  els.clear();
  hasEarlier = hasEarlier && !!current;
  if (hasEarlier) { const b = document.createElement('button'); b.className = 'notice'; b.id = 'earlier'; b.textContent = t('feed.earlier'); b.onclick = loadEarlier; feed.append(b); }
  const messages = model.messages(current);
  if (!messages.length) { const d = document.createElement('div'); d.className = 'empty'; d.id = 'empty'; d.textContent = loading === current || !events.info().queueId ? t('feed.loading') : !current ? t('feed.choose') : t('feed.none'); feed.append(d); }
  for (const m of messages) appendMessage(m);
  for (const l of locals.get(current) ?? []) feed.append(localEl(l));
  drawClosing();
  pinBottom();
  $('agent-name').textContent = current ?? t('agent.choose');
  highlight();
}

/** Keeps the feed at its end while layout settles (fonts, images, late renders), until the user scrolls. Never leaves scrollTop past the content. */
let pinUntilMs = 0, pinTimer = 0;
function pinBottom() {
  const end = () => { feed.scrollTop = Math.max(0, feed.scrollHeight - feed.clientHeight); };
  end();
  pinUntilMs = Date.now() + 2000;
  cancelAnimationFrame(pinTimer);
  const tick = () => { if (Date.now() < pinUntilMs && Date.now() - userScrollMs > 300) { end(); pinTimer = requestAnimationFrame(tick); } };
  pinTimer = requestAnimationFrame(tick);
}

/** Signed temporary link for an upload (one call, cached for 50 s). */
const attCache = new Map();
addEventListener('att-log', e => log('att', e.detail));
async function attUrl(uri, fresh = false) {
  const hit = attCache.get(uri);
  if (!fresh && hit && Date.now() - hit.at < 50000) return hit.r;
  const z = await zulip.call('GET', uri.slice(1));
  const r = z.ok ? {ok: true, url: new URL(z.data.url, cfg.site).href} : {ok: false};
  if (r.ok) attCache.set(uri, {at: Date.now(), r});
  return r;
}

function appendMessage(m) {
  feed.querySelector('#empty')?.remove();
  if (els.has(m.id)) return;
  const node = model.isAgent(m) ? agentEl(m, attUrl) : mineEl(m.content, 'sent', {}, attUrl);
  node.dataset.id = m.id;
  els.set(m.id, node);
  if (model.isMine(m)) {   // the server copy replaces the local bubble in the same tick: never two copies on screen
    const local = (locals.get(m.subject) ?? []).find(l => l.localId === m.local_message_id || (l.text === m.content && l.state !== 'failed'));
    // never `local.node.replaceWith`: a feed redrawn while the bubble waited has detached that node, and the server copy went nowhere (BUGS "Agent answer shown at the human's sent message")
    if (local) { if (!local.items) sendStep(4, [local.localId], m.id); lat.finish('send:' + local.localId, 'echo-visible'); local.node?.remove(); locals.set(m.subject, locals.get(m.subject).filter(x => x !== local)); }
  }
  // keep message order by id even when older messages arrive late (history or reconnect), so nothing looks re-sent
  const later = [...feed.querySelectorAll('.msg[data-id]')].find(n => +n.dataset.id > m.id);
  feed.insertBefore(node, later ?? feed.querySelector('[data-local]'));
}

/** A voice reply whose end word was heard, while its last words are transcribed: shown as being sent (`null`: it was sent or dropped). */
let closingReply = null;
function drawClosing() {
  feed.querySelector('#closing-reply')?.remove();
  if (!closingReply || closingReply.topic !== current) return;
  const stick = atBottom(), node = mineEl(closingReply.text, 'sending', {});
  node.id = 'closing-reply';
  feed.querySelector('#empty')?.remove();
  feed.append(node);
  if (stick) feed.scrollTop = feed.scrollHeight;
}
function showClosing(text) { closingReply = text === null ? null : {topic: closingReply?.topic ?? current, text}; drawClosing(); }

function localEl(l) {
  const node = mineEl(l.text, l.state, {retry: () => sendStep(l.state === 'failed' ? 5 : 7, [l.localId]), discard: () => { sendStep(6, [l.localId]); locals.set(current, locals.get(current).filter(x => x !== l)); renderFeed(); }});
  node.dataset.local = l.localId;
  l.node = node;
  return node;
}

function highlight() {
  for (const n of feed.querySelectorAll('.s.now')) n.classList.remove('now');
  if (nowMsgId === null) return;
  const node = els.get(nowMsgId)?.querySelectorAll('.s');
  for (const s of node ?? []) if (+s.dataset.from <= nowIdx && nowIdx <= +s.dataset.to) s.classList.add('now');
  updateJump();
}
/** The "jump to playing" pill shows exactly when the playing chunk is outside the visible feed, recomputed on every chunk change, scroll and layout change. */
function updateJump() {
  renderFirstUnreadButton();
  const n = nowMsgId === null ? null : feed.querySelector('.s.now');
  if (!n) { $('jump').hidden = true; return; }
  const box = feed.getBoundingClientRect(), r = n.getBoundingClientRect();
  $('jump').hidden = r.bottom > box.top && r.top < box.bottom;
}

function scrollToNow(force = false) {
  const target = feed.querySelector('.s.now');
  if (!target) return;
  pinUntilMs = 0; cancelAnimationFrame(pinTimer);   // the playing place wins over "stay at the bottom" (after a switch the pin held the feed at the end for 2 s)
  force = force || Date.now() - lastSwitchMs < 5000;   // right after a switch: jump, do not glide
  const box = feed.getBoundingClientRect(), r = target.getBoundingClientRect();
  if (!force && r.top >= box.top + 60 && r.bottom <= box.bottom - 20) return;
  feed.scrollTo({top: feed.scrollTop + r.top - box.top - box.height * 0.3, behavior: force || Math.abs(r.top - box.top) > box.height * 3 ? 'auto' : 'smooth'});
}

feed.addEventListener('click', e => {
  const b = e.target.closest?.('button.mark-read'); if (!b) return;
  const id = +b.dataset.markRead; log('read', `marked read by hand: ${id}`);
  const playing = nowMsgId === id && player.position().status !== 'idle'; if (playing) player.stop();
  reads.mark(READ.hand, [id]); renderUnread(); toast(t('toast.markedRead'));
});
function renderUnread() {
  for (const [id, node] of els) { const m = model.messages(current).find(x => x.id === id); if (m && model.isAgent(m)) setUnread(node, !m.flags?.includes('read')); }
  const other = model.topics().filter(t => t.name !== current).reduce((n, t) => n + t.unread, 0);
  $('agent-unread').hidden = !other;
  $('agent-unread').textContent = other;
  if (docked() && wasDocked) refreshSidebar();   // the sidebar is always showing: keep its rows, highlight and unread badges current
  renderNextButton();
}


// ---- data loading ----
const topicQuery = key => [{operator: 'stream', operand: streamOf(key)}, {operator: 'topic', operand: topicOf(key)}];

/** Loads recent messages of `topic`; returns `{fresh, arrived}`: the messages newly seen, and the ones the core counts as arrived (`reads::reload`). */
const askTopic = topic => zulip.call('GET', 'messages', {narrow: topicQuery(topic), anchor: 'newest', num_before: 40, num_after: 0, apply_markdown: false});
async function loadTopic(topic, asked = askTopic(topic)) {
  const r = await asked;
  if (!r.ok) return {fresh: [], arrived: []};
  const had = model.messages(topic).filter(m => !m.local).map(m => m.id), got = r.data.messages.map(m => m.id);
  const fresh = r.data.messages.map(ing).filter(addFetched);
  // A message deleted while the event queue was lost stays cached; gone from the history it was deleted.
  // Which are gone and which arrived is the core's (`reads::reload`, nvim's too).
  const {vanished, arrived} = reads.reload(had, got, r.data.found_oldest ? 0 : got.length ? Math.min(...got) : null);
  for (const id of vanished) onMessageDeleted(id, true);
  model.markRead(reads.pending());   // our reads the server has not confirmed yet stay read
  model.markLoaded(topic);
  if (topic === current) { if (fresh.length === r.data.messages.length) hasEarlier = !r.data.found_oldest; for (const m of fresh) appendMessage(m); }
  return {fresh, arrived: arrived.map(id => model.find(id)).filter(Boolean)};
}

async function loadEarlier() {
  const oldest = model.messages(current)[0];
  const r = await zulip.call('GET', 'messages', {narrow: topicQuery(current), anchor: oldest?.id ?? 'newest', num_before: 40, num_after: 0, include_anchor: false, apply_markdown: false});
  if (!r.ok) return toast(r.error);
  for (const m of r.data.messages) addFetched(ing(m));
  hasEarlier = !r.data.found_oldest;
  const before = feed.scrollHeight - feed.scrollTop;
  renderFeed();
  feed.scrollTop = feed.scrollHeight - before;
}

/** Latest messages of the whole channel, so the agent list can show a snippet per agent. */
const askChannel = (id, num_before) => zulip.call('GET', 'messages', {narrow: [{operator: 'stream', operand: id}], anchor: 'newest', num_before, num_after: 0, apply_markdown: false});
const askRecent = () => askChannel(cfg.streamId, 800);   // one call buckets every topic, so a switch never waits for the network
async function loadRecent(asked = askRecent(), after = null) {
  const others = includedChannels().filter(id => channelNames.has(id)).map(id => askChannel(id, 300));   // one call per extra channel buckets all its topics
  const all = await Promise.all([asked, ...others]);
  await after;   // the shown thread's own answer first: what arrived in it is told from what was here before
  for (const r of all) if (r.ok) for (const m of r.data.messages) addFetched(ing(m));
  model.markRead(reads.pending());
}


async function loadChannels() {
  const r = await zulip.call('GET', 'users/me/subscriptions');
  if (!r.ok) return;
  channelNames.clear();
  mutedChannels.clear();
  for (const sub of r.data.subscriptions) { channelNames.set(sub.stream_id, sub.name); if (sub.is_muted) mutedChannels.add(sub.stream_id); }
  store.set('voice2-subs', Object.fromEntries(channelNames)); store.set('voice2-muted-subs', [...mutedChannels]);
}
const askTopics = id => zulip.call('GET', `users/me/${id}/topics`);
async function loadTopics(unreadByTopic, asked = askTopics(cfg.streamId)) {
  const ids = includedChannels().filter(id => channelNames.has(id));
  const [r, ...others] = await Promise.all([asked, ...ids.map(askTopics)]);
  const list = r.ok ? [...r.data.topics] : [];
  for (const [i, x] of others.entries()) if (x.ok) for (const t of x.data.topics) list.push({name: keyFor(ids[i], t.name), max_id: t.max_id});
  if (r.ok) model.setTopics(list, unreadByTopic ?? new Map(model.topics(true).map(t => [t.name, t.unread])));
}
async function onInit(state, isResync) {
  if (cfg.relayStreamId) { voice.backfill(); voice.catchUp(); }   // results posted while the queue was being re-registered
  const unread = new Map(), idsByTopic = new Map();
  // About 20 requests one after another made connecting take seconds on a phone. What needs no other answer is asked at once; the answers are still taken in the order below.
  const shown = current, asked = {topic: shown && askTopic(shown), topics: askTopics(cfg.streamId), recent: askRecent()}, ownAsked = (state.unread_msgs?.streams ?? []).length
    ? zulip.call('GET', 'messages', {anchor: 'newest', num_before: 1000, num_after: 0, narrow: [{operator: 'sender', operand: cfg.humanId}, {operator: 'is', operand: 'unread'}], apply_markdown: false}) : null;
  await loadChannels();
  // the human's own messages are never unread: Zulip lists them as unread when posted through the API without read_by_sender; ids carry no sender, so ask for them when a topic's sender_ids includes the human
  let own = new Set();
  if (ownAsked) {   // was: only when a topic's sender_ids named the human; Zulip omits sender_ids, so own unread messages counted as unread and sorted their threads up
    const r = await ownAsked;
    if (r.ok) { own = new Set(r.data.messages.map(m => m.id)); if (own.size) { log('read', `${own.size} of the human's own messages were unread: marking read`); zulip.call('POST', 'messages/flags', {messages: [...own], op: 'add', flag: 'read'}); } }
  }
  for (const s of state.unread_msgs?.streams ?? []) if (s.stream_id === cfg.streamId || isOurChannel(s.stream_id)) { const ids = s.unread_message_ids.filter(id => !own.has(id)); unread.set(keyFor(s.stream_id, s.topic), ids.length); idsByTopic.set(keyFor(s.stream_id, s.topic), ids); }
  { const unreadIds = new Set(); for (const st of state.unread_msgs?.streams ?? []) for (const id of st.unread_message_ids ?? []) if (!own.has(id)) unreadIds.add(id);
    const changed = model.reconcileUnread(unreadIds, m => model.isAgent(m) && !reads.has(m.id));   // cached copies the server no longer lists as unread were read elsewhere
    if (changed.length) log('read', `${changed.length} cached messages were already read on the server`); }
  model.setUnreadIds(idsByTopic);
  reads.flush();   // our own unconfirmed reads go out first
  const topicsLoaded = loadTopics(unread, asked.topics),
    topicDone = {}, recentLoaded = loadRecent(asked.recent, new Promise(done => { topicDone.resolve = done; }));
  if (!current) { await topicsLoaded; current = model.topics()[0]?.name ?? null; }
  if (current) {
    const [{arrived}] = await Promise.all([current === shown ? loadTopic(shown, asked.topic) : loadTopic(current), topicsLoaded]);
    for (const m of arrived) if (isResync && model.isAgent(m) && !m.flags?.includes('read')) onNewAgentMessage(m);   // read already: read elsewhere, or the replacement of a read message whose deletion was missed
    if (!isResync) renderFeedKeepingScroll();
  }
  topicDone.resolve();
  await recentLoaded;
  if (current) catchUpReadMark(unread.get(current) ?? 0);
  renderUnread();
  maybeAutoplay();
  persist();
}

/** Forward-only read state on load (the core: everything older than the newest read agent message is read; the server-side call also covers the backlog beyond the loaded history). */
async function catchUpReadMark(serverUnread) {
  const r = await reads.catchUp(current, serverUnread, anchor => zulip.call('POST', 'messages/flags/narrow', {anchor, num_before: 1000, num_after: 0, narrow: topicQuery(current), op: 'add', flag: 'read'}));
  if (!r) return;
  renderUnread();
  log('read', `watermark at ${r.anchor}: ${r.result.ok ? 'ok' : r.result.error}`);
}

function renderFeedKeepingScroll() { const stick = atBottom(); if (!els.size || !feed.querySelector('.msg')) renderFeed(); if (stick) feed.scrollTop = feed.scrollHeight; $('agent-name').textContent = current ?? t('agent.choose'); }


// ---- events ----
function onEvent(event) {
  if (event.type === 'message') {
    const m = event.message;
    voice.onMessage(m);
    if (m.type === 'stream' && (m.stream_id === cfg.streamId || isOurChannel(m.stream_id))) onTaskMessage(ing(m));
  } else if (event.type === 'delete_message') {
    for (const id of event.message_ids ?? [event.message_id]) onMessageDeleted(id);
  } else if (event.type === 'update_message') {
    if (event.content !== undefined) onMessageEdited(event.message_id, event.content);
  } else if (event.type === 'update_message_flags' && event.flag === 'read') {
    if (event.op === 'add') {   // read on another device: never played here (a chunk already playing finishes, the rest of that message is dropped), no tone
      model.markRead(event.messages);
      reads.forget(event.messages);
      for (const id of event.messages) if (!reads.mine(id)) player.removeFuture(id);   // our own read flag coming back is not 'read elsewhere'
    } else { model.markUnread(event.messages.filter(id => { const m = model.find(id); return !(m && model.isMine(m)); }), Object.fromEntries(Object.entries(event.message_details ?? {}).filter(([, d]) => d.type === 'stream').map(([id, d]) => [id, keyFor(d.stream_id, d.topic)]))); }
    renderUnread();
  }
}

// ---- urgent messages ----
// While the app is open, an urgent message shows a pop-up like the one for a new version, from which it is easy to jump there (as in Neovim).
let urgentTopic = null;
function showUrgent(m) {
  urgentTopic = m.subject;
  const topic = m.subject.replace(/^urgent · /, ''), text = (parsed(m).body || parsed(m).title || m.content).replace(/\s+/g, ' ').slice(0, 120);
  $('urgent-text').textContent = t('urgent.banner', {topic, text});
  $('urgent').hidden = false;
  log('app', `urgent message in ${m.subject}: pop-up shown`);
  // An urgent switch never cuts off speech: a message being read finishes first (onItemEnd / onIdle run it)
  try { if (document.visibilityState === 'hidden' && globalThis.Notification?.permission === 'granted') new Notification(t('urgent.notify', {topic}), {body: text, tag: 'urgent-' + m.subject}); } catch { /* not supported */ }
  vctl.urgent(topic);   // the core releases the beeps and the spoken topic when the human is neither speaking nor in a session
}
const hideUrgent = () => { $('urgent').hidden = true; urgentTopic = null; };
$('urgent').onclick = e => { if (e.target.closest('#urgent-close')) { hideUrgent(); return; } const to = urgentTopic; hideUrgent(); if (to) switchTopic(to, true); };
// ask once, on the first tap, for system notifications (used only for urgent messages while the page is in the background)
document.addEventListener('pointerdown', () => { try { if (globalThis.Notification?.permission === 'default') Notification.requestPermission(); } catch { /* not supported */ } }, {once: true});

function onTaskMessage(m) {
  if (model.isMine(m) && !m.flags?.includes('read')) { reads.own(m); m = {...m, flags: [...(m.flags ?? []), 'read']}; }   // own messages are never unread: the core flags it alone
  if (!model.add(m)) return;
  if (model.isAgent(m) && /^urgent · /.test(m.subject) && m.subject !== current) showUrgent(m);
  else if (m.subject === urgentTopic && model.isMine(m)) hideUrgent();
  const stick = atBottom();
  if (m.subject === current) {
    appendMessage(m);
    if (stick) feed.scrollTop = feed.scrollHeight;   // not for the human's own message higher up: a typed one scrolled there when it was sent (`enqueue`), a spoken one stays put
    if (model.isAgent(m)) onNewAgentMessage(m);
  }
  renderUnread();
  persist();
}

/** A new agent message in the open topic: queue it for autoplay and honour its `[switch: TASK]` line. */
function onNewAgentMessage(m) {
  readFromStarted = null; vctl.messageArrived(m);   // the core knows by its ids whether it replaces a deleted message
  if (readFromStarted === m.id) return;
  if (reads.arrived(m)) { log('app', `replacement ${m.id} of a read message with the same text: marked read`); return; }
  lat.begin('play:' + m.id, 'playback', performance.now() - Math.max(0, Date.now() - m.timestamp * 1000));   // starts at the server's timestamp
  lat.stage('play:' + m.id, 'to-client');
  const items = itemsOf(m), idle = player.position().status === 'idle', read = !!m.flags?.includes('read');
  // the core decides (`app.rs` `arrival`, DESIGN step 5): a reading here goes on through it, else autoplay starts one; this page carries it out
  const act = policy.arrival({hasItems: items.length > 0, speaking: vctl.userSpeaking(), blocked: vctl.holdsReading() || dictation.active(), autoplay, hereRunning: !idle, unlocked: player.isUnlocked()});
  if (act === 'heard') reads.mark(READ.heard, [m.id]);   // nothing to hear
  else if (act === 'banner') showBanner(t('toast.tapListen'), 'tap', () => { player.unlock(); maybeAutoplay(); });
  else if (act === 'append') { if (!player.queuedMsgIds().includes(m.id)) player.append(items);   // the core may have started this message's reading in `messageArrived` above (nvim: `queued`)
    nav.msgs(current, planMsgs()); }   // the core moves the position through the appended message too
  else if (act === 'start') maybeAutoplay();
  // 'later': stays unread; the end of the speech, session or dictation autoplays it
  offerDirective(m, {willRead: act === 'start' || act === 'append' || (act === 'later' && autoplay), idle, read});
}

/** The answer to the human's own "new chat" or "new agent": they wait for that thread, so it opens without this line being heard first, as in Neovim. */
const isOpened = m => /^(Agent started|Chat opened)\.$/.test(parsed(m).body.trim());
/** Hands a `[switch: TASK]` line to the core: it waits for its message to be heard, or fires now when nothing will read it here
 * (the redirection to the new chat's thread, as in the Neovim plugin). */
function offerDirective(m, {willRead, idle, read = !!m.flags?.includes('read')}) {
  const to = parsed(m).switchTo;
  if (!to || m.subject !== current) return;
  const own = isOpened(m), wait = willRead && !own;
  // never in the middle of a spoken reply: its words are for the thread shown
  if (!wait && (vctl.sessionOpen() || dictation.active())) { setTimeout(() => offerDirective(m, {willRead, read, idle: player.position().status === 'idle'}), 500); return; }
  log('app', `[switch: ${to}] in ${m.id}: ${wait ? 'waits until it was heard' : idle ? 'now' : 'after the reading'}`);
  runSwitch(directives.arrived(m.id, to, {items: wait, read: read && !own, idle}));
}
/** The page was away (asleep, reconnecting) when the new chat's answer came: the newest message of the thread, unread and recent, is followed all the same. */
function offerMissed(topic) {
  const m = model.messages(topic).at(-1);
  if (m && model.isAgent(m) && isOpened(m) && !m.flags?.includes('read') && Date.now() / 1000 - m.timestamp < 600) offerDirective(m, {willRead: false, idle: player.position().status === 'idle'});
}

// ---- edited and deleted messages (amh replaces a message by deleting it and posting a new one) ----
const reading = id => nowMsgId === id && ['playing', 'loading', 'paused'].includes(player.position().status);
function forgetReadState(id, topic) {
  navEv(`D ${id}`, topic);   // a position on it moves on (the core's)
  reads.forget([id]);
}
function replaceNode(m) {
  const node = els.get(m.id); if (!node) return;
  const fresh = model.isAgent(m) ? agentEl(m, attUrl) : mineEl(m.content, 'sent', {}, attUrl);
  fresh.dataset.id = m.id; node.replaceWith(fresh); els.set(m.id, fresh);
}
/** Adds a fetched message; returns whether it was new. The server's text wins over a cached copy: an edit made while the page was not running
 *  (a likely cause of a reply shown cut in the middle) never reached this page as an event. */
function addFetched(m) {
  const old = model.find(m.id);
  if (old && typeof m.content === 'string' && old.content !== m.content) onMessageEdited(m.id, m.content);
  return model.add(m);
}
function onMessageEdited(id, content) {
  if (!model.find(id)) return;
  const wasReading = reading(id), m = model.edit(id, content);
  log('app', `message ${id} edited${wasReading ? ' while being read' : ''}`);
  replaceNode(m); highlight();
  if (!model.isAgent(m)) return;
  if (wasReading) { player.stop(); vctl.cue('updated'); setTimeout(() => playFrom(m, 0), 700); }   // the changed text is read from its start
  else if (!m.flags?.includes('read') && player.position().status !== 'idle') { player.removeFuture(id); player.append(itemsOf(m)); nav.msgs(current, planMsgs()); }
  renderUnread(); persist();
}
/** `vanished`: found gone on a reload, the deletion event missed (when it happened is not known). */
function onMessageDeleted(id, vanished = false) {
  const m = model.find(id); if (!m) return;
  const wasReading = reading(id), topic = m.subject, chunk = Math.max(0, nowIdx);
  if (model.isAgent(m)) (vanished ? reads.vanished : reads.deleted)(m);   // the core counts a replacement of a read message read, also one already here
  model.remove(topic, id);
  els.get(id)?.remove(); els.delete(id); forgetReadState(id, topic);
  log('app', `message ${id} ${vanished ? 'gone from the server (deletion missed)' : 'deleted'}${wasReading ? ' while being read' : ''}`);
  player.removeFuture(id);
  if (wasReading && model.isAgent(m)) { vctl.messageDeleted(id, m.sender_id, chunk); player.stop(); vctl.cue('updated'); }   // the core decides: wait for a replacement and read it from this chunk, or read on
  renderUnread(); persist();
}

let readFromStarted = null;   // the id of the message the core just had read from a chunk
/** The core's `read_from`: a replacement is read from the chunk its predecessor had reached (the last one when it is shorter), then what comes after. */
function readFrom(id, chunk) {
  const m = model.find(id); if (!m) return;
  readFromStarted = id; log('app', `replacement ${id} read from chunk ${chunk}`);
  playFrom(m, Math.min(chunk, Math.max(0, itemsOf(m).length - 1)));
}

// ---- reading ----
function playFrom(m, idx = 0) {
  // Only audio of the thread on screen may play: delayed starts (700 ms after an edit or delete, a skip burst) captured the thread left
  if (m.subject !== current) { log('app', `not playing ${m.id}: its thread ${m.subject} is not the one on screen (${current})`); return; }
  playNav(navAsk(`F ${m.id} ${idx}`));
}
/** Plays the core's answer `o` (its `play` queue; the web player starts each chunk at its start: the core's seek is nvim's). Returns whether something plays. */
function playNav(o) {
  if (o.hand.length) reads.mark(READ.hand, o.hand);
  if (o.heard.length) { log('read', `${o.heard.length} unread message(s) empty or already fully started (watermark): marking read`); reads.mark(READ.heard, o.heard); }   // the last chunk started (watermark) but the player stopped or the page reloaded before it ended: it is never played again, so it must not stay unread (blue dot)
  if (!o.play) return false;
  clearTimeout(skipTimer); skipTarget = null;
  setFollow(true);
  player.unlock();
  player.play(itemsFor(o.play.queue), 0);
  return true;
}

// The human can pause playback to think: a spoken pause holds until "resume"/"play" or until something plays again; ending a voice session no longer undoes it.
// The human's hold and the play tap's override are the core's (`tap.rs`, migration step 4): the shell reports taps and carries out what it answers.
let midMessage = false;   // a message is being read and has chunks left
function holdPlayback(on) { tap.step(TAP.hold, {on}); log('app', on ? 'playback held by pause' : 'playback hold released'); }
function gateCtx() {
  const status = player.position().status;
  return {userHold: tap.hold(), sessionOpen: vctl.holdsReading(), speaking: vctl.userSpeaking(), dictating: dictation.active(), autoplay, hasThread: !!current, idle: status === 'idle', paused: status === 'paused', pausedAcrossSwap: pausedAcrossSwap(), replacing: vctl.replacing(), micQuietMs: vctl.micQuietMs(), soundLeftMs: vctl.soundLeftMs?.() ?? 0};
}
/** `asked`: the human said "play" (or the core goes on with what they asked for), so it reads with autoplay off too. */
function resumeAfterPause(asked = false) {
  const gate = policy.resumeGate(gateCtx());   // the core decides (`app.rs`): a hold stays, the mic must be quiet (playback never starts while the human talks), a chime finishes first
  if (gate < 0) { log('app', 'held by pause: not resuming'); return; }
  if (gate > 0) { clearTimeout(resumeAfterPause.t); resumeAfterPause.t = setTimeout(resumeAfterPause, gate, asked); return; }
  player.unlock(); setFollow(true); if (nowMsgId !== null) scrollToNow();
  const st = player.position().status;
  if (st === 'paused') { player.resume(); return; }
  const cut = st === 'idle' && navCut();   // a reading cut off in an unread message (the core keeps where): on with it, then the unread after it
  if (cut) { log('app', `resume cut-off reading ${cut.msgId}:${cut.idx}`); if (playNav(navAsk('A'))) return; }
  maybeAutoplay(asked);
}

/** After an app swap the new player is idle but the human's pause still stands: nothing autoplays, and a play tap resumes the paused chunk. */
const OTHER_TAB_RETRY_MS = 3000;
function pausedAcrossSwap() {
  return !!(tap.hold() && player.position().status === 'idle' && navCut());
}
/** With autoplay off a switch says why nothing plays, or that nothing is new (the core's rule, `app.rs` `after_switch`). */
function tellHeld() {
  if (heldSwitch !== current || autoplay) return;
  const unread = model.unreadAgentMessages(current).length > 0;
  if (!unread && !model.isLoaded(current)) return;   // asked again when the history is there
  heldSwitch = null;
  const what = policy.afterSwitch({blocked: vctl.holdsReading() || dictation.active(), resume: !!navCut(), unread});
  log('audio', `switched to ${current}, autoplay off: ${what}`);
  if (what === 'quiet' || !vctl.enabled()) return;   // who taps threads with autoplay off and without voice control expects no sound
  vctl.cue(what === 'held' ? 'autoplay_held' : 'nothing');
  toast(t(what === 'held' ? 'toast.autoplayHeld' : 'toast.nothingNew'));
}
function maybeAutoplay(asked = false) {
  if (!asked) tellHeld();
  const ctx = gateCtx();
  if (asked) ctx.autoplay = true;
  const gate = policy.autoplayGate(ctx);   // the core decides (`app.rs`): never over a chime, a replacement, speech or a swap-held pause
  if (gate > 0) { clearTimeout(maybeAutoplay.t); maybeAutoplay.t = setTimeout(maybeAutoplay, gate, asked); return; }
  if (gate < 0) return;
  if (!turn.mine() && model.unreadAgentMessages(current).length) {   // another tab may be speaking: asked again later, when what it read is marked read
    turn.ask().then(ok => { if (ok) { maybeAutoplay(asked); return; } clearTimeout(maybeAutoplay.t); maybeAutoplay.t = setTimeout(maybeAutoplay, OTHER_TAB_RETRY_MS, asked); });
    return;
  }
  // The core picks what plays (`nav.rs` over `plan.rs`): a reading cut off mid-way goes on there, then forward only (anything older than the newest read message counts as read and is never played again), nothing at or before the watermark.
  const a = navAsk('A');
  if (a.hand.length) reads.mark(READ.hand, a.hand);
  if (a.heard.length) { log('read', `${a.heard.length} unread message(s) empty or already fully started (watermark): marking read`); reads.mark(READ.heard, a.heard); }   // the last chunk started (watermark) but the player stopped or the page reloaded before it ended: it is never played again, so it must not stay unread (blue dot)
  const queue = a.play?.queue ?? [];
  if (!queue.length) {
    hideBanner();
    // After a switch the human must know whether to expect playback: nothing to play here -> the end-of-queue sound and a note
    // Finishing the thread must be audible: unread messages with nothing to say (an amh
    // footer) were reached and are now read: that is the end of this thread's messages, so the end-of-messages beep, as after a reading
    if (switchedTo === current && a.heard.length) { switchedTo = null; log('audio', `switched to ${current}: unread messages with nothing to say, read: end beep`); vctl.queueEnd(); }
    else if (switchedTo === current && model.isLoaded(current)) { switchedTo = null; log('audio', `switched to ${current}: nothing to play`); vctl.cue('nothing'); toast(t('toast.nothingNew')); }
    return;
  }
  if (switchedTo === current) switchedTo = null;   // something will play: that is the answer
  if (!player.isUnlocked()) { navEv('H'); showBanner(t('toast.tapListenN', {n: queue.length}), 'tap', () => { player.unlock(); maybeAutoplay(asked); }); return; }
  hideBanner();
  player.play(itemsFor(queue), 0);
}

/** Skipped past the last chunk: stop, mark everything read, play nothing. */
function endOfQueue() {
  setFollow(true);
  clearTimeout(skipTimer); skipTarget = null;
  player.stop(); nowMsgId = null; highlight();
  log('read', `end of messages: marking ${model.unreadAgentMessages(current).length} unread as read`);
  reads.mark(READ.hand, model.agentMessages(current).map(m => m.id).slice(-1));   // the newest: the core reads every earlier one
  toast(t('toast.end'));   // the core forgot the position when it said End
}
/**
 * Steps one spoken chunk (one whole message when `whole`; `count` steps at once). The core (`nav.rs`) decides where: the first tap plays at once; further taps in quick
 * succession only move the highlighted target, and the core's last target plays when they stop. Previous message: from a later chunk to the message's beginning, from its first chunk to the message before.
 */
function jump(direction, whole = false, noRestart = false, defer = false, count = 1) {
  log('app', `skip ${direction * count}${whole ? ' message' : ''}`);
  navEv(`P ${Math.round(player.currentTime() * 1000)}`);
  // Skipping past the end stops reading and never wraps around: the core goes only to an unread chunk or past the last heard one, else reading ends.
  const r = navAsk(`N ${whole ? 1 : 0} ${direction} ${count} ${noRestart ? 0 : 1} - ${defer ? 1 : 0}`);
  if (r.nothing) { vctl.cue('nothing'); return toast(t('toast.noAgentMsgs')); }   // said too: a silent skip seems to hang
  if (r.end) { endOfQueue(); vctl.cue('nothing'); return; }   // skipping past the last chunk ends reading: nothing plays, nothing wraps around
  if (r.noEarlier) { vctl.cue('no_earlier'); return toast(t('toast.noEarlier')); }
  if (r.target) {
    skipTarget = r.target; nowMsgId = r.target.msgId; nowIdx = r.target.idx; highlight(); setFollow(true); scrollToNow();
    clearTimeout(skipTimer);
    skipTimer = setTimeout(() => { skipTarget = null; if (model.find(r.target.msgId)?.subject === current) playNav(navAsk('U')); }, r.target.ms);
    return;
  }
  if (r.play && model.find(r.play.queue[0].msgId)?.subject === current) playNav(r); else if (r.play) navEv('H');   // not played: the core must not count it as playing
}

// ---- waiting and interruptions: the user always knows whether audio is coming ----
// The core owns the waiting sound (tag 27, after 150 ms, never offline), the "connection lost" sentence (tag 28) and the end beep (tag 29); this shell only reports.
let lastPlayTapMs = 0, lastErrorTapMs = 0, lastStatus = 'idle', loadingSent = false;
let loading = null;   // the shown thread whose history is being fetched for the first time
/** Playback stopped unexpectedly (load error, stall, play rejected): the core says so, at most every 20 s and never while offline. */
function interrupted(reason) { log('audio', `interrupted: ${reason}`); vctl.cue('interrupted'); }
/**
 * The reading waits for its audio: 'loading' and 'error' (retrying). Not 'blocked': that waits for a tap (its banner says so), not for audio. Paused is the human's or the
 * connection's; offline the core says "connection lost" once instead of the waiting sound.
 */
// In voice control the switch is announced ("Now at agent ...") once the thread opens, with the loading sound while it loads: also while the
// history of a thread never shown before is fetched
function reportLoading(status) { const on = status === 'loading' || status === 'error' || (loading === current && loading !== null && vctl.enabled()); if (on !== loadingSent) { loadingSent = on; vctl.loading(on); } }
setInterval(() => {
  if (vctl.holdsReading()) tap.step(TAP.inputOpen);   // the override lasts until the next input session
  // A new message held at its start because of background speech must not stay paused: it starts once
  if (policy.holdOver(gateCtx())) { log('audio', 'hold for speech over: continuing'); player.resume(); }   // not silenced by background speech: only an open input session or dictation mutes it
  // iOS can pause the core's waiting sound on its own (audio session change): platform work, the pad is restarted while the core wants it
  if (player.ambientKeep()) log('audio', 'waiting sound had stopped by itself: restarted');
}, 1000);

/** What the shell sees for a tap (the core's `tap.rs` decides). */
const seen = () => ({status: player.position().status, inputOpen: vctl.holdsReading() || dictation.active(), online: zulip.isOnline(), browserOnline: navigator.onLine, pausedAcrossSwap: pausedAcrossSwap()});
/** Carries out the tap machine's answer (`tap.rs`); `tapped`: the message and chunk of a feed tap. */
function doTap(act, tapped = {}) {
  if (act !== 'nothing') log('app', `tap${tapped.message ? ` on ${tapped.message.id}` : ''}: ${act}`);   // what started a reading must be in the log
  if (act === 'heldByInput') { flash('✕'); toast(t('toast.heldInput')); }
  else if (act === 'pause') { player.pause(); flash('❚❚'); }
  else if (act === 'resume') { flash('▶'); player.resume(); }
  else if (act === 'resumeGated') { flash('▶'); resumeAfterPause(); }
  else if (act === 'retry') player.retry();
  else if (act === 'sayLoading') toast(t('toast.loadingAudio'));
  else if (act === 'sayWaitConn') { flash('⏳'); toast(t('toast.waitConn')); }
  else if (act === 'sayStillLoading') toast(t('toast.stillLoading'));
  else if (act === 'seek' && tapped.message) { clearTimeout(skipTimer); skipTarget = null; playFrom(tapped.message, tapped.from); }
  else if (act === 'playTapped' && tapped.message) playFrom(tapped.message, 0);
  else if (act === 'playThread') {
    flash('▶'); if (!zulip.isOnline()) toast(t('toast.waitConn'));
    const agents = model.agentMessages(current);
    const start = model.unreadAgentMessages(current).find(m => itemsOf(m).length) ?? agents.findLast(m => itemsOf(m).length);
    if (start) playFrom(start, 0); else toast(t('toast.nothingRead'));
  }
}
function togglePlay() { player.unlock(); doTap(tap.step(TAP.tap, seen())); }

/** Nothing read aloud here, not listening, not dictating: another tab may speak (a paused tab, perhaps forgotten, does not keep the others silent). */
function syncTurn() { if (!['loading', 'playing'].includes(player.position().status) && !vctl.enabled() && !dictation.active()) turn.free(); }
setInterval(syncTurn, 1000);
turn.onLost = () => {
  // held, as by the pause key: else the paused reading would resume by itself and take the turn back
  if (['loading', 'playing', 'error'].includes(player.position().status)) { holdPlayback(true); player.pause(); }
  vctl.yield(); toast(t('toast.otherTab'));
};
let lastTransport = {status: 'idle'};
function renderTransport({status, error, stopped = false}) {
  lastTransport = {status, error};
  // Keeps a message's last part from replaying: the queue ran out (the last chunk is not reported ended until after this) and the core's pending resume found that chunk as the
  // paused one and played it again. A finished or stopped queue has nothing paused: only status 'paused' does.
  const prevStatus = lastStatus;
  lastStatus = status;   // before the core hears of it: its answer (Play) can change the player at once, and that change comes back here with this same status
  // The end is marked by beeps, not words, so it is clear that playback finished rather than stalled: the reading ran out by itself (not `stop()`: a switch, a skip past the end).
  // Before the core hears of the idle: its beep holds a resume due now (the last chunk is reported ended only after this), see endOfQueueResumeDoesNotReplay.
  if (status === 'idle' && prevStatus === 'playing' && !stopped) { log('audio', 'queue finished: end beep'); vctl.queueEnd(); }
  if (status !== prevStatus) { if (['loading', 'playing'].includes(status)) turn.take(); vctl.playback(status); }
  reportLoading(player.position().status);   // the player's status now: the core's answer above may have changed it already (a nested report came first; this one is not older)
  $('play').dataset.state = status;
  try { navigator.mediaSession.playbackState = status === 'playing' || status === 'loading' ? 'playing' : status === 'paused' ? 'paused' : 'none'; } catch { /* unsupported */ }
  $('play').setAttribute('aria-label', status === 'playing' ? t('pause') : t('play'));
  if (status === 'error') showBanner(zulip.rateLimitedForMs() ? t('net.limited', {s: Math.ceil(zulip.rateLimitedForMs() / 1000)}) : t('banner.waitAudio', {error}), 'warn', () => player.retry());
  else if (status === 'blocked') showBanner(t('banner.resume'), 'tap', () => player.unlock());
  else if (bannerKind() === 'err') hideBanner();
  $('dock').classList.toggle('min', status === 'idle' && scrolledAway);
}

/** Lock screen, Control Center and headphone buttons: metadata names the agent and message; play/pause/next/previous map to the app's own controls. */
function setMediaSession(item) {
  if (!('mediaSession' in navigator)) return;
  const m = item ? model.find(item.msgId) : null, title = m ? (parsed(m).title.replace(/^\[[^\]]*\]\s*/, '') || current) : current;
  navigator.mediaSession.metadata = new MediaMetadata({title: title ?? t('media.title'), artist: current ?? t('media.artist'), album: t('media.album')});
  const handlers = {play: () => { player.unlock(); doTap(tap.step(TAP.mediaPlay, seen())); }, pause: () => doTap(tap.step(TAP.mediaPause)), nexttrack: () => jump(1, false, true), previoustrack: () => jump(-1, false, true), seekforward: () => jump(1), seekbackward: () => jump(-1)};
  for (const [name, fn] of Object.entries(handlers)) { try { navigator.mediaSession.setActionHandler(name, fn); } catch { /* unsupported action */ } }
}

// ---- switching agents ----
let previousTopic = store.get('voice2-prev', null);
function renderPrevButton() {
  const b = $('prev-agent');
  b.hidden = !previousTopic || previousTopic === current;
  b.title = b.hidden ? '' : t('prev-agent.title', {name: previousTopic});
  $('prev-agent-name').textContent = previousTopic ?? '';
}
/** Next thread with unread messages, in the picker's order (after the current one, wrapping round). */
function switchNextUnread(named) {
  // Switching next goes to the highest priority, not the one following the current agent: the first thread of the
  // list as shown (urgent unread, other unread, then by priority) that is not the current one
  // the core decides (`SwitchNext(name)`: the top of the list it was given, which is this list); the same rule is the fallback and the button's
  const next = (typeof named === 'string' && named && model.topics(true).find(t => t.name === named && t.name !== current)) || rank('').map(x => x.t).find(t => t.name !== current);
  if (!next) { toast(t('toast.noOther')); return false; }
  if (!(next.unread > 0)) toast(t('toast.noUnreadElsewhere'));
  switchTopic(next.name);
  return true;
}
function renderFirstUnreadButton() { $('first-unread').hidden = !current || !model.unreadAgentMessages(current).length; }
function renderNextButton() { renderFirstUnreadButton(); const n = model.topics().filter(t => t.name !== current && t.unread > 0).length; $('next-unread').hidden = !n; $('next-unread-count').textContent = n; }
function switchBack() {
  if (!previousTopic || previousTopic === current) { toast(t('toast.noPrev')); return false; }
  switchTopic(previousTopic);
  return true;
}

let lastSwitchMs = 0;
let heldSwitch = null;   // the same with autoplay off, until the human is told why nothing plays
let switchedTo = null;   // the thread just switched to, until autoplay says whether anything plays there
function switchTopic(topic, confirmed = false) {
  if (topic === urgentTopic) hideUrgent();
  // Urgent-channel threads only redirect to the real channel: an urgent-channel thread opens the agent's AMH thread of the same
  // name, and its urgent notices count as read
  { const real = topic && vctl.redirect(topic);
    if (real) {
      // Marked read, else it would redirect a second time: every message of the urgent thread, on the server too
      const notices = model.unreadBefore(topic, Number.MAX_SAFE_INTEGER);
      if (notices.length) reads.mark(READ.hand, notices.slice(-1));
      zulip.call('POST', 'messages/flags/narrow', {anchor: 'newest', num_before: 1000, num_after: 0, narrow: topicQuery(topic), op: 'add', flag: 'read'});
      log('app', `urgent thread ${topic}: redirected to ${real}`);
      topic = real;
    } }
  switchedTo = autoplay ? topic : null; heldSwitch = autoplay || topic === current ? null : topic;
  lastSwitchMs = Date.now();
  setFollow(true);
  lat.begin('switchfeed', 'switch-render');
  lat.finish('switch', 'switched');
  if (topic === current) { closePicker(); return; }
  player.stop();
  tap.step(TAP.hold, {on: false});   // a pause belongs to the thread left, as in the core (`ThreadChanged` clears `user_held`) and Neovim: else the core's Play is refused here over and over (nothing would play after switching next)
  clearTimeout(skipTimer); skipTarget = null; clearTimeout(maybeAutoplay.t); clearTimeout(resumeAfterPause.t); navEv('H');   // nothing scheduled for the thread left starts later; the core keeps where it stopped
  nowMsgId = null; directives.switched(); hideBanner();
  vctl.leavingThread?.();   // an open voice reply's text is not left in this thread's saved draft (the core draws it where the reply goes)
  saveDraft();
  if (current && current !== topic) { previousTopic = current; store.set('voice2-prev', current); }   // Alt-Tab style: the topic we just left
  current = topic;
  store.set('voice2-topic', topic);
  renderPrevButton();
  $('draft').value = store.get('voice2-draft:' + topic, '');
  photos.render(); autosize();
  hasEarlier = false;
  renderFeed();
  closePicker();
  loading = model.messages(topic).length ? null : topic;
  reportLoading(player.position().status);
  lat.finish('switchfeed', model.messages(topic).length ? 'from-cache' : 'EMPTY-cache');
  vctl.announceSwitch(topic, confirmed);   // before any playback starts: the click or "Now on X" is sequenced ahead of the messages, never over them
  if (model.messages(topic).length) maybeAutoplay();
  // To cut the delay of an agent switch: the speech of the first unread message was asked for only when "Now on X" had ended (leaving a silence); it is made while that plays
  if (autoplay) { const m = model.unreadAgentMessages(topic)[0]; if (m) player.prepare(itemsOf(m)[0]); }
  loadTopicUntilLoaded(topic);
  renderUnread();
}

/** Loads `topic`'s history, retrying with backoff (offline, 429) until it arrives; the feed shows "Loading…" meanwhile, never blank. */
async function loadTopicUntilLoaded(topic) {
  for (let attempt = 0; current === topic; attempt++) {
    const r = await zulip.call('GET', 'messages', {narrow: topicQuery(topic), anchor: 'newest', num_before: 40, num_after: 0, apply_markdown: false});
    if (r.ok) {
      for (const m of r.data.messages) addFetched(ing(m));   // channel topics are keyed "channel · topic": adding the raw message made a second, unkeyed row
      model.markLoaded(topic);
      if (current !== topic) return;
      hasEarlier = !r.data.found_oldest && r.data.messages.length >= 40;
      const shown = els.size; loading = null; reportLoading(player.position().status); renderUnread();
      if (!shown || model.messages(topic).length > shown) renderFeed();   // a cached topic is only redrawn when the fetch found something new
      maybeAutoplay(); offerMissed(topic);
      return;
    }
    log('app', `loading ${topic} failed (${r.error}); retry ${attempt + 1}`);
    await new Promise(res => setTimeout(res, Math.min(1000 * 2 ** attempt, 8000)));
  }
}

/** Carries out a directive the core fired (`directive.rs`): read its message first (never unread when the switch happens), keep the acted ids, switch. */
async function runSwitch({switch: sw, persist}) {
  if (persist) store.set('voice2-acted', persist);
  if (!sw) return;
  const {to, id} = sw;
  reads.mark(READ.heard, [id]);
  const from = current;
  for (let i = 0; !model.hasTopic(to) && i < 4; i++) {   // a thread made a moment ago: its first message may still be on the way
    if (i) await new Promise(res => setTimeout(res, 1000));
    await loadTopics();
  }
  if (current !== from) return;   // the human went elsewhere meanwhile
  const target = model.hasTopic(to) ? to : null;
  log('app', `[switch: ${to}] ${target ? 'opens' : 'not found'}`);
  if (!target) return toast(t('toast.notFound', {name: to}));
  switchTopic(target);
  toast(t('toast.switched', {name: target}), t('toast.back'), () => switchTopic(from));
}

const rank = (query, all = false) => rankTopics(model.topics(all), query);
/** Whether the list shows the old threads too (a separate list); a search always looks through both. */
let showOld = false;

function openPicker() {
  const query = $('search').value;
  const list = $('topics');
  list.replaceChildren();
  const recent = rank(query), every = rank(query, true), names = new Set(recent.map(x => x.t.name)), old = every.filter(x => !names.has(x.t.name));
  for (const {t: topic} of [...recent.slice(0, 80), ...(query.trim() || showOld ? old : [])]) {
    const last = model.lastMessage(topic.name);
    const snip = last ? `${ago(last.timestamp)} · ${(model.isAgent(last) ? parsed(last).body || parsed(last).title : t('you.prefix') + last.content).replace(/\s+/g, ' ').slice(0, 90)}` : '';
    list.append(topicRow(topic, snip, topic.name === current, () => switchTopic(topic.name)));
  }
  if (old.length && !query.trim()) list.append(oldRow(old.length, showOld, () => { showOld = !showOld; openPicker(); }));
  if (!$('picker').open) { if (docked()) $('picker').show(); else { $('picker').showModal(); fitPicker(); $('search').focus(); } }
}
/** Redraws the docked rows, but never under a finger: a row replaced between press and release gets no click, and the tap is lost. The redraw then comes right after the tap. */
let rowPressed = 0, rowsStale = false;
function refreshSidebar() { if (rowPressed) rowsStale = true; else openPicker(); }
function rowReleased() { clearTimeout(rowPressed); rowPressed = 0; if (rowsStale) setTimeout(() => { if (!rowsStale || rowPressed) return; rowsStale = false; if (docked() && wasDocked) openPicker(); }, 0); }
$('topics').addEventListener('pointerdown', () => { clearTimeout(rowPressed); rowPressed = setTimeout(rowReleased, 3000); });   // a release that never comes (the window lost it) holds the list 3 s at most
for (const type of ['pointerup', 'pointercancel']) document.addEventListener(type, () => { if (rowPressed) { clearTimeout(rowPressed); rowPressed = setTimeout(rowReleased, 100); } }, true);   // the click follows the release
document.addEventListener('click', () => { if (rowPressed) rowReleased(); }, true);
/** Picks close the modal picker; the docked sidebar stays (its rows refresh). */
function closePicker() { if (docked()) { if (wasDocked) refreshSidebar(); } else $('picker').close(); }
/** Docks or undocks the picker to match the width and the user's choice. */
function applyDock() {
  const d = docked();
  document.documentElement.classList.toggle('side', d);
  if (d === wasDocked) return;
  wasDocked = d;
  if ($('picker').open) $('picker').close();
  if (d) { document.documentElement.classList.remove('picker-open'); $('search').value = ''; openPicker(); }
}
function setSide(on) { sideOn = on; store.set('voice2-side', on); applyDock(); }
$('side-close').onclick = () => { if (docked()) setSide(false); else $('picker').close(); };
sideMq.addEventListener('change', applyDock);

// ---- files added to a message (photos.mjs): previews above the box until it is sent ----
const photos = createPhotos({tray: $('photos'), current: () => current, urlOf: attUrl, store, log, t, toast, onChange: () => autosize(), voiceBusy: () => vctl.unfinished(), failed: () => cue('upload_failed'),
  async upload(file) {
    const form = new FormData(); form.append('file', file, file.name || `photo-${Date.now()}`);
    const up = await zulip.call('POST', 'user_uploads', form, {timeoutMs: 120000});
    return up.ok ? {ok: true, uri: up.data.uri} : {ok: false, error: up.error};
  },
  post: (topic, text) => enqueue(newLocal(text, null, topic))});
$('attach').onclick = () => $('attach-input').click();
$('attach-input').onchange = e => { const files = [...e.target.files]; e.target.value = ''; if (files.length) photos.add(files); };
{ const hasFiles = e => [...e.dataTransfer?.types ?? []].includes('Files'), mark = on => document.documentElement.classList.toggle('dropping', on);
  document.addEventListener('dragover', e => { if (!hasFiles(e)) return; e.preventDefault(); if (!current) return; e.dataTransfer.dropEffect = 'copy'; mark(true); clearTimeout(mark.t); mark.t = setTimeout(() => mark(false), 300); });   // it fires all the time while something is held over the page
  document.addEventListener('drop', async e => {
    mark(false);
    if (!hasFiles(e)) { if (isLocalPath(e.dataTransfer?.getData('text/plain') || e.dataTransfer?.getData('text/uri-list'))) { e.preventDefault(); toast(t('photo.path')); } return; }
    e.preventDefault();   // else the browser leaves the page to show the file
    const topic = current;   // reading a folder takes a moment, and another conversation may be open by then
    if (!topic) return;
    const {files, skipped} = await dropped(e.dataTransfer);
    photos.add(files, skipped, topic);
  }); }

// ---- composer: typing and sending ----
const draftEl = $('draft');
let localCounter = 0;
function autosize() { draftEl.style.height = 'auto'; $('composer').classList.toggle('tall', dictation.active() || draftEl.value.length > 28 || draftEl.value.includes('\n')); draftEl.style.height = Math.min(draftEl.scrollHeight, innerHeight * 0.4) + 'px'; $('send').disabled = !dictation.active() && !draftEl.value.trim() && !photos.any(current); }
function saveDraft() { if (current) store.set('voice2-draft:' + current, draftEl.value); }
draftEl.addEventListener('input', () => { autosize(); saveDraft(); });
draftEl.addEventListener('keydown', e => { if (e.key === 'Enter' && !e.shiftKey && !matchMedia('(pointer: coarse)').matches) { e.preventDefault(); $('composer').requestSubmit(); } });
draftEl.addEventListener('focus', () => setTimeout(() => { if (atBottom()) feed.scrollTop = feed.scrollHeight; }, 300));

/** Navigation by voice: chunk or whole-message steps, or replay of the current chunk (dir 0). */
/** Scrolls the feed to the first unread message of the open agent (button and voice). Touches no playback state and marks nothing read. */
function showFirstUnread() {
  const m = model.unreadAgentMessages(current).find(x => itemsOf(x).length) ?? model.unreadAgentMessages(current)[0];
  const node = m && els.get(m.id);
  if (!node) { toast(t('toast.noUnreadHere')); return; }
  log('read', `show first unread message ${m.id}`);
  pinUntilMs = 0; cancelAnimationFrame(pinTimer);   // the bottom pin must not undo the jump
  setFollow(false);   // like a manual scroll: the playing chunk does not pull the view back; the jump pill offers the way back
  const box = feed.getBoundingClientRect(), r = node.getBoundingClientRect();
  feed.scrollTo({top: feed.scrollTop + r.top - box.top - box.height * 0.1, behavior: 'smooth'});
  node.classList.remove('flash-unread'); void node.offsetWidth; node.classList.add('flash-unread');
  setTimeout(() => node.classList.remove('flash-unread'), 1600);
}

function navigate({dir, whole, count, restart, unread, end}) {
  if (end) {   // the newest message of the open thread, read from its start; "previous message" then goes up one from it
    log('vc', 'navigate latest message');
    if (!playNav(navAsk('L'))) toast(t('toast.noAgentMsgs'));
    return;
  }
  if (unread) { log('vc', 'navigate first unread'); showFirstUnread(); return; }
  log('vc', `navigate ${restart ? 'restart message' : dir > 0 ? 'next' : dir < 0 ? 'previous' : 'again'}${whole ? ' message' : ''} x${count}`);
  player.unlock();
  if (restart) {   // the message being read (or last heard) from its first sentence
    playNav(navAsk('G'));   // nothing heard: the core goes to the previous message, as in nvim
    return;
  }
  // Repeated back-skips must not start older playback over and over: all the steps go to the core at once, then one play
  jump(dir, whole, true, false, count);   // by voice, "back" always means the previous chunk; "again" (0) the chunk playing or heard last
}

const vctl = createVoiceControl({
  reportLoading: () => reportLoading(player.position().status), showClosing, core, kept, store, log, lat, player, zulip, voice, model, draft: draftEl, autosize, saveDraft, navigate, send, sendLocal, switchTopic, setAutoplay, switchBack, switchNextUnread, listed: () => rank('').map(x => x.t), warmItems: name => { const m = model.unreadAgentMessages(name)[0]; /* what is known: no Zulip call for a warm */ return m ? itemsOf(m) : []; }, sendLog, autoplay: () => autoplay, maybeAutoplay, resumeAfterPause, holdPlayback, readFrom,
  turn, current: () => current, topicOf, dictating: () => dictation.active(), onClip: (...a) => dictation.onClip(...a), onLevel: drawLevel,
  sendLate: (text, items, topic) => enqueue(newLocal(text, items, topic)),   // not `sendLocal`: photos chosen since wait for the next reply
});
const dictation = createDictation({
  policy, turn, log, player, voice, recorder: () => vctl.recorder, draft: draftEl, autosize, saveDraft, send, sendLocal, resumeAfterPause, holdPlayback, maybeAutoplay,
  voiceDown: () => voiceState.ok === false, isLive: () => events.info().state === 'live',
});
$('composer').onsubmit = event => {
  event.preventDefault();
  if (dictation.active()) { dictation.stop({send: true}); return; }
  // offline it waits in the thread and goes by itself, once, as spoken replies and Neovim's do (a known objection: a reply that waited for hours may no longer fit)
  if (!zulip.isOnline() && draftEl.value.trim()) { toast(t('offline.queued')); log('app', 'send while offline: waits for the connection'); }
  send();
};

/** A new outgoing message for the open topic; `items` (text and audio parts) makes it a voice reply that the service assembles. */
function newLocal(text, items, topic) {
  const local = {localId: `l${Date.now()}_${localCounter++}`, topic: topic || current, text, state: 'sending', sentAtMs: Date.now()};
  if (items) Object.assign(local, {items, sendId: 'send_' + Array.from(crypto.getRandomValues(new Uint8Array(9)), b => b.toString(16).padStart(2, '0')).join('')});
  return local;
}
/** Shows `local` at the end of the feed, saves it to the outbox and delivers it. */
function enqueue(local) {
  lat.begin('send:' + local.localId, local.items ? 'send-voice' : 'send-text');
  locals.set(local.topic, [...(locals.get(local.topic) ?? []), local]);
  saveOutbox();
  if (local.topic === current) {   // a voice reply bound to the thread it was dictated in may go to a thread no longer shown
    // A finished reply must not scroll to the bottom: the human may be dictating while reading further up.
    const stick = atBottom() || !local.items;
    feed.querySelector('#empty')?.remove();
    feed.append(localEl(local));
    if (stick) feed.scrollTop = feed.scrollHeight;
  }
  sendStep(0, [local.localId, local.topic, local.text], local.items ? 1 : 0, Number(zulip.isOnline()));
  return local;
}
function sendLocal(text, items, topic) {
  const local = enqueue(newLocal(text, items, topic));
  if (items) photos.follow(local.topic);
  return local;
}
const MAX_MESSAGE = 10000;   // Zulip's limit, in characters
function send() {
  const text = draftEl.value.trim();
  if (!current || (!text && !photos.any(current))) return;
  if (text) { vctl.closeForManualSend(); draftEl.value = ''; saveDraft(); }
  const links = photos.take(current).join('\n'), all = [text, links].filter(Boolean).join('\n');
  autosize();
  if (all.length <= MAX_MESSAGE) { if (all) enqueue(newLocal(all)); }
  else { enqueue(newLocal(text)); if (links) enqueue(newLocal(links)); }
}

/** Unsent messages survive a reload: queued/sending/failed locals are saved (voice clips as base64 WAV) and re-sent with the same id. */
const OUTBOX_KEY = 'voice2-outbox';
const blobToB64 = blob => new Promise(res => { const r = new FileReader(); r.onload = () => res(String(r.result).split(',')[1]); r.readAsDataURL(blob); });
const b64ToBlob = b64 => new Blob([Uint8Array.from(atob(b64), c => c.charCodeAt(0))], {type: 'audio/wav'});
let outboxTimer = 0;
function saveOutbox() {
  clearTimeout(outboxTimer);
  outboxTimer = setTimeout(async () => {
    const list = [];
    for (const l of [...locals.values()].flat()) {
      if (l.state === 'sent') continue;
      list.push({sendId: l.sendId ?? null, localId: l.localId, topic: l.topic, text: l.text, sentAtMs: l.sentAtMs, items: l.items ? await Promise.all(l.items.map(async i => i.blob ? {b64: await blobToB64(i.blob), uri: i.uri} : {text: i.text})) : null});
    }
    store.set(OUTBOX_KEY, list.slice(-10));
  }, 300);
}
async function restoreOutbox() {
  for (const e of store.get(OUTBOX_KEY, [])) {
    const items = e.items?.map(i => i.b64 ? {blob: b64ToBlob(i.b64), uri: i.uri} : {text: i.text});
    const l = {localId: e.localId, sendId: e.sendId ?? undefined, topic: e.topic, text: e.text, items, state: 'queued', sentAtMs: e.sentAtMs};
    if (!l.items) delete l.items;
    locals.set(e.topic, [...(locals.get(e.topic) ?? []), l]);
    log('send', `restored unsent ${e.sendId ?? e.localId} from the previous session`);
    sendStep(8, [l.localId, l.topic, l.items ? 1 : 0, l.sentAtMs, 0, l.text]);   // the core checks a typed message first: an earlier session may have posted it
  }
  if (current) renderFeed();
}

function removeLocal(l) { locals.set(l.topic, (locals.get(l.topic) ?? []).filter(x => x !== l)); l.node?.remove(); saveOutbox(); }
function refreshLocal(l) { if (l.topic !== current) return; const old = l.node; const fresh = localEl(l); old?.replaceWith(fresh); }

let sending = 0, sendBusyTimer = 0;
/** The send button spins while a typed message's post is running (at most 20 s) so it never spins for ever. Voice replies wait on the relay for up to 90 s; their state shows on the message bubble, not here. */
function sendBusy(d) {
  sending = Math.max(0, sending + d);
  $('send').classList.toggle('busy', sending > 0);
  clearTimeout(sendBusyTimer);
  if (sending > 0) sendBusyTimer = setTimeout(() => $('send').classList.remove('busy'), 20000);
}
const findLocal = id => [...locals.values()].flat().find(l => l.localId === id);
let sendTimer = 0;
/** One event for the Rust core's outgoing queue (`send.rs`): it decides post, check, wait, retry, order and dedupe; this does the I/O it asks for. */
function sendStep(tag, fields, a, b) {
  for (const {kind, f} of snd(tag, fields, a, b)) {
    if (kind === 'post') postLocal(findLocal(f[0]));
    else if (kind === 'check') checkLocal(findLocal(f[0]));
    else if (kind === 'state') localState(findLocal(f[0]), f[1]);
    else if (kind === 'timer') { clearTimeout(sendTimer); sendTimer = setTimeout(() => sendStep(1, [], Number(zulip.isOnline())), Number(f[0])); }
    else if (kind === 'persist') saveOutbox();
    else if (kind === 'expired') log('send', `${f[0]}: ${f[1] === 'budget' ? 'out of time, failed (tap to retry)' : 'no answer to the ' + f[1] + ' in time'}`);
  }
}
function localState(l, name) {
  if (!l || ['duplicate', 'refused-duplicate', 'cancelled'].includes(name)) return;
  if (name === 'sent') {
    if (l.found) { log('send', 'uncertain send was delivered'); removeLocal(l); for (const m of l.found) if (model.isMine(m)) onTaskMessage(ing(m)); return; }   /* the human's own: agent messages come by the event queue (onTaskMessage plays them) */
    if (l.items) { lat.finish('send:' + l.localId, 'server-posted'); l.state = 'sent'; removeLocal(l); return; }
    lat.stage('send:' + l.localId, 'post'); l.state = 'sent'; saveOutbox(); setTimeout(() => { if ((locals.get(l.topic) ?? []).includes(l)) removeLocal(l); }, 4000); l.node?.querySelector('.state')?.replaceChildren(); l.node?.classList.remove('sending');
    return;
  }
  l.state = name; refreshLocal(l);
  if (name === 'failed') { cue(l.items?.some(i => i.blob) ? 'transcribe_failed' : 'upload_failed'); toast(l.error ?? t('offline.skip')); }
}
/** Posts `l` and reports the outcome: 0 delivered, 1 refused but worth retrying (rate limit), 2 refused for good, 3 no answer (it may have arrived). A voice reply goes through the relay, which dedupes by its send id. */
async function postLocal(l) {
  if (!l) return;
  l.found = null;
  if (l.items) {
    const v = await voice.sendVoice({sendId: l.sendId, topic: topicOf(l.topic), streamId: streamOf(l.topic), items: l.items, cancelWord: vctl.cancelWord(), commandWord: vctl.commandWord(), zhWords: vctl.zhWords(), lang: getLang()});
    if (v.ok && v.empty) { cue('empty'); toast(v.discarded ? t('toast.cancelled') : t('toast.nothingRecognised')); }
    // Words the relay discarded come back into that thread's compose box, never lost
    if (v.ok && v.discarded && v.kept) {
      const key = 'voice2-draft:' + l.topic, add = (d) => [String(d ?? '').trimEnd(), v.kept].filter(Boolean).join('\n');
      if (l.topic === current) { draftEl.value = add(draftEl.value); autosize(); saveDraft(); } else store.set(key, add(store.get(key, '')));
      log('app', `relay discarded the reply (${v.discarded}); its words are back in the compose box of ${l.topic}`);
    }
    l.error = v.error;
    return sendStep(2, [l.localId], v.ok ? 0 : 1);
  }
  sendBusy(+1);
  let r;
  try { r = await zulip.call('POST', 'messages', {type: 'stream', to: streamOf(l.topic), topic: topicOf(l.topic), content: l.text, read_by_sender: true, queue_id: events.queueId() ?? '', local_id: l.localId}); }
  finally { sendBusy(-1); }
  l.error = r.error;
  sendStep(2, [l.localId], r.ok ? 0 : r.uncertain || r.kind === 'offline' ? 3 : r.status === 429 ? 1 : 2, r.ok ? r.data.id : 0);
}
/** Fetches the thread's newest messages for the core to look for `l` in. */
async function checkLocal(l) {
  if (!l) return;
  if (l.items) return sendStep(3, [l.localId], 0);   // the relay dedupes voice replies: nothing to look for
  const r = await zulip.call('GET', 'messages', {narrow: topicQuery(l.topic), anchor: 'newest', num_before: 50, num_after: 0, apply_markdown: false});
  l.found = r.ok ? r.data.messages : null;
  sendStep(3, [l.localId + '\x1e' + (l.found ?? []).map(m => [m.id, m.sender_id === cfg.humanId ? 1 : 0, m.timestamp, m.content].join('\x1f')).join('\x1e')], r.ok ? 0 : 1);
}

// ---- controls ----
function renderRate() { $('rate').textContent = rate.toFixed(1) + '×'; $('slower').disabled = rate <= 0.5; $('faster').disabled = rate >= 3; $('set-rate').value = rate; $('set-rate-text').textContent = rate.toFixed(1) + '×'; }
function setRate(value) { rate = Math.round(Math.min(3, Math.max(0.5, value)) * 10) / 10; player.setRate(rate); store.set('voice2-rate', rate); renderRate(); }
function renderAuto() { $('auto').setAttribute('aria-pressed', String(autoplay)); $('set-auto').checked = autoplay; }
/** `by`: button, settings, key or voice. An accidental tap was noticed only as silence, so a change is logged and, in voice control, said. */
function setAutoplay(value, by) {
  autoplay = value; heldSwitch = null; store.set('voice2-autoplay', value); vctl.autoplayChanged();
  log('app', `autoplay ${value ? 'on' : 'off'} (${by})`); toast(t(value ? 'toast.autoplayOn' : 'toast.autoplayOff'));
  if (vctl.enabled()) vctl.cue(value ? 'autoplay_on' : 'autoplay_off');
  renderAuto(); if (value) maybeAutoplay(); else if (player.position().status === 'idle') hideBanner();
}

let lastScroll = 0, scrolledAway = false;
feed.addEventListener('scroll', () => {
  const top = feed.scrollTop, delta = top - lastScroll;
  if (Math.abs(delta) > 6) { scrolledAway = delta > 0 && top > 80 && !atBottom(); $('bar').classList.toggle('away', scrolledAway); $('dock').classList.toggle('min', scrolledAway && player.position().status === 'idle'); lastScroll = top; }
}, {passive: true});
/** A manual scroll while audio plays suspends following and offers a pill to resume. */
const setFollow = on => { follow = on; updateJump(); };
feed.addEventListener('touchmove', () => { if (nowMsgId !== null) setFollow(false); }, {passive: true});
feed.addEventListener('wheel', () => { if (nowMsgId !== null) setFollow(false); }, {passive: true});
let userScrollMs = 0, scrollPastTimer = 0;
for (const type of ['touchmove', 'wheel']) feed.addEventListener(type, () => { userScrollMs = Date.now(); }, {passive: true});
feed.addEventListener('scroll', () => {
  clearTimeout(scrollPastTimer);
  if (Date.now() - userScrollMs > 1500) return;
  scrollPastTimer = setTimeout(() => {   // an agent message fully above the viewport was scrolled past by hand: it counts as read
    const top = feed.getBoundingClientRect().top;
    const past = [...feed.querySelectorAll('.msg.agent.unread')].filter(n => n.getBoundingClientRect().bottom < top).map(n => +n.dataset.id);
    if (past.length) reads.mark(READ.past, past.slice(-1));
  }, 700);
}, {passive: true});
$('jump').onclick = () => { setFollow(true); scrollToNow(true); };
let jumpFrame = 0;
const scheduleJump = () => { if (!jumpFrame) jumpFrame = requestAnimationFrame(() => { jumpFrame = 0; updateJump(); }); };
feed.addEventListener('scroll', scheduleJump, {passive: true});
addEventListener('resize', scheduleJump);
new MutationObserver(scheduleJump).observe(feed, {childList: true, subtree: true});
/** Tapping the feed: while audio plays, a tap on empty space or on the playing sentence pauses (another sentence seeks); while paused, a tap on empty space resumes and a tap on a sentence reads from there; idle, a tap on a message reads it. */
feed.addEventListener('click', event => {
  if (event.target.closest('a, button, pre, .att, .footer') || String(getSelection()).length) return;
  const status = player.position().status;
  const node = event.target.closest('.msg.agent');
  const span = event.target.closest('.s');
  const other = span && node && !span.classList.contains('now');   // a different sentence still seeks
  player.unlock();
  const m = node && model.messages(current).find(x => x.id === +node.dataset.id);
  doTap(tap.step(TAP.feed, {...seen(), status, onSentence: !!span, sentenceIsNow: !!span?.classList.contains('now'), onMessage: !!node}), {message: m, from: span ? +span.dataset.from : 0});
});
// iOS only treats touchend/click as audio-unlocking gestures (not pointerdown); autoplay starts after the tap's own handlers ran.
for (const type of ['pointerup', 'touchend', 'click']) addEventListener(type, e => { if (e.target.closest?.('#listen')) return; if (!player.isUnlocked()) { player.unlock(); setTimeout(maybeAutoplay); } vctl.onGesture(); }, {capture: true});

let pickerClosedMs = 0;
$('picker').addEventListener('close', () => { pickerClosedMs = Date.now(); });
/** The keyboard shrinks the visual viewport (and iOS may scroll it): keep the picker inside it, so no gap opens between the picker and the keyboard. */
function fitPicker() {
  const p = $('picker'), v = window.visualViewport;
  if (!p.open || !v || docked()) return;
  // The list grows upward: the picker was pinned to the top of the visible area; it now sits on the bottom edge (just above the keyboard) and grows upward.
  p.style.position = 'fixed'; p.style.top = 'auto'; p.style.bottom = Math.max(0, window.innerHeight - v.offsetTop - v.height) + 'px'; p.style.margin = '0 auto'; p.style.maxHeight = Math.max(160, v.height - 8) + 'px';
  p.firstElementChild.style.maxHeight = p.style.maxHeight;
}
window.visualViewport?.addEventListener('resize', fitPicker);
window.visualViewport?.addEventListener('scroll', fitPicker);
$('picker').addEventListener('toggle', fitPicker);
/** Sticky: while the picker is open the page behind it cannot scroll (iOS otherwise drags the whole menu with the page), and only the topic list scrolls. */
$('picker').addEventListener('toggle', () => document.documentElement.classList.toggle('picker-open', $('picker').open && !docked()));
$('picker').addEventListener('close', () => { document.documentElement.classList.remove('picker-open'); if (!docked()) scrollTo(0, 0); });
$('picker').addEventListener('touchmove', e => { if (!e.target.closest('#topics')) e.preventDefault(); }, {passive: false});   // drags on the search row or backdrop do nothing
$('picker').addEventListener('click', e => { if (e.target === $('picker') && !docked()) $('picker').close(); });
window.visualViewport?.addEventListener('scroll', () => { if ($('picker').open && visualViewport.offsetTop) scrollTo(0, 0); });
// Enter in the search box closes the dialog and focus returns to the button, whose key-up would reopen it: ignore that click.
$('agent').onclick = $('find').onclick = () => {
  if (sideMq.matches) { if (!sideOn) setSide(true); $('search').value = ''; openPicker(); $('search').focus(); return; }   // wide: the chip (and find) open the sidebar, never the modal
  if (Date.now() - pickerClosedMs < 400) return; $('search').value = ''; openPicker();
};
$('search').oninput = openPicker;
applyDock();
$('search').onkeydown = e => { if (e.key === 'Enter') { e.preventDefault(); const q = $('search').value, first = rank(q)[0] ?? rank(q, true)[0]; if (first) switchTopic(first.t.name); } };
$('play').onclick = togglePlay;
/** Tap steps one chunk; holding for 0.5 s steps a whole message. */
for (const [id, direction] of [['prev', -1], ['next', 1]]) {
  let timer = 0, held = false;
  const button = $(id);
  button.addEventListener('pointerdown', () => { held = false; timer = setTimeout(() => { held = true; jump(direction, true); }, 500); });
  for (const type of ['pointerup', 'pointerleave', 'pointercancel']) button.addEventListener(type, () => clearTimeout(timer));
  button.onclick = () => { if (!held) jump(direction); held = false; };
}
$('first-unread').onclick = showFirstUnread;
$('slower').onclick = () => setRate(rate - 0.1);
$('faster').onclick = () => setRate(rate + 0.1);
$('auto').onclick = () => setAutoplay(!autoplay, 'button');
$('set-hide-att').checked = hideAllAttachments.on;
$('set-hide-att').onchange = e => { hideAllAttachments.on = e.target.checked; if (e.target.checked) try { localStorage.removeItem('voice2-att-expanded'); } catch { /* ignore */ } store.set('voice2-hide-att', e.target.checked ? '1' : '0'); try { localStorage.setItem('voice2-hide-att', e.target.checked ? '1' : '0'); } catch { /* ignore */ } renderFeed(); };
$('set-auto').onchange = e => setAutoplay(e.target.checked, 'settings');
// ---- language: the interface, spoken prompts and speech hints follow it; the voice keywords stay English ----
$('set-lang').value = getLang();
$('set-lang').onchange = e => setLang(e.target.value);
// A picker reopens an older build: deploy.sh keeps the last
// builds under /v/<version>/ (versions.json lists them); picking one opens it there, where it never swaps itself to the newest; "newest" goes back to /.
async function renderVersions() {
  const sel = $('set-version'), mine = BUILD.replace(/^v2\.0-?/, ''), pinned = /\/v\/[0-9a-f]{10}\/$/.test(location.pathname);
  let list = [];
  try { const r = await fetch(new URL('/versions.json', location.origin) + '?t=' + Date.now(), {cache: 'no-store'}); if (r.ok) list = await r.json(); } catch { /* offline: only the current one */ }
  const opt = (value, label) => { const o = document.createElement('option'); o.value = value; o.textContent = label; return o; };
  sel.replaceChildren(opt('', t('set.version.newest') + (pinned ? '' : ` · ${mine}`)), ...list.map(x => opt(x.v, `${x.v}${x.replaced ? ' · until ' + x.replaced.slice(0, 16).replace('T', ' ') : ''}`)));
  if (pinned && !list.some(x => x.v === mine)) sel.append(opt(mine, mine));
  sel.value = pinned ? mine : '';
}
$('set-version').onchange = e => { const v = e.target.value; log('app', `version picked: ${v || 'newest'}`); location.href = new URL(v ? `/v/${v}/` : '/', location.origin).href; };
$('settings').addEventListener('click', () => { renderVersions(); });
onLangChange(() => {
  $('set-lang').value = getLang();
  renderFeed(); renderTransport(lastTransport); renderPrevButton(); renderConn(events.info()); renderUnread();
  $('account-text').textContent = `${cfg.email} · ${cfg.site} · ${BUILD}`;
  vctl.relocalize(); dictation.relocalize(); renderRate();
});
$('set-rate').oninput = e => setRate(+e.target.value);
$('settings').onclick = () => { $('account-text').textContent = `${cfg.email} · ${cfg.site} · ${BUILD}`; $('settings-sheet').showModal(); };
$('reload').onclick = () => reloadNewest();
// ---- stored keyword models ----
const renderModels = async () => { const {storedModels} = await import('./kws.mjs'); const m = await storedModels(); $('models-info').textContent = t('models.info', {en: m.en.toFixed(1), zh: m.zh.toFixed(1), shared: m.shared.toFixed(1)}); };
$('del-model').onclick = async () => { const {deleteModels} = await import('./kws.mjs'); const lang = getLang() === 'zh' ? 'zh' : 'en'; await deleteModels(lang); log('app', `deleted the stored ${lang} keyword model`); toast(t('models.deleted')); renderModels(); };
$('clear-cache').onclick = async () => { try { for (const k of await caches.keys()) await caches.delete(k); } catch { /* no Cache Storage */ } log('app', 'cache cleared by the user; reloading'); location.reload(); };
$('settings').addEventListener('click', () => { renderModels(); });
$('sign-out').onclick = () => { if (confirm(t('sign-out.confirm'))) { try { localStorage.removeItem(ACCOUNT_KEY); } catch { /* ignore */ } location.reload(); } };
for (const dialog of document.querySelectorAll('dialog')) {
  dialog.addEventListener('click', e => { if (e.target === dialog || e.target.closest('[data-close]')) dialog.close(); });
}


// ---- connection and debug ----
let lastState = 'connecting', lastAutoLogMs = 0, wasLimited = false, wasDown = false, connSent = null;
/** Every problem has its own sound (600-1600 Hz, played on the app's audio element): empty = nothing was sent, error = gave up, limited = Zulip rate limit. */
function cue(kind) { vctl.cue(kind); }   // the core drops it while the human is in an input session (shown on screen instead)
/** How the opening went, for the log: when the page, its files and the core were there, and when the first thread was drawn; ms since the page was asked for. */
function logOpening() {
  try {
    const n = performance.getEntriesByType('navigation')[0], files = performance.getEntriesByType('resource').filter(r => new URL(r.name).origin === location.origin), core = files.find(r => /voice_core/.test(r.name)), ms = x => Math.round(x ?? 0);
    log('app', `opened: page +${ms(n?.responseEnd)}, ${files.length} files +${ms(Math.max(0, ...files.map(r => r.responseEnd)))} (${files.filter(r => r.transferSize > 0).length} from the network), core +${ms(core?.responseEnd)}, drawn +${ms(performance.now())} with ${current ? model.messages(current).length : 0} kept messages, ${navigator.serviceWorker?.controller ? 'service worker' : 'no service worker'}, ${matchMedia('(display-mode: standalone)').matches || navigator.standalone ? 'installed' : 'in a tab'}`);
  } catch (e) { log('app', `opening not measured: ${e.message}`); }
}
function renderConn(info) {
  // After an outage the timeline is the evidence; send it once (at most every 2 min).
  if (info.state === 'live' && lastState !== 'live' && lastState !== 'connecting' && Date.now() - lastAutoLogMs > 120000 && cfg.relayStreamId) { lastAutoLogMs = Date.now(); sendLog('reconnected after ' + lastState); }
  lastState = info.state;
  const limited = !!zulip.rateLimitedForMs(); if (limited && !wasLimited) cue('limited'); wasLimited = limited;
  const down = info.state === 'retrying' || info.state === 'offline';
  const conn = info.state === 'live' || info.state === 'offline' ? info.state : 'retrying';   // the core says "connection lost" once and "reconnected"
  if (conn !== connSent && (connSent !== null || conn !== 'retrying')) { connSent = conn; vctl.conn(conn); }
  zulip.setOnline(!down, info.state === 'offline');
  document.body.classList.toggle('offline', down);
  // a connection lost during playback gets the loading sound, and playback resumes by itself once the network returns, unless cancelled
  // only a real outage ending revives failed sends: the connection reports "live" every poll and every 3 s, and a kick (a frozen page) goes live -> connecting -> live without being down;
  // sending "online" on each of those turned a failed send back to "Sending..." within milliseconds, so the human never saw it fail or got a Retry button
  if (info.state === 'live' && wasDown) sendStep(7, []);
  if (info.state === 'live' && wasDown) { const st = player.position().status, act = tap.step(TAP.reconnected, {status: st}); if (act !== 'nothing') log('audio', `connection back: ${act} (player ${st})`); doTap(act); }   // the core: resume unless the human holds it
  wasDown = down;
  $('net').hidden = !down && !zulip.rateLimitedForMs();
  $('net').textContent = zulip.rateLimitedForMs() ? t('net.limited', {s: Math.ceil(zulip.rateLimitedForMs() / 1000)}) : t('net.off');
  $('conn').dataset.state = info.state;
  $('conn-text').textContent = info.state === 'live' ? '' : info.state === 'offline' ? t('conn.offline') : t('conn.reconnecting');
  if (document.querySelector('#debug-sheet[open]')) renderDebug();
}

function debugStatus() {
  const info = events.info();
  return [
    `build ${BUILD}  ${new Date().toISOString()}  interface ${getLang()}  keywords ${['start', 'command', 'end', 'cancel'].map(r => vctl.shownWord(r)).join('/')}`,
    `update: latest ${latestBuild ?? 'same'} swapping=${swapping} failed=${failedBuild ?? '-'} idle=${idle()} (why a newer build is not running)`,
    `ua: ${navigator.userAgent}`,
    `page: ${document.visibilityState}, navigator.onLine=${navigator.onLine}`,
    `events: ${info.state}${info.loading ? ' (history loading)' : ''} queue=${info.queueId} lastOk=${info.lastOkAgoMs ?? '-'}ms fails=${info.failures} poll=${info.pollAgeMs ?? '-'}ms`,
    vctl.debugLine(),
    (st => `stt: n=${st.n} p50=${st.p50}ms p90=${st.p90}ms server-work p50=${st.workP50}ms${st.n >= 3 && st.p50 > 1500 ? '  WARNING: speech-to-text is slow (>1.5 s), the server GPU is probably busy' : ''}`)(voice.sttStats()),
    `voice: ${voiceState.text}; prepared=${voice.preparedCount()} pending=${voice.pendingCount()}`,
    `player: ${JSON.stringify(player.snapshot())}`,
    `api: ${zulip.callsLastMinute()} calls in the last minute${zulip.rateLimitedForMs() ? '; RATE LIMITED for ' + Math.ceil(zulip.rateLimitedForMs() / 1000) + 's' : ''}`,
    ...lat.summary().map(l => 'latency ' + l),
    `view: topic=${current} msgs=${model.messages(current).length} unread=${model.unreadAgentMessages(current).length} autoplay=${autoplay} readQueue=${reads.size()}`,
  ].join('\n');
}
function renderDebug() {
  $('debug-status').textContent = debugStatus();
  const logEl = $('debug-log');
  const stick = logEl.scrollHeight - logEl.scrollTop - logEl.clientHeight < 40;
  logEl.textContent = log.text();
  if (stick) logEl.scrollTop = logEl.scrollHeight;
}
$('conn').onclick = () => { $('debug-sheet').showModal(); renderDebug(); };
$('open-keys').onclick = () => { $('settings-sheet').close(); $('keys-sheet').showModal(); };
$('open-debug').onclick = () => { $('settings-sheet').close(); $('conn').click(); };
setInterval(() => { if (document.querySelector('#debug-sheet[open]')) renderDebug(); }, 1000);
$('dbg-copy').onclick = async () => {
  const text = debugStatus() + '\n\n' + log.text();
  try { await navigator.clipboard.writeText(text); toast(t('toast.copied')); }
  catch { const range = document.createRange(); range.selectNodeContents($('debug-log')); getSelection().removeAllRanges(); getSelection().addRange(range); toast(t('toast.selectAll')); }
};
// the status block goes last: only the newest part of a long log is sent
// A log that could not be sent is kept here and goes out on the next connection (the evidence of what went wrong is the thing most worth keeping).
async function sendLog(label) {
  const text = log.text() + '\n--- status ---\n' + debugStatus();
  const r = await voice.sendLog(label, text);
  if (r.ok) sendRecentVoice(label);
  log('app', `log ${r.ok ? 'sent' : 'NOT sent, kept for the next connection'} (${label}): ${r.ok ? 'ok' : r.error}`);
  // the kept text is the same text, so its parts are the same and a retry resumes after the delivered ones
  if (!r.ok) store.set('voice2-unsent-log', {label, text: text.slice(-18000), at: Date.now(), done: r.done ?? 0, tries: 0}); else store.set('voice2-unsent-log', null);
  return r;
}
// ---- recent voice (`recent.mjs`; what to keep and whether to upload are the core's `rc_*`) ----
let recentOn = store.get('voice2-recent', false);
const recent = createRecent({core, log, enabled: () => recentOn, stream: () => kept.mic?.stream ?? null});
setInterval(() => recent.tick(), 1000);
$('set-recent').checked = recentOn;
$('set-recent').onchange = e => { recentOn = e.target.checked; store.set('voice2-recent', recentOn); log('recent', `keep recent voice ${recentOn ? 'on' : 'off'}`); recent.tick(); };
const RECENT_WHY = ['', 'setting off', 'nothing recorded', 'metered network (cellular or data saver)'];
/** After a log: the recent voice goes too when the core says so (`rc_upload`); the reason is logged when not. */
async function sendRecentVoice(label) {
  const why = recent.decide();
  if (why !== 0) { if (why !== 1) log('recent', 'recent voice not uploaded: ' + RECENT_WHY[why]); return; }
  await recent.flush();
  const segs = recent.segments();
  const blob = await recent.bundle(log.lines());
  const r = await voice.sendRecent(`recent voice (${label})`.slice(0, 80), `${segs.length} segments from ${new Date(segs[0].start).toISOString()}, ${Math.round(blob.size / 1024)} KB`, blob);
  log('recent', `recent voice ${r.ok ? 'sent' : 'NOT sent: ' + r.error} (${segs.length} segments, ${Math.round(blob.size / 1024)} KB)`);
}
/** The retrace view in the debug sheet: each kept segment, playable, with the log lines heard during it. */
let recentURLs = [];
function renderRecent() {
  const el = $('recent-list');
  for (const u of recentURLs) URL.revokeObjectURL(u);
  recentURLs = [];
  el.replaceChildren();
  const segs = recent.segments();
  const head = document.createElement('p'); head.className = 'muted'; head.textContent = segs.length ? t('recent.title') : t('recent.none'); el.append(head);
  const lines = log.lines().filter(l => segs.length && l.t >= segs[0].start);
  segs.forEach((s, i) => {
    const box = document.createElement('div'); box.className = 'recent-seg';
    const title = document.createElement('b'); title.textContent = `${new Date(s.start).toLocaleTimeString()} (${Math.round((s.end - s.start) / 1000)} s, ${Math.round(s.blob.size / 1024)} KB)`;
    const audio = document.createElement('audio'); audio.controls = true; audio.preload = 'none'; audio.src = URL.createObjectURL(s.blob); recentURLs.push(audio.src);
    const heard = document.createElement('pre');
    heard.textContent = lines.filter(l => recent.locate(l.t) === i).map(l => `+${((l.t - s.start) / 1000).toFixed(1)}s ${l.cat} ${l.msg}`).join('\n');
    box.append(title, audio, heard); el.append(box);
  });
}
$('dbg-recent').onclick = async () => { const el = $('recent-list'); if (!el.hidden) { el.hidden = true; return; } await recent.flush(); el.hidden = false; renderRecent(); };
const KEPT_LOG_TRIES = 5;
async function sendKeptLog() {
  const kept = store.get('voice2-unsent-log', null);
  if (!kept || !cfg.relayStreamId) return;
  store.set('voice2-unsent-log', null);
  if ((kept.tries ?? 0) >= KEPT_LOG_TRIES) { log('app', `a kept log was dropped after ${KEPT_LOG_TRIES} tries`); return; }
  const r = await voice.sendLog(`unsent from ${new Date(kept.at).toISOString()}: ${kept.label}`, kept.text, kept.done ?? 0);
  if (!r.ok) store.set('voice2-unsent-log', {...kept, done: Math.max(kept.done ?? 0, r.done ?? 0), tries: (kept.tries ?? 0) + 1}); else log('app', 'a log kept from an earlier failure was sent');
}
setInterval(() => { if (events.info().state === 'live') sendKeptLog(); }, 30000);
$('dbg-send').onclick = async () => toast((await sendLog('manual')).ok ? t('toast.sent') : t('toast.sendFailed'));
$('dbg-clear').onclick = () => { log.clear(); renderDebug(); };
$('dbg-kick').onclick = () => events.kick('manual');
$('dbg-ping').onclick = async () => { const r = await checkVoice(); toast(r.text); renderDebug(); };

function useRouting(r) { model.setPriorities(r.priorities); model.setClosed(r.closed, name => name === current); }
async function checkVoice() {
  const r = await voice.ping();
  voiceState = r.ok ? {ok: true, text: `ok rtt=${r.totalMs}ms stt=${r.workers?.stt} tts=${r.workers?.tts} active=${r.active} up=${r.uptimeS}s`} : {ok: false, text: `NOT responding: ${r.error}`};
  if (r.ok && r.priorities) {   // human-manager order of the agent list
    const more = await voice.closedNames(r.closedMore);
    const routing = {priorities: r.priorities, closed: [...new Set([...r.closed ?? [], ...more.names, ...more.complete ? [] : store.get('voice2-routing', null)?.closed ?? []])]};   // not all could be read: the names known before stay
    useRouting(routing); store.set('voice2-routing', routing); renderUnread();
  }
  log('voice', voiceState.text);
  return voiceState;
}

function persist() { vctl.prebuildCommands(); clearTimeout(persist.t); persist.t = setTimeout(saveCache, 800); }
/** What the next opening shows at once. A browser gives a page about 5 MB: with long messages the whole did not fit, nothing was kept, and the page opened empty. */
function saveCache() { if (![600, 300, 120, 40, 15, 5].some(n => store.set('voice2-cache', model.snapshot(current, n)))) log('app', 'no room to keep messages for the next opening'); }

const events = createEvents({core, zulip, log, eventTypes: ['message', 'update_message_flags', 'update_message', 'delete_message'], onInit, onEvent, onState: renderConn,
  onEarly: e => e.type === 'message' && !!cfg.relayStreamId && e.message.stream_id === cfg.relayStreamId && (voice.onMessage(e.message), true)});

// Blank-feed watchdog and uncaught errors ship the debug log to the server.
let lastErrLogMs = 0;
/** Slow playback is reported by the client itself:
 * a wait for audio over `SLOW_MS` (not counting time held for the human) sends its breakdown and the log lines around it as the log "auto: slow playback",
 * at most once per 10 minutes (across reloads) and never on a metered network (the same check as the recent voice). */
function reportSlowPlayback(w) {
  const last = store.get('voice2-slow-report-at', 0), net = netKind();
  if (!cfg.relayStreamId || !shouldReport({activeMs: w.activeMs, sinceLastMs: Date.now() - last, net})) return;
  store.set('voice2-slow-report-at', Date.now());
  voice.sendLog('auto: slow playback', reportText(w, log.lines()) + '\n--- status ---\n' + debugStatus()).then(r => log('app', `slow playback report ${r.ok ? 'sent' : 'NOT sent: ' + r.error} (active wait ${w.activeMs} ms)`));
}
const reportProblem = why => { if (!cfg.relayStreamId || Date.now() - lastErrLogMs < 60000) return; lastErrLogMs = Date.now(); log('app', 'PROBLEM ' + why); sendLog('problem: ' + why.slice(0, 40)); };
addEventListener('error', e => reportProblem(e.message));
addEventListener('unhandledrejection', e => reportProblem(String(e.reason?.message ?? e.reason)));
setInterval(() => { if (current && !feed.querySelector('.msg, #empty, .notice')) { reportProblem('blank feed'); renderFeed(); } }, 3000);

// ---- screen wake lock: keep the screen on while voice control is on or audio plays ----
let wakeLock = null;
async function syncWakeLock() {
  const want = vctl.enabled() || ['playing', 'loading'].includes(player.position().status) || (autoplay && model.unreadAgentMessages(current).length > 0);
  if (!navigator.wakeLock) return;
  if (!want || document.visibilityState !== 'visible') { if (wakeLock) { wakeLock.release().catch(() => {}); wakeLock = null; log('wake', 'released'); } return; }
  if (wakeLock) return;
  try { wakeLock = await navigator.wakeLock.request('screen'); log('wake', 'screen wake lock acquired'); wakeLock.addEventListener('release', () => { wakeLock = null; }); }
  catch (error) { log('wake', `not granted: ${error.name}`); }
}
setInterval(syncWakeLock, 2000);
// ---- agent keywords (keywords.mjs): the list comes from the relay (`amh keywords --json` on its host); a guest gets none, so no button and no help ----
let kwState = {status: 'loading', list: []};
async function loadKeywords() {
  if (kwState.status === 'ok' || loadKeywords.busy || !cfg.relayStreamId) return;
  loadKeywords.busy = true;
  const r = await voice.keywords().catch(error => ({ok: false, error: error.message}));
  loadKeywords.busy = false;
  kwState = r.ok ? {status: 'ok', list: validKeywords(r.list)} : {status: 'unavailable', list: []};
  log('kw', r.ok ? `${kwState.list.length} agent keywords` : `keyword list unavailable: ${r.error}`);
  renderKeywords();
}
function renderKeywords() {
  $('kw-open').hidden = !(kwState.status === 'ok' && kwState.list.length);
  renderKwHelp($('kw-help'), {state: kwState, lang: getLang(), t});
  renderKwPanel($('kw-body'), {state: kwState, lang: getLang(), t, onSend: text => {
    if (!current) { toast(t('kw.noTask')); return false; }
    log('kw', `send ${JSON.stringify(text.slice(0, 80))} to ${current}`);
    sendLocal(text); $('kw-sheet').close(); toast(t('kw.sent', {text: text.split('\n')[0]}));
    return true;
  }});
}
$('kw-open').onclick = () => { closePicker(); renderKeywords(); $('kw-sheet').showModal(); };
onLangChange(renderKeywords);
setTimeout(loadKeywords, 2500);
setInterval(() => { if (kwState.status !== 'ok' && document.visibilityState === 'visible') loadKeywords(); }, 300000);   // an older relay never answers: try again now and then, quietly
setTimeout(checkVoice, 4000);   // first priorities, then every minute while the page is visible (one relay round trip): an urgent task drops back to its place once the human has read its message
setInterval(() => { if (document.visibilityState === 'visible' && (voice.pendingCount?.() ?? 0) === 0) checkVoice(); }, 60000);
document.addEventListener('visibilitychange', syncWakeLock);

// ---- desktop keyboard shortcuts (ignored while typing; Esc leaves the text box) ----
function stepAgent(direction) {
  const names = rank('').map(r => r.t.name);
  if (!names.length) return;
  const at = names.indexOf(current);
  const next = names[(at + direction + names.length) % names.length];
  if (next && next !== current) { switchTopic(next); toast(next); }
}
addEventListener('keydown', e => {
  if (e.ctrlKey || e.metaKey || e.isComposing) return;
  const typing = e.target.closest?.('input, textarea, select, [contenteditable="true"]');
  if (e.key === 'Escape') {
    if (dictation.active()) { e.preventDefault(); $('cancel-rec').click(); return; }
    if (typing && !document.querySelector('dialog[open]')) { e.target.blur(); return; }
    return;
  }
  if (typing || document.querySelector('dialog[open]:not(#keys-sheet)')) return;
  const key = e.altKey ? 'Alt+' + e.key : e.shiftKey && e.key.startsWith('Arrow') ? 'Shift+' + e.key : e.key;
  const actions = {
    ' ': () => togglePlay(),
    ArrowLeft: () => jump(-1), ArrowRight: () => jump(1),
    'Shift+ArrowLeft': () => jump(-1, true), 'Shift+ArrowRight': () => jump(1, true),
    '[': () => setRate(rate - 0.1), ']': () => setRate(rate + 0.1),
    a: () => setAutoplay(!autoplay, 'key'),
    m: () => $('mic').click(),
    i: () => draftEl.focus(),
    '/': () => $('find').click(),
    'Alt+ArrowUp': () => stepAgent(-1), 'Alt+ArrowDown': () => stepAgent(1),
    v: () => $('listen').click(),
    '?': () => { const d = $('keys-sheet'); if (d.open) d.close(); else d.showModal(); },
  };
  const action = actions[key];
  if (!action) return;
  e.preventDefault();
  player.unlock();
  action();
});

// ---- offline: server-only controls are dimmed; a tap shows ✕ and does nothing ----
document.addEventListener('click', e => {
  const b = e.target.closest?.('[data-needs-server]');
  if (!b || zulip.isOnline()) return;
  e.preventDefault(); e.stopImmediatePropagation();
  flash('✕'); toast(t('offline.skip'));
  log('app', `tap on ${b.id} while offline: not done`);
}, true);
// every button acknowledges the tap at once, before its action finishes
document.addEventListener('pointerdown', e => { const b = e.target.closest?.('button'); if (!b) return; b.classList.remove('tapped'); void b.offsetWidth; b.classList.add('tapped'); }, true);

// ---- live update: when a newer build is published, swap to it inside this page once idle (no reload: a reload loses the microphone until a tap) ----
let updateShown = false, latestBuild = '', failedBuild = '', swapping = false;
/** Nothing is going on that a swap would cut: no playback, input session, unsent message or open dialog, and the event connection is live. */
// A live swap can happen almost at any time: playback does not block it (the new version resumes the chunk), nor does waiting for an idle moment, which may never come.
// Playback, an input or command session,
// a manual dictation and the draft are carried over (`stop` / the handoff below); sends in flight are saved and resent by the next version.
// Input must never be cut off: the clips of a reply still being transcribed are not carried over, so a swap waits for the end of an open
// reply and of its transcription (minutes at most, `REPLY_WAIT_MS`), and for a dictation by hand. A reading and a typed draft go on in the next version and never hold it back.
// A session that never ends (a room that is never quiet) holds it at most `SWAP_WAIT_MS`: then its words go on in the next version, once no clip is under way.
const SWAP_WAIT_MS = 600_000;
let swapWaiting = 0;
const idle = () => !vctl.unfinished() && (!(vctl.sessionOpen() || dictation.active()) || (swapWaiting > 0 && Date.now() - swapWaiting > SWAP_WAIT_MS));
async function checkForUpdate() {
  const mine = BUILD.replace(/^v2\.0-?/, '');
  if (!mine) return;   // unbuilt page: nothing to compare
  try {
    const r = await fetch('version.txt?t=' + Date.now(), {cache: 'no-store'});
    const latest = r.ok ? (await r.text()).trim() : '';
    if (/^[0-9a-f]{10}$/.test(latest) && latest !== mine) {
      latestBuild = latest;
      if (!updateShown) { updateShown = true; log('app', `update available: ${mine} -> ${latest}`); }   // no "tap to reload": the swap below happens at once, mid-playback or mid-session, and carries the core's state over
    }
  } catch { /* offline: try again later */ }
  swapWhenIdle();
}
/** Updates must not reload the page, which would lose the microphone until a tap: swaps the app code in place (`boot.mjs`), also while voice control is on. A refused or failed swap keeps this version running. */
/** Reload into the newest version: the kept page would open the version before. */
async function reloadNewest() { try { for (const k of await caches.keys()) if (k.startsWith('shell-')) await caches.delete(k); } catch { /* no Cache Storage */ } location.reload(); }
async function swapWhenIdle() {
  if (!latestBuild || swapping || failedBuild === latestBuild) return;
  if (!idle()) { if (!swapWaiting) { swapWaiting = Date.now(); log('app', `${latestBuild} waits for the end of the reply`); } clearTimeout(swapWhenIdle.t); swapWhenIdle.t = setTimeout(swapWhenIdle, 2000); return; }
  swapping = true;
  log('app', `swapping to ${latestBuild} in place`);
  const r = await host.swap();
  if (r.ok) return;   // this version is gone: touch nothing
  swapping = false;
  if (r.busy || r.retry) { log('app', `swap to ${latestBuild} not done yet (${r.error ?? 'busy'}), trying again`); swapWhenIdle.t = setTimeout(swapWhenIdle, r.busy ? 1000 : 5000); return; }
  failedBuild = latestBuild; log('app', `swap not done, still on ${BUILD}: ${r.error}`);
  showBanner(t('banner.update'), 'tap', reloadNewest);   // the new version cannot start in place: only then a reload (a tap is a gesture, so the microphone can be asked again)
}
// an installed app opens without a connection from what the service worker keeps (`sw.js`); an old version opened under v/ keeps nothing. A new version's worker is fetched here too, after the live update
if ('serviceWorker' in navigator && BUILD.includes('-') && !/\/v\/[0-9a-f]{10}\//.test(location.pathname)) setTimeout(() => navigator.serviceWorker.register('sw.js', {updateViaCache: 'none'}).then(r => log('app', `service worker ${r?.active ? 'on' : 'installing'}`), error => log('app', `service worker: ${error.message}`)), 3000);
setTimeout(checkForUpdate, 3000);   // the page opens from its kept copy, so a newer version is looked for soon
 setInterval(checkForUpdate, 15000);
document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') checkForUpdate(); });

// ---- start ----
renderRate(); renderAuto(); renderPrevButton(); $('prev-agent').onclick = switchBack; $('next-unread').onclick = switchNextUnread;
// A saved Voice control setting re-arms after reload: try at once, else on the first tap anywhere.
vctl.start();
{ const open = store.get('voice2-open-reply', null);   // the page was reloaded in the middle of a spoken reply: its words wait in its thread's box, unsent (a swap of the version goes on with it)
  if (open && !handoff) { store.set('voice2-open-reply', null); if (open.topic && open.text) { store.set('voice2-draft:' + open.topic, open.text); log('app', 'words of a spoken reply cut off by a reload are back in the box'); } } }
if (current) draftEl.value = store.get('voice2-draft:' + current, '');
renderFeed(); renderUnread();
photos.restore(handoff?.files); autosize();
if (!handoff) logOpening();
renderConn(events.info());
events.start();
restoreOutbox();
if (cfg.relayStreamId) {
  ensureRelayMuted(zulip, cfg.relayStreamId, store, log);
  setTimeout(checkVoice, 1500);
} else voiceState = {ok: false, text: 'voice-relay channel not found'};
if (handoff) {
  ({follow, nowMsgId, nowIdx} = handoff); tap.step(TAP.restore, {on: !!handoff.userHold});
  if (nowMsgId !== null) highlight();
  feed.scrollTop = handoff.scrollTop;
  if (handoff.dict) dictation.restore(handoff.dict);
  // Else the loading sound plays while idle: the restored core still believed the old player's audio was loading, and this player reports changes
  // only; idle, it never said "not loading" and the waiting sound looped. After the restore it tells its own state once.
  setTimeout(() => { vctl.resume(handoff.vc); loadingSent = null; reportLoading(player.position().status); log('audio', `loading told to the restored core: ${loadingSent}`); }, 400);
  if (handoff.wasPlaying) setTimeout(resumeAfterPause, 300);   // playback carries on from the chunk it was in
  log('app', handoff.restored ? `swap not done, still on ${BUILD}: ${handoff.restored}` : `swapped in from ${handoff.build}${navCut() ? `; cut off at ${navCut().msgId}:${navCut().idx}` : ''}`);
}
window.__voice = {swapLate: () => { swapWaiting = 1; }, saveCache, sendLocal: (text, items) => sendLocal(text, items), sendTick: () => sendStep(1, [], Number(zulip.isOnline())), resumeAfterPause: () => resumeAfterPause(), model, player, events, voice, zulip, log, vctl, build: BUILD, cfg: () => ({...cfg, key: '…'}), current: () => current, switchTopic: (to, manual) => switchTopic(to, manual)};
/** Tears this version down for a swap and returns what the next one resumes from. Each step is isolated: a failure is logged and the rest still runs. */
function stop() {
  const wasPlaying = ['playing', 'loading'].includes(player.position().status) && !tap.hold();
  const handoff = {userHold: tap.hold(), follow, nowMsgId, nowIdx, scrollTop: feed.scrollTop, build: BUILD, wasPlaying, vc: vctl.snapshot(), dict: dictation.snapshot(), files: photos.stop()};
  const step = (what, fn) => { try { fn(); } catch (error) { log('app', `stop ${what}: ${error.message}`); } };
  step('events', () => events.stop());   // the next version registers a fresh queue
  step('cache', () => { clearTimeout(persist.t); saveCache(); });
  step('draft', saveDraft);
  step('voice control', () => vctl.detach());   // the microphone stays open in `kept`
  step('player', () => player.detach());
  step('wake lock', () => { wakeLock?.release().catch(() => {}); wakeLock = null; });
  step('recent voice', () => recent.stop());
  step('log', () => log.flush());
  return handoff;
}
return {stop, idle};
}
