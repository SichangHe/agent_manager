/** Pure-logic checks (text chunking, message parsing, relay request validation, WAV duration). Prints only failures. */
import assert from 'node:assert/strict';
import {execFile, execFileSync} from 'node:child_process';
import {parseAgentMessage, messageChunks, speechPieces, speechText, useCore, assembleReply, isCancelWord, canonZh, ZH_DEFAULTS} from '../text.mjs';
import {loadCore as loadWasmCore} from '../zulip.mjs';
import {parseRequest, sttWithRetry, wavDurationMs, coreIsStale} from '../../service/relay.mjs';
import {createModel, itemsOf} from '../model.mjs';
import {packParts} from '../voice.mjs';
import {spelling, compose, ready, does, valid} from '../keywords.mjs';
import {readFileSync} from 'node:fs';
import {commandKey, createGapMonitor, feedMessage, restartPreroll} from '../kws.mjs';

/** Runs `test/NAME` and resolves its output, or rejects when it fails. Each plays made-up audio in real time and hardly uses the CPU, so all start now, side by side; they are checked further down. */
const run = (name, env = {}) => new Promise((done, fail) => execFile('node', [new URL('./' + name, import.meta.url).pathname], {env: {...process.env, ...env}, encoding: 'utf8'}, (error, out) => error ? fail(error) : done(out)));
const playerRuns = {once: ['', '3000', '6000', '9000'].map(SVC => run('player-once.mjs', {SVC})), label: [1, 2, 3].map(() => run('player-label.mjs')), firstAudio: run('first-audio.mjs')};
for (const p of Object.values(playerRuns).flat()) p.catch(() => {});   // a failure is thrown where it is awaited

useCore(await loadWasmCore());   // message chunking and speech text are the core's (`core/src/chunk.rs`, tested in `core/tests/chunk.rs`)
const real = '[weather_viz] Garden: the roses are planted\n\nGot these three.\n"Why does the gate squeak at night?" The hinge needs oil.\n\n- first point, e.g. this one\n- second `code` point with **bold**\n\n```js\nconst x = 1;\n```\nSee [docs](https://example.com/a/b) now.\n[switch: other_task.md]';
const p = parseAgentMessage(real);
assert.equal(p.title, '[weather_viz] Garden: the roses are planted');
assert.equal(p.switchTo, 'other_task');
assert.ok(!p.body.includes('switch:') && !p.body.includes('Zulip voice: Claude'));
assert.deepEqual(parseAgentMessage('no title here'), {title: '', body: 'no title here', switchTo: null, attachments: [], footers: []});
assert.equal(parseAgentMessage('[switch: a]').body, '');

