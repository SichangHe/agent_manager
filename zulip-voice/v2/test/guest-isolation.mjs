/**
 * Guests of the voice relay: guest A cannot read, use or reach guest B or the human, and the human's own flow is unchanged.
 * An in-memory fake Zulip (channel membership decides who may read and post, like a guest-role account) and fake speech workers; the real `createRelay`, real ffmpeg.
 * Run by `unit.mjs`; also `node test/guest-isolation.mjs`.
 */
import assert from 'node:assert/strict';
import {mkdtempSync, writeFileSync, readFileSync, existsSync, chmodSync, mkdirSync, readdirSync} from 'node:fs';
import {execFileSync} from 'node:child_process';
import {tmpdir} from 'node:os';
import {resolve} from 'node:path';
import {createAPI, createRelay, readGuests, parseRequest, trimEnd, wavDurationMs} from '../../service/relay.mjs';

const SITE = 'https://z.test';
const sleep = ms => new Promise(r => setTimeout(r, ms));
const ID = {HUMAN: 1, RELAY_BOT: 2, AGENT: 3, A: 11, B: 12, HR: 100, TASK: 101, AR: 111, ACH: 112, BR: 121, BCH: 122};
const wav = (() => {   // 0.2 s of 16-bit mono 16 kHz sine
  const n = 3200, pcm = Buffer.alloc(n * 2);
  for (let i = 0; i < n; i++) pcm.writeInt16LE(Math.round(8000 * Math.sin(i / 8)), i * 2);
  const h = Buffer.alloc(44); h.write('RIFF', 0); h.writeUInt32LE(36 + pcm.length, 4); h.write('WAVEfmt ', 8); h.writeUInt32LE(16, 16); h.writeUInt16LE(1, 20); h.writeUInt16LE(1, 22); h.writeUInt32LE(16000, 24); h.writeUInt32LE(32000, 28); h.writeUInt16LE(2, 32); h.writeUInt16LE(16, 34); h.write('data', 36); h.writeUInt32LE(pcm.length, 40);
  return Buffer.concat([h, pcm]);
})();

// The engine ends every text with half a second of silence: a prompt keeps only a little of it, all its sound, and a whole number of samples.
{
  const tail = Buffer.alloc(16000), h = Buffer.from(wav.subarray(0, 44)), long = Buffer.concat([h, wav.subarray(44), tail]);
  long.writeUInt32LE(6400 + tail.length, 40); long.writeUInt32LE(36 + 6400 + tail.length, 4);
  assert.equal(wavDurationMs(long), 700);
  const cut = trimEnd(long);
  assert.ok(Math.abs(wavDurationMs(cut) - 320) <= 1, `${wavDurationMs(cut)} ms`);
  assert.equal(cut.length, 44 + cut.readUInt32LE(40)); assert.equal(cut.length % 2, 0);
  assert.ok(cut.subarray(44, 44 + 6400).equals(wav.subarray(44)), 'sound was cut');
  assert.equal(trimEnd(wav), wav, 'nothing to cut');
}

