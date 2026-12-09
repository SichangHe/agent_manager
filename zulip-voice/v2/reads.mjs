/** Read flags: marked locally at once, queued (persisted) and flushed to Zulip; survives reloads and offline periods. */
import {READ} from './vcore.mjs';
const KEY = 'voice2-readq';

export function createReads({zulip, model, store, onChange, policy}) {
  const queue = new Set(store.get(KEY, []));
  let flushing = false;
  const save = () => store.set(KEY, [...queue]);

  const recent = new Map();   // id -> when this page marked it read: Zulip echoes the flag back, which must not look like a read on another device
  const note = ids => { const now = Date.now(); for (const id of ids) recent.set(id, now); for (const [k, t] of recent) if (now - t > 300000) recent.delete(k); };
  /** The core decides what is read (`../core/src/reads.rs`); this page tells it what it knows, then flags exactly the ids it returns. */
  const threads = new Map(), known = new Map();   // topic key -> number; message id -> read as the core knows it
  const thread = key => threads.get(key) ?? (threads.set(key, threads.size + 1), threads.size);
  function sync(topic) {
    for (const m of model.agentMessages(topic)) {
      const read = !!m.flags?.includes('read'), was = known.get(m.id);
      if (was === undefined) policy(READ.known, {id: m.id, thread: thread(topic), read, at: m.timestamp * 1000, text: m.content});
      else if (was !== read) policy(read ? READ.remote : READ.unmarked, {id: m.id});
      known.set(m.id, read);
    }
  }
  function apply(ids) {
    if (!ids.length) return ids;
    for (const id of ids) known.set(id, true);
    model.markRead(ids); note(ids);
    for (const id of ids) queue.add(id);
    save(); onChange(); flush();
    return ids;
  }
  /** `tag`: `READ.heard` (played to its end), `READ.past` (scrolled past), `READ.hand` (marked by hand or command). Each also reads every earlier unread message of its thread. */
  function mark(tag, ids) {
    const out = [];
    for (const id of ids) { const m = model.find(id); if (m) sync(m.subject); out.push(...policy(tag, {id})); }
    return apply([...new Set(out)]);
  }
  /** A new agent message: true when the core counts it read as the replacement of a read message deleted just before. */
  function arrived(m) { sync(m.subject); return apply(policy(READ.arrived, {id: m.id, thread: thread(m.subject), read: !!m.flags?.includes('read'), at: Date.now(), text: m.content})).includes(m.id); }
  /** An agent message was deleted (call before it leaves the model); returns the ids of a replacement already here that the core counts read. */
  function deleted(m) { sync(m.subject); known.delete(m.id); return apply(policy(READ.deleted, {id: m.id, at: Date.now()})); }
  async function flush() {
    if (flushing || !queue.size) return;
    flushing = true;
    const ids = [...queue];
    const r = await zulip.call('POST', 'messages/flags', {messages: ids, op: 'add', flag: 'read'});
    if (r.ok) { for (const id of ids) queue.delete(id); save(); }
    flushing = false;
    if (queue.size && r.ok) flush();   // ids added while this call was in flight (the last message ends moments after the previous one) go out now, not 15 s later
  }
  /** No longer ours to send (read elsewhere, or deleted). */
  function forget(ids) { for (const id of ids) queue.delete(id); save(); }
  setInterval(flush, 15000);
  document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') flush(); });
  return {mark, arrived, deleted, flush, mine: id => recent.has(id), forget, has: id => queue.has(id), pending: () => [...queue], size: () => queue.size};
}