const att = parseAgentMessage('[t] x\n\nLook [shot.png](/user_uploads/1/ab/shot.png) here.');
assert.deepEqual(att.attachments, [{name: 'shot.png', uri: '/user_uploads/1/ab/shot.png'}]);
assert.ok(!att.body.includes('user_uploads') && !speechPieces('[t] x\n\nLook [shot.png](/user_uploads/1/ab/shot.png) here.').join(' ').includes('shot'));
const real2 = '[weather_viz] weather_viz: fixes\n\nDone with the relay change.\n\npending item created:\n- "Water the plants"\n- "second item"\npending item deleted:\n- "old one"\n\nRemoved open item\n- "gone"\n\nStill speaking here.';
const f = parseAgentMessage(real2);
assert.equal(f.footers.filter(l => /^\s*-/.test(l)).length, 4, 'four bullets folded: ' + JSON.stringify(f.footers));
assert.ok(!/pending item|Removed open|debug log|gone/.test(f.body) && /Done with the relay/.test(f.body) && /Still speaking here/.test(f.body), 'body keeps the real text only: ' + f.body);
assert.ok(!speechPieces(real2).join(' ').match(/pending|debug log|gone|second item/), 'footers are never spoken');
const {chunks} = messageChunks(p.body);
const spoken = chunks.filter(c => c.speech);
assert.deepEqual(spoken.map(c => c.idx), spoken.map((_, i) => i), 'chunk idx must be 0..n-1 in order');
assert.ok(!spoken.some(c => /const x/.test(c.speech)), 'code blocks are not spoken');
assert.ok(!spoken.some(c => /\*\*|`|https?:/.test(c.speech)), 'markdown is cleaned for speech: ' + JSON.stringify(spoken.map(c => c.speech)));
assert.deepEqual(speechPieces('[t] x\n\nIs it? Yes.\n\n- one\n- two?'), ['Is it? Yes.' + '\u2029', 'one\u2029', 'two?\u2029'], 'a paragraph or bullet ends with U+2029 (a pause in the speech engine)');
assert.deepEqual(speechPieces(real), spoken.map(c => c.speech).slice(0, 20), 'relay pieces equal client chunks');
assert.equal(speechText('call weather_viz now'), 'call weather viz now');
assert.equal(speechText('> Be careful here.'), 'quote: Be careful here. unquote', 'a block quote is read quote: ... unquote');
const said = body => speechPieces('[t] x\n\n' + body).map(x => x.replace(/\u2029/g, ''));
assert.deepEqual(said('> ```\n> const x = 1;\n> y > 2\n> ```\nAfter it.'), ['After it.'], 'quoted code is skipped');
assert.deepEqual(said('> First line\n> second line.'), ['quote: First line second line. unquote'], 'a quoted paragraph is one quote');
assert.deepEqual(said('> a\n> > b\n> >c'), ['quote: a b c unquote'], 'nested markers are stripped');
assert.deepEqual(said('> - item one\n> # Head'), ['quote: item one', 'Head unquote'], 'list and heading inside a quote: one quote: once, unquote once');
assert.deepEqual(said('> Para one.\n> More.\n>\n> Para two.\n> \n> - bullet\nAfter.'), ['quote: Para one. More.', 'Para two.', 'bullet unquote', 'After.'], 'a multi-paragraph quote with blank quoted lines is one quote');
assert.deepEqual(said('> One.\n\nMid.\n\n> Two.'), ['quote: One. unquote', 'Mid.', 'quote: Two. unquote'], 'separate quotes are separate');
assert.ok(!said('> a\n>> b\n> > ```\n> > x\n> > ```').some(x => x.includes('>')), 'no > reaches speech');
// the shared cleanup vectors (speech-clean-vectors.json, with "41.2 vs 53.9 FPS" and the units/versions cases) through the speech engine's speech_clean.py; throws with the failures
execFileSync('python3', ['speech-clean-test.py'], {cwd: new URL('../../', import.meta.url).pathname, stdio: ['ignore', 'pipe', 'pipe']});
execFileSync('python3', ['mac-speech-test.py'], {cwd: new URL('../../', import.meta.url).pathname, stdio: ['ignore', 'pipe', 'pipe']});

const long = Array.from({length: 400}, (_, i) => `Sentence number ${i} is here.`).join(' ');
const longChunks = messageChunks(long).chunks;
assert.ok(longChunks.every(c => c.text.length <= 280), 'chunks stay short');
assert.equal(speechPieces('[t] x\n\n' + long).length, 20, 'relay renders at most 20 pieces');

const msg = (id, content) => ({id, sender_id: 2, subject: 't', content, timestamp: id, flags: []});
const model = createModel({botId: 2, humanId: 1});
assert.ok(model.isAgent({sender_id: 3}) && !model.isAgent({sender_id: 1}), "another machine's bot is an agent; the human is not");
assert.ok(model.add(msg(1, '[t] A\n\nOne. Two.')));
assert.ok(!model.add(msg(1, 'dup')));
model.add(msg(2, '[t] B\n\nThree.'));
assert.equal(model.unreadAgentMessages('t').length, 2);
model.markRead([1]);
model.markLoaded('t');
assert.equal(model.unreadAgentMessages('t').length, 1);
assert.equal(model.topics()[0].unread, 1);
assert.equal(itemsOf(model.messages('t')[1]).at(-1).last, true);

const req = (over, subject = 'tts') => ({type: 'stream', stream_id: 5, sender_id: 1, subject, content: JSON.stringify({voice: 1, id: 'abcdefgh1', op: subject, text: 'hi', uri: '/user_uploads/x', ...over})});
assert.ok(parseRequest(req({}), 1, 5));
assert.equal(parseRequest(req({}), 2, 5), null, 'other sender');
assert.equal(parseRequest(req({}), 1, 6), null, 'other channel');
assert.equal(parseRequest({...req({}), subject: 'stt'}, 1, 5), null, 'topic must equal op');
assert.equal(parseRequest(req({text: ' '}), 1, 5).invalid, 'invalid tts request', 'empty text gets an error');
assert.equal(parseRequest(req({id: 'short'}), 1, 5), null, 'bad id');
assert.ok(parseRequest(req({ids: ['a', 'b']}, 'ack'), 1, 5));
assert.ok(parseRequest(req({ids: [1]}, 'ack'), 1, 5).invalid);

// a generated 3 s, 24 kHz, 16-bit mono WAV: the unit test needs no live TTS worker
const pcmBytes = 24000 * 2 * 3, wav = Buffer.alloc(44 + pcmBytes);
wav.write('RIFF', 0); wav.writeUInt32LE(36 + pcmBytes, 4); wav.write('WAVEfmt ', 8); wav.writeUInt32LE(16, 16); wav.writeUInt16LE(1, 20); wav.writeUInt16LE(1, 22);
wav.writeUInt32LE(24000, 24); wav.writeUInt32LE(48000, 28); wav.writeUInt16LE(2, 32); wav.writeUInt16LE(16, 34); wav.write('data', 36); wav.writeUInt32LE(pcmBytes, 40);
const ms = wavDurationMs(wav);
assert.ok(ms > 2900 && ms < 3100, 'wav duration ' + ms);

// voice-command grammar
{
  const G = await import('../grammar.mjs');
  const topics = [{name: 'human_mgr', maxId: 2}, {name: 'weather_viz', maxId: 3}, {name: 'alpha', maxId: 1}];
  assert.equal(G.rankTopics(topics, 'human manager')[0].t.name, 'human_mgr');
  assert.equal(G.rankTopics(topics, 'weather viz')[0].t.name, 'weather_viz');
  assert.ok(G.clearWinner(G.rankTopics(topics, 'alpha')));
  assert.equal(G.spokenName('human_mgr'), 'human manager');
  assert.deepEqual(G.commandPhrases(['alpha']).map(p => p.text), G.commandPhrases(['beta', 'gamma', 'delta']).map(p => p.text), 'the on-device phrases do not depend on the agents (no rebuild when they change)');
  assert.ok(G.commandPhrases(['alpha']).every(p => !/^switch to/.test(p.text) && !/^skip/.test(p.text)));
  assert.ok(G.similarText('The build finished with two warnings today', 'The build finished with two warnings today!'));
}
{ // unread threads sort above read ones; each group keeps priority, then newest
  const m = createModel({botId: 2, humanId: 1});
  m.setTopics([{name: 'a', max_id: 9}, {name: 'b', max_id: 8}, {name: 'c', max_id: 7}, {name: 'd', max_id: 6}], new Map([['c', 1], ['d', 2]]));
  m.setPriorities({b: 1});
  assert.deepEqual(m.topics().map(t => t.name), ['c', 'd', 'b', 'a']);
  m.setTopics([{name: 'a', max_id: 9}, {name: 'b', max_id: 8}, {name: 'c', max_id: 7}, {name: 'urgent · x', max_id: 1}, {name: 'kite-urgent · y', max_id: 2}, {name: 'urgent · z', max_id: 3}], new Map([['c', 1], ['urgent · x', 1], ['kite-urgent · y', 1]]));
  assert.deepEqual(m.topics().map(t => t.name), ['urgent · x', 'c', 'kite-urgent · y', 'b', 'a', 'd', 'urgent · z']);
}
{ // closed tasks' topics are hidden unless unread or open
  const m = createModel({botId: 2, humanId: 1});
  m.setTopics([{name: 'live', max_id: 3}, {name: 'done_task', max_id: 2}, {name: 'done_unread', max_id: 1}, {name: 'done_open', max_id: 4}], new Map([['done_unread', 1]]));
  m.setClosed(['done_task', 'done_unread', 'done_open'], n => n === 'done_open');
  assert.deepEqual(m.topics().map(t => t.name).sort(), ['done_open', 'done_unread', 'live']);
  assert.equal(m.allTopics().length, 4);
}
{
  const {parseBlocks, messageChunks} = await import('../text.mjs');
  const b = parseBlocks('Intro\n\n| a | b |\n|---|:-:|\n| 1 | **x** |\n| 2 |\n\n| not | table |\nafter');
  const t = b.find(x => x.kind === 'table');
  if (!t || t.head.join() !== 'a,b' || t.rows.length !== 2 || t.rows[0][1] !== '**x**') throw new Error('table parse: ' + JSON.stringify(b));
  if (b.filter(x => x.kind === 'table').length !== 1) throw new Error('pipe lines without a separator row must stay text');
  if (!b.some(x => x.kind === 'p' && x.text.includes('| not | table | after'))) throw new Error('fallback text lost: ' + JSON.stringify(b));
  const spoken = messageChunks('| a | b |\n|---|---|\n| 1 | 2 |').chunks.filter(c => c.speech).map(c => c.speech);
  assert.deepEqual(spoken, ['Table start.', 'a.', 'b.', 'Row 1.', '1.', '2.']);
}

{   // symbols next to numbers made the speech engine drop or garble them (measured with the production workers)
  const cases = [
    ['It allows ~2%/hour.', 'It allows about 2 percent per hour.'],
    ['Use ~6.0%.', 'Use about 6%.'],
    ['It costs ~$5.', 'It costs about $5.'],
    ['Roughly ≈6.0% of cases.', 'Roughly about 6% of cases.'],
    ['From 1–2% to 6.0–8.0%.', 'From 1 to 2% to 6 to 8%.'],
    ['Between 50-60% of users.', 'Between 50 to 60% of users.'],
    ['Went 3%→8% today.', 'Went 3% to 8% today.'],
    ['It is <6% now, >4% then.', 'It is less than 6% now, more than 4% then.'],
    ['Gain of +6.0%.', 'Gain of +6%.'],
    ['Rate 6.0%/hour here.', 'Rate 6 percent per hour here.'],
    ['10k users, 2.5M events, ratio 3:1, at 12:30.', '10 thousand users, 2.5 million events, ratio 3 to 1, at 12:30.'],
    ['On 2026-11-17, v2.0 had 6.5% and 3.5 seconds.', 'On 2026-11-17, v2.0 had 6.5% and 3.5 seconds.'],   // dates, versions, real decimals stay
    ['Use <br> tags and a>b, in ~/bin.', 'Use <br> tags and a>b, in ~/bin.'],
    ['A small garden grew 250M seeds.', 'A small garden grew 250 million seeds.'],
  ];
  for (const [from, to] of cases) assert.equal(speechText(from), to);
}

{   // The relay's own function named `process` shadows Node's `process`: any `process.env` inside createRelay reads a property of that function and throws, which broke every ping (and so priorities) for days.
  const {readFileSync} = await import('node:fs');
  const src = readFileSync(new URL('../../service/relay.mjs', import.meta.url), 'utf8');
  const from = src.indexOf('export async function createRelay'), inner = src.slice(from, src.indexOf('\n}\n', from));   // the function body only: startup code after it may use process
  assert.equal(/\bprocess\.(env|argv|exit|cwd|platform)\b/.test(inner.replace(/globalThis\.process\./g, '')), false, 'use globalThis.process inside createRelay: a local function named `process` shadows it');
}
{ // unloaded topics' unread counts follow flag events
  const m = createModel({botId: 2, humanId: 1});
  m.setTopics([{name: 'a', max_id: 9}], new Map([['a', 2]]));
  m.setUnreadIds(new Map([['a', [5, 6]]]));
  assert.equal(m.topics()[0].unread, 2);
  m.markRead([5]); assert.equal(m.topics()[0].unread, 1);
  m.markUnread([7], {7: 'a'}); assert.equal(m.topics()[0].unread, 2);
}

{ // the core's policy through the WASM exports the page uses (`../core/src/{app,plan,pace,flags}.rs`; the rules themselves are tested in the core)
  const {loadCore} = await import('../zulip.mjs');
  const {appPolicy, createPlan, createReadState, READ, pace} = await import('../vcore.mjs');
  const core = await loadCore(), policy = appPolicy(core), plan = createPlan(core), pc = pace(core);
  // playback never starts over the human's speech
  const idle = {autoplay: true, hasThread: true, idle: true, micQuietMs: 5000};
  assert.equal(policy.resumeGate({micQuietMs: 5000}), 0);
  assert.equal(policy.resumeGate({micQuietMs: 100}), 250);
  assert.equal(policy.resumeGate({sessionOpen: true, micQuietMs: 5000}), 250);
  assert.equal(policy.resumeGate({userHold: true, micQuietMs: 5000}), -1);
  assert.equal(policy.autoplayGate(idle), 0);
  assert.equal(policy.autoplayGate({...idle, micQuietMs: 100}), 250);
  assert.equal(policy.autoplayGate({...idle, soundLeftMs: 1000}), 1060);
  assert.equal(policy.autoplayGate({...idle, replacing: true}), -1);
  assert.equal(policy.autoplayGate({...idle, speaking: true}), -1);
  assert.equal(policy.mayPlay({speaking: true}), false);
  assert.equal(policy.mayPlay({speaking: true, midMessage: true}), true);
  assert.equal(policy.mayPlay({sessionOpen: true, tapForce: true}), false);
  assert.equal(policy.holdOver({paused: true, autoplay: true, micQuietMs: 900}), true);
  // the human's clips over the waiting sound are checked, its quiet short echo is not
  assert.equal(policy.startClip({noHit: true, waiting: true, peak: 1.0}, 2000, 0), 'check');
  assert.equal(policy.startClip({noHit: true, waiting: true, peak: 0.50}, 950, 0), 'check');
  assert.equal(policy.startClip({noHit: true, waiting: true, peak: 0.30}, 350, 0), 'drop');
  assert.equal(policy.startClip({noHit: true, waiting: false, peak: 0.30}, 350, 0), 'check');
  // dictation
  assert.equal(policy.draft(' hi ', [{state: 'done', text: 'one'}, {state: 'pending'}]), 'hi one …');
  assert.equal(policy.finish([{state: 'done'}, {state: 'pending'}], {stopping: true, sendAfter: true, draftHasText: true}), null);
  assert.deepEqual(policy.finish([{state: 'done'}], {stopping: true, sendAfter: true, draftHasText: true, wasPlaying: true}), {offerRetry: false, send: true, then: 'resume'});
  assert.deepEqual(policy.finish([{state: 'failed'}], {stopping: true, sendAfter: true, draftHasText: true}), {offerRetry: true, send: false, then: 'autoplay'});
  assert.equal(policy.clipRetryMs(1), 1000); assert.equal(policy.clipRetryMs(12), null);
  // which message plays next
  const msgs = [{id: 1, mine: false, read: true, chunks: 2}, {id: 2, mine: true, read: true, chunks: 1}, {id: 3, mine: false, read: false, chunks: 3}];
  assert.deepEqual(plan.queue(msgs, 1, 1), [{msgId: 1, idx: 1}, {msgId: 3, idx: 0}]);
  const a = plan.autoplay(msgs, null, false, false, {msgId: 3, idx: 0});
  assert.deepEqual(a.queue, [{msgId: 3, idx: 1}]);
  assert.deepEqual(plan.jump(msgs, {from: {msgId: 3, idx: 2}}), {kind: 'end'});
  assert.deepEqual(plan.jump(msgs, {whole: true, dir: -1, from: {msgId: 3, idx: 0}}), {kind: 'to', msgId: 1, idx: 0});
  // batches and resume numbers
  assert.equal(pc.batch(new Array(30).fill(100), 0), 9); assert.equal(pc.batch(new Array(30).fill(100), 1), 18); assert.equal(pc.batch([], 0), 0);
  assert.equal(pc.heardDone(1800, 1000, 2000), true); assert.equal(pc.heardDone(1975, 1000, 2000), false);
  assert.equal(pc.resumeSeek(500, 5000, 9000), 3000);
  // how a chunk gets its audio is the core's (`pace.rs`), the same for nvim: the cold-start split, which bundle, what loads ahead, the load timeout
  assert.equal(pc.first(12, true, false), 1); assert.equal(pc.first(12, false, false), 12); assert.equal(pc.first(11, false, true), 1);
  assert.equal(pc.source({serviceFits: true, localFits: true, localLoaded: true}), 'local'); assert.equal(pc.source({serviceFits: true}), 'service');
  assert.equal(pc.source({inFlight: true}), 'join'); assert.equal(pc.source({}), 'request'); assert.equal(pc.source({serviceFits: true, localEngine: true}), 'request');
  assert.deepEqual(pc.warm([5, 5, 6, 0, 7, 8, 9]), [2, 4, 5]); assert.deepEqual(pc.warm([1]), []);
  assert.equal(pc.loadTimeoutMs, 30000);
  assert.deepEqual(pc.askAhead([1, 1, 1, 1, 0, 0, 0]), [4, 5], 'the chunks after the playing bundle'); assert.equal(pc.audioLoadMs(500), 8000); assert.equal(pc.audioLoadMs(20000), 20000);
  // read flags: one request after the quiet gap, kept until answered
  const rs = createReadState(core);
  for (const id of [5, 6, 7]) rs.step(READ.known, {id, thread: 1, at: 1, text: 'message ' + id});
  assert.deepEqual(rs.step(READ.started, {id: 7}).read, [5, 6]);   // a start reads the earlier unread, not itself
  assert.deepEqual(rs.step(READ.flush).send, [5, 6]);
  assert.deepEqual(rs.step(READ.answered, {ok: false}).persist, [5, 6]);
  assert.equal(rs.ours(5), true);
  assert.deepEqual(rs.step(READ.sent).read, []);   // sending marks nothing
}

{ // playback never starts over the human's speech (source-level guard on the recorder only)
  const {readFileSync} = await import('node:fs');
  const vc = readFileSync(new URL('../voicecontrol.mjs', import.meta.url), 'utf8');
  assert.doesNotMatch(vc, /END_WORD_QUIET_MS/);   // an on-device end word sends at once
}

{ // the core's answer to a status can change the player at once, and that newer status is reported first (nested);
  // the outer report then told the core the older one ("loading" after "playing"), and the waiting sound played with nothing loading. The player's status now is reported (source-level guard).
  const app = readFileSync(new URL('../app.mjs', import.meta.url), 'utf8');
  const body = app.slice(app.indexOf('function renderTransport('), app.indexOf("$('play').dataset.state = status;"));
  assert.match(body, /reportLoading\(player\.position\(\)\.status\)/);
  assert.doesNotMatch(body, /reportLoading\(status\)/);
}

{ // the command chime does not swallow the speech that follows the command word (source-level guard)
  const {readFileSync} = await import('node:fs');
  assert.match(readFileSync(new URL('../recorder.mjs', import.meta.url), 'utf8'), /if \(replyMode\) \{ preroll\.push\(frame\);[^]*?\} else preroll = \[\];\s*return;/);
}

// the start word followed by Chinese text with a full-width comma and no space

{ const {pieceSchedule} = await import('../recorder.mjs'); assert.deepEqual(pieceSchedule(100), {maxS: 10, softS: 8, refreshMs: 5000}); assert.equal(pieceSchedule(50).maxS, 20); assert.equal(pieceSchedule(400).maxS, 6, 'a slow server gets shorter pieces, never under 6 s'); assert.equal(pieceSchedule(10).maxS, 20, 'capped');
  const {pieceEnds} = await import('../recorder.mjs'), slow = pieceSchedule(400);
  assert.equal(pieceEnds(slow, 6016, 0), false, 'a piece is not cut mid-sentence at its target length');
  assert.equal(pieceEnds(slow, 15000, 300), false, 'nor at a short breath'); assert.equal(pieceEnds(slow, 6016, 700), true, 'it ends at a pause');
  assert.equal(pieceEnds(slow, 3000, 700), false, 'not at a pause early in it'); assert.equal(pieceEnds(slow, 20000, 0), true, 'and at the cap'); }

{ // attachments keep their place in the text; never spoken
  const {messageChunks: mc} = await import('../text.mjs');
  const bl = mc(att.body).blocks.map(b => b.kind);
  assert.deepEqual(bl, ['p', 'att', 'p'], 'image between the sentences: ' + bl);
  assert.ok(!mc(att.body).chunks.some(c => //.test(c.speech) || c.block === 1));
}

{
  // one tab speaks at a time; a spec-like lock manager: a grant and the AbortError of a stolen lock arrive as separate tasks
  const {createTurn} = await import('../turn.mjs');
  const mgr = () => { let held = null; return {request(_, how, cb) { return new Promise((res, rej) => setTimeout(async () => {
    if (how.steal && held) { const h = held; held = null; setTimeout(() => h.rej(Object.assign(Error('stolen'), {name: 'AbortError'}))); }
    if (held) { res(await cb(null)); return; }
    const me = held = {rej}; const v = await cb({}); if (held === me) held = null; res(v); })); }}; };
  const sleep = ms => new Promise(r => setTimeout(r, ms)), locks = mgr(); let t = 0; const now = () => t;
  const mk = n => { const x = createTurn({log() {}, locks, now}); x.lost = 0; x.onLost = () => x.lost++; return x; };
  const a = mk(), b = mk(), A = (c, m) => { if (!c) throw Error(m); };
  await Promise.all([a.take(), a.take(), a.ask()]); await sleep(20); A(a.mine() && a.lost === 0, 'double take');
  A(!(await b.ask()), 'b asks'); await b.take(); await sleep(20); A(b.mine() && !a.mine() && a.lost === 1 && b.lost === 0, 'b takes');
  b.free(); t = 1500; b.free(); await sleep(20); A(!b.mine(), 'freed'); A(await a.ask(), 'a asks'); await sleep(20); A(a.mine() && a.lost === 1, 'a has it');
  a.free(); t = 3000; a.free(); const p = a.ask(); a.take(); await p; await sleep(20); A(a.mine() && a.lost === 1, 'ask then take');
  console.log('ok one tab speaks at a time');
}
{ // shared rate-limit gate: one 429 closes every path until the reset; waiters leave one stagger apart; repeated 429s back off
  const {createGate} = await import('../gate.mjs');
  const FAST = 1000, slept = [], now = () => Date.now() * FAST;   // time runs 1000x faster than real time
  const gate = createGate({now, sleep: ms => { slept.push(ms); return new Promise(r => setTimeout(r, ms / FAST)); }, staggerMs: 100000, random: () => 0});   // a stagger of 100 s = 100 ms real
  assert.equal(gate.leftMs(), 0);
  await gate.clear(); assert.deepEqual(slept, [], 'open gate: no wait');
  assert.equal(createGate({now: () => 5, random: () => 0}).hit(10), 10000, 'waits the time Zulip asked');   // a still clock: on the fast one a millisecond between two looks is 1000
  gate.hit(10);
  const times = []; await Promise.all([1, 2, 3].map(async () => { await gate.clear(); times.push(Date.now()); }));
  times.sort((x, y) => x - y);
  assert.ok(times[1] - times[0] >= 80 && times[2] - times[1] >= 80, 'released one stagger apart: ' + times);
  assert.equal(gate.leftMs(), 0);
  const g2 = createGate({now: () => 5, random: () => 0});
  assert.equal(g2.hit(0), 3000, 'never less than 3 s'); assert.equal(g2.hit(0), 6000, 'doubles while 429s keep coming'); assert.equal(g2.hit(0), 12000);
  assert.equal(createGate({now: () => 5, random: () => 0}).hit(100), 60000, 'at most 60 s');
}

{ // zulip.mjs: after a 429 no call leaves the page until the gate opens (no per-call retry storm)
  const {createZulip} = await import('../zulip.mjs');
  let fetches = 0;
  const fake = async () => { fetches++; return {status: 429, ok: false, headers: new Headers({'retry-after': '5'}), json: async () => ({result: 'error', code: 'RATE_LIMIT_HIT', 'retry-after': 5, msg: 'rate limited'})}; };
  const z = createZulip({site: 'http://x', email: 'a', key: 'b'}, () => {}, fake);
  const first = await z.call('POST', 'messages', {});
  assert.equal(first.status, 429); assert.ok(z.rateLimitedForMs() >= 4000);
  for (let i = 0; i < 20; i++) assert.equal((await z.call('POST', 'messages', {})).status, 429);
  assert.equal(fetches, 1, '20 more calls during the limit made no request');
  assert.equal(z.callsLastMinute(), 1, 'refused calls do not count against the budget');
}

{ // the player never starts, resumes or retries speech while mayPlay() is false (input session open)
  const started = [];
  class El { constructor() { this.listeners = {}; this.paused = true; this.currentTime = 0; this.readyState = 4; this.buffered = {length: 0}; } setAttribute() {} addEventListener() {} removeEventListener() {} load() {} pause() { this.paused = true; } play() { started.push(this.src); this.paused = false; return Promise.resolve(); } }
  globalThis.Audio = El; globalThis.document = {body: {append() {}}}; globalThis.navigator ??= {}; 
  const {createPlayer} = await import('../player.mjs');
  const {loadCore} = await import('../zulip.mjs');
  const core = await loadCore();
  const logs = []; let allowed = false, calls = 0;
  const part = {id: 'b1', messageId: 7, firstIdx: 0, texts: ['One.'], offsetsMs: [0], durationMs: 1000, audioURL: 'u1', arrivedMs: Date.now(), spans: undefined};
  const voice = {bundleFor: () => part, chunkIndex: () => 0, clipUrl: async c => ({ok: true, url: c.audioURL}), ttsBatch: async () => { calls++; return {ok: false, error: 'rate limited'}; }};
  const item = {msgId: 7, idx: 0, text: 'One.', key: '7:0'};
  const p = createPlayer({core, kept: {}, log: (...a) => logs.push(a.join(' ')), voice, mayPlay: () => allowed});
  p.play([item], 0);
  await new Promise(r => setTimeout(r, 300));
  assert.equal(started.length, 0, 'play() during a session starts nothing');
  assert.equal(p.position().status, 'paused');
  p.resume(); assert.equal(started.length, 0, 'resume() during a session starts nothing'); p.retry(); assert.equal(started.length, 0);
  allowed = true; p.resume();
  await new Promise(r => setTimeout(r, 300));
  assert.equal(started.length, 1, 'plays once the session is closed');
  // a failing load never retries into a session
  const p2 = createPlayer({kept: {}, core: await loadCore(), log: () => {}, voice: {...voice, bundleFor: () => null, chunkIndex: () => -1}, mayPlay: () => false});
  p2.play([item], 0);
  await new Promise(r => setTimeout(r, 3500));
  assert.equal(p2.position().status, 'paused', 'a load error during a session holds instead of looping');
  assert.ok(calls <= 2, 'no request storm: ' + calls);
}

{ // a chunk never plays past its own end, whenever the service's bundle of the same chunks arrives
  for (const out of await Promise.all(playerRuns.once)) assert.match(out, /^ok:/m, out);
}
{ // a slot never holds one bundle's audio under another's label when the service's bundles arrive after a local batch
  for (const out of await Promise.all(playerRuns.label)) assert.match(out, /^ok:/m, out);
}
{ // the first chunk plays after its own rendering, not the whole message's
  const out = await playerRuns.firstAudio; assert.match(out, /^ok:/m, out);
}

{ // one sound owner: the player has no queue of its own, it plays at once what the core's queue says (the order, the pause of reading and the drain are tested in core/tests/voice_sim.rs); a cancel stops what plays
  const played = [];
  class El { constructor() { this.paused = true; this.currentTime = 0; this.readyState = 4; this.buffered = {length: 0}; } setAttribute() {} addEventListener() {} removeEventListener() {} load() {} pause() { this.paused = true; this.onpause?.(); } play() { played.push(this.src); this.paused = false; return Promise.resolve(); } }
  globalThis.Audio = El;
  const {createPlayer} = await import('../player.mjs');
  const {loadCore} = await import('../zulip.mjs');
  const core = await loadCore();
  const part = {id: 'b1', messageId: 7, firstIdx: 0, texts: ['One.'], offsetsMs: [0], durationMs: 60000, audioURL: 'msg', arrivedMs: Date.now()};
  const voice = {bundleFor: () => part, chunkIndex: () => 0, clipUrl: async c => ({ok: true, url: c.audioURL}), ttsBatch: async () => ({ok: true, clip: {audioURL: 'prompt', durationMs: 150}})};
  const p = createPlayer({core, kept: {}, log: () => {}, voice});
  p.play([{msgId: 7, idx: 0, text: 'One.', key: '7:0'}], 0);
  await new Promise(r => setTimeout(r, 300));
  assert.equal(p.position().status, 'playing');
  const first = p.say('Now on X');
  assert.ok(await first >= 0);
  assert.equal(played.filter(u => u === 'prompt').length, 1, 'a prompt plays at once');
  const second = p.say('Then Y');
  await new Promise(r => setTimeout(r, 100));
  p.stopSay();
  assert.equal(await Promise.race([second, new Promise(r => setTimeout(() => r('late'), 300))]) !== 'late', true, 'a cancel ends the prompt in the making');
  p.stop();
}

{ // the voice core's state crosses a live swap (#537): saved by one build, loaded by the next; a session stays open and its timer runs on with what remained
  const {createVoiceCore, TAG, KW} = await import('../vcore.mjs');
  const {loadCore} = await import('../zulip.mjs');
  const core = await loadCore(), first = createVoiceCore(core), second = createVoiceCore(core);
  first.step(TAG.voiceOn, '', 1, 0, 0, 0, 1000); first.step(TAG.keyword, '', KW.ATTENTION, 1000, 0, 0, 1000); first.step(TAG.onset, '', 1, 0, 0, 0, 1500); first.step(TAG.partial, 'Look at the build log', 1, 0, 0, 0, 2000);
  const text = first.save();
  assert.equal(second.load('garbage', 3000), null, 'a damaged snapshot is refused');
  assert.equal(second.state() & 1, 0);
  const acts = second.load(text, 5000);
  assert.ok(Array.isArray(acts) && acts.some(a => a.kind === 'start_timer'), 'the timers pending are started again');
  assert.equal(second.state() & 1, 1, 'the session is open in the next build');
  assert.equal(second.save().length > 0, true);
  assert.deepEqual(second.step(TAG.partial, 'Look at the build log now', 1, 0, 0, 0, 5100).filter(a => a.kind === 'draft').map(a => a.text), ['Look at the build log now']);
  console.log('ok core save and load');
}

{ // the core decides what follows a deleted message being read (the wasm core, as the page runs it)
  const {createVoiceCore, TAG, STATE} = await import('../vcore.mjs');
  const {loadCore} = await import('../zulip.mjs');
  const c = createVoiceCore(await loadCore());
  c.step(TAG.config, 'autoplay=1', 0, 0, 0, 0, 0); c.step(TAG.chunkStarted, '', 0, 0, 0, 0, 100);
  const waiting = c.step(TAG.deleted, '', 10, 7, 3, 0, 2000);
  assert.ok(waiting.some(a => a.kind === 'start_timer' && a.ms === 4000) && !waiting.some(a => a.kind === 'play'), 'it waits 4 s for a replacement');
  assert.equal(c.state() & STATE.replacing, STATE.replacing);
  assert.deepEqual(c.step(TAG.message, '', 1, 9, 8, 0, 2500).filter(a => a.kind === 'read_from'), [], 'another sender does not replace it');
  assert.deepEqual(c.step(TAG.message, '', 1, 11, 7, 0, 3000).filter(a => a.kind === 'read_from'), [{kind: 'read_from', id: 11, chunk: 3}], 'the same sender is read from the chunk reached');
  c.step(TAG.chunkStarted, '', 0, 0, 0, 0, 3100);
  c.step(TAG.deleted, '', 11, 7, 1, 0, 4000);
  assert.ok(c.step(TAG.timer, '', 7, 0, 0, 0, 8000).some(a => a.kind === 'play'), 'without a replacement reading goes on');
  console.log('ok deleted message');
}

{ // migration step 2: the core owns the loading sound, the offline sentence and the end beep; the page's autoplay setting reaches it (the wasm core through vcore.mjs, as the page runs it)
  const {createVoiceCore, TAG, CONN} = await import('../vcore.mjs');
  const {loadCore} = await import('../zulip.mjs');
  const core = await loadCore(), said = acts => acts.filter(a => a.kind === 'sound' && a.say).map(a => a.say.args[0]);
  // with autoplay=0 a switch to a thread with something to read plays nothing and waits silently
  const c = createVoiceCore(core);
  c.step(TAG.config, 'autoplay=0', 0, 0, 0, 0, 0); c.step(TAG.voiceOn, '', 1, 0, 0, 0, 0);
  const sw = [...c.step(TAG.thread, 'beta', 1, 0, 0, 0, 1000), ...c.step(TAG.timer, '', 1, 0, 0, 0, 3000)];
  assert.ok(!sw.some(a => a.kind === 'play' || a.kind === 'read_from' || a.waiting), 'autoplay off: a switch neither plays nor makes the waiting sound: ' + JSON.stringify(sw));
  // loading: the waiting sound after 150 ms (timer 8), stopped when the audio plays
  const l = createVoiceCore(core);
  l.step(TAG.config, 'autoplay=1', 0, 0, 0, 0, 0);
  const arm = l.step(TAG.loading, '', 1, 0, 0, 0, 1000).find(a => a.kind === 'start_timer');
  assert.deepEqual([arm?.timer, arm?.ms], [8, 150], 'the core waits 150 ms itself');
  assert.ok(l.step(TAG.timer, '', 8, 0, 0, 0, 1150).some(a => a.kind === 'sound' && a.waiting), 'then the waiting sound');
  assert.ok(l.step(TAG.loading, '', 0, 0, 0, 0, 1400).some(a => a.kind === 'stop_sound'), 'loading over: it stops');
  // offline says "Connection lost." once, no waiting sound; "Reconnected." when back
  const o = createVoiceCore(core);
  assert.deepEqual(said(o.step(TAG.connection, '', CONN.offline, 0, 0, 0, 10)), [], 'silent while voice control is off');
  o.step(TAG.connection, '', CONN.live, 0, 0, 0, 20);
  o.step(TAG.voiceOn, '', 1, 0, 0, 0, 30);
  const lost = said(o.step(TAG.connection, '', CONN.offline, 0, 0, 0, 1000));
  assert.deepEqual(lost, ['Connection lost.']);
  assert.deepEqual(said(o.step(TAG.connection, '', CONN.offline, 0, 0, 0, 1100)), [], 'once');
  o.step(TAG.soundDone, '', 1, 0, 0, 0, 2000);
  o.step(TAG.loading, '', 1, 0, 0, 0, 2100);
  assert.ok(!o.step(TAG.timer, '', 8, 0, 0, 0, 2300).some(a => a.waiting), 'no waiting sound offline');
  assert.deepEqual(said(o.step(TAG.connection, '', CONN.live, 0, 0, 0, 3000)), ['Reconnected.']);
  // the end of the messages is a beep
  const e = createVoiceCore(core).step(TAG.queueEnd, '', 0, 0, 0, 0, 1000);
  assert.deepEqual(e.filter(a => a.kind === 'sound').map(a => [a.earcon, a.say]), [['end', null]], 'the end of the reading is a beep, not words');
  const {EARCON_NOTES} = await import('../recorder.mjs');
  assert.deepEqual(EARCON_NOTES.end, [587, 440], 'the old end-of-queue tone');
  console.log('ok core owns loading, connection and end sounds');
}

// ratecap: never more than `cap` starts in any window; low priority limited to lowCap and served after high
{
  const {createRateCap} = await import('../ratecap.mjs');
  const rc = createRateCap({cap: 3, lowCap: 1, windowMs: 150});
  const order = [];
  for (let i = 0; i < 4; i++) rc.take().then(() => order.push('h' + i));
  rc.take(true).then(() => order.push('low1')); rc.take(true).then(() => order.push('low2'));
  await new Promise(r => setTimeout(r, 30));
  if (rc.used() !== 3) throw Error('ratecap: expected 3 used, got ' + rc.used());
  if (order.join() !== 'h0,h1,h2') throw Error('ratecap: order ' + order.join());
  await new Promise(r => setTimeout(r, 200));
  if (order.join() !== 'h0,h1,h2,h3') throw Error('ratecap: low must wait while lowCap slots are used: ' + order.join());
  await new Promise(r => setTimeout(r, 200));
  if (order.join() !== 'h0,h1,h2,h3,low1') throw Error('ratecap: low after window ' + order.join());
  console.log('ok ratecap');
}

{   // recent voice (recent.mjs): the tar the relay unpacks, the timeline against the segments, the network kinds the core's rc_upload takes
  const {tar, timeline, netKind, segName} = await import('../recent.mjs');
  const {mkdtempSync: mk, writeFileSync: wf, readFileSync: rf} = await import('node:fs');
  const d = mk((await import('node:os')).tmpdir() + '/zv-tar-');
  const big = new Uint8Array(1000).map((_, i) => i % 251);
  wf(d + '/v.tar', Buffer.from(await tar([{name: '120000.000Z.webm', bytes: big}, {name: 'timeline.txt', bytes: new TextEncoder().encode('hi\n')}]).arrayBuffer()));
  assert.deepEqual(execFileSync('tar', ['-tf', 'v.tar'], {cwd: d, encoding: 'utf8'}).trim().split('\n'), ['120000.000Z.webm', 'timeline.txt']);
  execFileSync('tar', ['-xf', 'v.tar'], {cwd: d});
  assert.deepEqual([...rf(d + '/120000.000Z.webm')], [...big], 'tar keeps the bytes');
  assert.equal(segName(Date.UTC(2026, 11, 15, 12, 0, 20, 5)), '120020.005Z');
  const t0 = Date.UTC(2026, 11, 15, 12, 0, 0);
  const segs = [{start: t0, end: t0 + 20000, name: 'a.webm'}, {start: t0 + 30000, end: t0 + 50000, name: 'b.webm'}];
  const locate = t => { const i = segs.findIndex(s => s.start <= t && t < s.end); return i >= 0 ? i : t >= segs[1].end ? 2 : NaN; };
  const tl = timeline([{t: t0 - 1, cat: 'vc', msg: 'before'}, {t: t0 + 1500, cat: 'vc', msg: 'heard: hello'}, {t: t0 + 25000, cat: 'vc', msg: 'gap'}, {t: t0 + 95000, cat: 'kws', msg: 'POTATO'}, {t: t0 + 60000, cat: 'x', msg: 'now'}], segs, locate);
  assert.ok(!tl.includes('before') && /a\.webm \+0:01\.5 +vc +heard: hello/.test(tl) && /\(gap\).*gap/.test(tl) && /\(recording\)/.test(tl), tl);
  assert.deepEqual([undefined, {type: 'wifi'}, {type: 'cellular'}, {saveData: true, type: 'wifi'}, {type: 'other'}].map(c => netKind(c ?? null)), [0, 1, 2, 3, 0]);
}
await import('./guest-isolation.mjs');   // the relay's guests: isolation between users

// The command spotter is rebuilt only when its phrases change (not when the thread list re-sorts), and late audio frames are noticed.
{
  const a = [{tag: 'A', text: 'switch to alpha'}, {tag: 'B', text: 'switch to beta'}], b = [a[1], a[0]];
  assert.equal(commandKey(a), commandKey(b), 'the same phrases in another order are one spotter');
  assert.notEqual(commandKey(a), commandKey([a[0]]), 'a changed list is a new spotter');
  const g = createGapMonitor(400);
  assert.equal(g.tick(1000), 0); assert.equal(g.tick(1085), 0); assert.equal(g.tick(2235), 1150, 'a 1.15 s stall is reported'); assert.equal(g.tick(2320), 0);
  assert.equal(restartPreroll(0.6, 0), 0.6); assert.equal(restartPreroll(0.6, 2000), 1); assert.ok(Math.abs(restartPreroll(0.6, 900) - 1) < 1e-9);   // a restart replays at least what the replaced stream heard, up to the 1 s ring
  assert.ok(restartPreroll(0.6, 100) >= 0.6);
  // guarantee: a frame is never dropped, muted or not (the spotter is never deaf: muted audio waits in the ring, a restart replays it); muted audio is never decoded
  { const m = feedMessage(1, new Float32Array(4), false, true, true); assert.equal(m.ringOnly, true); assert.equal(m.own, true); assert.equal(m.cmd, false); const u = feedMessage(2, new Float32Array(4), false, true); assert.equal(u.ringOnly, false); assert.equal(u.cmd, true); }
  console.log('ok kws rebuild key and late-frame monitor');
}
{   // a reply of over 50 parts was ignored by the relay (cap 40 parts) and stayed "Sending..." for ever
  const long = Array.from({length: 54}, (_, i) => ({text: `Sentence ${i + 1}.`}));
  const packed = packParts(long);
  assert.ok(packed.length <= 30, 'long reply not packed');
  assert.equal(packed.map(p => p.text).join(' '), long.map(p => p.text).join(' '), 'packing changed the words');
  const mixed = [...long.slice(0, 31), {blob: 'a'}, ...long.slice(31, 40), {blob: 'b'}];
  assert.deepEqual(packParts(mixed).filter(p => p.blob).map(p => p.blob), ['a', 'b'], 'a clip still to transcribe was merged or moved');
  assert.deepEqual(packParts(long.slice(0, 5)), long.slice(0, 5), 'a short reply was changed');
  console.log('ok long replies are packed under the relay cap');
}
{ // the core keeps playback position (`nav.rs`); positions saved by a build before it are carried over once (found in review)
  const {createNav, navFromLegacy} = await import('../vcore.mjs'), {loadCore} = await import('../zulip.mjs');
  const core = await loadCore();
  const blob = navFromLegacy({topic: 'AMH · a b', msgId: 10, idx: 1}, {topic: 'AMH · a b', msgId: 10, idx: 1}, {'AMH · a b': {msgId: 10, idx: 1}, other: {msgId: 5, idx: 0}});
  let t = 0;
  const nav = createNav(core, () => t);
  nav.restore(blob);
  nav.msgs('AMH · a b', [{id: 10, mine: false, read: false, chunks: 3}, {id: 11, mine: false, read: false, chunks: 1}]);
  assert.deepEqual(nav.ask('AMH · a b', 'C').play.queue, [{msgId: 10, idx: 1}, {msgId: 11, idx: 0}], 'an old saved position resumes after the upgrade');
  assert.equal(nav.dump().split('\n').filter(Boolean).length, 2, 'both threads kept');
  // the skip debounce: a new tap restarts it; a target whose Due never came does not stop the position for good
  nav.event('AMH · a b', 'S 10 0');
  assert.ok(nav.ask('AMH · a b', 'N 0 1 1 1 - 0').play);
  t = 100; assert.ok(nav.ask('AMH · a b', 'N 0 1 1 1 - 0').target);
  t = 2000; nav.event('AMH · a b', 'S 11 0');
  assert.match(nav.dump(), /^AMH%20·%20a%20b 11 0 /m, 'recorded once the debounce is over');
  console.log('ok nav: position, legacy migration, debounce');
}
{ // on-device spotter gain: a pause does not raise the gain, so the next word is not amplified 12x at its onset and cut back inside its first syllable
  const {readFileSync} = await import('node:fs');
  const src = readFileSync(new URL('../kws-worker.js', import.meta.url), 'utf8');
  const load = () => new Function('postMessage', 'importScripts', src + '\nreturn {agc, handlers};')(() => {}, () => {});   // the whole worker, fresh state
  const agc = load().agc;
  const frame = a => Float32Array.from({length: 1365}, (_, i) => a * Math.sin(i / 3));
  const gainOf = (a, out) => Math.max(...out.map(Math.abs)) / Math.max(...frame(a).map(Math.abs));
  for (let i = 0; i < 10; i++) agc(frame(0.5), false);   // speech at a normal level
  for (let i = 0; i < 1500; i++) agc(frame(0.002), false);   // 2 min of a quiet room
  assert.ok(gainOf(0.05, agc(frame(0.05), false)) < 1.01, 'the soft onset of the next word keeps the speech gain (1x), not 6x');
  const quiet = load().agc;
  for (let i = 0; i < 10; i++) quiet(frame(0.03), false);   // a phone at arm's length
  for (let i = 0; i < 1500; i++) quiet(frame(0.001), false);
  assert.ok(gainOf(0.03, quiet(frame(0.03), false)) > 9, 'a quiet speaker still gets ~10x');
  // Loud input (dictation, a yell, a tap) held the gain at 1x, so a normal "Attention" seconds
  // later reached the spotter unamplified. The stream primed at the speech onset takes its gain from that onset; the continuous stream keeps the held gain.
  const streams = [];
  globalThis.Kws = class { createStream() { const s = {peaks: [], acceptWaveform: (sr, x) => s.peaks.push(Math.max(...x.map(Math.abs))), free() {}}; streams.push(s); return s; } isReady() { return false; } free() {} };
  try {
    const w = load().handlers;
    w.build({which: 'kw', lines: 'x', threshold: 0.25, key: 1}); const main = streams.at(-1);
    for (let i = 0; i < 10; i++) w.feed({id: i, samples: frame(0.5), own: false});   // loud speech
    for (let i = 0; i < 36; i++) w.feed({id: i, samples: frame(0.001), own: false});   // 3 s of quiet
    for (let i = 0; i < 5; i++) w.feed({id: i, samples: frame(0.8), own: true});   // our own loud prompt: never sets a primed stream's gain
    for (let i = 0; i < 2; i++) w.feed({id: i, samples: frame(0.02), own: false});   // a normal-volume word starts
    w.restart({id: 99, which: 'kw', preroll: 1});
    const alt = streams.at(-1);
    assert.ok(alt.peaks[0] < 0.81, 'our own prompt in the replayed second keeps the held gain (not 12x): ' + alt.peaks[0]);
    w.feed({id: 100, samples: frame(0.02), own: false});
    assert.ok(main.peaks.at(-1) < 0.03, 'the continuous stream keeps the held gain: ' + main.peaks.at(-1));
    assert.ok(Math.abs(alt.peaks.at(-1) - 0.24) < 0.01, 'the primed stream amplifies the word 12x: ' + alt.peaks.at(-1));
    w.feed({id: 101, samples: frame(0.1), own: false});
    assert.ok(alt.peaks.at(-1) <= 0.31, 'the word getting louder lowers the primed gain at once: ' + alt.peaks.at(-1));
  } finally { delete globalThis.Kws; }
  console.log('ok spotter gain: held across pauses; primed stream gains from its own onset');
}

{ // a TTS answer that comes after the timeout is still used (it came a second late, was dropped, and the chunks were rendered again, far longer)
  const {createVoice} = await import('../voice.mjs');
  const posted = [], logs = [];
  const zulip = {call: async (method, path, body) => { if (path === 'messages' && method === 'POST') posted.push(JSON.parse(body.content)); return {ok: true, data: {messages: []}}; }, rateLimitedForMs: () => 0, gateClear: async () => {}};
  const v = createVoice({zulip, cfg: {relayStreamId: 1, humanId: 2, ttsTimeoutMs: 100, ttsLateMs: 2000}, log: (...a) => logs.push(a.join(' '))});
  const answer = (id, extra = {}) => v.onMessage({stream_id: 1, sender_id: 9, timestamp: Date.now() / 1000, content: JSON.stringify({voice: 1, op: 'result', id, audioURL: 'u-' + id, texts: ['a'], offsetsMs: [0], durationMs: 500, synthMs: 40, timings: {queueMs: 0, workMs: 50, eventLagMs: 10}, ...extra})});
  const pending = v.ttsBatch(['a']);
  await new Promise(r => setTimeout(r, 160));   // the first timed out; the retry is posted
  assert.equal(posted.length, 2, 'a retry is posted after the timeout');
  answer(posted[0].id);   // the first's answer arrives late
  const r = await pending;
  assert.ok(r.ok && r.clip.audioURL === 'u-' + posted[0].id, 'the late answer of the first request plays: ' + JSON.stringify(r));
  assert.equal(r.clip.req.late, true); assert.equal(r.clip.req.attempts, 2); assert.equal(r.clip.req.synthMs, 40); assert.equal(r.clip.req.lagMs, 10);
  assert.ok(logs.some(l => /LATE/.test(l)), 'the late answer is logged');
  // a retry that answers first wins; with no answer at all the failure comes once both gave up
  posted.length = 0;
  const p2 = v.ttsBatch(['b']);
  await new Promise(r => setTimeout(r, 160));
  answer(posted[1].id);
  const r2 = await p2;
  assert.ok(r2.ok && r2.clip.audioURL === 'u-' + posted[1].id && r2.clip.req.late === false);
  const v3 = createVoice({zulip, cfg: {relayStreamId: 1, humanId: 2, ttsTimeoutMs: 50, ttsLateMs: 300}, log: () => {}});
  const r3 = await v3.ttsBatch(['c']);
  assert.ok(!r3.ok && r3.req.attempts === 2, 'no answer: a failure with its timing');
}

{ // the wait for audio (`playwait.mjs`): held time is not counted; the report is rate limited, never on a metered network, and holds the log around the wait
  const {createPlayWait, shouldReport, reportText, formatTts, SLOW_MS, REPORT_GAP_MS} = await import('../playwait.mjs');
  let now = 0; const done = [];
  const w = createPlayWait({now: () => now, onDone: d => done.push(d)});
  w.mark('ignored');   // no wait open
  w.status('loading'); now = 50; w.mark('tts-sent', '3 chunk(s)'); now = 18000; w.mark('tts-back', formatTts({totalMs: 17950, postMs: 217, lagMs: 300, queueMs: 0, workMs: 17337, synthMs: 16000, backMs: 96}));
  w.status('paused'); now = 60000; w.status('loading'); now = 60100; w.status('playing', '1001:0');
  assert.equal(done.length, 1);
  assert.deepEqual([done[0].totalMs, done[0].heldMs, done[0].activeMs, done[0].key], [60100, 42000, 18100, '1001:0']);
  assert.match(done[0].marks.join(' '), /^tts-sent \+50ms\(3 chunk\(s\)\) tts-back \+18000ms\(rt=17950 post=217 lag=300 queue=0 work=17337 synth=16000 back=96\)$/);
  w.status('loading'); w.status('idle'); now += 1; w.status('playing'); assert.equal(done.length, 1, 'a stop ends the wait unreported');
  w.status('loading'); w.status('error'); w.status('loading'); w.status('playing'); assert.equal(done[1].errors, 1);
  assert.ok(shouldReport({activeMs: SLOW_MS + 1, sinceLastMs: REPORT_GAP_MS, net: 1}));
  assert.ok(shouldReport({activeMs: SLOW_MS + 1, sinceLastMs: Infinity, net: 0}), 'unknown network (iOS) reports');
  assert.ok(!shouldReport({activeMs: SLOW_MS, sinceLastMs: Infinity, net: 1}), 'fast enough');
  assert.ok(!shouldReport({activeMs: 60000, sinceLastMs: REPORT_GAP_MS - 1, net: 1}), 'at most one per 10 min');
  assert.ok(!shouldReport({activeMs: 60000, sinceLastMs: Infinity, net: 2}) && !shouldReport({activeMs: 60000, sinceLastMs: Infinity, net: 3}), 'never on cellular or data saver');
  const end = Date.UTC(2026, 0, 1, 12, 1, 0, 0);
  const text = reportText(done[0], [{t: end - 70000, cat: 'audio', msg: 'too old'}, {t: end - 60000, cat: 'audio', msg: 'idle -> loading item 0'}, {t: end, cat: 'audio', msg: 'start 1:0'}], {endMs: end});
  assert.match(text, /^wait 1001:0 total=60100ms active=18100ms held=42000ms/);
  assert.ok(text.includes('12:00:00.000 audio  idle -> loading item 0') && !text.includes('too old'), text);
}


{ // agent keywords (keywords.mjs): the rows are `amh keywords --json`
  const rows = Object.fromEntries(valid(JSON.parse(readFileSync(new URL('./keywords.json', import.meta.url), 'utf8'))).map(r => [r.id, r]));
  assert.deepEqual(Object.keys(rows), ['interrupt', 'status', 'replace', 'terminate', 'for_manager']);
  assert.equal(spelling(rows.status), 'report agent status');
  assert.equal(spelling(rows.status, 'zh'), '汇报智能体状态', 'the first spelling with Han characters');
  assert.equal(compose(rows.replace, 'en', {tool: 'codex', model: 'gpt-5', effort: 'high', text: 'try again'}), 'replace this agent with codex gpt-5 high\ntry again');
  assert.equal(compose(rows.replace, 'zh', {model: 'opus'}), '替换此智能体 用 opus');
  assert.equal(compose(rows.replace, 'en', {tool: '  '}), 'replace this agent');
  assert.equal(compose(rows.terminate, 'en', {tool: 'x', text: ' done '}), 'terminate this agent\ndone', 'with only for replace');
  assert.equal(compose(rows.status, 'en', {text: 'ignored'}), 'report agent status', 'status takes no message');
  assert.ok(!ready(rows.for_manager, ' ') && ready(rows.for_manager, 'hi') && ready(rows.interrupt, ''));
  assert.match(does(rows.terminate, 'zh'), /智能体/);
  assert.equal(spelling({spellings: ['only english']}, 'zh'), 'only english');
  assert.deepEqual(valid([{id: 'x'}, null, 3]), []);
}

{
  const {loadNodeCore} = await import('../text.mjs');
  const {writeFile, mkdtemp} = await import('node:fs/promises');
  const {tmpdir} = await import('node:os');
  const dir = await mkdtemp(`${tmpdir()}/core-`);
  await assert.rejects(loadNodeCore(new URL(`file://${dir}/none.wasm`)), /missing.*cargo build --release --target wasm32-unknown-unknown.*zulip-voice\/core/s, 'a missing wasm says how to build it');
  await writeFile(`${dir}/stale.wasm`, new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));   // a valid empty module: no msg_chunks
  await assert.rejects(loadNodeCore(new URL(`file://${dir}/stale.wasm`)), /stale.*cargo build --release --target wasm32-unknown-unknown.*zulip-voice\/core/s, 'a wasm without msg_chunks fails at once');
}