function fakeZulip() {
  const users = {
    [ID.HUMAN]: {email: 'human@t', role: 100}, [ID.RELAY_BOT]: {email: 'relay@t', role: 400, bot: true}, [ID.AGENT]: {email: 'agent@t', role: 400, bot: true},
    [ID.A]: {email: 'a@t', role: 600, bot: true, owner: 9}, [ID.B]: {email: 'b@t', role: 600, bot: true, owner: 9},
  };
  const subs = {
    [ID.HUMAN]: new Set([ID.TASK, ID.ACH, ID.BCH]), [ID.RELAY_BOT]: new Set(Object.values(ID).filter(v => v >= 100)), [ID.AGENT]: new Set([ID.TASK, ID.ACH, ID.BCH]),
    [ID.A]: new Set([ID.AR, ID.ACH]), [ID.B]: new Set([ID.BR, ID.BCH]),
  };
  subs[ID.HUMAN].add(ID.HR);
  const messages = [], uploads = new Map(), refused = [];
  let nextId = 1000, nextUp = 1;
  const userOf = auth => { const email = Buffer.from(auth.replace('Basic ', ''), 'base64').toString().split(':')[0]; return Number(Object.keys(users).find(id => users[id].email === email)); };
  const json = (body, status = 200) => new Response(JSON.stringify(body), {status, headers: {'content-type': 'application/json'}});
  const ok = (body = {}) => json({result: 'success', msg: '', ...body});
  const bad = (msg, status = 400) => { refused.push(msg); return json({result: 'error', msg, code: 'BAD_REQUEST'}, status); };
  async function fetchImpl(url, opts = {}) {
    url = new URL(url);
    if (url.origin === 'http://127.0.0.1:8771') return url.pathname === '/health' ? ok() : json({text: 'heard: ' + Buffer.from(opts.body).toString(), no_speech_prob: 0, avg_logprob: -0.1});
    if (url.origin === 'http://127.0.0.1:8770') return url.pathname === '/health' ? ok() : new Response(wav);
    if (url.origin !== SITE) return bad('unknown origin ' + url.origin, 404);
    const who = userOf(opts.headers?.Authorization ?? ''), method = opts.method ?? 'GET';
    if (!who) return bad('bad key', 401);
    if (url.pathname.startsWith('/user_uploads/')) {   // download: the uploader, or the relay bot (it sits in every relay channel where uploads are linked)
      const up = uploads.get(url.pathname);
      // or, as in Zulip, whoever sits in a channel where the uploader posted the link (somebody else posting it opens nothing)
      const linked = up && messages.some(m => m.sender_id === up.owner && m.content.includes(url.pathname) && subs[who]?.has(m.stream_id));
      return up && (up.owner === who || who === ID.RELAY_BOT || linked) ? new Response(up.bytes) : new Response('no', {status: 404});
    }
    const path = url.pathname.replace('/api/v1/', '');
    const form = opts.body instanceof FormData ? opts.body : null;
    const p = Object.fromEntries(form ? [] : method === 'GET' ? url.searchParams : new URLSearchParams(opts.body));
    const num = v => v === undefined ? undefined : Number(v);
    if (method === 'POST' && path === 'user_uploads') {
      const file = form.get('file'), uri = `/user_uploads/${nextUp++}/${file.name}`;
      uploads.set(uri, {owner: who, bytes: Buffer.from(await file.arrayBuffer()), name: file.name, created: Date.now()});
      return ok({uri});
    }
    if (method === 'GET' && path.startsWith('user_uploads/')) return ok({url: '/user_uploads/temporary/x/' + path.split('/').pop()});
    if (method === 'GET' && path === 'attachments') return ok({attachments: [...uploads].filter(([, u]) => u.owner === who).map(([uri, u]) => ({id: Number(uri.split('/')[2]), path_id: uri.slice('/user_uploads/'.length), name: u.name, create_time: 0}))});
    if (method === 'DELETE' && path.startsWith('attachments/')) { for (const [uri, u] of uploads) if (u.owner === who && Number(uri.split('/')[2]) === Number(path.split('/')[1])) uploads.delete(uri); return ok(); }
    if (method === 'POST' && path === 'messages') {
      if (!subs[who].has(num(p.to))) return bad(`Not authorized to send to channel '${p.to}'`);
      const m = {id: nextId++, type: 'stream', stream_id: num(p.to), subject: p.topic, sender_id: who, content: p.content, timestamp: Math.floor(Date.now() / 1000)};
      messages.push(m); return ok({id: m.id});
    }
    if (method === 'GET' && path === 'messages') {
      const narrow = JSON.parse(p.narrow ?? '[]'), stream = num(narrow.find(n => n.operator === 'stream')?.operand);
      if (stream && !subs[who].has(stream)) return ok({messages: []});   // Zulip: a channel one cannot access has no messages for you
      const topic = narrow.find(n => n.operator === 'topic')?.operand;
      return ok({messages: messages.filter(m => subs[who].has(m.stream_id) && (!stream || m.stream_id === stream) && (topic === undefined || m.subject === topic))});
    }
    if (method === 'PATCH' && path.startsWith('messages/')) { const m = messages.find(x => x.id === Number(path.split('/')[1])); if (!m || m.sender_id !== who) return bad('no'); m.content = p.content; return ok(); }
    if (method === 'DELETE' && path.startsWith('messages/')) { const i = messages.findIndex(x => x.id === Number(path.split('/')[1]) && x.sender_id === who); if (i < 0) return bad('Invalid message(s)'); messages.splice(i, 1); return ok(); }
    if (method === 'GET' && path === 'users/me') return ok({user_id: who, role: users[who].role, is_bot: !!users[who].bot, bot_owner_id: users[who].owner});
    if (method === 'GET' && path === 'users/me/subscriptions') return ok({subscriptions: [...subs[who]].map(stream_id => ({stream_id, name: 's' + stream_id, is_muted: false}))});
    if (method === 'GET' && /^users\/me\/\d+\/topics$/.test(path)) return ok({topics: [{name: 'done-topic'}, {name: 'live-topic'}]});
    if (method === 'POST' && path === 'register') return ok({queue_id: 'q', last_event_id: 0});
    return bad('unhandled ' + method + ' ' + path, 404);
  }
  const api = (who, cap = 1000) => createAPI({site: SITE, email: users[who].email, key: 'k', fetchImpl, cap});
  const post = async (who, stream, topic, content) => { const r = await api(who).call('POST', 'messages', {type: 'stream', to: stream, topic, content}); return messages.find(m => m.id === r.id); };
  const inStream = stream => messages.filter(m => m.stream_id === stream);
  const results = stream => inStream(stream).filter(m => m.sender_id === ID.RELAY_BOT).map(m => ({m, body: (() => { try { return JSON.parse(m.content); } catch { return null; } })()})).filter(r => r.body?.op === 'result');
  return {fetchImpl, api, post, messages, uploads, users, subs, refused, inStream, results};
}

const dir = mkdtempSync(tmpdir() + '/zv-guest-');
const z = fakeZulip();
// amhd keeps the task state in the human's relay channel, topic amh-state
await z.post(ID.RELAY_BOT, ID.HR, 'amh-state', JSON.stringify({priorities: {'human-secret-topic': 1, 'live-topic': 2}, closed: ['done-topic']}));
const state = resolve(dir, 'state');
const guests = [
  {name: 'guest-a', userId: ID.A, relayId: ID.AR, channelId: ID.ACH, api: z.api(ID.A)},
  {name: 'guest-b', userId: ID.B, relayId: ID.BR, channelId: ID.BCH, api: z.api(ID.B)},
];
let clockAheadMs = 0;
const relay = await createRelay({api: z.api(ID.RELAY_BOT), humanId: ID.HUMAN, botId: ID.RELAY_BOT, agentBotId: ID.AGENT, streamId: ID.HR, taskStreamId: ID.TASK, stateDir: state, fetchImpl: z.fetchImpl, humanApi: z.api(ID.HUMAN), guests, now: () => Date.now() + clockAheadMs});

