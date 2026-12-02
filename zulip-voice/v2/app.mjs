/** Wires the model, Zulip events, voice service, player, voice control and DOM: feed, playback order, read state, switching, sending. Behavior is described in `design.md`. */
import {createLog} from './log.mjs';
import {createLatency} from './latency.mjs';
import {createZulip, createEvents, loadCore} from './zulip.mjs';
import {createVoice} from './voice.mjs';
import {createPlayer} from './player.mjs';
import {EARCON_NOTES, EARCON_NOTE_S} from './recorder.mjs';
import {createModel, parsed, itemsOf} from './model.mjs';
import {hideAllAttachments, agentEl, mineEl, setUnread, topicRow, ago} from './view.mjs';
import {store} from './store.mjs';
import {ACCOUNT_KEY, login, completeAccount, ensureRelayMuted} from './account.mjs';
import {$, toast, showBanner, hideBanner, bannerKind, flash, drawLevel} from './chrome.mjs';
import {createReads} from './reads.mjs';
import {createVoiceControl} from './voicecontrol.mjs';
import {createDictation} from './dictation.mjs';
import {rankTopics, similarText} from './grammar.mjs';
import {t, applyStatic, onLangChange, setLang, getLang} from './i18n.mjs';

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
let cfg = store.get(ACCOUNT_KEY, null) ?? await login(store, log);
if (new URL(cfg.site).protocol !== 'https:') throw Error('Zulip must use HTTPS');
const zulip = createZulip(cfg, log);
const core = await loadCore();   // the Rust core (WASM): connection, outbox and playback decisions
$('app').hidden = false;
cfg = await completeAccount(cfg, zulip, store);

const model = createModel(cfg);
let lastDelayToastMs = 0;
const voice = createVoice({zulip, cfg, log, onDelay: ms => { if (Date.now() - lastDelayToastMs > 8000) { lastDelayToastMs = Date.now(); toast(t('toast.rateDelay', {s: Math.ceil(ms / 1000)})); } }});
let current = store.get('voice2-topic', null);
let autoplay = store.get('voice2-autoplay', true);
// 🧑 "When the screen is wide enough ... agent selection panel to the left side ... able to be hidden": wide screens dock the picker as a sidebar (non-modal dialog); the choice is per device
const SIDE_MIN_PX = 900;
const sideMq = window.matchMedia(`(min-width: ${SIDE_MIN_PX}px)`);
let sideOn = store.get('voice2-side', true), wasDocked = false;
const docked = () => sideMq.matches && sideOn;
let rate = store.get('voice2-rate', 1);
let follow = true, nowMsgId = null, nowIdx = -1, hasEarlier = false, voiceState = {ok: null, text: 'checking'};
let pendingSwitch = null;
/** Directive messages already acted on (persisted): each `[switch:]` fires at most once ever, so returning to the topic never replays it. */
const actedKey = 'voice2-acted';
const acted = new Set(store.get(actedKey, []));
const hasActed = id => id !== null && acted.has(id);
function markActed(id) { if (id === null) return; acted.add(id); store.set(actedKey, [...acted].slice(-400)); }
const locals = new Map();
const els = new Map();
const feed = $('feed');
const reads = createReads({zulip, model, store, onChange: () => renderUnread()});
const markRead = reads.markRead;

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

const player = createPlayer({core, kept,
  log, voice, mayPlay: () => !vctl.sessionOpen() && !dictation.active() && (tapForce || midMessage || !vctl.userSpeaking()),   // 🧑 "it randomly stops in the middle of agent playback": background speech never holds the next chunk of a message already being read, only the start of a new one   // a play tap overrides 'you are talking' (background speech kept the player held: 🧑 2026-11-29 log), never an open input session budgetTight: () => !!zulip.rateLimitedForMs() || zulip.lowBudget() || zulip.callsLastMinute() > 30,
  onItemStart(item) { userHold = false; midMessage = !item.last; log('audio', `start ${item.key}`); lat.finish('play:' + item.msgId, 'ready+playing'); if (burst?.pending) return; store.set('voice2-pos', {topic: current, msgId: item.msgId, idx: item.idx}); store.set('voice2-last', {topic: current, msgId: item.msgId, idx: item.idx}); if (after(item, watermark())) store.set(wmKey(current), {msgId: item.msgId, idx: item.idx}); pausedItem = {topic: current, msgId: item.msgId, idx: item.idx}; const before = model.unreadAgentMessages(current).filter(m => m.id < item.msgId).map(m => m.id); if (before.length) markRead(before); nowMsgId = item.msgId; nowIdx = item.idx; highlight(); if (follow) scrollToNow(); updateJump(); setMediaSession(item); },
  onItemEnd(item) {
    if (!item) return;   // 🧑 2026-12-02 "TypeError: undefined is not an object (evaluating 'item.last')": the queue was replaced before the end of the old one was reported
    if (item.last) midMessage = false;
    if (!item.last) { if (burst) log('read', `chunk ${item.key} ended mid-skip (not last)`); return; }
    store.set('voice2-pos', null); if (pausedItem?.msgId === item.msgId) pausedItem = null;
    const played = model.find(item.msgId), wasUnread = played && !played.flags?.includes('read');
    if (wasUnread && !pendingSwitch && parsed(played).switchTo && !hasActed(item.msgId)) pendingSwitch = {to: parsed(played).switchTo, msgId: item.msgId};   // also for messages played from the backlog after a reload
    log('read', `message ${item.msgId} finished${wasUnread ? '' : ' (was already read)'}`);
    markRead([item.msgId]);
    if (pendingSwitch?.msgId === item.msgId) runSwitch();
    runUrgentNotice();
  },
  onIdle() { runUrgentNotice(); store.set('voice2-pos', null); nowMsgId = null; highlight(); $('jump').hidden = true; if (pendingSwitch && (pendingSwitch.msgId === null || model.find(pendingSwitch.msgId)?.flags?.includes('read'))) runSwitch(); else if (pendingSwitch) pendingSwitch = null; /* an unplayed message's directive does not fire */ maybeAutoplay(); },
  onStatus: renderTransport, onInterrupt: reason => interrupted(reason),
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
  if (!messages.length) { const d = document.createElement('div'); d.className = 'empty'; d.id = 'empty'; d.textContent = !current ? t('feed.choose') : loading === current ? t('feed.loading') : t('feed.none'); feed.append(d); }
  for (const m of messages) appendMessage(m);
  for (const l of locals.get(current) ?? []) feed.append(localEl(l));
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
    if (local) { clearTimeout(local.timer); if (!local.items) obStep(local, 7, m.id); lat.finish('send:' + local.localId, 'echo-visible'); local.node?.replaceWith(node); locals.set(m.subject, locals.get(m.subject).filter(x => x !== local)); return; }
  }
  // keep message order by id even when older messages arrive late (history or reconnect), so nothing looks re-sent
  const later = [...feed.querySelectorAll('.msg[data-id]')].find(n => +n.dataset.id > m.id);
  feed.insertBefore(node, later ?? feed.querySelector('[data-local]'));
}

function localEl(l) {
  const node = mineEl(l.text, l.state, {retry: () => deliver(l), discard: () => { if (!l.items) { clearTimeout(l.timer); obStep(l, 9); } locals.set(current, locals.get(current).filter(x => x !== l)); renderFeed(); }});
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
  markRead([id]); renderUnread(); toast(t('toast.markedRead'));
});
function renderUnread() {
  for (const [id, node] of els) { const m = model.messages(current).find(x => x.id === id); if (m && model.isAgent(m)) setUnread(node, !m.flags?.includes('read')); }
  const other = model.topics().filter(t => t.name !== current).reduce((n, t) => n + t.unread, 0);
  $('agent-unread').hidden = !other;
  $('agent-unread').textContent = other;
  if (docked() && wasDocked) openPicker();   // the sidebar is always showing: keep its rows, highlight and unread badges current
  renderNextButton();
}


// ---- data loading ----
const topicQuery = key => [{operator: 'stream', operand: streamOf(key)}, {operator: 'topic', operand: topicOf(key)}];

/** Loads recent messages of `topic`; returns the newly seen ones. */
async function loadTopic(topic) {
  const r = await zulip.call('GET', 'messages', {narrow: topicQuery(topic), anchor: 'newest', num_before: 40, num_after: 0, apply_markdown: false});
  if (!r.ok) return [];
  const fresh = r.data.messages.map(ing).filter(m => model.add(m));
  model.markRead(reads.pending());   // our reads the server has not confirmed yet stay read
  model.markLoaded(topic);
  if (topic === current) { if (fresh.length === r.data.messages.length) hasEarlier = !r.data.found_oldest; for (const m of fresh) appendMessage(m); }
  return fresh;
}

async function loadEarlier() {
  const oldest = model.messages(current)[0];
  const r = await zulip.call('GET', 'messages', {narrow: topicQuery(current), anchor: oldest?.id ?? 'newest', num_before: 40, num_after: 0, include_anchor: false, apply_markdown: false});
  if (!r.ok) return toast(r.error);
  for (const m of r.data.messages) model.add(ing(m));
  hasEarlier = !r.data.found_oldest;
  const before = feed.scrollHeight - feed.scrollTop;
  renderFeed();
  feed.scrollTop = feed.scrollHeight - before;
}