// the relay threw away a whole reply with the word "turned" in it
{
  const said = ["Attention. The red bicycle is new.", 'Its bell rings twice near the bakery, and we turned a bit.', 'Left again when the bridge was closed.', 'Seven geese crossed first, was that funny, Tomato?'];
  const r = assembleReply(said);
  assert.equal(r.discard, false, 'a reply with "turned" in it is not cancelled');
  assert.ok(r.text.startsWith("The red bicycle is new.") && r.text.includes('we turned a bit'), r.text);
  for (const w of ['turned', 'turn', 'turning']) { assert.equal(isCancelWord(w, 'tornado'), false, w); assert.equal(assembleReply([`Then we ${w} it off, please.`]).text, `Then we ${w} it off, please.`, 'as the command word it cuts nothing off'); }
  assert.equal(isCancelWord('tornado', 'tornado'), true);
  // "pollute" threw two long replies away
  for (const w of ['pollute', 'potatoes', 'polite', 'parity', 'rotate']) { assert.equal(isCancelWord(w, 'potato'), false, w); assert.equal(assembleReply([`Then they ${w} it.`], {commandWord: 'tornado', cancelWord: 'potato'}).text, `Then they ${w} it.`); }
  // a page from before the swap of the default words and one from after it: each reply is read by the words its page sent
  for (const [command, cancel] of [['potato', 'tornado'], ['tornado', 'potato']]) {
    const read = t => assembleReply([canonZh(t, ZH_DEFAULTS, {command, cancel})], {commandWord: command, cancelWord: cancel});
    assert.equal(read('请修复这个问题 发布指令').text, '请修复这个问题', `the command word, page with ${command}`);
    assert.equal(read('请修复这个问题 全部作废').discard, true, `the cancel word, page with ${command}`);
  }
  assert.equal(assembleReply(['Some reply. Potato.']).discard, true, 'the real cancel word still cancels');
}



