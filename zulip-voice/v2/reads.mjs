/** Read flags: marked locally at once, queued by the core (`../core/src/flags.rs`: batching, one request in flight, retry, what survives a reload) and sent to Zulip. */
import {READ, FLAGQ, createFlagQueue} from './vcore.mjs';
const KEY = 'voice2-readq';

export function createReads({zulip, model, store, onChange, policy, core}) {
  const fq = createFlagQueue(core);
  let pending = [], wake = null;
  /** Does what the core's queue says: send the ids, keep the persisted list, run its timer. */
  function run(out) {
    pending = out.persist; store.set(KEY, pending);
    clearTimeout(wake); wake = out.wakeMs === null ? null : setTimeout(() => run(fq.step(FLAGQ.tick)), out.wakeMs);
    if (out.send.length) zulip.call('POST', 'messages/flags', {messages: out.send, op: 'add', flag: 'read'}).then(r => run(fq.step(FLAGQ.sent, [], r.ok)));
  }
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
    model.markRead(ids);
    run(fq.step(FLAGQ.add, ids)); onChange();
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
  const flush = () => run(fq.step(FLAGQ.flush));
  /** No longer ours to send (read elsewhere, or deleted). */
  function forget(ids) { run(fq.step(FLAGQ.forget, ids)); }
  /** The human's own message: never unread, flagged alone. `m.flags` says whether the server already has it read. */
  function own(m) { const ids = apply(policy(READ.own, {id: m.id, thread: thread(m.subject), read: !!m.flags?.includes('read'), at: m.timestamp * 1000})); return ids.length > 0; }
  /** Forward-only read state on load: the core reads everything older than the newest read message of `topic`; its server-side catch-up (one call, also covering the backlog beyond the loaded history) goes to the anchor it names. */
  async function catchUp(topic, serverUnread, narrow) {
    sync(topic);
    const ids = apply(policy(READ.catchUp, {id: serverUnread, thread: thread(topic)})), anchor = policy.anchor();
    if (anchor === null) return null;
    return {ids, anchor, result: await narrow(anchor)};
  }
  const restored = store.get(KEY, []);
  if (restored.length) run(fq.step(FLAGQ.restore, restored));
  document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') flush(); });
  return {mark, arrived, deleted, own, catchUp, flush, mine: fq.ours, forget, has: id => pending.includes(id), pending: () => pending, size: () => pending.length};
}
