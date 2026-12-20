/** Read state: the core decides what is read and when the flag request goes out (`../core/src/read.rs`); this page tells it facts, shows read what it says and sends exactly its requests. */
import {READ, createReadState} from './vcore.mjs';
const KEY = 'voice2-readq';

export function createReads({zulip, model, store, onChange, core}) {
  const rs = createReadState(core);
  let pending = [], wake = null;
  /** Does what the core says: show its ids read, keep the persisted list, run its timer, send its one request. */
  function run(out) {
    if (out.read.length) { for (const id of out.read) known.set(id, true); model.markRead(out.read); onChange(); }
    pending = out.persist; store.set(KEY, pending);
    clearTimeout(wake); wake = out.wakeMs === null ? null : setTimeout(() => run(rs.step(READ.tick)), out.wakeMs);
    if (out.send.length) zulip.call('POST', 'messages/flags', {messages: out.send, op: 'add', flag: 'read'}).then(r => run(rs.step(READ.answered, {ok: r.ok})));
    return out;
  }
  const threads = new Map(), known = new Map();   // topic key -> number; message id -> read as the core knows it
  const thread = key => threads.get(key) ?? (threads.set(key, threads.size + 1), threads.size);
  /** Tells the core the agent messages of `topic` it does not know yet, and the ones whose read flag changed elsewhere. */
  function sync(topic) {
    for (const m of model.agentMessages(topic)) {
      const read = !!m.flags?.includes('read'), was = known.get(m.id);
      if (was === undefined) run(rs.step(READ.known, {id: m.id, thread: thread(topic), read, at: m.timestamp * 1000, text: m.content}));
      else if (was !== read) run(rs.step(read ? READ.remote : READ.unmarked, {id: m.id}));
      known.set(m.id, read);
    }
  }
  /** `tag`: `READ.heard` (played to its end), `READ.past` (scrolled past), `READ.hand` (marked by hand or command). Each also reads every earlier unread message of its thread. Returns the ids read. */
  function mark(tag, ids) {
    const out = [];
    for (const id of ids) { const m = model.find(id); if (m) sync(m.subject); out.push(...run(rs.step(tag, {id})).read); }
    return out;
  }
  /** A chunk of message `id` started playing: the core reads the earlier unread messages of its thread. */
  function started(id) { const m = model.find(id); if (m) sync(m.subject); return run(rs.step(READ.started, {id})).read; }
  /** A new agent message: true when the core counts it read as the replacement of a read message deleted just before. */
  function arrived(m) { sync(m.subject); const read = !!m.flags?.includes('read'); known.set(m.id, read); return run(rs.step(READ.arrived, {id: m.id, thread: thread(m.subject), read, at: Date.now(), text: m.content})).read.includes(m.id); }
  /** An agent message was deleted (call before it leaves the model): a replacement already here may count read; the id is no longer ours to send. */
  function deleted(m) { sync(m.subject); known.delete(m.id); return run(rs.step(READ.deleted, {id: m.id, at: Date.now()})).read; }
  /** An agent message gone from the server's history whose deletion this page never heard (call before it leaves the model): its replacement, already here or not, may count read. */
  function vanished(m) { sync(m.subject); known.delete(m.id); return run(rs.step(READ.vanished, {id: m.id})).read; }
  /** What a reload of a thread's history means, the core's (`reads::reload`): `{vanished, arrived}` ids. */
  const reload = (prev, got, from) => rs.reload(prev, got, from);
  const flush = () => run(rs.step(READ.flush));
  /** No longer ours to send (read elsewhere, or deleted). */
  function forget(ids) { run(rs.step(READ.forget, {ids})); }
  /** The human's own message: never unread, flagged alone. `m.flags` says whether the server already has it read. */
  function own(m) { return run(rs.step(READ.own, {id: m.id, thread: thread(m.subject), read: !!m.flags?.includes('read'), at: m.timestamp * 1000})).read.length > 0; }
  /** Forward-only read state on load: the core reads everything older than the newest read message of `topic`; its server-side catch-up goes to the anchor it names. */
  async function catchUp(topic, serverUnread, narrow) {
    sync(topic);
    const out = run(rs.step(READ.catchUp, {id: serverUnread, thread: thread(topic)}));
    if (out.anchor === null) return null;
    return {ids: out.read, anchor: out.anchor, result: await narrow(out.anchor)};
  }
  const restored = store.get(KEY, []);
  if (restored.length) run(rs.step(READ.restore, {ids: restored}));
  document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') flush(); });
  return {mark, started, arrived, deleted, vanished, reload, own, catchUp, flush, mine: rs.ours, forget, has: id => pending.includes(id), pending: () => pending, size: () => pending.length};
}