/** Latest messages of the whole channel, so the agent list can show a snippet per agent. */
async function loadRecent() {
  const r = await zulip.call('GET', 'messages', {narrow: [{operator: 'stream', operand: cfg.streamId}], anchor: 'newest', num_before: 800, num_after: 0, apply_markdown: false});   // one call buckets every topic, so a switch never waits for the network
  if (r.ok) for (const m of r.data.messages) model.add(ing(m));
  for (const id of includedChannels()) {   // one call per extra channel buckets all its topics
    if (!channelNames.has(id)) continue;
    const x = await zulip.call('GET', 'messages', {narrow: [{operator: 'stream', operand: id}], anchor: 'newest', num_before: 300, num_after: 0, apply_markdown: false});
    if (x.ok) for (const m of x.data.messages) model.add(ing(m));
  }
  model.markRead(reads.pending());
  markReadBeforeOwnReplies();
}

/** 🧑 "threads that I've read ... have my message as the last message ... screws up the ordering": in every thread with a loaded message of the human's,
 * everything before the human's latest message counts as read (sent to Zulip too, so other clients agree). */
/** The player still has (part of) message `id` to read: playback marks it read when it is heard, nothing else may (🧑 2026-11-29: a reply cut a message off mid-way). */
const queuedForPlay = id => player.position().status !== 'idle' && (player.queuedMsgIds?.() ?? []).includes(id);
function markReadBeforeOwnReplies() {
  const ids = [];
  for (const t of model.allTopics()) {
    const mine = model.messages(t.name).filter(m => model.isMine(m) && !m.local).at(-1);
    if (mine) ids.push(...model.unreadBefore(t.name, mine.id).filter(id => !queuedForPlay(id)));
  }
  if (!ids.length) return;
  log('read', `${ids.length} message(s) before your own replies marked read`);
  markRead(ids);
}

async function loadChannels() {
  const r = await zulip.call('GET', 'users/me/subscriptions');
  if (!r.ok) return;
  channelNames.clear();
  mutedChannels.clear();
  for (const sub of r.data.subscriptions) { channelNames.set(sub.stream_id, sub.name); if (sub.is_muted) mutedChannels.add(sub.stream_id); }
  store.set('voice2-subs', Object.fromEntries(channelNames)); store.set('voice2-muted-subs', [...mutedChannels]);
}
async function loadTopics(unreadByTopic) {
  const r = await zulip.call('GET', `users/me/${cfg.streamId}/topics`);
  const list = r.ok ? [...r.data.topics] : [];
  for (const id of includedChannels()) {
    if (!channelNames.has(id)) continue;
    const x = await zulip.call('GET', `users/me/${id}/topics`);
    if (x.ok) for (const t of x.data.topics) list.push({name: keyFor(id, t.name), max_id: t.max_id});
  }
  if (r.ok) model.setTopics(list, unreadByTopic ?? new Map(model.topics().map(t => [t.name, t.unread])));
}

async function onInit(state, isResync) {
  if (cfg.relayStreamId) voice.backfill();
  const unread = new Map(), idsByTopic = new Map();
  await loadChannels();
  // the human's own messages are never unread: Zulip lists them as unread when posted through the API without read_by_sender; ids carry no sender, so ask for them when a topic's sender_ids includes the human
  let own = new Set();
  if ((state.unread_msgs?.streams ?? []).length) {   // was: only when a topic's sender_ids named the human; Zulip omits sender_ids, so own unread messages counted as unread and sorted their threads up (🧑 2026-11-29)
    const r = await zulip.call('GET', 'messages', {anchor: 'newest', num_before: 1000, num_after: 0, narrow: [{operator: 'sender', operand: cfg.humanId}, {operator: 'is', operand: 'unread'}], apply_markdown: false});
    if (r.ok) { own = new Set(r.data.messages.map(m => m.id)); if (own.size) { log('read', `${own.size} of the human's own messages were unread: marking read`); zulip.call('POST', 'messages/flags', {messages: [...own], op: 'add', flag: 'read'}); } }
  }
  for (const s of state.unread_msgs?.streams ?? []) if (s.stream_id === cfg.streamId || isOurChannel(s.stream_id)) { const ids = s.unread_message_ids.filter(id => !own.has(id)); unread.set(keyFor(s.stream_id, s.topic), ids.length); idsByTopic.set(keyFor(s.stream_id, s.topic), ids); }
  { const unreadIds = new Set(); for (const st of state.unread_msgs?.streams ?? []) for (const id of st.unread_message_ids ?? []) if (!own.has(id)) unreadIds.add(id);
    const changed = model.reconcileUnread(unreadIds, m => model.isAgent(m) && !reads.has(m.id));   // cached copies the server no longer lists as unread were read elsewhere
    if (changed.length) log('read', `${changed.length} cached messages were already read on the server`); }
  model.setUnreadIds(idsByTopic);
  reads.flush();   // our own unconfirmed reads go out first
  const topicsLoaded = loadTopics(unread);
  if (!current) { await topicsLoaded; current = model.topics()[0]?.name ?? null; }
  if (current) {
    const [fresh] = await Promise.all([loadTopic(current), topicsLoaded]);
    for (const m of fresh) if (isResync && model.isAgent(m)) onNewAgentMessage(m);
    if (!isResync) renderFeedKeepingScroll();
  }
  await loadRecent();
  if (current) catchUpReadMark(unread.get(current) ?? 0);
  renderUnread();
  maybeAutoplay();
  persist();
}