{   // playback thresholds and the reload diff are the core's (`core/src/pace.rs`, `core/src/reads.rs`): the page only asks
  const {pace, createReadState} = await import('../vcore.mjs');
  const c = await loadWasmCore(), pc = pace(c);
  assert.equal(pc.boundary(974, 1000, 1000), 0); assert.equal(pc.boundary(975, 1000, 1000), 1); assert.equal(pc.boundary(990, 1000, 1100), 2); assert.equal(pc.boundary(990, 1000, NaN), 2);
  assert.ok(pc.keep(900, 1000, 2000) && !pc.keep(1976, 1000, 2000) && pc.mustSeek(0, 121) && !pc.mustSeek(0, 120));
  assert.equal(pc.warmWait({}), 0); assert.ok(pc.warmWait({onDemand: true}) > 0);
  const rs = createReadState(c);
  assert.deepEqual(rs.reload([1, 5, 7], [5, 8], 5), {vanished: [7], arrived: [8]});
  assert.deepEqual(rs.reload(null, [5, 8], 5), {vanished: [], arrived: []});
  assert.deepEqual(rs.reload([5], [8], null), {vanished: [], arrived: [8]});
}
{   // a clip's length (the page's transcription times took 8-bit clips for 16-bit: half as long)
  const {resampleToWav, clipSeconds} = await import('../recorder.mjs');
  const clip = async s => { const blob = resampleToWav([new Float32Array(48000 * s)], 48000); return {blob, bytes: Buffer.from(await blob.arrayBuffer())}; };
  const [two, twenty] = [await clip(2), await clip(20)];
  const {joinWavs} = await import('../recorder.mjs'), joined = await joinWavs([two.blob, twenty.blob]);   // parts of a reply heard again as one
  assert.equal(clipSeconds(joined), 22); assert.equal(wavDurationMs(Buffer.from(await joined.arrayBuffer())), 22000);
  assert.equal(clipSeconds(two.blob), 2); assert.equal(wavDurationMs(twenty.bytes), 20000);
}
{ // the relay asks the speech service again after a dropped connection, never after a timeout
  let calls = 0;
  assert.equal(await sttWithRetry(async () => { if (++calls === 1) throw Error('socket hang up'); return 'text'; }), 'text');
  assert.equal(calls, 2);
  calls = 0;
  const keepAlive = setTimeout(() => {}, 5000);   // the timeout's own timer does not keep node running
  const hang = signal => new Promise((_, reject) => { calls++; signal.addEventListener('abort', () => reject(signal.reason)); });
  await assert.rejects(sttWithRetry(hang, 30), {name: 'TimeoutError'});
  assert.equal(calls, 1);
  calls = 0;
  await assert.rejects(sttWithRetry(signal => calls ? hang(signal) : (calls++, Promise.reject(Error('dropped'))), 30), {name: 'TimeoutError'});
  assert.equal(calls, 2, 'the second try ends at the same deadline');
  clearTimeout(keepAlive);
}
{ // a fetch on a dead socket may stay pending although its abort signal fired (iOS Safari after a network change); the call still ends at its timeout
  const {createZulip} = await import('../zulip.mjs');
  const deaf = () => new Promise(() => {});   // never settles, ignores the abort signal
  const z = createZulip({site: 'http://x', email: 'a', key: 'b'}, () => {}, deaf);
  const t0 = Date.now();
  const r = await Promise.race([z.call('GET', 'events', {}, {timeoutMs: 300}), new Promise(res => setTimeout(() => res('hung'), 3000))]);
  assert.notEqual(r, 'hung', 'a fetch on a dead socket hangs the call past its timeout');
  assert.equal(r.ok, false); assert.equal(r.kind, 'timeout'); assert.ok(Date.now() - t0 < 2000);
}