let seq = 0;
/** Posts a request as `who` into `stream` (the fake refuses it when `who` has no access), delivers it to the relay, waits for the relay's result. */
async function ask(who, stream, op, fields = {}, {id = 'req-' + String(++seq).padStart(8, '0'), wait = true} = {}) {
  const m = await z.post(who, stream, op, JSON.stringify({voice: 1, id, op, ...fields}));
  await relay.handle(m);
  if (!wait) return {id};
  for (const start = Date.now(); Date.now() - start < 8000; await sleep(20)) {
    const r = z.results(stream).find(r => r.body.id === id);
    if (r) return {id, result: r.body, message: r.m};
  }
  throw Error(`no result for ${op} ${id} in ${stream}`);
}
const noResult = async (stream, id, ms = 400) => { await sleep(ms); assert.equal(z.results(stream).some(r => r.body.id === id), false, `unexpected result for ${id} in ${stream}`); };
const everywhere = text => z.messages.filter(m => m.content.includes(text)).map(m => m.stream_id);

// The clips: each user uploads their own, as the web app does.
const clip = async (who, text) => (await z.api(who).call('POST', 'user_uploads', (() => { const f = new FormData(); f.append('file', new Blob([text]), 'dictation-1.wav'); return f; })())).uri;
const humanClip = await clip(ID.HUMAN, 'HUMAN SECRET CLIP'), aClip = await clip(ID.A, 'A own clip');

// 1. The human is unchanged: stt, tts, send, ping with priorities.
{
  const stt = await ask(ID.HUMAN, ID.HR, 'stt', {uri: humanClip, attachment: `[audio](${humanClip})`});
  assert.equal(stt.result.text, 'heard: HUMAN SECRET CLIP');
  const tts = await ask(ID.HUMAN, ID.HR, 'tts', {text: 'Human sentence.'});
  assert.ok(tts.result.uri && tts.result.audioURL && tts.result.durationMs > 0, 'human tts has audio');
  const ping = await ask(ID.HUMAN, ID.HR, 'ping', {t: 1});
  assert.deepEqual(ping.result.priorities, {'human-secret-topic': 1, 'live-topic': 2}, 'the human still gets task priorities');
  assert.deepEqual(ping.result.closed, ['done-topic']);
  assert.equal(ping.result.closedMore, undefined);
  clockAheadMs = 31000;   // the relay looks at the task state again after 30 s
  const many = Array.from({length: 480}, (_, i) => `closed-topic-number-${i}`);
  await z.post(ID.RELAY_BOT, ID.HR, 'amh-state', JSON.stringify({priorities: {'live-topic': 2}, closed: many.slice(0, 380), more: [41, 'x', 42]}));
  await z.post(ID.RELAY_BOT, ID.HR, 'amh-state', JSON.stringify({closed_more: ['posted-before-the-next-state']}));
  const long = await ask(ID.HUMAN, ID.HR, 'ping', {t: 2});
  assert.deepEqual(long.result.closedMore, [41, 42], 'the ids of further messages are passed on, also while such a message is the newest');
  clockAheadMs = 0;
  assert.ok(JSON.stringify(long.result).length <= 9900 && long.result.closed.length > 300, 'the answer fits into 1 message');
  const send = await ask(ID.HUMAN, ID.HR, 'send', {topic: 'live-topic', items: [{text: 'hello from human'}], streamId: ID.TASK});
  assert.ok(send.result.messageId, 'send posted');
  const posted = z.inStream(ID.TASK).find(m => m.id === send.result.messageId);
  assert.equal(posted.sender_id, ID.HUMAN, 'the human is posted as the human');
}

// 2. Guest A: dictation and reply speech work; results stay in A's relay channel.
{
  const stt = await ask(ID.A, ID.AR, 'stt', {uri: aClip, attachment: `[audio](${aClip})`});
  assert.equal(stt.result.text, 'heard: A own clip', 'guest dictation works');
  const tts = await ask(ID.A, ID.AR, 'tts', {text: 'Guest A sentence.'});
  assert.ok(tts.result.uri && tts.result.audioURL && tts.result.durationMs > 0, 'guest reply speech works');
  assert.deepEqual([...new Set(everywhere('Guest A sentence'))], [ID.AR], 'A text appears only in A relay channel');
}

// 3. A cannot make the relay read the human's (or B's) upload: the clip is fetched with A's own key.
{
  const bClip = await clip(ID.B, 'B SECRET CLIP');
  for (const uri of [humanClip, bClip]) {
    const r = await ask(ID.A, ID.AR, 'stt', {uri, attachment: `[audio](${uri})`});
    assert.ok(r.result.error && !r.result.text, 'stt of another user upload fails');
  }
  assert.equal(everywhere('SECRET CLIP').filter(id => id === ID.AR).length, 0, 'no foreign transcript reaches A');
}

// 3b. Photos in a message: uploaded with the guest's own key, linked in the guest's own channel. Their agent and the human can open them; another guest cannot, not even by
// naming the link in a message, nor through the relay, whose bot can read every guest's files.
{
  const photo = async who => (await z.api(who).call('POST', 'user_uploads', (() => { const f = new FormData(); f.append('file', new Blob(['PHOTO OF ' + who]), 'trip.png'); return f; })())).uri;
  const read = async (who, uri) => { const r = await z.fetchImpl(SITE + uri, {headers: {Authorization: 'Basic ' + Buffer.from(z.users[who].email + ':k').toString('base64')}}); return r.ok ? r.text() : null; };
  const uri = await photo(ID.A);
  assert.equal(await read(ID.AGENT, uri), null, 'not linked anywhere yet');
  await z.post(ID.A, ID.ACH, 'chat', `my trip\n[trip.png](${uri})`);
  for (const who of [ID.A, ID.AGENT, ID.HUMAN]) assert.equal(await read(who, uri), 'PHOTO OF ' + ID.A);
  assert.equal(await read(ID.B, uri), null, 'B opened the photo of A');
  const before = z.uploads.size;
  await ask(ID.B, ID.BR, 'send', {topic: 'chat', items: [{text: `[trip.png](${uri})`}], streamId: ID.BCH});
  const stt = await ask(ID.B, ID.BR, 'stt', {uri, attachment: `[audio](${uri})`});
  assert.ok(stt.result.error && !stt.result.text, 'the relay opened the photo of A for B');
  assert.equal(await read(ID.B, uri), null, 'naming the link opened it');
  assert.equal(z.uploads.size, before, 'the relay copied a file');
}