/** Forward-only read state on load: everything older than the newest read agent message is read (one call, also covers backlog beyond the loaded history). */
async function catchUpReadMark(serverUnread) {
  const agents = model.agentMessages(current);
  const newestRead = agents.filter(m => m.flags?.includes('read')).at(-1);
  if (!newestRead) return;
  const earlier = agents.filter(m => m.id < newestRead.id && !m.flags?.includes('read'));
  if (!earlier.length && serverUnread <= model.unreadAgentMessages(current).length) return;
  model.markRead(earlier.map(m => m.id));
  renderUnread();
  const r = await zulip.call('POST', 'messages/flags/narrow', {anchor: newestRead.id, num_before: 1000, num_after: 0, narrow: topicQuery(current), op: 'add', flag: 'read'});
  log('read', `watermark at ${newestRead.id}: ${r.ok ? 'ok' : r.error}`);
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
// 🧑 "Just like the Neovim version, the web app should also produce some sort of notification while it is open when there is an urgent message ... a way to switch to that urgent message easily ... the same kind of pop up [as] the new version available pop up"
let urgentTopic = null;
function showUrgent(m) {
  urgentTopic = m.subject;
  const topic = m.subject.replace(/^urgent · /, ''), text = (parsed(m).body || parsed(m).title || m.content).replace(/\s+/g, ' ').slice(0, 120);
  $('urgent-text').textContent = t('urgent.banner', {topic, text});
  $('urgent').hidden = false;
  log('app', `urgent message in ${m.subject}: pop-up shown`);
  // 🧑 2026-11-30 "It overlaps with whatever that it's playing. What should happen is that it should wait until the current thing stops playing": a message being read finishes first (onItemEnd / onIdle run it)
  try { if (document.visibilityState === 'hidden' && globalThis.Notification?.permission === 'granted') new Notification(t('urgent.notify', {topic}), {body: text, tag: 'urgent-' + m.subject}); } catch { /* not supported */ }
  urgentNotice = () => announceUrgent(topic);
  if (!midMessage || player.position().status !== 'playing') runUrgentNotice();
}
let urgentNotice = null;
function runUrgentNotice() { const f = urgentNotice; urgentNotice = null; f?.(); }
function announceUrgent(topic) {
  if (vctl.sessionOpen() || dictation.active() || vctl.suspended()) return;
  const was = ['playing', 'loading'].includes(player.position().status); if (was) player.pause();
  player.earcon(EARCON_NOTES.limited, EARCON_NOTE_S);   // three high beeps
  // 🧑 "in voice control mode, there's no way to know there is a notification, and who that notification is from": say it (the reading pauses for it)
  const resume = () => { if (was && !userHold) player.resume(); };
  if (vctl.enabled()) setTimeout(() => { if (!vctl.sessionOpen() && !dictation.active()) player.say(t('urgent.say', {topic: topic.replace(/_/g, ' ')})).then(resume); else resume(); }, 700);
  else setTimeout(resume, 700);
}
const hideUrgent = () => { $('urgent').hidden = true; urgentTopic = null; };
$('urgent').onclick = e => { if (e.target.closest('#urgent-close')) { hideUrgent(); return; } const to = urgentTopic; hideUrgent(); if (to) switchTopic(to, true); };
// ask once, on the first tap, for system notifications (used only for urgent messages while the page is in the background)
document.addEventListener('pointerdown', () => { try { if (globalThis.Notification?.permission === 'default') Notification.requestPermission(); } catch { /* not supported */ } }, {once: true});

function onTaskMessage(m) {
  if (model.isMine(m) && !m.flags?.includes('read')) { m = {...m, flags: [...(m.flags ?? []), 'read']}; zulip.call('POST', 'messages/flags', {messages: [m.id], op: 'add', flag: 'read'}); }   // own messages are never unread
  if (!model.add(m)) return;
  if (model.isAgent(m) && /^urgent · /.test(m.subject) && m.subject !== current) showUrgent(m);
  else if (m.subject === urgentTopic && model.isMine(m)) hideUrgent();
  // 🧑 "the threads that I replied to still show unread messages": a reply (from here, Neovim or Zulip) means everything before it in that thread was read
  if (model.isMine(m)) { const before = model.unreadBefore(m.subject, m.id).filter(id => !queuedForPlay(id)); if (before.length) { log('read', `reply in ${m.subject}: ${before.length} earlier message(s) marked read`); markRead(before); renderUnread(); } }
  const stick = atBottom();
  if (m.subject === current) {
    appendMessage(m);
    if (stick || model.isMine(m)) feed.scrollTop = feed.scrollHeight;
    if (model.isAgent(m)) onNewAgentMessage(m);
  }
  renderUnread();
  persist();
}

/** A new agent message in the open topic: queue it for autoplay and honour its `[switch: TASK]` line. */
function onNewAgentMessage(m) {
  if (takeReplacement(m)) return;
  if (inheritReadFromDeleted(m)) return;
  lat.begin('play:' + m.id, 'playback', performance.now() - Math.max(0, Date.now() - m.timestamp * 1000));   // starts at the server's timestamp
  lat.stage('play:' + m.id, 'to-client');
  const items = itemsOf(m);
  const p = parsed(m);
  if (p.switchTo && !hasActed(m.id) && !m.flags?.includes('read')) pendingSwitch = {to: p.switchTo, msgId: items.length ? m.id : null, sourceId: m.id};
  if (!items.length) markRead([m.id]);
  else if (vctl.userSpeaking()) { /* stays unread; read after the user finishes */ }
  else if (autoplay || player.position().status !== 'idle') {
    if (!player.isUnlocked()) showBanner(t('toast.tapListen'), 'tap', () => { player.unlock(); maybeAutoplay(); });
    else player.append(items);
  }
  if (pendingSwitch && !items.length && player.position().status === 'idle') runSwitch();
}

// ---- edited and deleted messages (amh replaces a message by deleting it and posting a new one) ----
let replacementWait = null;   // `{topic, until, timer}` while the message being read was deleted and its replacement may still arrive
const reading = id => nowMsgId === id && ['playing', 'loading', 'paused'].includes(player.position().status);
function forgetReadState(id) {
  const pos = store.get('voice2-pos', null); if (pos?.msgId === id) store.set('voice2-pos', null);
  const last = store.get('voice2-last', null); if (last?.msgId === id) store.set('voice2-last', null);
  if (pausedItem?.msgId === id) pausedItem = null;
  reads.forget([id]);
}
function replaceNode(m) {
  const node = els.get(m.id); if (!node) return;
  const fresh = model.isAgent(m) ? agentEl(m, attUrl) : mineEl(m.content, 'sent', {}, attUrl);
  fresh.dataset.id = m.id; node.replaceWith(fresh); els.set(m.id, fresh);
}
function onMessageEdited(id, content) {
  if (!model.find(id)) return;
  const wasReading = reading(id), m = model.edit(id, content);
  log('app', `message ${id} edited${wasReading ? ' while being read' : ''}`);
  replaceNode(m); highlight();
  if (!model.isAgent(m)) return;
  if (wasReading) { player.stop(); player.earcon(EARCON_NOTES.updated, EARCON_NOTE_S); setTimeout(() => playFrom(m, 0), 700); }   // the changed text is read from its start
  else if (!m.flags?.includes('read') && player.position().status !== 'idle') { player.removeFuture(id); player.append(itemsOf(m)); }
  renderUnread(); persist();
}
function onMessageDeleted(id) {
  const m = model.find(id); if (!m) return;
  const wasReading = reading(id), topic = m.subject;
  if (model.isAgent(m)) { recentlyDeleted.push({topic, content: m.content, read: !!m.flags?.includes('read'), at: Date.now()}); if (recentlyDeleted.length > 10) recentlyDeleted.shift(); }
  model.remove(topic, id);
  { const d = recentlyDeleted.at(-1); if (d && d.read && d.topic === topic) for (const x of model.unreadAgentMessages(topic)) if (x.id > id && Math.abs(Date.now() - x.timestamp * 1000) <= REPLACEMENT_WINDOW_MS && inheritReadFromDeleted(x)) break; }   // the replacement was already here
  els.get(id)?.remove(); els.delete(id); forgetReadState(id);
  log('app', `message ${id} deleted${wasReading ? ' while being read' : ''}`);
  player.removeFuture(id);
  if (wasReading && model.isAgent(m)) {
    player.stop(); player.earcon(EARCON_NOTES.updated, EARCON_NOTE_S);
    const recent = x => model.isAgent(x) && x.id > id && !x.flags?.includes('read') && Math.abs(Date.now() - x.timestamp * 1000) <= REPLACEMENT_WINDOW_MS;
    const found = model.agentMessages(topic).find(recent);
    if (found) setTimeout(() => playFrom(found, 0), 700);
    else {   // the replacement is usually posted a moment after the delete; if none comes, reading carries on with whatever is queued
      const timer = setTimeout(() => { replacementWait = null; maybeAutoplay(); }, 3000);
      replacementWait = {topic, until: Date.now() + REPLACEMENT_WINDOW_MS, timer};
    }
  }
  renderUnread(); persist();
}

// ---- amh replaces a message by delete + new post: a replacement of an already-read message with (nearly) the same text is read too ----
const recentlyDeleted = [];   // {topic, content, read, at}
/** True (and the message is marked read) when `m` replaces a read predecessor deleted within the window with near-identical text. */
function inheritReadFromDeleted(m) {
  const now = Date.now(), pred = recentlyDeleted.find(d => d.topic === m.subject && d.read && Math.abs(now - d.at) <= REPLACEMENT_WINDOW_MS && similarText(d.content, m.content));
  if (!pred) return false;
  log('app', `replacement ${m.id} of a read message with the same text: marked read`);
  const i = recentlyDeleted.indexOf(pred); recentlyDeleted.splice(i, 1);
  reads.markOne(m.id);
  return true;
}
const REPLACEMENT_WINDOW_MS = 10000;
/** A new agent message that replaces the one just deleted (same topic, within the window): read it from its start. */
function takeReplacement(m) {
  if (!replacementWait || replacementWait.topic !== m.subject || Date.now() > replacementWait.until) return false;
  clearTimeout(replacementWait.timer); replacementWait = null;
  log('app', `replacement ${m.id} read from its start`);
  setTimeout(() => playFrom(m, 0), 700);
  return true;
}

// ---- reading ----
function playFrom(m, idx = 0) {
  // 🧑 2026-12-02 "the audio playing is from the agent before the switch, not the one on screen": delayed starts (700 ms after an edit or delete, a skip burst) captured the thread left; only the thread on screen plays
  if (m.subject !== current) { log('app', `not playing ${m.id}: its thread ${m.subject} is not the one on screen (${current})`); return; }
  setFollow(true);
  player.unlock();
  const later = model.agentMessages(current).filter(x => x.id > m.id);
  player.play([...itemsOf(m, idx), ...later.flatMap(x => itemsOf(x))], 0);
}

/** Forward-only watermark per topic: the newest (message, chunk) ever started. Autoplay never queues anything at or before it. */
const wmKey = topic => 'voice2-wm:' + topic;
const after = (a, b) => !b || a.msgId > b.msgId || (a.msgId === b.msgId && a.idx > b.idx);   // is `a` strictly after `b`?
const watermark = () => store.get(wmKey(current), null);
const pastWatermark = it => after(it, watermark());
/** What was paused (by a voice session or otherwise) and is not finished: resumes it mid-chunk, else falls back to autoplay. */
let pausedItem = null;
// 🧑 "I need a way to pause the. Play, so I can think": a spoken pause holds until "resume"/"play" or until something plays again; ending a voice session no longer undoes it.
let userHold = false, tapForce = false, midMessage = false;   // midMessage: a message is being read and has chunks left   // tapForce: the user tapped play; cleared by a pause tap or when an input session opens
function holdPlayback(on) { userHold = on; if (on) tapForce = false; log('app', on ? 'playback held by pause' : 'playback hold released'); }
const PLAY_QUIET_MS = 800;
function resumeAfterPause() {
  if (userHold) { log('app', 'held by pause: not resuming'); return; }
  if (vctl.sessionOpen() || vctl.userSpeaking() || vctl.micQuietMs() < PLAY_QUIET_MS) { clearTimeout(resumeAfterPause.t); resumeAfterPause.t = setTimeout(resumeAfterPause, 250); return; }   // 🧑 playback began over the human's speech: it starts only after the mic has been quiet
  { const wait = vctl.soundLeftMs?.() ?? 0; if (wait > 0 && wait < 3000) { clearTimeout(resumeAfterPause.t); resumeAfterPause.t = setTimeout(resumeAfterPause, wait + 60); return; } }   // let a chime finish first
  player.unlock(); setFollow(true); if (nowMsgId !== null) scrollToNow();
  const st = player.position().status;
  if (st === 'paused') { player.resume(); return; }
  const m = pausedItem && model.find(pausedItem.msgId);
  if (st === 'idle' && m && !m.flags?.includes('read') && pausedItem.topic === current) {
    log('app', `resume paused item ${pausedItem.msgId}:${pausedItem.idx}`);
    const later = model.agentMessages(current).filter(x => x.id > m.id && !x.flags?.includes('read')).flatMap(x => itemsOf(x));
    player.play([...itemsOf(m, pausedItem.idx), ...later], 0);
    return;
  }
  maybeAutoplay();
}

/** After an app swap the new player is idle but the human's pause still stands: nothing autoplays, and a play tap resumes the paused chunk. */
function pausedAcrossSwap() {
  const m = userHold && pausedItem && player.position().status === 'idle' && pausedItem.topic === current && model.find(pausedItem.msgId);
  return !!m && !m.flags?.includes('read');
}
function maybeAutoplay() {
  if (pausedAcrossSwap()) return;
  { const wait = vctl.soundLeftMs?.() ?? 0; if (wait > 0 && wait < 3000) { clearTimeout(maybeAutoplay.t); maybeAutoplay.t = setTimeout(maybeAutoplay, wait + 60); return; } }   // a chime (e.g. cancel) is still playing: reading starts after it, never over it
  if (replacementWait) return;
  if (autoplay && current && player.position().status === 'idle' && !vctl.userSpeaking() && vctl.micQuietMs() < PLAY_QUIET_MS) { clearTimeout(maybeAutoplay.t); maybeAutoplay.t = setTimeout(maybeAutoplay, 250); return; }
  if (!autoplay || !current || vctl.userSpeaking() || player.position().status !== 'idle') return;   // never start speech while the user speaks
  // Forward only: anything older than the newest read message counts as read and is never played again.
  const newestRead = model.agentMessages(current).filter(m => m.flags?.includes('read')).at(-1);
  if (newestRead) markRead(model.unreadAgentMessages(current).filter(m => m.id < newestRead.id).map(m => m.id));
  const unread = model.unreadAgentMessages(current);
  const speakable = unread.filter(m => itemsOf(m).some(pastWatermark));
  markRead(unread.filter(m => !itemsOf(m).length).map(m => m.id));
  { const stale = unread.filter(m => itemsOf(m).length && !speakable.includes(m) && m.id !== store.get('voice2-pos', null)?.msgId); if (stale.length) { log('read', `${stale.length} unread message(s) already fully started (watermark): marking read`); markRead(stale.map(m => m.id)); } }   // the last chunk started (watermark) but the player stopped or the page reloaded before it ended: it is never played again, so it must not stay unread (blue dot)
  let pos = store.get('voice2-pos', null);
  if (pos && (model.find(pos.msgId)?.flags?.includes('read') || (pos.topic === current && !pastWatermark({msgId: pos.msgId, idx: pos.idx - 1})))) { store.set('voice2-pos', null); pos = null; }   // finished, or older than the watermark   // a finished message is never resumed
  const resumable = pos?.topic === current && model.find(pos.msgId) && itemsOf(model.find(pos.msgId), pos.idx).length;
  if (!speakable.length && !resumable) {
    hideBanner();
    // 🧑 "after I've just switched agent, [I need to know] whether I'm expecting something to play or not": nothing to play here -> the end-of-queue sound and a note
    if (switchedTo === current && model.isLoaded(current)) { switchedTo = null; log('audio', `switched to ${current}: nothing to play`); player.earcon([587, 440], EARCON_NOTE_S); toast(t('toast.nothingNew')); }
    return;
  }
  if (switchedTo === current) switchedTo = null;   // something will play: that is the answer
  if (!player.isUnlocked()) { showBanner(t('toast.tapListenN', {n: speakable.length}), 'tap', () => { player.unlock(); maybeAutoplay(); }); return; }
  hideBanner();
  const at = pos?.topic === current ? model.find(pos.msgId) : null;
  if (at && itemsOf(at, pos.idx).length) {   // resume exactly where listening stopped, then continue forward
    player.play([...itemsOf(at, pos.idx), ...model.agentMessages(current).filter(m => m.id > at.id && !m.flags?.includes('read')).flatMap(m => itemsOf(m))], 0);
    return;
  }
  player.play(speakable.flatMap(m => itemsOf(m).filter(pastWatermark)), 0);
}

/** Skipped past the last chunk: stop, mark everything read, play nothing. */
function endOfQueue() {
  setFollow(true);
  clearTimeout(burst?.timer); burst = null;
  player.stop(); nowMsgId = null; highlight();
  log('read', `end of messages: marking ${model.unreadAgentMessages(current).length} unread as read`);
  markRead(model.agentMessages(current).map(m => m.id));
  store.set('voice2-pos', null);
  toast(t('toast.end'));
}
const RESTART_AFTER_S = 2;
const SKIP_DEBOUNCE_MS = 350;
let burst = null;   // taps within SKIP_DEBOUNCE_MS of each other: `{msgId, idx, pending, timer}`
/**
 * Steps one spoken chunk (one whole message when `whole`). The first tap plays at once; further taps in quick succession move the
 * highlighted target instantly and only the final target is loaded after the debounce. Previous restarts the chunk if it played >2 s.
 */
function jump(direction, whole = false, noRestart = false, defer = false) {
  const agents = model.agentMessages(current);
  const flat = agents.flatMap(m => itemsOf(m));
  if (!flat.length) return toast(t('toast.noAgentMsgs'));
  const from = burst ?? (nowMsgId === null ? null : {msgId: nowMsgId, idx: nowIdx});
  const at = from ? flat.findIndex(it => it.msgId === from.msgId && it.idx === from.idx) : -1;
  let target;
  // 🧑 "It wraps back when skipping next from the end ... Skipping forward at the end should just run out instead of wrapping to the beginning": when idle, forward used to fall back
  // to the first chunk (or first message) whenever the last heard position was unknown; it now goes only to an unread chunk or past the last heard one, else reading ends.
  const heard = store.get('voice2-last', null);
  const hi = heard?.topic === current ? flat.findIndex(it => it.msgId === heard.msgId && it.idx === heard.idx) : -1;
  const firstUnread = flat.find(it => !model.find(it.msgId)?.flags?.includes('read'));
  if (whole) {
    const mi = from ? agents.findIndex(m => m.id === from.msgId) : -1;
    const m = from ? agents[mi + direction + (direction < 0 && from.idx > 0 && !burst && !noRestart ? 1 : 0)]
      : direction < 0 ? agents.at(-1)
      : firstUnread ? agents.find(a => a.id === firstUnread.msgId) : hi >= 0 ? agents[agents.findIndex(a => a.id === flat[hi].msgId) + 1] : null;
    target = m && itemsOf(m)[0];
  } else if (at < 0) {   // idle: previous replays the last heard chunk, next goes to the first unheard one
    if (direction < 0) target = hi >= 0 ? flat[hi] : flat.at(-1);
    else target = firstUnread ?? (hi >= 0 ? flat[hi + 1] : null);
  }
  else if (direction < 0 && !burst && !noRestart && player.currentTime() > RESTART_AFTER_S) target = flat[at];
  else target = flat[at + direction];
  if (!target && direction > 0) { endOfQueue(); return; }   // skipping past the last chunk ends reading: nothing plays, nothing wraps around
  if (!target) return toast(t('toast.noEarlier'));
  const play = () => playFrom(agents.find(m => m.id === target.msgId), target.idx);
  if (burst) clearTimeout(burst.timer);
  const pending = !!burst || defer;
  burst = {msgId: target.msgId, idx: target.idx, pending};
  if (pending) { nowMsgId = target.msgId; nowIdx = target.idx; highlight(); setFollow(true); scrollToNow(); } else play();
  burst.timer = setTimeout(() => { const b = burst; burst = null; if (b.pending) play(); }, SKIP_DEBOUNCE_MS);
}

// ---- waiting and interruptions: the user always knows whether audio is coming ----
let lastInterruptMs = 0, waitingSinceMs = 0, lastPlayTapMs = 0, lastErrorTapMs = 0;
const WAITING_SOUND_AFTER_MS = 5000;   // the soft tick of the iOS fallback
const LOADING_SOUND_AFTER_MS = 150;    // loading that ends sooner is silent; otherwise the waiting sound starts now (it used to wait for WAITING_SOUND_AFTER_MS)
/** Playback stopped unexpectedly (load error, stall, play rejected): one distinct falling tone, at most every 20 s. */
function interrupted(reason) {
  log('audio', `interrupted: ${reason}`);
  if (vctl.userSpeaking() || Date.now() - lastInterruptMs < 20000) return;
  lastInterruptMs = Date.now();
  player.earcon(EARCON_NOTES.interrupted, EARCON_NOTE_S);
}
let ambientStops = 0, lastWaitTickMs = 0, lastStatus = 'idle';
/** Every second: is the user waiting for audio (loading or retrying, queue not empty)? The 50 ms interval below starts the soft waiting sound after 150 ms; it stops when audio plays or the wait ends. */
setInterval(() => {
  const {status} = player.position(), wanted = status === 'loading' || status === 'error' || status === 'blocked' || (status === 'paused' && !userHold && !zulip.isOnline());
  const waiting = wanted && !vctl.sessionOpen() && !dictation.active();
  if (vctl.sessionOpen()) tapForce = false;   // the override lasts until the next input session
  // 🧑 "it randomly stopped again": a new message held at its start because of background speech stayed paused for a minute; it starts once that speech is over
  if (status === 'paused' && !userHold && autoplay && !vctl.sessionOpen() && !dictation.active() && !vctl.userSpeaking() && vctl.micQuietMs() >= PLAY_QUIET_MS) { log('audio', 'hold for speech over: continuing'); player.resume(); }   // not silenced by background speech: only an open input session or dictation mutes it
  if (!waiting) { waitingSinceMs = 0; ambientStops = 0; if (player.ambientOn()) { log('audio', 'waiting sound off'); player.ambient(false); } return; }
  waitingSinceMs ||= Date.now();
  if (player.ambientKeep()) { ambientStops++; log('audio', 'waiting sound had stopped by itself: restarted'); }
  // 🧑 "I have no idea whether it just got stuck or it's finished": iOS kept stopping the pad every second (silent). Then a soft tick every 2 s says "still loading".
  if (ambientStops >= 2 && Date.now() - waitingSinceMs >= WAITING_SOUND_AFTER_MS && Date.now() - lastWaitTickMs >= 2000) { lastWaitTickMs = Date.now(); player.earcon(EARCON_NOTES.tick, EARCON_NOTE_S); }
}, 1000);
/** Every 50 ms: the waiting sound starts once the wait passes 150 ms and stops the moment it ends. */
setInterval(() => {
  const {status} = player.position(), wanted = status === 'loading' || status === 'error' || status === 'blocked' || (status === 'paused' && !userHold && !zulip.isOnline());
  if (!wanted || vctl.sessionOpen() || dictation.active()) { if (player.ambientOn()) { log('audio', 'waiting sound off'); player.ambient(false); } return; }
  waitingSinceMs ||= Date.now();
  if (Date.now() - waitingSinceMs >= LOADING_SOUND_AFTER_MS && !player.ambientOn()) { log('audio', `waiting sound on (${status} for ${Date.now() - waitingSinceMs} ms)`); player.ambient(true); }
}, 50);

function togglePlay() {
  const {status} = player.position(), resumePaused = pausedAcrossSwap();
  player.unlock();
  if (vctl.sessionOpen() || dictation.active()) { flash('✕'); toast(t('toast.heldInput')); log('app', 'play tap during an input session: held'); return; }
  if (status !== 'playing') { tapForce = true; userHold = false; flash('▶'); if (!zulip.isOnline()) toast(t('toast.waitConn')); }
  else { tapForce = false; }
  if (status === 'loading') {   // idempotent: a quick second tap never restarts or queues; a later tap cancels
    if (!zulip.isOnline()) { flash('⏳'); toast(t('toast.waitConn')); return; }   // waiting for the connection: a tap says so and keeps waiting; playback resumes on reconnect
    if (Date.now() - lastPlayTapMs < 1500) { toast(navigator.onLine ? t('toast.loadingAudio') : t('toast.waitConn')); lastPlayTapMs = Date.now(); return; }
    tapForce = false; userHold = true; player.pause(); flash('❚❚'); return;
  }
  lastPlayTapMs = Date.now();
  if (status === 'playing') { userHold = true; player.pause(); }
  else if (status === 'paused') player.resume();
  else if (status === 'error' || status === 'blocked') { if (Date.now() - lastErrorTapMs < 1500) { toast(navigator.onLine ? t('toast.stillLoading') : t('toast.waitConn')); return; } lastErrorTapMs = Date.now(); player.retry(); }
  else if (resumePaused) resumeAfterPause();
  else {
    const agents = model.agentMessages(current);
    const start = model.unreadAgentMessages(current).find(m => itemsOf(m).length) ?? agents.findLast(m => itemsOf(m).length);
    if (start) playFrom(start, 0); else toast(t('toast.nothingRead'));
  }
}

let lastTransport = {status: 'idle'};
function renderTransport({status, error}) {
  lastTransport = {status, error};
  // 🧑 2026-12-02 "playback replayed the end of a message three times" (log 18:38:59): the queue ran out (the last chunk is not reported ended until after this) and the core's pending resume found that chunk as the
  // paused one and played it again. A finished or stopped queue has nothing paused: only status 'paused' does.
  if (status === 'idle' && lastStatus !== 'paused') pausedItem = null;
  if (status === 'idle' && lastStatus === 'playing' && !vctl.userSpeaking() && !dictation.active()) { log('audio', 'queue finished: end sound'); player.earcon([587, 440], EARCON_NOTE_S); }   // 🧑 "no idea whether it just got stuck or it's finished"
  if (status !== lastStatus) vctl.playback(status);
  lastStatus = status;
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
  const handlers = {play: () => { player.unlock(); if (player.position().status === 'paused') { userHold = false; resumeAfterPause(); } else togglePlay(); }, pause: () => { userHold = true; player.pause(); }, nexttrack: () => jump(1, false, true), previoustrack: () => jump(-1, false, true), seekforward: () => jump(1), seekbackward: () => jump(-1)};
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
function switchNextUnread() {
  // 🧑 "It should switch to the top of the list ... not the one after the agent on the list ... the next highest priority thing": the first thread of the
  // list as shown (urgent unread, other unread, then by priority) that is not the current one
  const next = rank('').map(x => x.t).find(t => t.name !== current);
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
let switchedTo = null;   // the thread just switched to, until autoplay says whether anything plays there
function switchTopic(topic, confirmed = false) {
  if (topic === urgentTopic) hideUrgent();
  // 🧑 "make the urgent channels just redirect the human to the real channels": an urgent-channel thread opens the agent's AMH thread of the same
  // name, and its urgent notices count as read
  { const m = /^urgent · (.+)$/.exec(topic ?? '');
    if (m && model.allTopics().some(t => t.name === m[1])) {
      // 🧑 "correctly mark that redirection as already being read, which would make it so that it does not redirect again": every message of the urgent thread, on the server too
      const notices = model.unreadBefore(topic, Number.MAX_SAFE_INTEGER);
      if (notices.length) markRead(notices);
      zulip.call('POST', 'messages/flags/narrow', {anchor: 'newest', num_before: 1000, num_after: 0, narrow: topicQuery(topic), op: 'add', flag: 'read'});
      log('app', `urgent thread ${topic}: redirected to ${m[1]}`);
      topic = m[1];
    } }
  switchedTo = autoplay ? topic : null;
  lastSwitchMs = Date.now();
  setFollow(true);
  lat.begin('switchfeed', 'switch-render');
  lat.finish('switch', 'switched');
  if (topic === current) { closePicker(); return; }
  player.stop();
  clearTimeout(burst?.timer); burst = null; clearTimeout(maybeAutoplay.t); clearTimeout(resumeAfterPause.t); pausedItem = null;   // nothing scheduled for the thread left starts later
  nowMsgId = null; pendingSwitch = null; hideBanner();
  saveDraft();
  if (current && current !== topic) { previousTopic = current; store.set('voice2-prev', current); }   // Alt-Tab style: the topic we just left
  current = topic;
  store.set('voice2-topic', topic);
  renderPrevButton();
  $('draft').value = store.get('voice2-draft:' + topic, '');
  autosize();
  hasEarlier = false;
  renderFeed();
  closePicker();
  loading = model.messages(topic).length ? null : topic;
  lat.finish('switchfeed', model.messages(topic).length ? 'from-cache' : 'EMPTY-cache');
  vctl.announceSwitch(topic, confirmed);   // before any playback starts: the click or "Now on X" is sequenced ahead of the messages, never over them
  if (model.messages(topic).length) maybeAutoplay();
  loadTopicUntilLoaded(topic);
  renderUnread();
}

let loading = null;
/** Loads `topic`'s history, retrying with backoff (offline, 429) until it arrives; the feed shows "Loading…" meanwhile, never blank. */
async function loadTopicUntilLoaded(topic) {
  for (let attempt = 0; current === topic; attempt++) {
    const r = await zulip.call('GET', 'messages', {narrow: topicQuery(topic), anchor: 'newest', num_before: 40, num_after: 0, apply_markdown: false});
    if (r.ok) {
      for (const m of r.data.messages) model.add(ing(m));   // channel topics are keyed "channel · topic": adding the raw message made a second, unkeyed row
      model.markLoaded(topic);
      { const mine = model.messages(topic).filter(x => model.isMine(x) && !x.local).at(-1); const before = mine ? model.unreadBefore(topic, mine.id).filter(id => !queuedForPlay(id)) : []; if (before.length) { log('read', `${topic}: ${before.length} message(s) before your last reply marked read`); markRead(before); } }   // threads replied to before the reply rule existed
      if (current !== topic) return;
      hasEarlier = !r.data.found_oldest && r.data.messages.length >= 40;
      const shown = els.size; loading = null; renderUnread();
      if (!shown || model.messages(topic).length > shown) renderFeed();   // a cached topic is only redrawn when the fetch found something new
      maybeAutoplay();
      return;
    }
    log('app', `loading ${topic} failed (${r.error}); retry ${attempt + 1}`);
    await new Promise(res => setTimeout(res, Math.min(1000 * 2 ** attempt, 8000)));
  }
}

function runSwitch() {
  const {to, sourceId, msgId} = pendingSwitch;
  pendingSwitch = null;
  const id = msgId ?? sourceId ?? null;
  if (hasActed(id)) return;
  if (id !== null) { markRead([id]); markActed(id); }   // read first, then act: the message is never unread when the switch happens
  const target = model.hasTopic(to) ? to : null;
  if (!target) return toast(t('toast.notFound', {name: to}));
  const from = current;
  switchTopic(target);
  toast(t('toast.switched', {name: target}), t('toast.back'), () => switchTopic(from));
}

const rank = query => rankTopics(model.topics(), query);

function openPicker() {
  const query = $('search').value;
  const list = $('topics');
  list.replaceChildren();
  for (const {t: topic} of rank(query).slice(0, 80)) {
    const last = model.lastMessage(topic.name);
    const snip = last ? `${ago(last.timestamp)} · ${(model.isAgent(last) ? parsed(last).body || parsed(last).title : t('you.prefix') + last.content).replace(/\s+/g, ' ').slice(0, 90)}` : '';
    list.append(topicRow(topic, snip, topic.name === current, () => switchTopic(topic.name)));
  }
  if (!$('picker').open) { if (docked()) $('picker').show(); else { $('picker').showModal(); fitPicker(); $('search').focus(); } }
}
/** Picks close the modal picker; the docked sidebar stays (its rows refresh). */
function closePicker() { if (docked()) { if (wasDocked) openPicker(); } else $('picker').close(); }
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

// ---- attachments: upload to Zulip, then the link goes into the draft like any message text ----
$('attach').onclick = () => $('attach-input').click();
$('attach-input').onchange = async e => {
  const files = [...e.target.files]; e.target.value = '';
  if (!files.length) return;
  toast(t('toast.uploading', {n: files.length}));
  $('attach').classList.add('busy');   // 🧑 buttons show they are loading
  const links = [];
  try {
  for (const file of files) {
    const form = new FormData(); form.append('file', file, file.name || `photo-${Date.now()}`);
    const up = await zulip.call('POST', 'user_uploads', form, {timeoutMs: 120000});
    log('att', `upload ${file.name} ${file.size}B: ${up.ok ? 'ok' : up.error}`);
    if (up.ok) links.push(`[${(file.name || 'file').replace(/[\[\]]/g, '')}](${up.data.uri})`);
    else { cue('error'); flash('✕'); toast(t('toast.uploadFailed', {name: file.name, error: up.error})); }
  }
  } finally { $('attach').classList.remove('busy'); }
  if (!links.length) return;
  draftEl.value = [draftEl.value.trimEnd(), ...links].filter(Boolean).join('\n'); autosize(); saveDraft();
  toast(links.length > 1 ? t('toast.attachedN') : t('toast.attached1'));
};

// ---- composer: typing and sending ----
const draftEl = $('draft');
let localCounter = 0;
function autosize() { draftEl.style.height = 'auto'; $('composer').classList.toggle('tall', dictation.active() || draftEl.value.length > 28 || draftEl.value.includes('\n')); draftEl.style.height = Math.min(draftEl.scrollHeight, innerHeight * 0.4) + 'px'; $('send').disabled = !dictation.active() && !draftEl.value.trim(); }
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

function navigate({dir, whole, count, restart, unread}) {
  if (unread) { log('vc', 'navigate first unread'); showFirstUnread(); return; }
  log('vc', `navigate ${restart ? 'restart message' : dir > 0 ? 'next' : dir < 0 ? 'previous' : 'again'}${whole ? ' message' : ''} x${count}`);
  player.unlock();
  if (restart) {   // the message being read (or last heard) from its first sentence
    const last = store.get('voice2-last', null), m = nowMsgId !== null ? model.find(nowMsgId) : last && model.find(last.msgId);
    if (m) playFrom(m, 0); else jump(-1, true);
    return;
  }
  if (dir === 0) {
    const m = nowMsgId !== null ? model.find(nowMsgId) : null, last = store.get('voice2-last', null);
    const target = m ? {m, idx: nowIdx} : last && model.find(last.msgId) ? {m: model.find(last.msgId), idx: last.idx} : null;
    if (target) playFrom(target.m, target.idx); else jump(-1);
    return;
  }
  // 🧑 "Every time we skip backward, it starts playing the older playback multiple times": each step used to start playback; the steps now only move, then one play
  for (let i = 0; i < count; i++) jump(dir, whole, true, true);   // by voice, "back" always means the previous chunk
  if (burst) { clearTimeout(burst.timer); const b = burst; burst = null; const m = model.agentMessages(current).find(x => x.id === b.msgId); if (m) playFrom(m, b.idx); }
}

const vctl = createVoiceControl({
  core, kept, store, log, lat, player, zulip, voice, model, draft: draftEl, autosize, saveDraft, navigate, send, sendLocal, switchTopic, switchBack, switchNextUnread, sendLog, maybeAutoplay, resumeAfterPause, holdPlayback,
  current: () => current, topicOf, dictating: () => dictation.active(), onClip: (...a) => dictation.onClip(...a), onLevel: drawLevel,
});
const dictation = createDictation({
  log, player, voice, recorder: () => vctl.recorder, draft: draftEl, autosize, saveDraft, send, sendLocal, resumeAfterPause, holdPlayback, maybeAutoplay,
  voiceDown: () => voiceState.ok === false, isLive: () => events.info().state === 'live',
});
$('composer').onsubmit = event => {
  if (!zulip.isOnline() && !dictation.active()) { event.preventDefault(); flash('✕'); toast(t('offline.skip')); log('app', 'send while offline: not sent, kept in the draft'); return; }
  event.preventDefault();
  if (dictation.active()) { dictation.stop({send: true}); return; }
  send();
};

/** A new outgoing message for the open topic; `items` (text and audio parts) makes it a voice reply that the service assembles. */
function newLocal(text, items) {
  const local = {localId: `l${Date.now()}_${localCounter++}`, topic: current, text, state: 'sending', sentAtMs: Date.now()};
  if (items) Object.assign(local, {items, sendId: 'send_' + Array.from(crypto.getRandomValues(new Uint8Array(9)), b => b.toString(16).padStart(2, '0')).join('')});
  return local;
}
/** Shows `local` at the end of the feed, saves it to the outbox and delivers it. */
function enqueue(local) {
  lat.begin('send:' + local.localId, local.items ? 'send-voice' : 'send-text');
  locals.set(current, [...(locals.get(current) ?? []), local]);
  saveOutbox();
  feed.querySelector('#empty')?.remove();
  feed.append(localEl(local));
  feed.scrollTop = feed.scrollHeight;
  deliver(local);
  return local;
}
function sendLocal(text, items) { return enqueue(newLocal(text, items)); }
function send() {
  const text = draftEl.value.trim();
  if (!text || !current) return;
  vctl.closeForManualSend();
  draftEl.value = '';
  saveDraft(); autosize();
  enqueue(newLocal(text));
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
    if (!l.items) { delete l.items; l.uncertain = true; }   // an earlier session may have posted it: check first
    locals.set(e.topic, [...(locals.get(e.topic) ?? []), l]);
    log('send', `restored unsent ${e.sendId ?? e.localId} from the previous session`);
    deliver(l);
  }
  if (current) renderFeed();
}

function removeLocal(l) { locals.set(l.topic, (locals.get(l.topic) ?? []).filter(x => x !== l)); l.node?.remove(); saveOutbox(); }
function refreshLocal(l) { if (l.topic !== current) return; const old = l.node; const fresh = localEl(l); old?.replaceWith(fresh); }

let sending = 0, sendBusyTimer = 0;
/** The send button spins while a typed message's post is running (at most 20 s: 🧑 "the send button keeps spinning"). Voice replies wait on the relay for up to 90 s; their state shows on the message bubble, not here. */
function sendBusy(d) {
  sending = Math.max(0, sending + d);
  $('send').classList.toggle('busy', sending > 0);
  clearTimeout(sendBusyTimer);
  if (sending > 0) sendBusyTimer = setTimeout(() => $('send').classList.remove('busy'), 20000);
}
/** Steps text message `l`'s state in the Rust core's outbox (`outbox.rs`, Verus-checked); `l.ob` is `[tag, attempt, notBefore, x]`. Returns the request: 0 none, 1 post, 2 check. */
function obStep(l, ev, a = 0) {
  const s = l.ob ?? [0, 0, 0, l.uncertain ? 1 : 0];
  const req = core.outbox_step(...s, ev, a, Date.now());
  l.ob = [0, 1, 2, 3].map(i => core.ob_out(i));
  return req;
}
/** Delivers a typed message: the core decides post, check (after an unknown outcome) or wait; this does the I/O. `ev`: 0 tick, 8 retry, 10 connection back. */
async function deliverText(l, ev = 0) {
  if (l.inflight) return;
  const req = obStep(l, ev, ev === 0 ? Number(zulip.isOnline()) : 0);
  if (req === 0) {
    if (l.ob[0] === 0) { l.state = 'queued'; refreshLocal(l); clearTimeout(l.timer); if (zulip.isOnline()) l.timer = setTimeout(() => deliverText(l), Math.max(0, l.ob[2] - Date.now())); }
    else if (l.ob[0] === 4 && l.state !== 'failed') { l.state = 'failed'; refreshLocal(l); cue('error'); toast(l.error ?? t('offline.skip')); }
    return;
  }
  l.inflight = true; l.state = 'sending'; refreshLocal(l); saveOutbox(); sendBusy(+1);
  let outcome, found = null;
  try {
    if (req === 2) {
      const r = await zulip.call('GET', 'messages', {narrow: topicQuery(l.topic), anchor: 'newest', num_before: 5, num_after: 0, apply_markdown: false});
      found = r.ok ? r.data.messages : null;
      const m = found?.find(m => m.sender_id === cfg.humanId && m.content === l.text && m.timestamp * 1000 > l.sentAtMs - 5000);
      outcome = !found ? [6] : m ? [4, m.id] : [5];
    } else {
      const r = await zulip.call('POST', 'messages', {type: 'stream', to: streamOf(l.topic), topic: topicOf(l.topic), content: l.text, read_by_sender: true, queue_id: events.queueId() ?? '', local_id: l.localId});
      outcome = r.ok ? [1, r.data.id] : r.uncertain ? [3] : [2];
      l.error = r.error;
    }
  } finally { l.inflight = false; sendBusy(-1); }
  obStep(l, ...outcome);
  if (l.ob[0] !== 3) { saveOutbox(); deliverText(l); return; }
  if (found) { log('send', 'uncertain send was delivered'); removeLocal(l); for (const m of found) if (model.add(m) && l.topic === current) appendMessage(m); return; }
  lat.stage('send:' + l.localId, 'post'); l.state = 'sent'; l.sentId = l.ob[3]; saveOutbox(); setTimeout(() => { if ((locals.get(l.topic) ?? []).includes(l)) removeLocal(l); }, 4000); l.node?.querySelector('.state')?.replaceChildren(); l.node?.classList.remove('sending');
}
/** Sends `l`: typed messages through `deliverText`; voice replies through the relay, requeued with backoff so they never need a manual retry unless 12 attempts failed. */
async function deliver(l) {
  if (!l.items) return deliverText(l, l.state === 'failed' ? 8 : 0);
  if (l.inflight) return;
  l.inflight = true; l.state = 'sending'; refreshLocal(l); saveOutbox();
  try {
    const v = await voice.sendVoice({sendId: l.sendId, topic: topicOf(l.topic), streamId: streamOf(l.topic), items: l.items, cancelWord: vctl.cancelWord(), commandWord: vctl.commandWord(), zhWords: vctl.zhWords(), lang: getLang()});
    if (v.ok) { lat.finish('send:' + l.localId, 'server-posted'); l.state = 'sent'; removeLocal(l); saveOutbox(); if (v.empty) { cue('empty'); toast(v.discarded ? t('toast.cancelled') : t('toast.nothingRecognised')); } return; }
    l.attempts = (l.attempts ?? 0) + 1;
    if (l.attempts <= 12) { l.state = 'queued'; refreshLocal(l); setTimeout(() => { if (l.state === 'queued') deliver(l); }, Math.min(1500 * 2 ** l.attempts, 15000)); }
    else { l.state = 'failed'; refreshLocal(l); cue('error'); toast(v.error); }
  } finally { l.inflight = false; }
}

// ---- controls ----
function renderRate() { $('rate').textContent = rate.toFixed(1) + '×'; $('slower').disabled = rate <= 0.5; $('faster').disabled = rate >= 3; $('set-rate').value = rate; $('set-rate-text').textContent = rate.toFixed(1) + '×'; }
function setRate(value) { rate = Math.round(Math.min(3, Math.max(0.5, value)) * 10) / 10; player.setRate(rate); store.set('voice2-rate', rate); renderRate(); }
function renderAuto() { $('auto').setAttribute('aria-pressed', String(autoplay)); $('set-auto').checked = autoplay; }
function setAutoplay(value) { autoplay = value; store.set('voice2-autoplay', value); renderAuto(); if (value) maybeAutoplay(); else if (player.position().status === 'idle') hideBanner(); }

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
    if (past.length) markRead(past);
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
  if ((status === 'playing' || status === 'loading') && !other) { player.unlock(); userHold = true; player.pause(); flash('❚❚'); return; }
  if (span && node) { const m = model.messages(current).find(x => x.id === +node.dataset.id); clearTimeout(burst?.timer); burst = null; playFrom(m, +span.dataset.from); return; }
  if (status === 'paused') { player.unlock(); userHold = false; resumeAfterPause(); flash('▶'); return; }
  if (node) { const m = model.messages(current).find(x => x.id === +node.dataset.id); playFrom(m, 0); }
});
// iOS only treats touchend/click as audio-unlocking gestures (not pointerdown); autoplay starts after the tap's own handlers ran.
for (const type of ['pointerup', 'touchend', 'click']) addEventListener(type, e => { if (e.target.closest?.('#listen')) return; if (!player.isUnlocked()) { player.unlock(); setTimeout(maybeAutoplay); } vctl.onGesture(); }, {capture: true});

