/** Conversation state (pure data, no DOM, no network): messages per topic, unread, play queues. */
import {parseAgentMessage, messageChunks} from './text.mjs';

const parsedCache = new WeakMap();

/** `{title, body, switchTo, blocks, chunks}` of an agent message (cached per message object). */
export function parsed(message) {
  let p = parsedCache.get(message);
  if (!p) {
    const {title, body, switchTo, attachments, footers} = parseAgentMessage(message.content);
    p = {title, body, switchTo, attachments, footers, ...messageChunks(body)};
    parsedCache.set(message, p);
  }
  return p;
}

/** Player items for the spoken chunks of `message`, starting at chunk `fromIdx`. `last` marks the item that completes the message. */
export function itemsOf(message, fromIdx = 0) {
  const spoken = parsed(message).chunks.filter(c => c.speech);
  return spoken.filter(c => c.idx >= fromIdx).map(c => ({key: `${message.id}:${c.idx}`, text: c.speech, msgId: message.id, idx: c.idx, last: c.idx === spoken.length - 1}));
}

export function createModel({botId, humanId}) {
  const authoritativeSkip = false;
  const byTopic = new Map();
  const topics = new Map(); let priorities = {}, closed = new Set(), keep = () => false, oldBefore = 0;
  const loaded = new Set();
  const unreadIds = new Map();   // topic -> ids the server listed as unread at registration, kept current by flag events (counts for topics whose history is not loaded)
  // Every sender but the human is an agent: each machine posts with its own bot (oak's bot was shown as the human's).
  // 🧑 "The voice app displays oak messages as mine"
  const isAgent = m => humanId != null ? m.sender_id !== humanId : m.sender_id === botId;
  const topicInfo = name => { let t = topics.get(name); if (!t) { t = {name, maxId: 0, unread: 0}; topics.set(name, t); } return t; };

  return {
    isAgent,
    isMine: m => m.sender_id === humanId,
    /** Adds a message; returns true when it was new. */
    add(message) {
      let map = byTopic.get(message.subject);
      if (!map) { map = new Map(); byTopic.set(message.subject, map); }
      if (map.has(message.id)) { const old = map.get(message.id); if (message.flags && !authoritativeSkip) old.flags = [...message.flags]; return false; }   // the server's flags win over a cached copy
      map.set(message.id, message);
      // 🧑 "switch next does not go to the urgent agents": a new unread agent message in a thread whose history is not loaded did not count as unread,
      // so that thread did not sort into the unread groups (log 2026-11-30 21:03: urgent · memo_kh skipped for pb_support)
      if (isAgent(message) && !message.flags?.includes('read') && !loaded.has(message.subject)) { if (!unreadIds.has(message.subject)) unreadIds.set(message.subject, new Set()); unreadIds.get(message.subject).add(message.id); }
      const t = topicInfo(message.subject);
      t.maxId = Math.max(t.maxId, message.id);
      return true;
    },
    find(id) { for (const map of byTopic.values()) if (map.has(id)) return map.get(id); },
    remove(topic, id) { byTopic.get(topic)?.delete(id); },
    /** Replaces the content of message `id` (a new object, so cached parsing is dropped); returns it, or undefined. */
    edit(id, content) { for (const map of byTopic.values()) if (map.has(id)) { const m = {...map.get(id), content}; map.set(id, m); return m; } },
    messages: topic => [...(byTopic.get(topic)?.values() ?? [])].sort((a, b) => a.id - b.id),
    agentMessages(topic) { return this.messages(topic).filter(m => isAgent(m) && !m.local); },
    unreadAgentMessages(topic) { return this.agentMessages(topic).filter(m => !m.flags?.includes('read')); },
    /** The server says `ids` are unread (read elsewhere then unread again, or a stale cache): they lose the read flag. */
    markUnread(ids, topicOf = {}) { for (const id of ids) { const t = topicOf[id] ?? this.find(id)?.subject; if (t !== undefined && unreadIds.has(t)) unreadIds.get(t).add(id); }
      for (const map of byTopic.values()) for (const id of ids) { const m = map.get(id); if (m?.flags?.includes('read')) m.flags = m.flags.filter(f => f !== 'read'); } },
    /** Marks every cached message of ours that the server no longer lists as unread as read. Returns the ids changed. */
    reconcileUnread(unreadIds, mine) { const out = []; for (const map of byTopic.values()) for (const m of map.values()) if (mine(m) && !m.flags?.includes('read') && !unreadIds.has(m.id) && !m.local) { m.flags = [...(m.flags ?? []), 'read']; out.push(m.id); } return out; },
    /** Ids of unread agent messages in `topic` older than `id`, from the loaded history and the registration's unread list. */
    unreadBefore(topic, id) { const out = new Set(this.unreadAgentMessages(topic).filter(m => m.id < id).map(m => m.id)); for (const u of unreadIds.get(topic) ?? []) if (u < id) out.add(u); return [...out]; },
    markRead(ids) {
      for (const set of unreadIds.values()) for (const id of ids) set.delete(id);
      for (const map of byTopic.values()) for (const id of ids) {
        const m = map.get(id);
        if (m && !m.flags?.includes('read')) m.flags = [...(m.flags ?? []), 'read'];
      }
    },
    /** Topics whose full recent history is in memory count unread from it; the others keep the registration's count. */
    markLoaded(topic) { loaded.add(topic); },
    isLoaded: topic => loaded.has(topic),
    /** Replaces topic metadata from the topics endpoint and the registration's unread list. */
    setTopics(list, unreadByTopic) {
      for (const {name, max_id} of list) { const t = topicInfo(name); t.maxId = Math.max(t.maxId, max_id); }
      for (const t of topics.values()) t.unread = unreadByTopic.get(t.name) ?? 0;
    },
    /** Registration's unread ids per topic; later flag events keep them current. */
    setUnreadIds(map) { unreadIds.clear(); for (const [t, ids] of map) unreadIds.set(t, new Set(ids)); },
    /** Human-manager priorities (topic -> number or null; lower = first, unset last). */
    setPriorities(map) { priorities = map ?? {}; },
    /** 🧑 "I'm still seeing old threads on the web interface, and agent switching also gives them as options": closed tasks' topics are hidden unless they have unread messages or `keepFn(name)` (the open topic). */
    setClosed(names, keepFn) { closed = new Set(names ?? []); if (keepFn) keep = keepFn; },
    /** 🧑 2026-12-25 "we should have two separate lists": threads whose newest message id is below `id` are old: out of `topics()`, in `topics(true)`. */
    setOldBefore(id, keepFn) { oldBefore = id; if (keepFn) keep = keepFn; },
    /** The recent threads; `all`: the old ones too. */
    topics(all = false) {
      const old = t => !all && t.maxId > 0 && t.maxId < oldBefore;
      const tier = t => t.unread > 0 ? (/^urgent · /.test(t.name) ? 0 : 1) : 2;   // unread urgent-channel threads (keys are "channel · topic"), other unread, read
      for (const t of topics.values()) { if (loaded.has(t.name)) t.unread = this.unreadAgentMessages(t.name).length; else if (unreadIds.has(t.name)) t.unread = unreadIds.get(t.name).size; }
      return this.allTopics().filter(t => !(closed.has(t.name) || old(t)) || t.unread > 0 || keep(t.name)).sort((a, b) => tier(a) - tier(b));   // 🧑 "clients should sort unread threads above read ones": stable, so each group keeps priority-then-newest
    },
    /** The thread list with what the core needs to order it (`rank_threads`): unread count, priority, closed, urgent channel. */
    threads() { this.topics(); return this.allTopics().map(t => ({name: t.name, maxId: t.maxId ?? 0, unread: t.unread ?? 0, prio: priorities[t.name], closed: closed.has(t.name), urgent: /^urgent · /.test(t.name), old: t.maxId > 0 && t.maxId < oldBefore})); },
    /** Every topic, closed ones too. */
    allTopics() {
      const rank = n => priorities[n] ?? Infinity;   // Infinity - Infinity is NaN: compare explicitly
      return [...topics.values()].sort((a, b) => (rank(a.name) === rank(b.name) ? 0 : rank(a.name) < rank(b.name) ? -1 : 1) || b.maxId - a.maxId);
    },
    hasTopic: name => topics.has(name),
    lastMessage(topic) { return this.messages(topic).at(-1); },
    /** Compact copy for the offline cache. */
    snapshot(current) {
      const msgs = {};
      let budget = 600;   // bounded: the newest 50 of the open topic, 20 of every other, 600 messages in all
      const names = [current, ...this.topics(true).map(t => t.name).filter(n => n !== current)];
      for (const name of names) {
        if (budget <= 0) break;
        msgs[name] = this.messages(name).filter(m => !m.local).slice(-Math.min(name === current ? 50 : 20, budget)).map(({id, sender_id, subject, content, timestamp, flags, stream_id, t0}) => ({id, sender_id, subject, content, timestamp, flags, ...(t0 !== undefined ? {stream_id, t0} : {})}));
        budget -= msgs[name].length;
      }
      return {topics: this.allTopics().slice(0, 150), msgs, current};
    },
    restore(snapshot) {
      for (const t of snapshot.topics ?? []) topics.set(t.name, t);
      for (const list of Object.values(snapshot.msgs ?? {})) for (const m of list) this.add(m);
    },
  };
}