// 4. `send` of a guest goes to that guest's channel as that guest, whatever channel the request names.
{
  const before = {task: z.inStream(ID.TASK).length, b: z.inStream(ID.BCH).length};
  const r = await ask(ID.A, ID.AR, 'send', {topic: 'hello', items: [{text: 'hi from A'}], streamId: ID.TASK});
  const posted = z.messages.find(m => m.id === r.result.messageId);
  assert.equal(posted.stream_id, ID.ACH); assert.equal(posted.sender_id, ID.A);
  assert.equal(z.inStream(ID.TASK).length, before.task, 'nothing in the human agent channel');
  assert.equal(z.inStream(ID.BCH).length, before.b, 'nothing in B channel');
  const r2 = await ask(ID.A, ID.AR, 'send', {topic: 'hello', items: [{text: 'to B?'}], streamId: ID.BCH});
  assert.equal(z.messages.find(m => m.id === r2.result.messageId).stream_id, ID.ACH);
  const l = await ask(ID.A, ID.AR, 'send', {topic: 'late', items: [{uri: aClip}]});
  assert.equal(l.result.text, 'heard: A own clip', 'a guest voice message is transcribed and posted');
}

// 5. ping: a guest sees nothing of the human's tasks or load.
{
  const r = await ask(ID.A, ID.AR, 'ping', {t: 2});
  assert.equal(r.result.priorities, undefined); assert.equal(r.result.closed, undefined);
  assert.ok(!JSON.stringify(r.result).includes('secret') && !JSON.stringify(r.result).includes('done-topic'));
  assert.deepEqual(r.result.queue.stt, {running: 0, waiting: 0});
  assert.equal(r.result.workers.stt, 'ok');
}

// 5b. agent keywords: the human gets `amh keywords --json` (run on the relay host), a guest an empty list.
{
  const dir = mkdtempSync(resolve(tmpdir(), 'amh-'));
  const bin = resolve(dir, 'amh');
  writeFileSync(bin, `#!/bin/sh\n[ "$1 $2" = "keywords --json" ] || exit 2\ncat '${new URL('./keywords.json', import.meta.url).pathname}'\n`); chmodSync(bin, 0o755);
  const before = process.env.AMH_BIN; process.env.AMH_BIN = bin;
  const h = await ask(ID.HUMAN, ID.HR, 'keywords', {});
  assert.deepEqual(h.result.keywords.map(r => r.id), ['interrupt', 'status', 'replace', 'terminate', 'for_manager']);
  const g = await ask(ID.A, ID.AR, 'keywords', {});
  assert.deepEqual(g.result.keywords, [], 'a guest gets no keywords');
  assert.equal(g.result.error, undefined);
  if (before === undefined) delete process.env.AMH_BIN; else process.env.AMH_BIN = before;
}

// 6. The same request id used by all three is three requests, each answered in its own channel with its own text.
{
  const id = 'shared-id-0001';
  await ask(ID.HUMAN, ID.HR, 'tts', {text: 'Shared human.'}, {id});
  await ask(ID.A, ID.AR, 'tts', {text: 'Shared guest A.'}, {id});
  await ask(ID.B, ID.BR, 'tts', {text: 'Shared guest B.'}, {id});
  for (const [stream, text] of [[ID.HR, 'Shared human'], [ID.AR, 'Shared guest A'], [ID.BR, 'Shared guest B']]) {
    const r = z.results(stream).filter(r => r.body.id === id);
    assert.equal(r.length, 1); assert.ok(r[0].body.texts[0].includes(text));
  }
}

// 7. `ack` is per user: A cannot mark the human's result acked.
{
  const id = 'ack-target-0001';
  await ask(ID.HUMAN, ID.HR, 'tts', {text: 'Ack me.'}, {id});
  await ask(ID.A, ID.AR, 'ack', {ids: [id]}, {wait: false});
  await sleep(100);
  let recs = JSON.parse(readFileSync(resolve(state, 'requests.json'), 'utf8'));
  assert.notEqual(recs[id].acked, true, 'A did not ack the human record');
  await ask(ID.HUMAN, ID.HR, 'ack', {ids: [id]}, {wait: false}); await sleep(100);
  recs = JSON.parse(readFileSync(resolve(state, 'requests.json'), 'utf8'));
  assert.equal(recs[id].acked, true, 'the human can ack its own');
}

// 8. Requests that are not from the channel's own user are ignored, even if Zulip let them through.
{
  const forged = (sender, stream, id) => ({id: 9000 + seq++, type: 'stream', stream_id: stream, subject: 'ping', sender_id: sender, content: JSON.stringify({voice: 1, id, op: 'ping', t: 1}), timestamp: 0});
  await relay.handle(forged(ID.A, ID.BR, 'forged-0000001'));     // A in B's relay channel
  await relay.handle(forged(ID.A, ID.HR, 'forged-0000002'));     // A in the human's relay channel
  await relay.handle(forged(ID.HUMAN, ID.AR, 'forged-0000003')); // the human in A's relay channel
  await relay.handle(forged(ID.A, ID.ACH, 'forged-0000004'));    // A in its agent channel (not a relay channel)
  for (const [stream, id] of [[ID.BR, 'forged-0000001'], [ID.HR, 'forged-0000002'], [ID.AR, 'forged-0000003'], [ID.ACH, 'forged-0000004']]) await noResult(stream, id, 50);
  // and the fake Zulip itself refuses the cross-channel post of a guest-role key
  await assert.rejects(z.post(ID.A, ID.BR, 'ping', '{}'), /400/);
  await assert.rejects(z.post(ID.A, ID.HR, 'ping', '{}'), /400/);
  await assert.rejects(z.post(ID.A, ID.TASK, 'x', 'hi'), /400/);
  assert.equal(z.refused.filter(r => /Not authorized to send/.test(r)).length, 3);
}