let pickerClosedMs = 0;
$('picker').addEventListener('close', () => { pickerClosedMs = Date.now(); });
/** The keyboard shrinks the visual viewport (and iOS may scroll it): keep the picker inside it, so no gap opens between the picker and the keyboard. */
function fitPicker() {
  const p = $('picker'), v = window.visualViewport;
  if (!p.open || !v || docked()) return;
  // 🧑 "The list still does not. Grow from the bottom up": the picker was pinned to the top of the visible area; it now sits on the bottom edge (just above the keyboard) and grows upward.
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
$('search').onkeydown = e => { if (e.key === 'Enter') { e.preventDefault(); const first = rank($('search').value)[0]; if (first) switchTopic(first.t.name); } };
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
$('auto').onclick = () => setAutoplay(!autoplay);
$('set-hide-att').checked = hideAllAttachments.on;
$('set-hide-att').onchange = e => { hideAllAttachments.on = e.target.checked; if (e.target.checked) try { localStorage.removeItem('voice2-att-expanded'); } catch { /* ignore */ } store.set('voice2-hide-att', e.target.checked ? '1' : '0'); try { localStorage.setItem('voice2-hide-att', e.target.checked ? '1' : '0'); } catch { /* ignore */ } renderFeed(); };
$('set-auto').onchange = e => setAutoplay(e.target.checked);
// ---- language: the interface, spoken prompts and speech hints follow it; the voice keywords stay English ----
$('set-lang').value = getLang();
$('set-lang').onchange = e => setLang(e.target.value);
onLangChange(() => {
  $('set-lang').value = getLang();
  renderFeed(); renderTransport(lastTransport); renderPrevButton(); renderConn(events.info()); renderUnread();
  $('account-text').textContent = `${cfg.email} · ${cfg.site} · ${BUILD}`;
  vctl.relocalize(); dictation.relocalize(); renderRate();
});
$('set-rate').oninput = e => setRate(+e.target.value);
$('settings').onclick = () => { $('account-text').textContent = `${cfg.email} · ${cfg.site} · ${BUILD}`; $('settings-sheet').showModal(); };
$('reload').onclick = () => location.reload();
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
let lastState = 'connecting', lastAutoLogMs = 0, wasLimited = false, wasDown = false, saidOffline = false;
/** Every problem has its own sound (600-1600 Hz, played on the app's audio element): empty = nothing was sent, error = gave up, limited = Zulip rate limit. */
function cue(kind) { if (vctl.userSpeaking() || dictation.active()) { log('audio', `cue ${kind} not played: the human is in an input session (shown on screen instead)`); return; } player.earcon(EARCON_NOTES[kind], EARCON_NOTE_S); }
function renderConn(info) {
  // After an outage the timeline is the evidence; send it once (at most every 2 min).
  if (info.state === 'live' && lastState !== 'live' && lastState !== 'connecting' && Date.now() - lastAutoLogMs > 120000 && cfg.relayStreamId) { lastAutoLogMs = Date.now(); sendLog('reconnected after ' + lastState); }
  lastState = info.state;
  const limited = !!zulip.rateLimitedForMs(); if (limited && !wasLimited) cue('limited'); wasLimited = limited;
  const down = info.state === 'retrying' || info.state === 'offline';
  if (info.state === 'offline' && !saidOffline && !vctl.suspended() && !vctl.sessionOpen() && !dictation.active()) player.earcon(EARCON_NOTES.disconnected, 0.7);
  saidOffline = info.state === 'offline' || (saidOffline && info.state !== 'live');   // 🧑 classic disconnection sound: a continuous glide down
  zulip.setOnline(!down, info.state === 'offline');
  document.body.classList.toggle('offline', down);
  // 🧑 "when we lose connection while playing ... play the loading sound, and as soon as we get a connection back, resume, unless that's cancelled"
  if (info.state === 'live' && wasDown && !userHold) { const st = player.position().status; log('audio', `connection back: resuming (player ${st})`); if (st === 'error' || st === 'blocked') player.retry(); else if (st === 'paused' || st === 'idle') resumeAfterPause(); }
  wasDown = down;
  $('net').hidden = !down && !zulip.rateLimitedForMs();
  $('net').textContent = zulip.rateLimitedForMs() ? t('net.limited', {s: Math.ceil(zulip.rateLimitedForMs() / 1000)}) : t('net.off');
  if (info.state === 'live') for (const list of locals.values()) for (const l of list) if (l.state === 'queued' || l.state === 'failed') { l.attempts = 0; if (l.items) deliver(l); else deliverText(l, l.state === 'failed' ? 8 : 10); }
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
    `events: ${info.state} queue=${info.queueId} lastOk=${info.lastOkAgoMs ?? '-'}ms fails=${info.failures} poll=${info.pollAgeMs ?? '-'}ms`,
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
  log('app', `log ${r.ok ? 'sent' : 'NOT sent, kept for the next connection'} (${label}): ${r.ok ? 'ok' : r.error}`);
  if (!r.ok) store.set('voice2-unsent-log', {label, text: text.slice(-18000), at: Date.now()}); else store.set('voice2-unsent-log', null);
  return r;
}
async function sendKeptLog() {
  const kept = store.get('voice2-unsent-log', null);
  if (!kept || !cfg.relayStreamId) return;
  store.set('voice2-unsent-log', null);
  const r = await voice.sendLog(`unsent from ${new Date(kept.at).toISOString()}: ${kept.label}`, kept.text);
  if (!r.ok) store.set('voice2-unsent-log', kept); else log('app', 'a log kept from an earlier failure was sent');
}
setInterval(() => { if (events.info().state === 'live') sendKeptLog(); }, 30000);
$('dbg-send').onclick = async () => toast((await sendLog('manual')).ok ? t('toast.sent') : t('toast.sendFailed'));
$('dbg-clear').onclick = () => { log.clear(); renderDebug(); };
$('dbg-kick').onclick = () => events.kick('manual');
$('dbg-ping').onclick = async () => { const r = await checkVoice(); toast(r.text); renderDebug(); };

async function checkVoice() {
  const r = await voice.ping();
  voiceState = r.ok ? {ok: true, text: `ok rtt=${r.totalMs}ms stt=${r.workers?.stt} tts=${r.workers?.tts} active=${r.active} up=${r.uptimeS}s`} : {ok: false, text: `NOT responding: ${r.error}`};
  if (r.ok && r.priorities) { model.setPriorities(r.priorities); model.setClosed(r.closed, name => name === current); renderUnread(); }   // human-manager order of the agent list
  log('voice', voiceState.text);
  return voiceState;
}

function persist() { vctl.prebuildCommands(); clearTimeout(persist.t); persist.t = setTimeout(() => store.set('voice2-cache', model.snapshot(current)), 800); }

const events = createEvents({core, zulip, log, eventTypes: ['message', 'update_message_flags', 'update_message', 'delete_message'], onInit, onEvent, onState: renderConn});

// Blank-feed watchdog and uncaught errors ship the debug log to the server.
let lastErrLogMs = 0;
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
    a: () => setAutoplay(!autoplay),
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
// 🧑 2026-11-30 "the live reload could pretty much happen anywhere ... the plane flying while swapping parts in": playback no longer blocks a swap (the new version resumes the chunk); only an open input session, speech or a send in flight does
// 🧑 2026-12-02 "the live swap waits for idle and the human is never idle" (log 18:43: still on the old build with idle=false): nothing blocks a swap any more. Playback, an input or command session,
// a manual dictation and the draft are carried over (`stop` / the handoff below); sends in flight are saved and resent by the next version.
const idle = () => true;
async function checkForUpdate() {
  const mine = BUILD.replace(/^v2\.0-?/, '');
  if (!mine) return;   // unbuilt page: nothing to compare
  try {
    const r = await fetch('version.txt?t=' + Date.now(), {cache: 'no-store'});
    const latest = r.ok ? (await r.text()).trim() : '';
    if (/^[0-9a-f]{10}$/.test(latest) && latest !== mine) {
      latestBuild = latest;
      if (!updateShown) { updateShown = true; log('app', `update available: ${mine} -> ${latest}`); showBanner(t('banner.update'), 'tap', () => location.reload()); }   // a tap is a gesture: a reload from it is the fallback when a swap is refused
    }
  } catch { /* offline: try again later */ }
  swapWhenIdle();
}
/** 🧑 "The web app should not refresh itself. It should live reload the script it's running." and "when the browser page reloads ... the pad loses its ability to get voice ... in voice control, the user does not click": swaps the app code in place (`boot.mjs`), also while voice control is on. A refused or failed swap keeps this version running. */
async function swapWhenIdle() {
  if (!latestBuild || swapping || failedBuild === latestBuild) return;
  swapping = true;
  log('app', `swapping to ${latestBuild} in place`);
  const r = await host.swap();
  if (r.ok) return;   // this version is gone: touch nothing
  swapping = false;
  if (r.busy) { swapWhenIdle.t = setTimeout(swapWhenIdle, 1000); return; }
  failedBuild = latestBuild; log('app', `swap not done, still on ${BUILD}: ${r.error}`);
}
setTimeout(checkForUpdate, 8000); setInterval(checkForUpdate, 15000);
document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') checkForUpdate(); });

// ---- start ----
renderRate(); renderAuto(); renderPrevButton(); $('prev-agent').onclick = switchBack; $('next-unread').onclick = switchNextUnread;
// A saved Voice control setting re-arms after reload: try at once, else on the first tap anywhere.
vctl.start();
if (current) { draftEl.value = store.get('voice2-draft:' + current, ''); renderFeed(); renderUnread(); }
autosize();
renderConn(events.info());
events.start();
restoreOutbox();
if (cfg.relayStreamId) {
  ensureRelayMuted(zulip, cfg.relayStreamId, store, log);
  setTimeout(checkVoice, 1500);
} else voiceState = {ok: false, text: 'voice-relay channel not found'};
if (handoff) {
  ({pausedItem, userHold, follow, nowMsgId, nowIdx} = handoff);
  if (nowMsgId !== null) highlight();
  feed.scrollTop = handoff.scrollTop;
  if (handoff.dict) dictation.restore(handoff.dict);
  setTimeout(() => vctl.resume(handoff.vc), 400);
  if (handoff.wasPlaying) setTimeout(resumeAfterPause, 300);   // playback carries on from the chunk it was in
  log('app', handoff.restored ? `swap not done, still on ${BUILD}: ${handoff.restored}` : `swapped in from ${handoff.build}${pausedItem ? `; paused at ${pausedItem.msgId}:${pausedItem.idx}` : ''}`);
}
window.__voice = {resumeAfterPause: () => resumeAfterPause(), model, player, events, voice, zulip, log, vctl, build: BUILD, cfg: () => ({...cfg, key: '…'}), current: () => current};
/** Tears this version down for a swap and returns what the next one resumes from. Each step is isolated: a failure is logged and the rest still runs. */
function stop() {
  const wasPlaying = ['playing', 'loading'].includes(player.position().status) && !userHold;
  const handoff = {pausedItem, userHold, follow, nowMsgId, nowIdx, scrollTop: feed.scrollTop, build: BUILD, wasPlaying, vc: vctl.snapshot(), dict: dictation.snapshot()};
  const step = (what, fn) => { try { fn(); } catch (error) { log('app', `stop ${what}: ${error.message}`); } };
  step('events', () => events.stop());   // the next version registers a fresh queue
  step('cache', () => { clearTimeout(persist.t); store.set('voice2-cache', model.snapshot(current)); });
  step('draft', saveDraft);
  step('voice control', () => vctl.detach());   // the microphone stays open in `kept`
  step('player', () => player.detach());
  step('wake lock', () => { wakeLock?.release().catch(() => {}); wakeLock = null; });
  step('log', () => log.flush());
  return handoff;
}
return {stop, idle};
}