{ // the page mutes the relay channel and every topic it posts to, so neither push nor email notifies
  const oldDocument = globalThis.document, element = () => ({});
  globalThis.document = {...oldDocument, getElementById: element, createElement: element, addEventListener() {}, documentElement: element(), body: element()};   // chrome.mjs looks up DOM nodes when imported
  const {ensureRelayMuted} = await import('../account.mjs');
  globalThis.document = oldDocument;
  const posted = [], saved = new Map();
  const zulip = {call: async (method, path, fields) => {
    if (method === 'GET') return {ok: true, data: {subscriptions: [{stream_id: 11, is_muted: false, push_notifications: true, desktop_notifications: null, audible_notifications: true, email_notifications: true, wildcard_mentions_notify: true}]}};
    posted.push({path, fields}); return {ok: true, data: {}};
  }};
  assert.equal(await ensureRelayMuted(zulip, 11, {get: (k, d) => saved.has(k) ? saved.get(k) : d, set: (k, v) => saved.set(k, v)}, () => {}), true);
  const topics = posted.filter(p => p.path === 'user_topics' && p.fields.stream_id === 11 && p.fields.visibility_policy === 1).map(p => p.fields.topic);
  for (const topic of ['ping', 'stt', 'tts', 'log', 'send', 'result']) assert.ok(topics.includes(topic), `relay topic ${topic} is not muted`);
  const props = posted.find(p => p.path === 'users/me/subscriptions/properties')?.fields.subscription_data ?? [];
  const value = property => props.find(d => d.stream_id === 11 && d.property === property)?.value;
  assert.equal(value('is_muted'), true, 'the relay channel is not muted');
  for (const p of ['push_notifications', 'email_notifications', 'desktop_notifications', 'audible_notifications', 'wildcard_mentions_notify']) assert.equal(value(p), false, `relay channel ${p} is left on`);
}