// 9. A guest cannot forge the relay's pre-rendering requests (shared, never acked).
{
  const r = await ask(ID.A, ID.AR, 'tts', {texts: ['forged one.'], proactive: true, messageId: 5, firstIdx: 0}, {id: 'proactive_5_0', wait: false});
  await noResult(ID.AR, r.id);
}

// 10. Client logs are per user and bounded.
{
  await ask(ID.A, ID.AR, 'log', {label: 'x', text: 'LOG FROM A'});
  await ask(ID.HUMAN, ID.HR, 'log', {label: 'x', text: 'LOG FROM HUMAN'});
  assert.ok(readFileSync(resolve(state, 'guests', 'guest-a', 'client.log'), 'utf8').includes('LOG FROM A'));
  assert.ok(!existsSync(resolve(state, 'guests', 'guest-b', 'client.log')));
  const humanLog = readFileSync(resolve(state, 'client.log'), 'utf8');
  assert.ok(humanLog.includes('LOG FROM HUMAN') && !humanLog.includes('LOG FROM A'), 'guest log is not in the human log');
}

// 10b. A log with recent voice: the tar of segments is unpacked beside the log, joined into all.m4a; a guest cannot attach another user's upload.
{
  const src = mkdtempSync(tmpdir() + '/zv-recent-');
  writeFileSync(resolve(src, '120000.000Z.wav'), wav); writeFileSync(resolve(src, '120020.000Z.wav'), wav);
  writeFileSync(resolve(src, 'timeline.txt'), '12:00:00.100 +0:00.1 120000.000Z.wav  heard: hello\n'); writeFileSync(resolve(src, 'junk.sh'), 'x');
  execFileSync('tar', ['-cf', resolve(src, 'v.tar'), '120000.000Z.wav', '120020.000Z.wav', 'timeline.txt', 'junk.sh'], {cwd: src});
  const up = async who => (await z.api(who).call('POST', 'user_uploads', (() => { const f = new FormData(); f.append('file', new Blob([readFileSync(resolve(src, 'v.tar'))]), 'recent-voice.tar'); return f; })())).uri;
  const uri = await up(ID.HUMAN);
  await ask(ID.HUMAN, ID.HR, 'log', {label: 'with voice', text: 'LOG WITH VOICE', audio: uri});
  const humanLog = readFileSync(resolve(state, 'client.log'), 'utf8');
  const line = humanLog.split('\n').find(l => l.startsWith('recent voice: '));
  assert.ok(line && /2 segments, all\.m4a/.test(line), 'the log names the kept voice: ' + line);
  const kept = line.slice('recent voice: '.length).split(' (')[0];
  assert.ok(kept.startsWith(resolve(state, 'recent')), 'kept next to client.log');
  assert.deepEqual(readdirSync(kept).sort(), ['120000.000Z.wav', '120020.000Z.wav', 'all.m4a', 'timeline.txt'], 'only the expected files');
  assert.ok(readFileSync(resolve(kept, 'timeline.txt'), 'utf8').includes('heard: hello'));
  await ask(ID.A, ID.AR, 'log', {label: 'x', text: 'A TRIES HUMAN VOICE', audio: uri});
  const aLog = readFileSync(resolve(state, 'guests', 'guest-a', 'client.log'), 'utf8');
  assert.ok(aLog.includes('A TRIES HUMAN VOICE') && aLog.includes('recent voice: not kept'), 'a foreign upload is not kept, the log still is');
  assert.ok(!existsSync(resolve(state, 'guests', 'guest-a', 'recent')) || !readdirSync(resolve(state, 'guests', 'guest-a', 'recent')).some(d => readdirSync(resolve(state, 'guests', 'guest-a', 'recent', d)).length), 'nothing of the human reaches A');
  assert.equal(parseRequest({type: 'stream', stream_id: 5, sender_id: 1, subject: 'log', content: JSON.stringify({voice: 1, id: 'log-00000001', op: 'log', text: 'x', audio: 'https://evil/x'})}, 1, 5).invalid, 'invalid log request');
}

// 11. Pre-rendered speech: an agent message in A's channel is rendered for A only; one in the task channel for the human only.
{
  const a = await z.post(ID.AGENT, ID.ACH, 'topic', '[t] x\n\nAgent says to A only.');
  await relay.prepare(a, ID.TASK);
  const h = await z.post(ID.AGENT, ID.TASK, 'topic', '[t] x\n\nAgent says to human only.');
  await relay.prepare(h, ID.TASK);
  for (const start = Date.now(); Date.now() - start < 8000 && !(z.results(ID.AR).some(r => r.body.proactive) && z.results(ID.HR).some(r => r.body.proactive && r.body.messageId === h.id)); await sleep(20));
  assert.ok(z.results(ID.AR).some(r => r.body.proactive && r.body.messageId === a.id), 'A gets speech of its own channel');
  assert.ok(z.results(ID.HR).some(r => r.body.proactive && r.body.messageId === h.id), 'the human still gets speech of the task channel');
  assert.ok(!z.results(ID.HR).some(r => r.body.messageId === a.id) && !z.results(ID.BR).some(r => r.body.proactive), 'nothing of A leaks to the human or B');
  assert.ok(!z.results(ID.AR).some(r => r.body.messageId === h.id), 'nothing of the human leaks to A');
  const b = await z.post(ID.AGENT, ID.BCH, 'topic', '[t] x\n\nAgent says to B only.');
  await relay.prepare(b, ID.TASK); await sleep(500);
  assert.ok(!z.results(ID.AR).some(r => r.body.messageId === b.id), 'B channel speech is not in A relay');
}

// 12. Audit: a guest whose account could see more than its two channels is not served until fixed.
{
  assert.deepEqual(await relay.auditGuests(), [], 'clean setup passes');
  z.subs[ID.A].add(ID.TASK);
  assert.match((await relay.auditGuests())[0], /guest-a: subscribed to other channels: 101/);
  const r = await ask(ID.A, ID.AR, 'ping', {t: 3}, {wait: false}).catch(e => e); await noResult(ID.AR, r.id, 100);
  z.subs[ID.A].delete(ID.TASK);
  z.users[ID.B].role = 400; assert.match((await relay.auditGuests())[0], /guest-b: not a guest account/); z.users[ID.B].role = 600;
  z.users[ID.B].owner = ID.HUMAN; assert.match((await relay.auditGuests())[0], /guest-b: bot owned by the human/); z.users[ID.B].owner = 9;
  assert.deepEqual(await relay.auditGuests(), [], 'fixed setup passes again');
  const again = await ask(ID.A, ID.AR, 'ping', {t: 4}); assert.ok(again.result.relayMs);
}

// 13. Key files: group/other-readable ones are not loaded.
{
  const gdir = resolve(dir, 'guests'); mkdirSync(gdir);
  const file = n => resolve(gdir, n + '.zuliprc');
  for (const n of ['guest-ok', 'guest-open']) writeFileSync(file(n), `[api]\nemail=e@t\nkey=k\nsite=${SITE}\n\n[voice]\nname=${n}\nuser_id=21\nchannel_id=22\nrelay_stream_id=23\n`, {mode: 0o600});
  chmodSync(file('guest-open'), 0o644);
  const loaded = await readGuests({VOICE_GUESTS_DIR: gdir});
  assert.deepEqual(loaded.map(g => g.name), ['guest-ok']);
}

// 14. Overlapping tenants are refused at startup.
await assert.rejects(createRelay({api: z.api(ID.RELAY_BOT), humanId: ID.HUMAN, botId: ID.RELAY_BOT, streamId: ID.HR, taskStreamId: ID.TASK, stateDir: resolve(dir, 's2'), fetchImpl: z.fetchImpl, guests: [{...guests[0], channelId: ID.TASK}, ]}).then(r => { if (r.tenants().length) throw Error('should refuse'); }), /Guest overlaps another tenant|should refuse/);
await assert.rejects(createRelay({api: z.api(ID.RELAY_BOT), humanId: ID.HUMAN, botId: ID.RELAY_BOT, streamId: ID.HR, taskStreamId: ID.TASK, stateDir: resolve(dir, 's3'), fetchImpl: z.fetchImpl, guests: [guests[0], {...guests[1], name: 'guest-a'}]}), /overlaps/);

// 15. The web app finds a guest's two channels by name (a guest has no AMH channel and sees nothing else).
{
  const element = () => new Proxy(function () {}, {get: (_, k) => k === Symbol.toPrimitive ? () => '' : element(), apply: () => element(), set: () => true});
  const oldDocument = globalThis.document;
  globalThis.document = {...oldDocument, getElementById: element, createElement: element, addEventListener() {}, documentElement: element(), body: element()};   // chrome.mjs looks up DOM nodes when imported
  const {completeAccount} = await import('../account.mjs');
  const stub = subs => ({call: async (m, path) => path === 'users/me/subscriptions' ? {ok: true, data: {subscriptions: subs.map(([stream_id, name]) => ({stream_id, name}))}} : {ok: true, data: {messages: [{sender_id: 3}]}}});
  const stored = {};
  const cfg = await completeAccount({humanId: 11}, stub([[112, 'guest-1234561111'], [111, 'voice-relay-guest-1234561111']]), {set: (k, v) => { stored[k] = v; }});
  assert.equal(cfg.streamId, 112); assert.equal(cfg.relayStreamId, 111);
  const human = await completeAccount({humanId: 1}, stub([[10, 'AMH'], [11, 'voice-relay'], [12, 'urgent']]), {set() {}});
  assert.equal(human.streamId, 10); assert.equal(human.relayStreamId, 11);
  globalThis.document = oldDocument;
}