{ // no on-device "stop", "pause" or "wait" phrase: "stop" fired on names that sound like it; these commands come only from the transcript
  const G = await import('../grammar.mjs');
  assert.ok(G.commandPhrases(['shell_list_sort']).every(p => !['stop', 'pause', 'wait'].includes(p.text)), 'an on-device stop or pause phrase');
}
{ // a `git pull` changes the core's sources, not its build: the relay says so at its start
  const {mkdtemp, mkdir, writeFile, utimes} = await import('node:fs/promises'), {tmpdir} = await import('node:os'), {pathToFileURL} = await import('node:url');
  const dir = pathToFileURL(await mkdtemp(tmpdir() + '/core-') + '/'), src = new URL('src/', dir), wasm = new URL('core.wasm', dir);
  await mkdir(src); await writeFile(new URL('voice.rs', src), ''); await writeFile(wasm, '');
  await utimes(wasm, 1000, 1000); assert.equal(await coreIsStale(wasm, src), true, 'sources newer than the core');
  await utimes(wasm, 4e9, 4e9); assert.equal(await coreIsStale(wasm, src), false, 'a core built after its sources');
}
{ // defaults that the web app and the Neovim plugin must share; the plugin checks its own against the same file (tests/e2e/shared.sh there)
  const want = JSON.parse(readFileSync(new URL('../../shared-tests/defaults.json', import.meta.url))), read = f => readFileSync(new URL(f, import.meta.url), 'utf8');
  const {LONG_SILENCE_DEFAULT_S} = await import('../grammar.mjs');
  const got = {autoplay: read('../app.mjs').match(/'voice2-autoplay', (\w+)\)/)?.[1] === 'true', join: read('../voicecontrol.mjs').match(/'voice2-join', (\w+)\)/)?.[1] === 'true',
    long_silence_s: LONG_SILENCE_DEFAULT_S, empty_s: Number(read('../../core/src/voice.rs').match(/const EMPTY_MS: u64 = (\d+);/)?.[1]) / 1000};
  assert.deepEqual(got, want, 'shared defaults: change both apps and shared-tests/defaults.json');
}
console.log('unit ok');
process.exit(0);   // the player under test keeps timers