// After "next message" the waiting sound played for a long time: the page sent the chunk it waits for and the look-ahead
// chunks behind it as two requests; the look-ahead reached the relay first and the relay (one TTS render at a time in production) rendered all of it first.
// A look-ahead request (`ahead`) yields to every request a human waits for: the waited-for chunk waits for at most the one render in progress.
{
  const renders = []; let silentEnd = false;
  const slowTts = async (url, opts) => {
    if (String(url).startsWith('http://127.0.0.1:8770/tts')) { renders.push(JSON.parse(opts.body).text); await sleep(150); if (silentEnd) { const w = Buffer.concat([wav, Buffer.alloc(16000)]); w.writeUInt32LE(w.length - 44, 40); w.writeUInt32LE(w.length - 8, 4); return new Response(w); } }
    return z.fetchImpl(url, opts);
  };
  const before = process.env.VOICE_TTS_CONCURRENCY; process.env.VOICE_TTS_CONCURRENCY = '1';
  const relay2 = await createRelay({api: z.api(ID.RELAY_BOT), humanId: ID.HUMAN, botId: ID.RELAY_BOT, agentBotId: ID.AGENT, streamId: ID.HR, taskStreamId: ID.TASK, stateDir: resolve(dir, 'state-ahead'), fetchImpl: slowTts, humanApi: z.api(ID.HUMAN)});
  if (before === undefined) delete process.env.VOICE_TTS_CONCURRENCY; else process.env.VOICE_TTS_CONCURRENCY = before;
  const send = async (id, fields) => relay2.handle(await z.post(ID.HUMAN, ID.HR, 'tts', JSON.stringify({voice: 1, id, op: 'tts', ...fields})));
  await send('ahead-00000001', {texts: ['Ahead one.', 'Ahead two.', 'Ahead three.', 'Ahead four.'], ahead: true});
  await sleep(30);
  await send('waited-0000001', {texts: ['Waited for.']});
  for (const start = Date.now(); Date.now() - start < 8000 && !['ahead-00000001', 'waited-0000001'].every(id => z.results(ID.HR).some(r => r.body.id === id)); ) await sleep(20);
  assert.ok(renders.indexOf('Waited for.') >= 0 && renders.indexOf('Waited for.') <= 1, 'the chunk waited for was rendered after the look-ahead: ' + JSON.stringify(renders));
  assert.equal(renders.length, 5, 'every text rendered once: ' + JSON.stringify(renders));
  // the page then waits for a chunk that its look-ahead request holds, and asks for it alone: it is answered before the look-ahead, and still rendered once
  renders.length = 0;
  const long = 'More one, ' + 'a chunk of ordinary length, longer than what the relay keeps in its cache of short texts, '.repeat(2);
  await send('ahead-00000002', {texts: [long, 'More two.', 'More three.', 'More four.'], ahead: true});
  for (const start = Date.now(); Date.now() - start < 5000 && renders.length < 2; ) await sleep(5);   // the long chunk is made, the request goes on
  await send('waited-0000002', {texts: [long]});
  await send('waited-0000003', {texts: ['More three.']});
  const has = id => z.results(ID.HR).some(r => r.body.id === id);
  let aheadLast = false;
  for (const start = Date.now(); Date.now() - start < 8000 && !['ahead-00000002', 'waited-0000002', 'waited-0000003'].every(has); ) { if (has('waited-0000002') && has('waited-0000003') && !has('ahead-00000002')) aheadLast = true; await sleep(5); }
  assert.ok(aheadLast, 'the chunks waited for were answered with or after the whole look-ahead');
  assert.deepEqual([...renders].sort(), ['More four.', long, 'More three.', 'More two.'].sort(), 'every text rendered once');
  // a look-ahead that took over 25 s is asked for again; the repeat came after the first had ended and made everything again
  renders.length = 0;
  await send('ahead-00000012', {texts: [long, 'More two.', 'More three.', 'More four.'], ahead: true});
  for (const start = Date.now(); Date.now() - start < 5000 && !has('ahead-00000012'); ) await sleep(10);
  assert.ok(has('ahead-00000012')); assert.deepEqual(renders, [], 'a repeated look-ahead was made again');
  // the look-ahead reaches the relay 0.1 s before the chunk it was sent behind; that chunk is still rendered first
  renders.length = 0;
  await send('ahead-00000003', {texts: ['Behind one.', 'Behind two.'], ahead: true}); await sleep(100); await send('waited-0000004', {texts: ['In front.']});
  for (const start = Date.now(); Date.now() - start < 5000 && renders.length < 3; ) await sleep(10);
  assert.deepEqual(renders, ['In front.', 'Behind one.', 'Behind two.']);
  // the first chunk of a message is short, so the second, asked for alone, is needed soon: it is made before the rest of the message, though that reached the relay first
  renders.length = 0;
  await send('ahead-00000004', {texts: ['Third one.', 'Fourth one.'], ahead: true}); await sleep(100); await send('ahead-00000005', {texts: ['Second one.'], ahead: true});
  await sleep(100); await send('waited-0000006', {texts: ['First one.']});
  for (const start = Date.now(); Date.now() - start < 5000 && renders.length < 4; ) await sleep(10);
  assert.deepEqual(renders, ['First one.', 'Second one.', 'Third one.', 'Fourth one.']);
  // only a request that says it is a prompt gets its end cut: pieces of a message keep their pauses
  silentEnd = true;
  await send('prompt-0000001', {texts: ['Name alone.'], prompt: true}); await send('piece-00000009', {texts: ['Name alone.']});
  for (const start = Date.now(); Date.now() - start < 5000 && !['prompt-0000001', 'piece-00000009'].every(has); ) await sleep(10);
  silentEnd = false;
  const lasts = id => z.results(ID.HR).find(r => r.body.id === id).body.durationMs;
  assert.ok(Math.abs(lasts('prompt-0000001') - 320) <= 1, `prompt: ${lasts('prompt-0000001')} ms`); assert.equal(lasts('piece-00000009'), 700);
  // look-ahead for other threads came first and is long: the next piece of what plays now waits for the one render in progress at most
  renders.length = 0;
  await send('warm-000000001', {texts: ['Other one.', 'Other two.', 'Other three.', 'Other four.'], ahead: true, warm: true});
  await send('warm-000000002', {texts: ['Another one.'], ahead: true, warm: true});
  for (const start = Date.now(); Date.now() - start < 5000 && renders.length < 1; ) await sleep(5);
  await send('ahead-00000006', {texts: ['Playing two.'], ahead: true});
  for (const start = Date.now(); Date.now() - start < 8000 && !['warm-000000001', 'warm-000000002', 'ahead-00000006'].every(has); ) await sleep(10);
  assert.ok(renders.indexOf('Playing two.') >= 0 && renders.indexOf('Playing two.') <= 2, 'the next piece waited behind other threads: ' + JSON.stringify(renders));
  assert.equal(renders.length, 6, JSON.stringify(renders));
  // a page asks for the first chunk of a new message while the relay prepares that chunk by itself: one render answers both
  renders.length = 0;
  const news = 'A chunk that the relay prepares by itself. ' + 'It is long enough to be cut into pieces of whole sentences for the speech engine. '.repeat(4);
  await relay2.handle(await z.post(ID.HUMAN, ID.HR, 'tts', JSON.stringify({voice: 1, id: 'proactive_77_0', op: 'tts', texts: [news], proactive: true, messageId: 77, firstIdx: 0})), true);
  for (const start = Date.now(); Date.now() - start < 5000 && renders.length < 1; ) await sleep(5);
  const pieces = () => renders.length; await send('waited-0000005', {texts: [news]});
  for (const start = Date.now(); Date.now() - start < 8000 && !['proactive_77_0', 'waited-0000005'].every(has); ) await sleep(10);
  assert.ok(pieces() > 1 && new Set(renders).size === renders.length && !renders.includes(news), 'the chunk was made twice: ' + JSON.stringify(renders));
}

{   // a background clip (parts of a dictation heard again as one) takes no slot of the clips waited for, is marked for the worker, and adds no recording to those kept
  const got = [], held = [], stateDir = resolve(dir, 'state-behind');
  const slowStt = async (url, opts = {}) => {
    if (String(url) !== 'http://127.0.0.1:8771/stt') return z.fetchImpl(url, opts);
    const behind = opts.headers['X-Background'] === '1', text = Buffer.from(opts.body).toString(); got.push([text, behind]);
    if (behind) await new Promise(r => held.push(r));
    return new Response(JSON.stringify({text, no_speech_prob: 0, avg_logprob: -0.1}));
  };
  const relay3 = await createRelay({api: z.api(ID.RELAY_BOT), humanId: ID.HUMAN, botId: ID.RELAY_BOT, agentBotId: ID.AGENT, streamId: ID.HR, taskStreamId: ID.TASK, stateDir, fetchImpl: slowStt, humanApi: z.api(ID.HUMAN)});
  const has = id => z.results(ID.HR).some(r => r.body.id === id);
  const send = async (id, text, fields = {}) => { const form = new FormData(); form.append('file', new Blob([text]), 'c.wav');
    const {uri} = await z.api(ID.HUMAN).call('POST', 'user_uploads', form);
    await relay3.handle(await z.post(ID.HUMAN, ID.HR, 'stt', JSON.stringify({voice: 1, id, op: 'stt', uri, attachment: `[audio](${uri})`, ...fields}))); };
  const until = async (what, f) => { for (const start = Date.now(); !f(); await sleep(10)) assert.ok(Date.now() - start < 8000, what); };
  await send('behind-0000001', 'whole one', {background: true}); await send('behind-0000002', 'whole two', {background: true});
  await until('the background clip starts', () => held.length === 1);
  await send('front-00000001', 'part one'); await send('front-00000002', 'part two');
  await until('the clips waited for are answered first', () => has('front-00000001') && has('front-00000002'));
  assert.ok(!has('behind-0000001') && held.length === 1, 'one background clip at a time');
  held[0](); await until('the second background clip starts', () => held.length === 2); held[1](); await until('both are answered', () => has('behind-0000001') && has('behind-0000002'));
  assert.deepEqual(got.map(g => g.join()).sort(), ['part one,false', 'part two,false', 'whole one,true', 'whole two,true']);
  assert.equal(readdirSync(resolve(stateDir, 'keep/clips')).length, 2, 'a background clip was kept');
}

{   // a preview (the growing piece while the human talks) takes no place of the clips waited for, is marked for the worker, and its recording is kept as before
  const got = [], held = [], stateDir = resolve(dir, 'state-preview');
  const slowStt = async (url, opts = {}) => {
    if (String(url) !== 'http://127.0.0.1:8771/stt') return z.fetchImpl(url, opts);
    const behind = opts.headers['X-Background'] === '1', text = Buffer.from(opts.body).toString(); got.push([text, behind]);
    await new Promise(r => held.push({text, go: r}));
    return new Response(JSON.stringify({text, no_speech_prob: 0, avg_logprob: -0.1}));
  };
  const relay4 = await createRelay({api: z.api(ID.RELAY_BOT), humanId: ID.HUMAN, botId: ID.RELAY_BOT, agentBotId: ID.AGENT, streamId: ID.HR, taskStreamId: ID.TASK, stateDir, fetchImpl: slowStt, humanApi: z.api(ID.HUMAN)});
  const has = id => z.results(ID.HR).some(r => r.body.id === id);
  const send = async (id, text, fields = {}) => { const form = new FormData(); form.append('file', new Blob([text]), 'c.wav');
    const {uri} = await z.api(ID.HUMAN).call('POST', 'user_uploads', form);
    await relay4.handle(await z.post(ID.HUMAN, ID.HR, 'stt', JSON.stringify({voice: 1, id, op: 'stt', uri, attachment: `[audio](${uri})`, ...fields}))); };
  const until = async (what, f) => { for (const start = Date.now(); !f(); await sleep(10)) assert.ok(Date.now() - start < 8000, what); };
  await send('preview-000001', 'half', {preview: true}); await until('the preview starts', () => held.length === 1);
  await send('piece-00000001', 'whole'); await send('piece-00000002', 'next word');
  await until('the final and the next clip start beside a running preview', () => held.length === 3);
  for (const h of held.filter(h => h.text !== 'half')) h.go();
  await until('both are answered before the preview', () => has('piece-00000001') && has('piece-00000002'));
  assert.ok(!has('preview-000001')); held[0].go(); await until('the preview is answered', () => has('preview-000001'));
  assert.deepEqual(got.map(g => g.join()).sort(), ['half,true', 'next word,false', 'whole,false']);
  assert.equal(readdirSync(resolve(stateDir, 'keep/clips')).length, 3, 'a recording was not kept');
}

console.log('ok guest isolation');
