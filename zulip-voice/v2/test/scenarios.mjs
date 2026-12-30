/**
 * Regression scenarios: the built page in a headless browser against a fake Zulip (`fake-zulip.mjs`, `harness.mjs`). Prints only failures.
 * Usage: DIST=<build dir> node test/scenarios.mjs [name...]   (no DIST: builds into a temp dir first). BROWSER=webkit|chromium|firefox (default chromium).
 * Every reported bug gets a scenario here (see README.md): it must fail on the code before its fix.
 */
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {cpSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {tmpdir} from 'node:os';
import {createFake, IDS} from './fake-zulip.mjs';
import {openApp, serve, sleep} from './harness.mjs';

const {HUMAN, BOT} = IDS;
const PARAGRAPHS = ['First paragraph of the report.', 'Second paragraph of the report.', 'Third paragraph of the report.', 'Fourth paragraph of the report.'].join('\n\n');
const report = (title, body = PARAGRAPHS) => `[alpha] ${title}\n\n${body}`;
export const scenarios = {};

/** Starts a fake, a page on it, and the first gesture; `seed(fake)` runs before the page loads. `topic` is the open thread. */
export async function world(ctx, {seed = () => {}, topic = 'alpha', fakeOpts, prefs, live = false, fakeMic = false, phone = false, installed = false} = {}) {
  const fake = createFake(fakeOpts);
  seed(fake);
  let srv = ctx.srv, publish;
  if (live) {   // its own copy of the build, so `publish()` can put a newer build (all module URLs and the version changed) on the same site
    const dir = mkdtempSync(tmpdir() + '/zv-live-');
    cpSync(ctx.dist, dir, {recursive: true});
    ctx.closers.push(async () => rmSync(dir, {recursive: true, force: true}));
    srv = await serve(dir); { const own = srv; let shut = null; srv = {...own, close: () => shut ??= own.close()}; } ctx.closers.push(srv.close);
    publish = (edit = text => text) => {   // `edit` changes the new app.mjs (to break it)
      const old = readFileSync(dir + '/version.txt', 'utf8').trim(), next = createHash('sha1').update(old + Date.now()).digest('hex').slice(0, 10);
      for (const name of readdirSync(dir).filter(n => /\.(mjs|html)$/.test(n))) writeFileSync(`${dir}/${name}`, readFileSync(`${dir}/${name}`, 'utf8').replaceAll(old, next));
      writeFileSync(`${dir}/app.mjs`, edit(readFileSync(`${dir}/app.mjs`, 'utf8')));
      writeFileSync(dir + '/version.txt', next + '\n');
    };
  }
  const app = await openApp({srv, fake, fakeMic, phone, installed, trackTimers: live, prefs: {'voice2-topic': topic, ...prefs}});
  ctx.closers.push(app.close); ctx.page = app.page;
  await app.waitFor('app live', () => window.__voice?.events.info().state === 'live' && !window.__voice.events.info().loading, undefined, 15000);
  /** Publishes a newer build and makes the page look for it now; resolves once the page runs it. */
  const swap = async (edit, expectBuild = true, late = false) => {
    if (late) await app.page.evaluate(() => window.__voice.swapLate?.());   // it has waited for the end of the open reply as long as it may
    const before = await app.page.evaluate(() => window.__voice.build);
    publish(edit);
    await app.page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
    if (!expectBuild) return;
    await app.waitFor('the page runs the new build', b => window.__voice.build !== b && window.__voice.events.info().state === 'live' && !window.__voice.events.info().loading, before, 20000);
  };
  return {fake, app, swap, srv};
}

// (a) e65dcbb: a reply arriving while a message is read aloud cut the reading off.
scenarios.replyMidPlaybackKeepsReading = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  const id = fake.post({topic: 'alpha', content: report('Mid')});
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing');
  const {queued} = await app.player();
  assert.ok(queued >= 3, `expected several chunks, got ${queued}`);
  fake.post({sender: HUMAN, topic: 'alpha', content: 'a reply from the human, typed on another client'});
  await sleep(1200);
  assert.equal(fake.isRead(id), false, 'the message the player still has queued was marked read by the reply');
  await app.waitFor('every chunk started', n => (window.__voice.log.text().match(/audio\s+start \d+:\d+/g) ?? []).length >= n, queued, 20000);
  await app.waitFor('message read at the end', () => window.__voice.player.snapshot().status === 'idle');
  for (let i = 0; i < 50 && !fake.isRead(id); i++) await sleep(100);   // the core's flag queue sends the batch 1.5 s after the last id
  assert.equal(fake.isRead(id), true, 'read once heard');
};

// The switch next command on the web did not reach the next urgent unread thread: it took the first unread thread
// after the current one in list order, not the most important unread thread.
scenarios.switchNextTakesTopUnread = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: fake => {
    fake.post({topic: 'alpha', content: report('Here'), unread: false});
    fake.post({topic: 'gamma', content: report('Top')});
    fake.post({topic: 'beta', content: report('Later')});
    fake.setPriorities({gamma: 1, alpha: 2, beta: 3});
  }});
  await app.waitFor('threads listed', () => window.__voice.model.topics().length === 3);
  const top = 'gamma';   // the first unread thread as listed, once the priorities have arrived
  await app.waitFor('priorities', () => window.__voice.model.topics().find(t => t.unread > 0 && t.name !== 'alpha')?.name === 'gamma');
  await app.page.click('#next-unread', {force: true});
  await app.waitFor('switched', () => document.getElementById('agent-name').textContent !== 'alpha');
  assert.equal(await app.page.evaluate(() => document.getElementById('agent-name').textContent), top);
};

// Switch next on the web must go to the urgent agents.
scenarios.switchNextGoesToUrgentAgent = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', prefs: {'voice2-channels': [IDS.URGENT]}, seed: fake => {
    fake.post({topic: 'alpha', content: report('Here'), unread: false});
    fake.post({topic: 'beta', content: report('Beta work'), unread: false});
    fake.post({stream: IDS.URGENT, topic: 'beta', content: report('Earlier'), unread: false});
    fake.post({topic: 'gamma', content: report('Gamma news')});
    fake.setPriorities({gamma: 1, alpha: 2, beta: 3});
  }});
  await app.waitFor('threads listed', () => window.__voice.model.topics().length >= 3, undefined, 15000);
  fake.post({stream: IDS.URGENT, topic: 'beta', content: report('Beta needs you')});   // arrives while the app is open, as in the log
  await app.waitFor('urgent message arrived', () => !document.getElementById('urgent').hidden, undefined, 10000);
  await app.page.click('#next-unread', {force: true});
  await app.waitFor('switched', () => document.getElementById('agent-name').textContent !== 'alpha');
  assert.equal(await app.page.evaluate(() => document.getElementById('agent-name').textContent), 'beta', 'switch next did not go to the agent with an urgent message');
};

// After a switch, the audio played was the previous agent's, not the thread on screen: a start scheduled for the thread left (700 ms after an
// edit of the message being read) fired after the switch and played the old thread. After a switch nothing of the thread left plays.
scenarios.switchSilencesTheOldThread = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: fake => {
    fake.post({topic: 'alpha', content: report('Alpha reading')});
    fake.post({topic: 'beta', content: report('Beta here'), unread: false});
  }});
  await app.unlock();
  await app.waitFor('alpha playing', () => window.__voice.player.snapshot().status === 'playing');
  const alphaIds = await app.page.evaluate(() => window.__voice.model.messages('alpha').map(m => m.id));
  await app.page.setViewportSize({width: 1200, height: 800});
  await app.waitFor('sidebar listed', () => document.querySelectorAll('#picker #topics li').length >= 2);
  const mark = await app.page.evaluate(() => window.__voice.log.text().length);
  fake.edit(alphaIds[0], report('Alpha edited'));   // the reading restarts in 700 ms ...
  await app.waitFor('edit seen', () => window.__voice.log.text().includes('edited while being read'));
  await app.page.click('#picker #topics li:not([aria-current])');   // ... but the human switches first
  await app.waitFor('switched', () => document.getElementById('agent-name').textContent === 'beta');
  await sleep(2000);
  const after = (await app.page.evaluate(() => window.__voice.log.text())).slice(mark).split('edited while being read').pop();
  const started = [...after.matchAll(/audio\s+start (\d+):/g)].map(m => +m[1]);
  assert.ok(started.every(id => !alphaIds.includes(id)), `chunks of the thread left started after the switch: ${started}`);
};

// The end of a message was replayed several times: the core's resume, due as the queue ran out, replayed the last chunk (stale "paused item").
scenarios.endOfQueueResumeDoesNotReplay = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: fake => { fake.post({topic: 'alpha', content: report('Alpha reading')}); }});
  await app.page.evaluate(() => { const v = window.__voice, orig = v.vctl.playback; v.vctl.playback = s => { orig(s); if (s === 'idle') v.resumeAfterPause(); }; });
  await app.unlock();
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing');
  const {queued} = await app.player();
  await app.waitFor('every chunk started', n => (window.__voice.log.text().match(/audio\s+start \d+:\d+/g) ?? []).length >= n, queued, 20000);
  await app.waitFor('idle', () => window.__voice.player.snapshot().status === 'idle');
  await sleep(2500);
  const starts = (await app.page.evaluate(() => window.__voice.log.text().match(/audio\s+start \d+:\d+/g) ?? [])).length;
  assert.equal(starts, queued, `chunks started ${starts} times for ${queued} chunks: the end was replayed`);
  const errs = await app.page.evaluate(() => window.__voice.log.text().includes('PROBLEM'));
  assert.equal(errs, false, 'a TypeError was reported');
};

// Reading was cut off in the middle of an agent's message: an agent replaces a message by deleting it and posting the new text. The core decides (the same rule as nvim):
// the reading stops, waits 4 s for a message of the same sender, reads it from the chunk reached; with none it goes on with the next message.
scenarios.deletedMessageIsReplacedAtTheChunkReached = async ctx => {
  const {fake, app} = await world(ctx, {fakeOpts: {ttsMsPerChunk: 700}});
  await app.unlock();
  const id = fake.post({topic: 'alpha', content: report('First draft of the answer')});
  await app.waitFor('chunk 1 playing', () => /audio\s+start \d+:1\b/.test(window.__voice.log.text()));
  fake.remove(id);
  await app.waitFor('the message is stopped', () => window.__voice.player.snapshot().status === 'idle');
  const id2 = fake.post({topic: 'alpha', content: report('Second draft of the answer')});
  await app.waitFor('the replacement is read from the chunk reached', n => window.__voice.log.text().includes(`replacement ${n} read from chunk`), id2, 8000);
  await app.waitFor('it plays', () => window.__voice.player.snapshot().status === 'playing');
};
scenarios.deletedMessageWithoutReplacementReadsOn = async ctx => {
  const {fake, app} = await world(ctx, {fakeOpts: {ttsMsPerChunk: 5000}});
  await app.unlock();
  const id = fake.post({topic: 'alpha', content: report('Draft to be deleted')});
  const next = fake.post({topic: 'alpha', content: report('The message after it')});   // older than the 4 s window when the first is deleted: not a replacement
  await app.waitFor('chunk 1 playing', () => /audio\s+start \d+:1\b/.test(window.__voice.log.text()));
  fake.remove(id);
  await app.waitFor('the message is stopped', () => window.__voice.player.snapshot().status === 'idle');
  await sleep(2500);
  assert.equal((await app.player()).status === 'playing', false, 'reading went on before the 4 s wait');
  await app.waitFor('reading goes on with the next message', n => new RegExp(`audio\\s+start ${n}:`).test(window.__voice.log.text()), next, 8000);
};

// The live swap must not wait for idle, since the human may never be idle: a newer build swaps in within seconds
// whatever the app is doing, and carries the playback, the dictation and the voice session across.
scenarios.swapWhilePlaying = async ctx => {
  const {fake, app, swap} = await world(ctx, {live: true, topic: 'alpha', seed: fake => { fake.post({topic: 'alpha', content: report('Alpha reading')}); }});
  await app.unlock();
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing');
  const t0 = Date.now();
  await swap();
  assert.ok(Date.now() - t0 < 8000, 'the swap took too long');
  await app.waitFor('playback carried on', () => ['playing', 'loading'].includes(window.__voice.player.snapshot().status), undefined, 8000);
};
scenarios.swapWhileDictating = async ctx => {
  const {app, swap} = await world(ctx, {live: true, fakeMic: 'tone'});
  await app.page.locator('#mic').click();
  await app.waitFor('recording', () => document.getElementById('composer').classList.contains('rec'));
  await swap(undefined, true, true);
  await app.waitFor('dictation carried on', () => document.getElementById('composer').classList.contains('rec'), undefined, 8000);
};
// Seen in a GitHub run (Firefox, once): swapped while the microphone was still starting, the old version saw a failed start and switched off the recording display of the new one, which was recording.
scenarios.swapWhileTheMicrophoneStarts = async ctx => {
  const {app, swap} = await world(ctx, {live: true, fakeMic: 'tone'});
  await app.page.exposeFunction('slowMic', () => sleep(1500));   // not a timer of the page: a swap clears those
  await app.page.evaluate(() => { const real = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices); navigator.mediaDevices.getUserMedia = async c => { await window.slowMic(); return real(c); }; });
  await app.page.locator('#mic').click();
  await app.waitFor('recording', () => document.getElementById('composer').classList.contains('rec'));
  await swap(undefined, true, true);
  await sleep(4500);
  assert.equal(await app.page.evaluate(() => document.getElementById('composer').className.split(' ').filter(c => c === 'rec' || c === 'warming').join(' ')), 'rec', 'the recording display was lost, or still says starting');
};
scenarios.swapWhileInInputSession = async ctx => {
  const {app, swap} = await world(ctx, {live: true, fakeMic: 'tone', prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  await app.page.evaluate(() => { window.__voice.vctl.hear.on(); window.__voice.vctl.hear.keyword('ATTENTION'); });
  await app.waitFor('session open', () => window.__voice.vctl.sessionOpen());
  await swap(undefined, true, true);
  await app.waitFor('session carried on', () => window.__voice.vctl.sessionOpen(), undefined, 8000);
};
// A swap to the new version may come at any time, even mid-session, and everything resumes where it was (the core is serialized and restored): a reply half dictated, the open session and its pending timer
// are the old core's state, saved and loaded by the next build: the words said before the swap and after it are one reply, and no "tap to reload" is shown.
scenarios.swapMidReplyRestoresTheCore = async ctx => {
  const {app, swap} = await world(ctx, {live: true, fakeMic: 'tone', prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  await app.page.evaluate(() => { window.__voice.vctl.hear.on(); window.__voice.vctl.hear.keyword('ATTENTION'); });
  await app.waitFor('session open', () => window.__voice.vctl.sessionOpen());
  await app.page.evaluate(() => { window.__voice.vctl.hear.onset(1); });
  await swap(undefined, true, true);
  await app.waitFor('the core was restored', () => /voice core restored from the previous version \(session open\)/.test(window.__voice.log.text()), undefined, 8000);
  assert.ok(await app.page.evaluate(() => window.__voice.vctl.sessionOpen()), 'the session did not carry on');
  assert.ok(await app.page.evaluate(() => document.getElementById('banner').hidden), 'a reload banner was shown');
};

// Input must never be cut off by an update: a newer build waits for the end of the open reply and for its words, then swaps in by itself.
scenarios.swapWaitsForTheReply = async ctx => {
  const {fake, app, swap} = await endWordWorld(ctx, 'please fix the blue door', undefined, {live: true});
  const build = () => app.page.evaluate(() => window.__voice.build), first = await build();
  const mine = () => fake.messages.filter(m => m.sender_id === HUMAN && m.stream_id === IDS.AMH && /blue door/.test(m.content));
  await swap(undefined, false);
  await sleep(6000);
  assert.equal(await build(), first, 'the page changed version in the middle of a reply');
  fake.holdRelay(req => req.op === 'stt');   // the last words are slow
  await app.page.evaluate(() => { window.__micGain.gain.value = 0; window.__voice.vctl.hear.keyword('TOMATO'); });
  await sleep(6000);
  assert.equal(await build(), first, 'the page changed version while words of the reply were being transcribed');
  assert.equal(mine().length, 0, 'the transcript was not held: the test shows nothing');
  fake.holdRelay(false);
  await app.waitFor('the page runs the new build', b => window.__voice.build !== b, first, 40000);
  await sleep(1500);
  assert.equal(mine().length, 1, 'the reply was lost or sent twice');
};
// Several photos in a message, by the picker or dragged in; a dragged folder must not arrive as its path alone.
const PNG = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==', 'base64');
const pick = (app, names) => app.page.setInputFiles('#attach-input', names.map(name => ({name, mimeType: /pdf$/.test(name) ? 'application/pdf' : 'image/png', buffer: PNG})));
const tray = app => app.page.evaluate(() => [...document.querySelectorAll('#photos .photo')].map(x => `${x.title} ${x.dataset.state}`));
const ownPosts = fake => fake.messages.filter(m => m.sender_id === HUMAN && m.stream_id === IDS.AMH && m.subject === 'alpha').map(m => m.content);
const untilPosts = async (fake, n) => { for (let i = 0; i < 200 && ownPosts(fake).length < n; i++) await sleep(50); return ownPosts(fake); };
/** Drops onto the page what a browser hands over: `{name: size or {folder}}`, folders as entries whose reader gives two at a time. */
const dropOn = (app, tree) => app.page.evaluate(tree => {
  const file = (name, size) => { const f = new File([new Uint8Array(Math.min(size, 10))], name, {type: /png$/.test(name) ? 'image/png' : ''}); if (size > 10) Object.defineProperty(f, 'size', {value: size}); return f; };
  const entry = (name, v) => typeof v === 'number' ? {name, isDirectory: false, file: ok => ok(file(name, v))}
    : {name, isDirectory: true, createReader: () => { const left = Object.entries(v).map(([n, x]) => entry(n, x)); return {readEntries: ok => setTimeout(() => ok(left.splice(0, 2)))}; }};
  const e = new Event('drop', {bubbles: true, cancelable: true});
  Object.defineProperty(e, 'dataTransfer', {value: {types: ['Files'], items: Object.entries(tree).map(([n, v]) => ({kind: 'file', webkitGetAsEntry: () => entry(n, v), getAsFile: () => typeof v === 'number' ? file(n, v) : null}))}});
  document.getElementById('draft').dispatchEvent(e);
  return e.defaultPrevented;
}, tree);
scenarios.photosFromThePickerGoWithTheText = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: sideSeed});
  await pick(app, ['one.png', 'two.png', 'three.png', 'plan.pdf']);
  await app.waitFor('all uploaded', () => document.querySelectorAll('.photo[data-state="done"]').length === 4);
  assert.equal(await app.page.evaluate(() => document.getElementById('draft').value), '', 'links were put into the text box');
  await app.waitFor('previews', () => [...document.querySelectorAll('.photo img')].filter(i => i.naturalWidth).length === 3);
  await app.page.locator('.photo-x').nth(1).click();
  await app.page.fill('#draft', 'here they are');
  await app.page.locator('#send').click();
  const [post] = await untilPosts(fake, 1);
  assert.match(post, /^here they are\n\[one\.png\]\(\/user_uploads\/fake\/1\/\S+\)\n\[three\.png\]\(\/user_uploads\/fake\/3\/\S+\)\n\[plan\.pdf\]\(\/user_uploads\/fake\/4\/\S+\)$/);
  await sleep(500); assert.equal(ownPosts(fake).length, 1); assert.deepEqual(await tray(app), []);
  // a text so long that the links would not fit under Zulip's limit: they go in the next message
  await pick(app, ['long.png']); await app.waitFor('uploaded', () => document.querySelectorAll('.photo[data-state="done"]').length === 1);
  await app.page.fill('#draft', 'x'.repeat(9990)); await app.page.locator('#send').click();
  assert.deepEqual((await untilPosts(fake, 3)).slice(1).map(m => m.replace(/\(.*/, '').length), [9990, 10]);
  // photos alone are a message too
  await pick(app, ['four.png']); await app.waitFor('uploaded', () => document.querySelectorAll('.photo[data-state="done"]').length === 1);
  await app.page.locator('#send').click();
  assert.match((await untilPosts(fake, 4))[3], /^\[four\.png\]\(\S+\)$/);
  assert.deepEqual(app.errors, []);
};
scenarios.photosAndFoldersDraggedIn = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: sideSeed});
  assert.equal(await dropOn(app, {'a.png': 9, trip: {'b.png': 9, 'c.png': 9, 'notes.txt': 9, '.DS_Store': 9, day2: {'d.png': 9}}}), true, 'the browser would have shown the file itself');
  await app.waitFor('uploaded', () => document.querySelectorAll('.photo[data-state="done"]').length === 4);
  assert.deepEqual(await tray(app), ['a.png done', 'b.png done', 'c.png done', 'd.png done']);
  assert.match(await app.page.evaluate(() => document.getElementById('toast').textContent), /only pictures are added; other files left out: 1/);
  // too many, too big: said, never silently left out
  await dropOn(app, {'big.png': 60e6, ...Object.fromEntries(Array.from({length: 28}, (_, i) => [`p${i}.png`, 9]))});
  await app.waitFor('30 at most', () => document.querySelectorAll('.photo').length === 30);
  assert.match(await app.page.evaluate(() => document.getElementById('toast').textContent), /Too big.*big\.png.*At most 30.*2 not added/);
  // only the path of a folder arrives: said, not put into the text
  const prevented = await app.page.evaluate(() => { const e = new Event('drop', {bubbles: true, cancelable: true}); Object.defineProperty(e, 'dataTransfer', {value: {types: ['text/plain'], getData: () => 'file:///Users/someone/Desktop/photos'}}); document.getElementById('draft').dispatchEvent(e); return e.defaultPrevented; });
  assert.ok(prevented, 'the path went into the message'); assert.match(await app.page.evaluate(() => document.getElementById('toast').textContent), /paperclip/);
  assert.equal(ownPosts(fake).length, 0); assert.deepEqual(app.errors, []);
};
scenarios.textNeverWaitsForPhotos = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: sideSeed});
  let release = fake.hold((method, path) => path === 'user_uploads');
  await pick(app, ['slow.png', 'slower.png']);
  await app.page.fill('#draft', 'the text first'); await app.page.locator('#send').click();
  assert.deepEqual(await untilPosts(fake, 1), ['the text first'], 'the text waited for the upload');
  assert.deepEqual(await tray(app), ['slow.png waiting', 'slower.png waiting']);
  // in another conversation meanwhile: they still go where they were added
  await app.page.evaluate(() => { [...document.querySelectorAll('#topics li')].find(li => /beta/.test(li.textContent))?.click(); });
  release();
  assert.match((await untilPosts(fake, 2))[1], /^\[slow\.png\]\(\S+\)\n\[slower\.png\]\(\S+\)$/);
  await sleep(500); assert.equal(ownPosts(fake).length, 2);
  assert.equal(fake.messages.filter(m => m.sender_id === HUMAN && m.subject === 'beta').length, 0);
  assert.deepEqual(app.errors, []);
};
scenarios.spokenReplyNeverWaitsForPhotos = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: sideSeed});
  const release = fake.hold((method, path) => path === 'user_uploads');
  await pick(app, ['said.png']);
  await app.page.evaluate(() => window.__voice.sendLocal('a spoken reply', [{text: 'a spoken reply'}]));
  assert.deepEqual(await untilPosts(fake, 1), ['a spoken reply'], 'the reply waited for the upload, or its words changed');
  release();
  assert.match((await untilPosts(fake, 2))[1], /^\[said\.png\]\(\S+\)$/);
  assert.deepEqual(app.errors, []);
};
scenarios.photosSurviveAFailureAndASwap = async ctx => {
  const {fake, app, swap} = await world(ctx, {live: true, topic: 'alpha', seed: sideSeed});
  await pick(app, ['kept.png']); await app.waitFor('uploaded', () => document.querySelectorAll('.photo[data-state="done"]').length === 1);
  const release = fake.hold((method, path) => path === 'user_uploads');
  await pick(app, ['under way.png']); await sleep(300);
  await swap();
  assert.deepEqual(await tray(app), ['kept.png done', 'under way.png waiting'], 'a new version of the page lost files');
  release();
  await app.waitFor('uploaded by the new version', () => document.querySelectorAll('.photo[data-state="done"]').length === 2);
  await app.page.locator('#send').click();
  assert.match((await untilPosts(fake, 1))[0], /^\[kept\.png\]\(\S+\)\n\[under way\.png\]\(\S+\)$/);
  // no connection for the upload: it stays, marked, and goes by a tap on ↻
  await app.page.route('**/api/v1/user_uploads', r => r.abort());
  await pick(app, ['again.png']);
  await app.waitFor('failed', () => document.querySelector('.photo[data-state="failed"] .photo-again'), undefined, 20000);
  await app.page.unroute('**/api/v1/user_uploads');
  await app.page.locator('.photo-again').click();
  await app.waitFor('uploaded after all', () => document.querySelectorAll('.photo[data-state="done"]').length === 1);
  assert.deepEqual(app.errors, []);
};
// The event poll can die silently for a minute, and transcripts are then read back late. The page notices by its own post, whose event does not come, and polls anew.
scenarios.deadPollIsNoticedByOurOwnPost = async ctx => {
  const {fake, app} = await world(ctx);
  // the page's own poll must be the stalled one: a poll that ended just before left none to stall, and the next one was healthy (once in chromium)
  for (let stalled = false, i = 0; !stalled; i++) {
    assert.ok(i < 20, 'no poll could be stalled');
    await app.waitFor('a poll is open', () => window.__voice.events.info().pollAgeMs > 300, undefined, 15000);
    if (!fake.stallPolls()) continue;
    await sleep(200);
    stalled = await app.page.evaluate(() => window.__voice.events.info().pollAgeMs > 450);
  }
  const r = await app.page.evaluate(async () => { const t = performance.now(), r = await window.__voice.voice.ping(); return {ok: !!r.ok, ms: Math.round(performance.now() - t)}; });
  assert.ok(r.ok && r.ms < 6000, `the answer took ${r.ms} ms`);
  assert.match(await app.page.evaluate(() => window.__voice.log.text()), /the poll is dead/);
};
// The event of the page's own post came, and the poll after it died: the answer was ready soon and read back many seconds late, heard as silence inside a message.
scenarios.pollThatDiesAfterOurPostIsNoticed = async ctx => {
  const {fake, app} = await world(ctx);
  await app.waitFor('a poll is open', () => window.__voice.events.info().pollAgeMs > 300, undefined, 15000);
  await sleep(4000);   // the posts of the start are answered, and their own checks are over
  fake.holdRelay(req => req.op === 'ping');
  fake.stallPollWhen(() => true);
  setTimeout(() => fake.holdRelay(false), 1000);
  const r = await app.page.evaluate(async () => { const t = performance.now(), r = await window.__voice.voice.ping(); return {ok: !!r.ok, ms: Math.round(performance.now() - t)}; });
  assert.ok(r.ok && r.ms < 5500, `the answer took ${r.ms} ms`);
  assert.match(await app.page.evaluate(() => window.__voice.log.text()), /the poll may be dead/);
};
// Speech requests that failed on the network took the poll with them, noticed only seconds later. A post that fails on the network asks the poll again at once.
scenarios.failedPostAsksThePollAgain = async ctx => {
  const {app} = await world(ctx);
  await app.waitFor('a poll is open', () => window.__voice.events.info().pollAgeMs > 500, undefined, 15000);
  await app.page.route('**/api/v1/messages', r => r.request().method() === 'POST' ? r.abort() : r.fallback());
  const r = await app.page.evaluate(async () => { const r = await window.__voice.voice.ping(); return {ok: !!r.ok, log: window.__voice.log.text()}; });
  assert.equal(r.ok, false);
  assert.match(r.log, /kick: a post failed on the network/);
  await app.page.unroute('**/api/v1/messages');
  await app.waitFor('live again', () => window.__voice.events.info().state === 'live' && !window.__voice.events.info().loading, undefined, 3000);
  assert.ok(await app.page.evaluate(async () => !!(await window.__voice.voice.ping()).ok), 'the next request failed');
};
// Seen on a phone: the page asked for no events until its history was loaded (over 10 s), so speech and keywords the relay had long answered were read late.
scenarios.relayAnswersComeWhileTheHistoryLoads = async ctx => {
  const {fake, app} = await world(ctx);
  const release = fake.hold((method, path, p) => method === 'GET' && path === 'messages' && !JSON.stringify(p.narrow).includes(String(IDS.RELAY)));
  await app.page.reload();
  await app.waitFor('registered', () => window.__voice?.events.info().queueId, undefined, 15000);
  const r = await app.page.evaluate(async () => { const t = performance.now(), r = await window.__voice.voice.ping(); return {ok: !!r.ok, ms: Math.round(performance.now() - t), loading: window.__voice.events.info().loading}; });
  fake.post({topic: 'alpha', content: report('Posted meanwhile')});
  await sleep(500);
  release();
  assert.ok(r.ok && r.loading && r.ms < 3000, `the answer took ${r.ms} ms (still loading: ${r.loading})`);
  await app.waitFor('the message posted meanwhile is shown', () => !window.__voice.events.info().loading && [...document.querySelectorAll('#feed .msg')].filter(m => m.textContent.includes('Posted meanwhile')).length === 1, undefined, 10000);
  // WebKit reports the poll that the reload cut off as an error of the page
  assert.deepEqual(app.errors.filter(e => !/api\/v1\/events\?.* due to access control checks/.test(e)), []);
};
// The same case: the relay's own speech for the message was ready seconds after the wait began, but only the page's own request, late by the network, ended the wait.
scenarios.preparedSpeechEndsTheWait = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  const asked = []; fake.holdRelay(req => req.op === 'tts' && !!asked.push(req));   // the page's own requests are never answered
  const id = fake.post({topic: 'alpha', content: report('Made ahead')});
  for (let i = 0; i < 100 && !asked.length; i++) await sleep(100);
  assert.ok(asked.length, 'no speech was asked for');
  await sleep(300);
  const first = asked.find(r => !r.ahead);
  fake.postPrepared(id, ['Another wording.']);   // speech of an older wording ends no wait
  await sleep(700);
  assert.equal(await app.page.evaluate(() => window.__voice.player.snapshot().status), 'loading');
  fake.postPrepared(id, first.texts);
  await app.waitFor('the prepared speech plays', () => window.__voice.player.snapshot().status === 'playing', undefined, 3000);
  assert.deepEqual(app.errors, []);
};
// Sounds must not pile up and play all at once at the unlock: prompts and tones the phone froze while locked (playing, but not moving) must not sound then.
scenarios.frozenSoundsStayOffAfterTheUnlock = async ctx => {
  const {app} = await world(ctx);
  await app.unlock();
  const left = await app.page.evaluate(async () => {
    const real = HTMLMediaElement.prototype.play, frozen = new Set(); let locked = true;
    HTMLMediaElement.prototype.play = function () { if (locked && !this.loop) { frozen.add(this); this.playbackRate = 0; } return real.call(this); };
    const p = window.__voice.player; p.say('beta'); p.earcon([440, 550], 0.2);
    await new Promise(r => setTimeout(r, 6000));
    locked = false; for (const el of frozen) el.playbackRate = 1;   // the unlock
    return {n: frozen.size, sounding: [...frozen].filter(el => !el.paused).length};
  });
  assert.ok(left.n > 0, 'no sound was frozen');
  assert.equal(left.sounding, 0, 'a sound given up on went on at the unlock');
  assert.match((await app.log()), /not over after/);
  assert.match((await app.log()), /stalled: sound of \d+ms not begun after 1 s: page visible, .*it moved 0\.00s, microphone clock/);
};
// Words said near the end of a reply must not be lost: the last words cannot be transcribed (3 tries, each refused). The reply goes with their audio, once.
scenarios.failedTranscriptionSendsTheAudio = async ctx => {
  const {fake, app} = await endWordWorld(ctx, null);
  const sends = []; fake.holdRelay(req => { if (req.op === 'send') sends.push(req); return false; });
  await app.page.evaluate(() => { window.__micGain.gain.value = 0; window.__voice.vctl.hear.keyword('TOMATO'); });
  for (let i = 0; i < 90 && !sends.length; i++) await sleep(500);
  await sleep(2000);
  assert.deepEqual(sends.map(s => s.items.some(i => i.uri)), [true], `the reply did not go once with its audio: ${JSON.stringify(sends.map(s => s.items))}`);
};

// The command word was less sensitive just after leaving command mode: the command spotter was rebuilt (~900 ms, page blocked) after every command. Mode changes never rebuild it
// while the phrase list is the same, and "skip backward"/"skip forward" are not spotted on-device (the number after them would be lost).
scenarios.commandModeDoesNotRebuildTheSpotter = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', prefs: {'voice2-vc': true, 'voice2-kws': true}, fakeMic: 'tone', seed: fake => {
    fake.post({topic: 'alpha', content: report('Here'), unread: false}); fake.post({topic: 'beta', content: report('There'), unread: false});
  }});
  await app.unlock();
  await app.waitFor('spotter ready', () => window.__voice.log.text().includes('kws    ready in'), undefined, 30000);
  await app.page.evaluate(() => window.__voice.vctl.hear.on());
  const builds = () => app.page.evaluate(() => (window.__voice.log.text().match(/command spotter: \d+ phrases/g) ?? []).length);
  for (let i = 0; i < 3; i++) {
    await app.page.evaluate(() => window.__voice.vctl.hear.keyword('TORNADO'));
    await sleep(600);
    await app.page.evaluate(() => window.__voice.vctl.hear.keyword('TOMATO'));
    await sleep(1700);   // past the repeat window
  }
  fake.post({topic: 'delta', content: report('A new agent appears'), unread: false});   // the agent list changes: the on-device phrases must not
  await sleep(1500);
  await app.page.evaluate(() => window.__voice.vctl.hear.keyword('TORNADO'));
  await sleep(800);
  assert.ok(await builds() <= 1, `the command spotter was rebuilt ${await builds()} times for 3 mode changes`);
  const text = await app.page.evaluate(() => window.__voice.log.text());
  assert.ok(!/skip (forward|backward)/.test((text.match(/command spotter: .*/g) ?? []).join()), 'skip phrases are spotted on-device');
};

// Sending the log by voice seemed to do nothing (the relay received none): every command, said after the command word with no pause, reaches its action.
const commandWorld = async (ctx, extra = {}) => {
  const w = await world(ctx, {topic: 'alpha', prefs: {'voice2-vc': true, 'voice2-kws': true}, fakeMic: 'tone', seed: fake => {
    fake.post({topic: 'alpha', content: report('Here'), unread: false}); fake.post({topic: 'beta', content: report('There'), unread: false}); fake.post({topic: 'gamma', content: report('New one')});
  }, ...extra});
  await w.app.unlock();
  await w.app.waitFor('spotter ready', () => window.__voice.log.text().includes('kws    ready in'), undefined, 30000);
  await w.app.page.evaluate(() => window.__voice.vctl.hear.on());
  return w;
};
const inCommand = async (app, said) => {   // the command word, then the command (as the transcript delivers it), nothing in between
  await app.page.evaluate(() => window.__voice.vctl.hear.keyword('TORNADO'));
  await app.page.evaluate(t => window.__voice.vctl.hear.commands(t), said);
};
// web-tests, WebKit: the command spotter's worker crashed as it was built, and commands stayed unspotted until the phrases changed.
scenarios.commandSpotterIsBuiltAgainAfterACrash = async ctx => {
  const {app} = await commandWorld(ctx, {fakeMic: 'silent'});
  await app.waitLog(/command spotter: \d+ phrases/, 40000);
  const ms = await app.page.evaluate(async () => {
    const real = Worker.prototype.postMessage; let crashes = 0;
    Worker.prototype.postMessage = function (m, ...rest) {
      if (m?.type === 'build' && m.which === 'cmd' && crashes-- > 0) return void this.dispatchEvent(new MessageEvent('message', {data: {type: 'error', message: 'made-up crash'}}));
      return real.call(this, m, ...rest);
    };
    // the page's own command list, changed at the same moment, replaces this build, which then answers 0 (chromium, web-tests of 869661f): asked again, with a new crash
    for (let i = 0, ms = 0; ; i++) { crashes = 1; ms = await window.__voice.vctl.kws.setCommands([{tag: 'X' + i, text: 'switch to beta'}]); if (ms > 0 || i === 3) return ms; await new Promise(r => setTimeout(r, 1000)); }
  });
  assert.ok(ms > 0, `not built again (${ms})`);
  assert.match(await app.page.evaluate(() => window.__voice.log.text()), /command worker: made-up crash/);
};
scenarios.commandSendLog = async ctx => {
  const {fake, app} = await commandWorld(ctx);
  await inCommand(app, 'Send log to server.');
  await app.waitFor('a log reached the relay', () => true);
  await sleep(1500);
  assert.ok(fake.relayRequests.some(r => r.op === 'log'), 'send log: the relay got no log');
};
// the log's quotes and newlines double when JSON-encoded: a long, quote-heavy log must still go through under Zulip's 10000-character message limit
scenarios.sendLogQuoteHeavyLog = async ctx => {
  const {fake, app} = await commandWorld(ctx);
  await app.page.evaluate(() => { for (let i = 0; i < 400; i++) window.__voice.log('vc', `heard "quoted \\"text\\" number ${i}" (speech ${i}ms)\n"x"`); });
  await inCommand(app, 'Send log to server.');
  await sleep(2500);
  const logs = fake.relayRequests.filter(r => r.op === 'log');
  assert.ok(logs.length >= 1, 'a quote-heavy log never reached the relay');
};

// Recent voice is recorded and can be played back; a sent log carries it, but not on a cellular network:
// with "Keep recent voice" on and the microphone open, a sent log is followed by a log carrying the recent voice upload; the debug sheet plays the segments;
// on cellular the audio stays on the phone and the log says why.
scenarios.recentVoiceGoesWithALog = async ctx => {
  const {fake, app} = await world(ctx, {fakeMic: 'tone', prefs: {'voice2-recent': true}});
  await app.page.locator('#mic').click();
  await app.waitFor('recording', () => document.getElementById('composer').classList.contains('rec'));
  await sleep(2500);
  if (process.env.BROWSER === 'webkit' && await app.page.evaluate(() => /no MediaRecorder for audio here/.test(window.__voice.log.text()))) return console.log('SKIP recentVoiceGoesWithALog: this WebKit build has no MediaRecorder for audio (an iPhone has one)');
  await app.page.evaluate(() => { document.getElementById('debug-sheet').showModal(); document.getElementById('dbg-recent').click(); });
  await app.waitFor('a playable segment', () => document.querySelectorAll('#recent-list audio').length >= 1, undefined, 8000);
  await app.page.evaluate(() => document.getElementById('dbg-send').click());
  await app.waitFor('recent voice sent', () => window.__voice.log.lines().some(l => l.cat === 'recent' && /recent voice sent/.test(l.msg)), undefined, 10000);
  const withAudio = fake.relayRequests.filter(r => r.op === 'log' && r.audio);
  assert.equal(withAudio.length, 1, 'one log carries the recent voice');
  assert.ok(withAudio[0].audio.startsWith('/user_uploads/') && /segments from/.test(withAudio[0].text));
  await app.page.evaluate(() => Object.defineProperty(navigator, 'connection', {value: {type: 'cellular'}, configurable: true}));
  await app.page.evaluate(() => document.getElementById('dbg-send').click());
  await app.waitFor('skipped on cellular', () => window.__voice.log.lines().some(l => l.cat === 'recent' && /not uploaded: metered/.test(l.msg)), undefined, 10000);
  assert.equal(fake.relayRequests.filter(r => r.op === 'log' && r.audio).length, 1, 'no audio on cellular');
};

// Every command, said right after the command word (no pause), reaches its action with the real spotter configuration.
scenarios.commandsEndToEnd = async ctx => {
  const {fake, app} = await commandWorld(ctx);
  const cur = () => app.page.evaluate(() => window.__voice.current());
  const logHas = re => app.page.evaluate(src => new RegExp(src).test(window.__voice.log.text()), re.source);
  const gap = () => sleep(1700);   // past the repeat window of the command word
  await inCommand(app, 'Switch next.');
  await app.waitFor('switched to the unread thread', () => window.__voice.current() === 'gamma'); await gap();
  await inCommand(app, 'Switch back.');
  await app.waitFor('switched back', () => window.__voice.current() === 'alpha'); await gap();
  await inCommand(app, 'Switch to beta.');
  await app.waitFor('switched to beta', () => window.__voice.current() === 'beta'); await gap();
  await inCommand(app, 'Skip back 3.');
  await app.waitFor('skip back 3', () => /navigate previous x3/.test(window.__voice.log.text())); await gap();
  await inCommand(app, 'Skip backward three times.');
  await app.waitFor('skip backward three times', () => (window.__voice.log.text().match(/navigate previous x3/g) ?? []).length >= 2); await gap();
  await inCommand(app, 'Next message.');
  await app.waitFor('next message', () => /navigate next message x1/.test(window.__voice.log.text())); await gap();
  await inCommand(app, 'Send log to server.');
  await app.waitFor('send log', () => true); await sleep(1500);
  assert.ok(fake.relayRequests.some(r => r.op === 'log'), 'send log did nothing');
};

// Command mode could not be entered and start words were missed (phone, very quiet speech): the microphone is asked for without noise suppression (iOS voice processing
// gates quiet speech), and the speech gate sits below such levels.
scenarios.microphoneKeepsQuietSpeech = async ctx => {
  const {app} = await world(ctx, {fakeMic: 'tone', prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  await app.waitFor('microphone open', () => window.__voice.vctl.recorder.micOpen());
  const c = await app.page.evaluate(() => window.__gumConstraints?.audio);
  assert.deepEqual([c?.echoCancellation, c?.noiseSuppression, c?.autoGainControl], [true, false, true], 'microphone constraints: ' + JSON.stringify(c));
};

// (b) b13da3e: Zulip lists the human's own API posts as unread and omits `sender_ids`, so threads counted them unread and sorted by unread instead of by priority.
scenarios.ownUnreadAtRegistrationIsNotUnread = async ctx => {
  const {fake, app} = await world(ctx, {seed: fake => {
    for (const topic of ['alpha', 'beta']) { fake.post({topic, content: report('Old'), unread: false}); fake.post({sender: HUMAN, topic, content: 'my answer, posted through the API', unread: true}); }
    fake.post({topic: 'gamma', content: report('News')});   // the only real unread
    fake.setPriorities({beta: 1, alpha: 2, gamma: 3});
  }});
  await app.waitLog(/voice\s+ok/);
  await app.waitFor('threads listed', () => window.__voice.model.topics().length === 3);
  assert.deepEqual(await app.threads(), [{name: 'gamma', unread: 1}, {name: 'beta', unread: 0}, {name: 'alpha', unread: 0}]);
  await sleep(500);   // the flag call is fire-and-forget
  assert.ok(fake.messages.filter(m => m.sender_id === HUMAN).every(m => fake.isRead(m.id)), 'the human\'s own messages stay unread on the server');
};

// Sending a message must not mark everything read: a reply of the human's (here from another client) marks nothing read, in its thread or in others.
// It replaces (c) 4d01756, which asserted the opposite.
scenarios.replyMarksNothingRead = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'beta', seed: fake => fake.post({topic: 'beta', content: report('Else')})});
  const steps = [{at: 0, do: 'post', topic: 'alpha', content: report('One')}, {at: 100, do: 'post', topic: 'alpha', content: report('Two')}];
  await fake.replay(steps);
  await app.waitFor('two unread in alpha', () => window.__voice.model.unreadAgentMessages('alpha').length === 2);
  await fake.replay([{at: 0, do: 'post', sender: HUMAN, topic: 'alpha', content: 'reply from the neovim client'}]);
  await sleep(1500);
  const others = fake.messages.filter(m => m.sender_id !== HUMAN && ['alpha', 'beta'].includes(m.subject));
  assert.ok(others.length >= 3);
  assert.deepEqual(others.filter(m => fake.isRead(m.id)).map(m => m.subject + ':' + m.id), [], 'a reply marked messages read on the server');
  assert.equal(await app.page.evaluate(() => window.__voice.model.unreadAgentMessages('alpha').length), 2, 'a reply marked alpha read in the page');
};

// A heard message must not play again after a send: amh deletes a heard message and reposts it under a new id (changed footer, Chinese text, short text).
// The repost stays read in the page and on the server, and is never played; the human's reply changes nothing else.
scenarios.heardMessageRepostedAfterSendIsNotReplayed = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha'});
  const heard = ['The build finished with two warnings today and the tests pass.\n\nPending: one item', '构建完成了两个警告请查看结果然后告诉我下一步怎么做 待办一项', 'All done now.'];
  const again = ['The build finished with two warnings today and the tests pass.\n\nPending: two items', '构建完成了两个警告请查看结果然后告诉我下一步怎么做 待办两项', 'All done now.'];
  for (let i = 0; i < heard.length; i++) {
    const id = fake.post({topic: 'alpha', content: heard[i], unread: false});
    await app.waitFor('shown', t => document.body.textContent.includes(t), heard[i].slice(0, 12));
    await fake.replay([{at: 0, do: 'post', sender: HUMAN, topic: 'alpha', content: 'reply ' + i}]);
    fake.remove(id);
    const id2 = fake.post({topic: 'alpha', content: again[i]});
    await sleep(1200);
    assert.equal(await app.page.evaluate(() => window.__voice.model.unreadAgentMessages('alpha').length), 0, `repost ${i} of a heard message is unread`);
    assert.ok(!/audio\s+start/.test(await app.page.evaluate(() => window.__voice.log.text())), `repost ${i} was played`);
  }
};

// With an unstable connection the previous agent message could be replayed after an input ended:
// amh replaces a message (new footer) by deleting it and posting the new text; when that happened while the event queue was lost, the page never saw the deletion,
// so on re-registering the reposted text was a new unread message and was read aloud again. The reload now notices the vanished message and the core matches its replacement.
scenarios.replacedDuringDropIsNotReplayed = async ctx => {
  const {fake, app} = await world(ctx, {fakeOpts: {ttsMsPerChunk: 300}});
  await app.unlock();
  const text = 'The build finished with two warnings today and the tests pass.\n\nPending: one item';
  const x = fake.post({topic: 'alpha', content: text});
  await app.waitFor('heard', id => new RegExp(`audio\\s+start ${id}:0`).test(window.__voice.log.text()), x);
  await app.waitFor('idle', () => window.__voice.player.snapshot().status === 'idle', undefined, 15000);
  await app.waitFor('read sent', id => !window.__voice.model.unreadAgentMessages('alpha').length, x);
  for (let i = 0; i < 100 && !fake.isRead(x); i++) await sleep(50);
  let held = false;
  const release = fake.hold((m, path) => path === 'events' && (held = true));
  fake.post({topic: 'beta', content: 'wake the poll', unread: false});
  for (let i = 0; i < 100 && !held; i++) await sleep(50);
  assert.ok(held, 'no poll held');
  fake.remove(x);   // the agent replaces its message while the page hears nothing
  const x2 = fake.post({topic: 'alpha', content: text.replace('one item', 'two items')});
  fake.expireQueue();
  release();
  await app.waitFor('shown', id => window.__voice.model.find(id), x2, 15000);
  await sleep(2500);
  if (process.env.DBG) console.log((await app.page.evaluate(() => window.__voice.log.text())).slice(-2500));
  assert.ok(!(await app.page.evaluate(id => new RegExp(`audio\\s+start ${id}:0`).test(window.__voice.log.text()), x2)), 'the replacement of a heard message was played after the reconnect');
};

// (d) a229bdf: after a connection drop while waiting for audio, playback resumes by itself on reconnect (it used to stop and need a tap). Now offline is said ("connection lost"), not the waiting sound.
scenarios.dropWhileLoadingResumesOnReconnect = async ctx => {
  const {fake, app} = await world(ctx, {fakeOpts: {ttsMsPerChunk: 500}});
  await app.unlock();
  const first = fake.post({topic: 'alpha', content: report('First')});
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing');
  // The last part of the first message plays before the relay is held, so only the second message can be loading: the first one loading between two parts was taken for it,
  // the tap below then paused the first, rightly, and nothing played after the reconnect (4 of 32 runs in WebKit)
  const last = (await app.player()).queued - 1;
  await app.waitFor('the last part of the first message plays', k => new RegExp(`audio\\s+start ${k}\\b`).test(window.__voice.log.text()), `${first}:${last}`);
  const waits = await app.logCount('waiting sound on');
  fake.holdRelay(true);   // the relay is slow for the second message
  const second = fake.post({topic: 'alpha', content: report('Second')});
  await app.waitFor('loading the second message', () => window.__voice.player.snapshot().status === 'loading', undefined, 15000);
  await app.waitFor('waiting sound on', n => window.__voice.log.text().split('waiting sound on').length - 1 > n, waits, 15000);
  fake.setFault('down');
  await app.waitFor('offline', () => document.body.classList.contains('offline'), undefined, 30000);
  assert.ok(await app.page.evaluate(() => document.body.classList.contains('offline')), 'page shows offline');
  // a play tap always changes state or shows feedback: offline and waiting, a tap says so
  await app.page.locator('#play').click({force: true});
  assert.ok(await app.page.evaluate(() => !document.getElementById('toast').hidden || document.getElementById('tap-flash').textContent !== ''), 'a play tap while waiting for the connection gave no feedback');
  assert.equal((await app.player()).status, 'loading', 'the tap changed the reading that waits for the connection');
  fake.clearFault(); fake.holdRelay(false);
  await app.waitFor('second message plays after the reconnect', id => new RegExp(`audio\\s+start ${id}:0`).test(window.__voice.log.text()), second, 20000);
};

// Slow playback should be reported by the client itself:
// a wait for audio over 8 s sends "auto: slow playback" with the breakdown (TTS round trip and its parts) and the log lines around it, by itself.
scenarios.slowPlaybackReportsItself = async ctx => {
  const {fake, app} = await world(ctx, {fakeOpts: {ttsMsPerChunk: 500}});
  await app.unlock();
  fake.holdRelay(req => req.op === 'tts');   // a slow TTS
  const m = fake.post({topic: 'alpha', content: report('Slow one')});
  await app.waitFor('loading', () => window.__voice.player.snapshot().status === 'loading', undefined, 15000);
  await new Promise(r => setTimeout(r, 8500));
  fake.holdRelay(false);
  await app.waitFor('it plays', id => new RegExp(`audio\\s+start ${id}:0`).test(window.__voice.log.text()), m, 20000);
  const deadline = Date.now() + 10000;
  let rep;
  while (!(rep = fake.relayRequests.find(r => r.op === 'log' && /^auto: slow playback/.test(r.label))) && Date.now() < deadline) await new Promise(r => setTimeout(r, 200));
  assert.ok(rep, 'no automatic slow-playback report');
  assert.match(rep.text, /^wait \d+:0 total=\d+ms active=\d+ms held=\d+ms errors=0 .*tts-sent .*tts-back \+\d+ms\(rt=\d+ post=\d+ .*canplay .*play\(\)/, rep.text.slice(0, 400));
  assert.match(rep.text, /--- log from \d+ s back ---[^]*idle -> loading/, 'the log lines around the wait');
};

// (g) the waiting sound starts right after 150 ms of loading (not after 5 s) and stops the moment the audio plays; loads under 150 ms stay silent (by the threshold).
scenarios.loadingSoundStartsAtOnce = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  fake.post({topic: 'alpha', content: report('First')});
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing');
  const ons = () => app.page.evaluate(() => (window.__voice.log.text().match(/waiting sound on/g) || []).length), before = await ons();
  const first = await app.page.evaluate(() => window.__voice.player.snapshot().queued);   // the first message's chunks: its own short load between two of them (50 ms, warmed) is not the one under test
  fake.holdRelay(true);
  const second = fake.post({topic: 'alpha', content: report('Second')});
  await app.waitFor('loading the second message', n => { const s = window.__voice.player.snapshot(); return s.status === 'loading' && s.index >= n; }, first, 15000);
  const t0 = Date.now();
  await app.waitFor('waiting sound on', n => (window.__voice.log.text().match(/waiting sound on/g) || []).length > n, before, 3000);
  assert.ok(Date.now() - t0 < 3000, 'the waiting sound came late');
  assert.ok(await app.page.evaluate(() => window.__voice.player.ambientOn()), 'the waiting sound is not playing');
  fake.holdRelay(false);
  await app.waitFor('second message plays', id => new RegExp(`audio\\s+start ${id}:0`).test(window.__voice.log.text()), second, 20000);
  await app.waitFor('waiting sound off', () => !window.__voice.player.ambientOn(), undefined, 3000);
};

// The waiting sound played at random while idle: three ways it played on with nothing loading.
// (1) a live swap while audio loaded: the restored core still believed it loaded, and the new player, idle, never said otherwise (it reports changes only).
scenarios.swapWhileLoadingLeavesNoWaitingSound = async ctx => {
  const {fake, app, swap} = await world(ctx, {live: true, prefs: {'voice2-autoplay': false}});   // no autoplay: the new build starts no reading of its own
  await app.unlock();
  fake.holdRelay(true);
  fake.post({topic: 'alpha', content: report('Held')});
  await app.waitFor('message shown', () => document.querySelectorAll('.msg').length === 1);
  await app.page.locator('#play').click();
  await app.waitFor('waiting sound on', () => /waiting sound on/.test(window.__voice.log.text()), undefined, 15000);
  await swap(text => text.replace('if (handoff.wasPlaying) setTimeout(resumeAfterPause, 300);', ''));   // the new player does not carry the reading on: idle
  await app.waitFor('the core was restored', () => /voice core restored from the previous version/.test(window.__voice.log.text()), undefined, 8000);
  await app.page.evaluate(() => window.__voice.vctl.autoplayChanged());   // any later event lets the core act on what it believes (here: a config push)
  await sleep(2000);
  const st = await app.page.evaluate(() => ({status: window.__voice.player.position().status, on: window.__voice.player.ambientOn(), log: window.__voice.log.text().slice(-1500)}));
  assert.ok(!['loading', 'error'].includes(st.status), `the new player loads (${st.status}): not the case under test`);
  assert.ok(!st.on, 'the waiting sound plays on an idle player after the swap\n' + st.log);
  fake.holdRelay(false);
};
// (2) the shell carried out a nested step's stop before the outer step's waiting sound started: that sound then played on, and nothing stopped it.
scenarios.reportDuringWaitingSoundStartIsHandledAfterIt = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  await app.page.evaluate(() => {   // the player reports "no longer loading" at once, from inside the start of the waiting sound
    const p = window.__voice.player, ambient = p.ambient; let once = true;
    p.ambient = on => { if (on && once) { once = false; window.__voice.vctl.loading(false); } return ambient(on); };
  });
  fake.holdRelay(true);
  fake.post({topic: 'alpha', content: report('Held')});
  await app.waitFor('waiting sound on', () => /waiting sound on/.test(window.__voice.log.text()), undefined, 15000);
  await app.waitFor('the waiting sound is stopped', () => !window.__voice.player.ambientOn(), undefined, 2000).catch(async () => assert.fail('the waiting sound plays on after the core stopped it\n' + await app.page.evaluate(() => window.__voice.log.text().slice(-1500))));
  fake.holdRelay(false);
};
// (3) the looping element started by something else (the OS, media keys) is logged and paused.
scenarios.waitingSoundStartedByTheOsIsPaused = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  await app.page.evaluate(() => { const play = HTMLMediaElement.prototype.play; HTMLMediaElement.prototype.play = function () { if (this.loop) window.__ringback = this; return play.call(this); }; });
  fake.holdRelay(true);
  const m = fake.post({topic: 'alpha', content: report('Held')});
  await app.waitFor('waiting sound on', () => /waiting sound on/.test(window.__voice.log.text()), undefined, 15000);
  fake.holdRelay(false);
  await app.waitFor('it plays', id => new RegExp(`audio\\s+start ${id}:0`).test(window.__voice.log.text()), m, 20000);
  await app.waitFor('waiting sound off', () => !window.__voice.player.ambientOn(), undefined, 3000);
  assert.ok(await app.page.evaluate(() => !!window.__ringback), 'the ringback element was not found');
  await app.page.evaluate(() => { window.__ringback.play().catch(() => {}); });   // what a media key does
  await app.waitFor('logged and paused', () => /waiting sound started by something else/.test(window.__voice.log.text()) && window.__ringback.paused, undefined, 3000);
};

// After "next message" the waiting sound played for a long time: the chunk waited for and the look-ahead went as two requests that
// raced; the relay rendered the look-ahead first. The look-ahead request says so (`ahead`), the one waited for does not: the relay renders it first (guest-isolation.mjs).
scenarios.lookAheadRequestIsMarked = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  fake.post({topic: 'alpha', content: report('Cold start')});
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing', undefined, 15000);
  const tts = fake.relayRequests.filter(r => r.op === 'tts' && !r.proactive);
  assert.ok(tts.length >= 2, 'expected the chunk waited for and the look-ahead as two requests: ' + JSON.stringify(tts.map(r => r.texts?.length)));
  const [a, b] = tts;   // in the order they reached the relay, which is the race
  assert.equal([a, b].filter(r => r.ahead === true).length, 1, 'exactly one of the two is look-ahead: ' + JSON.stringify([a, b].map(r => ({n: r.texts?.length, ahead: r.ahead}))));
  assert.ok([a, b].find(r => r.ahead === undefined).texts.length <= [a, b].find(r => r.ahead).texts.length, 'the chunk waited for is the small request');
};

// Several short messages to read at once: the first piece of each was asked for as if the human waited for it, and the relay made a later one first (seconds more before the first sound).
scenarios.onlyTheFirstMessageIsWaitedFor = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: fake => { for (const n of ['One', 'Two', 'Three', 'Four']) fake.post({topic: 'alpha', content: `[alpha] ${n}\n\nMessage ${n} is short.`}); }});
  await app.waitFor('messages shown', () => document.getElementById('feed').textContent.includes('Message Four'));
  const asked = []; fake.holdRelay(req => req.op === 'tts' && !!asked.push(req));
  await app.page.locator('#feed .msg', {hasText: 'Message One'}).click();   // the first tap: read from here
  await app.waitFor('loading', () => window.__voice.player.snapshot().status === 'loading');
  await sleep(500);
  const tts = asked.filter(r => !r.proactive && !r.warm);
  assert.ok(tts.length >= 2, 'expected look-ahead beside the piece waited for: ' + JSON.stringify(tts.map(r => r.texts)));
  assert.deepEqual(tts.filter(r => !r.ahead).map(r => r.texts.join(' ').match(/One|Two|Three|Four/)?.[0]), ['One'], JSON.stringify(tts.map(r => [r.ahead, r.texts])));
  fake.holdRelay(false);
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing', undefined, 10000);
  assert.deepEqual(app.errors, []);
};

// Playback sometimes took very long: a clip prepared minutes before it was played had a dead link ("load error
// code=4"), and its speech was made again (seconds, and the relay's queue). A link too old is renewed when the clip is loaded: no error, no speech made twice.
scenarios.preparedClipPlaysAfterItsLinkExpired = async ctx => {
  const {fake, app} = await world(ctx, {fakeOpts: {ttsMsPerChunk: 4000}});
  await app.unlock();
  fake.holdRelay(req => req.op === 'tts' && req.ahead === true);
  fake.post({topic: 'alpha', content: report('Prepared early')});
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing', undefined, 15000);
  await app.page.click('#play', {force: true});   // paused: nothing is loaded ahead, as on a phone whose page is hidden
  await app.waitFor('paused', () => window.__voice.player.snapshot().status === 'paused', undefined, 3000);
  fake.holdRelay(false);   // the next chunks are prepared now, with their link
  await sleep(1000);
  fake.expireLinks();
  await app.page.evaluate(() => { const real = Date.now; Date.now = () => real() + 40000; });
  await app.page.click('#play', {force: true});
  await app.waitFor('the prepared chunk plays', () => { const p = window.__voice.player.snapshot(); return p.status === 'playing' && p.index >= 1; }, undefined, 15000);
  assert.doesNotMatch(await app.page.evaluate(() => window.__voice.log.text()), /load error/);
  const texts = fake.relayRequests.filter(r => r.op === 'tts').flatMap(r => r.texts);
  assert.equal(new Set(texts).size, texts.length, 'speech made twice: ' + JSON.stringify(texts.map(t => t.slice(0, 20))));
};

// Playback sometimes took very long: the next chunk was inside a look-ahead request still rendering;
// it is asked for alone as soon as it is waited for, and plays while the look-ahead is still on its way
scenarios.waitedForChunkInsideLookAheadIsAskedForAlone = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  fake.holdRelay(req => req.op === 'tts' && req.ahead === true);   // the look-ahead never answers
  fake.post({topic: 'alpha', content: report('Slow look-ahead')});
  await app.waitFor('second chunk plays', () => { const s = window.__voice.player.snapshot(); return s.status === 'playing' && s.index >= 1; }, undefined, 25000);
  assert.match(await app.page.evaluate(() => window.__voice.log.text()), /is waited for inside a look-ahead request: asked for alone/);
  fake.holdRelay(false);
};

// In the relay, texts were asked for in two requests at once. Reading that starts a little earlier asked again for the chunks a request already held.
scenarios.chunksBeingMadeAreNotAskedForAgain = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  const asked = []; fake.holdRelay(req => { if (req.op === 'tts') asked.push(...req.texts); return req.op === 'tts'; });   // nothing is made yet
  await app.page.evaluate(() => {
    const items = Array.from({length: 6}, (_, idx) => ({msgId: 990001, idx, text: `Chunk number ${idx} says something of its own.`})), p = window.__voice.player;
    p.play(items, 2); setTimeout(() => p.play(items, 0), 300);
  });
  await sleep(1500);
  const texts = asked.filter(t => t.startsWith('Chunk number'));
  fake.holdRelay(false);
  assert.ok(texts.some(t => t.includes('number 0')) && texts.some(t => t.includes('number 3')), 'the chunks were not asked for: ' + JSON.stringify(texts));
  assert.equal(new Set(texts).size, texts.length, 'asked for twice: ' + JSON.stringify(texts));
};

// (e) e4a8946: the page never starts more Zulip calls than its cap in any minute, however many user actions and events ask for them.
scenarios.callCap = async ctx => {
  const {fake, app} = await world(ctx);
  await app.page.evaluate(() => { for (let i = 0; i < 250; i++) window.__voice.zulip.call('GET', 'users/me'); });   // far more than one minute's cap, at once
  for (let i = 0; i < 15; i++) { await app.page.locator('#draft').fill('typed ' + i); await app.submit(); }   // real user actions meanwhile
  for (let i = 0; i < 20; i++) fake.post({topic: 'alpha', content: report('N' + i), unread: false});   // and events
  await sleep(10000);
  const peak = fake.maxCallsPerMinute();
  assert.ok(peak <= 100, `${peak} calls reached Zulip within one minute (cap 100)`);
  assert.ok(peak >= 50, `the burst never reached Zulip (${peak} calls); the scenario tests nothing`);
};

// (e) e4a8946: a 429 closes the gate: nothing leaves the page until Retry-After has passed, then calls resume (no retry storm).
scenarios.rateLimitClosesGate = async ctx => {
  const {fake, app} = await world(ctx);
  fake.setFault('limit', 6000);
  const before = fake.calls.length;
  await app.page.evaluate(async () => { await window.__voice.zulip.call('GET', 'users/me'); for (let i = 0; i < 40; i++) window.__voice.zulip.call('GET', 'users/me'); });
  await sleep(4000);
  const during = fake.calls.length - before;
  assert.ok(during <= 2, `${during} calls reached Zulip while rate limited (expected the first one only)`);
  await app.waitFor('calls resume after the rate limit', async () => (await window.__voice.zulip.call('GET', 'users/me')).ok, undefined, 15000);
};

// (f) 170fe2c: offline, server-only buttons answer a tap with ✕ and do nothing; a typed message waits in the thread and goes once by itself (as in Neovim).
scenarios.offlineButtonsRefuse = async ctx => {
  const {fake, app} = await world(ctx);
  fake.setFault('down');
  await app.waitFor('offline', () => document.body.classList.contains('offline'), undefined, 20000);
  for (const id of ['attach', 'mic']) assert.equal(await app.page.evaluate(id => document.getElementById(id).hasAttribute('data-needs-server'), id), true, `${id} is not marked server-only`);
  const flashText = () => app.page.evaluate(() => document.getElementById('tap-flash').textContent);
  for (const id of ['attach', 'mic']) {
    await app.page.evaluate(() => { document.getElementById('tap-flash').textContent = ''; });
    await app.page.locator('#' + id).click({force: true});
    assert.equal(await flashText(), '✕', `tap on ${id} while offline gave no ✕`);
    assert.ok(await app.page.evaluate(() => !document.getElementById('toast').hidden), `tap on ${id} while offline showed no message`);
  }
  await app.page.locator('#draft').fill('typed while offline');
  await app.submit();
  await app.waitLog(/send while offline: waits/, 3000);
  const posted = () => fake.messages.filter(m => m.content === 'typed while offline').length;
  assert.equal(posted(), 0, 'an offline send reached the server');
  assert.equal(await app.page.locator('#draft').inputValue(), '', 'the text is in the box and in the thread');
  assert.match(await app.page.locator('.msg.mine').last().innerText(), /typed while offline[\s\S]*Waiting for connection/);
  fake.setFault(null);
  for (let i = 0; i < 200 && !posted(); i++) await sleep(100);
  await sleep(1500); assert.equal(posted(), 1, 'sent when the connection is back, once');
};

// The web app never refreshes itself: a new build is live reloaded, since a page reload loses the microphone until a tap, and in voice control nobody taps:
// a newer build is swapped in without a reload, so the microphone stream, the audio context, the unlocked audio elements and the voice mode are the very same objects.
scenarios.liveSwapKeepsMicAudioAndVoiceMode = async ctx => {
  const {app, swap} = await world(ctx, {live: true, fakeMic: 'tone'});
  await app.unlock();
  await app.page.locator('#listen').click();
  await app.waitFor('microphone open', () => window.__voice.vctl.recorder.micOpen());
  await app.page.evaluate(() => { const k = window.__boot.kept; window.__keep = {nav: performance.timeOrigin, stream: k.mic.stream, ctx: k.mic.ctx, slot: k.audio.slotEls[0], say: k.audio.say}; });
  await swap();
  await app.waitFor('microphone taken over', () => window.__voice.vctl.recorder.micOpen());
  const r = await app.page.evaluate(() => { const k = window.__boot.kept, o = window.__keep; return {
    sameOrigin: performance.timeOrigin === o.nav, gum: window.__gum, stream: k.mic.stream === o.stream, ctx: k.mic.ctx === o.ctx, live: k.mic.stream.getTracks().every(t => t.readyState === 'live'),
    slot: k.audio.slotEls[0] === o.slot && o.slot.isConnected, say: k.audio.say === o.say, unlocked: window.__voice.player.isUnlocked(), mode: window.__voice.vctl.enabled(), saved: localStorage.getItem('voice2-vc'),
    state: document.getElementById('listen').dataset.state}; });
  assert.equal(r.sameOrigin, true, 'the page reloaded');
  assert.equal(r.gum, 1, 'the microphone was asked for again');
  assert.deepEqual([r.stream, r.ctx, r.live, r.slot, r.say], [true, true, true, true, true], 'a live resource was replaced');
  assert.equal(r.unlocked, true, 'audio is locked again');
  assert.deepEqual([r.mode, r.saved], [true, 'true'], 'voice mode was lost');
  assert.notEqual(r.state, 'off', 'the voice button shows off');
  assert.deepEqual(app.errors, [], 'page errors');
};

// The old version's timers, listeners and poll loop must be gone: a second poll loop would re-register the queue again and again (each registers over the other).
scenarios.liveSwapRunsOneOfEverything = async ctx => {
  const {fake, app, swap} = await world(ctx, {live: true});
  const stats = () => app.page.evaluate(() => window.__boot.stats());
  const intervals = () => app.page.evaluate(() => window.__intervals.size);
  const first = await stats(), firstReal = await intervals(), queue = fake.polls.at(-1).queue;
  await swap();
  await swap();
  const at = Date.now();
  await sleep(4500);   // longer than a heartbeat: a surviving old loop would poll again by then
  const after = await stats();
  assert.equal(await intervals(), firstReal, `${firstReal} intervals running at load, now ${await intervals()}: timers of an old version still run`);
  assert.equal(after.intervals, first.intervals, `interval count ${first.intervals} -> ${after.intervals}: timers of an old version still run`);
  assert.ok(after.listeners <= first.listeners + 3, `listeners ${first.listeners} -> ${after.listeners}`);
  assert.equal(fake.calls.filter(c => c.path === 'register').length, 3, 'one register at load and one per swap, no more');
  assert.equal(fake.polls.filter(p => p.queue === queue && p.at > at).length, 0, 'the first version still polls its old queue');
  fake.post({topic: 'alpha', content: 'after the swaps'});
  await app.waitFor('the message shows once', () => document.querySelectorAll('.msg').length === 1);
  assert.deepEqual(app.errors, [], 'page errors');
};

// A paused message resumes at the chunk it was paused in, after a swap.
scenarios.liveSwapKeepsPlaybackPosition = async ctx => {
  const {fake, app, swap} = await world(ctx, {live: true});
  await app.unlock();
  const id = fake.post({topic: 'alpha', content: report('Position')});
  await app.waitFor('second chunk playing', () => /audio\s+start \d+:1/.test(window.__voice.log.text()) && window.__voice.player.snapshot().status === 'playing');
  await app.page.locator('#play').click();
  await app.waitFor('paused', () => window.__voice.player.snapshot().status === 'paused');
  // the core keeps the position (`nav.rs`); the page stores its dump: one line per thread, `key resume_id resume_idx seek ...`
  const pos = await app.page.evaluate(() => { const f = (JSON.parse(localStorage.getItem('voice2-nav')) ?? '').split('\n').find(l => l.startsWith('alpha '))?.split(' '); return f && {msgId: +f[1], idx: +f[2]}; });
  assert.equal(pos.msgId, id);
  assert.ok(pos.idx >= 1, 'paused in a later chunk');
  await swap();
  await sleep(400);
  assert.equal((await app.player()).status, 'idle', 'the human paused: nothing may start by itself after the swap');
  await app.page.locator('#play').click();
  await app.waitFor(`chunk ${pos.idx} plays again`, k => new RegExp(`swapped in[^]*audio\\s+start ${k}`).test(window.__voice.log.text()), `${pos.msgId}:${pos.idx}`);
  const text = await app.log();
  assert.ok(!new RegExp(`swapped in[^]*audio\\s+start ${id}:0`).test(text), 'playback restarted from the start of the message');
  assert.deepEqual(app.errors, [], 'page errors');
};

// A new build that fails to start must leave the running version working (never a broken page).
scenarios.liveSwapFailureKeepsOldVersion = async ctx => {
  const {fake, app, swap} = await world(ctx, {live: true});
  const before = await app.page.evaluate(() => window.__voice.build);
  await swap(text => text.replace('export async function start({kept, handoff, host}) {', 'export async function start({kept, handoff, host}) { throw Error(\'boom\');'), false);
  await app.waitLog(/swap not done, still on/);
  await app.waitFor('the old version runs again', () => window.__voice.events.info().state === 'live' && !window.__voice.events.info().loading && !document.getElementById('app').hidden);
  assert.equal(await app.page.evaluate(() => window.__voice.build), before, 'the build changed');
  fake.post({topic: 'alpha', content: 'after the failed swap'});
  await app.waitFor('the old version shows new messages', () => document.querySelectorAll('.msg').length === 1);
  await app.page.locator('#draft').fill('typing still works');
  await app.submit();
  await app.waitFor('the send works', () => document.querySelectorAll('.msg').length === 2);
  for (let i = 0; i < 50 && !fake.messages.some(m => m.content === 'typing still works'); i++) await sleep(100);   // the bubble shows before the post reaches the server
  assert.equal(fake.messages.filter(m => m.content === 'typing still works').length, 1);
};

// Pause must suspend everything until a resume command (said after the command word).
// Only the player was paused: new messages, sounds, the start word and other commands all kept working.
scenarios.pauseSuspendsEverythingUntilCommandResume = async ctx => {
  const {fake, app} = await world(ctx, {prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  const v = (fn, arg) => app.page.evaluate(fn, arg);
  const id = fake.post({topic: 'alpha', content: report('First')});
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing');
  await v(() => { window.__voice.vctl.hear.on(); window.__voice.vctl.hear.keyword('TORNADO'); });
  await app.waitFor('command session', () => window.__voice.vctl.sessionOpen());
  await v(() => { window.__voice.vctl.hear.commands('pause'); });
  await app.waitFor('suspended', () => window.__voice.vctl.suspended());
  assert.equal(await v(() => window.__voice.player.snapshot().status), 'paused');
  await sleep(2500);   // the spoken confirmation of the pause command itself ('paused') is not a sound made while suspended
  await v(() => { const p = window.__voice.player; window.__sounds = 0; for (const k of ['earcon', 'say']) { const o = p[k]; p[k] = (...a) => { window.__sounds++; return o.apply(p, a); }; } });
  fake.post({topic: 'alpha', content: report('Second')});
  fake.post({topic: 'urgent · beta', content: 'urgent thing', unread: true});
  await sleep(1500);
  await v(() => { const c = window.__voice.vctl; c.hear.keyword('ATTENTION'); });
  assert.equal(await v(() => window.__voice.vctl.sessionOpen()), false, 'the start word opened a session while suspended');
  assert.notEqual(await v(() => window.__voice.player.snapshot().status), 'playing', 'playback started while suspended');
  assert.equal(await v(() => window.__sounds), 0, 'a sound was played while suspended');
  assert.equal(await v(() => document.getElementById('listen').dataset.state), 'paused');
  // the command word opens a session, but only resume works in it
  await v(() => { window.__voice.vctl.hear.keyword('TORNADO'); });
  await app.waitFor('quiet command session', () => window.__voice.vctl.sessionOpen());
  await v(() => { window.__voice.vctl.hear.commands('next three'); });
  assert.equal(await v(() => window.__voice.vctl.suspended()), true, 'a command other than resume ended the suspension');
  await v(() => { window.__voice.vctl.hear.commands('resume'); });
  assert.equal(await v(() => window.__voice.vctl.suspended()), false);
  await app.waitFor('playing again', () => window.__voice.player.snapshot().status === 'playing', undefined, 15000);
};

// The end word detected on the device must cut at once, with a sound, without waiting for silence; if the server
// disagrees, the message comes back to the client with a notification sound.
// The microphone here carries continuous noise, so there is never a quiet moment.
const endWordWorld = async (ctx, stt, seed, extra = {}) => {
  const w = await world(ctx, {fakeMic: 'tone', seed, prefs: {'voice2-vc': true, 'voice2-kws': true}, ...extra});
  w.fake.setStt(stt);
  await w.app.unlock();
  await w.app.waitLog(/command spotter: \d+ phrases/, 40000);   // Firefox blocks the page for 5 s building it, longer than the empty-session timer
  await w.app.waitFor('microphone open', () => window.__voice.vctl.recorder.micOpen(), undefined, 15000);   // the session must not open before the microphone does (slow machine)
  await w.app.page.evaluate(() => { const c = window.__voice.vctl; c.hear.on(); c.hear.keyword('ATTENTION'); });
  await w.app.waitFor('session open', () => window.__voice.vctl.sessionOpen());
  await w.app.waitLog(/speech detected while/, 20000);   // the recorder holds a piece
  return w;
};
scenarios.endWordOnDeviceSendsAtOnce = async ctx => {
  const {fake, app} = await endWordWorld(ctx, 'please fix the build tomato');
  const t0 = Date.now();
  await app.page.evaluate(() => window.__voice.vctl.hear.keyword('TOMATO'));
  await app.page.evaluate(() => { for (let u = 1; u < 400; u++) window.__voice.vctl.hear.failed(u); });   // the fake microphone talks without end: nothing else is being transcribed
  await app.waitFor('posted', () => /sending now/.test(window.__voice.log.text()), undefined, 6000);
  assert.ok(Date.now() - t0 < 4000, 'the reply waited for silence');
  assert.equal(await app.page.evaluate(() => window.__voice.vctl.sessionOpen()), false);
  await sleep(500);
  assert.ok(fake.messages.some(m => m.sender_id === HUMAN && m.subject === 'alpha' && /build/.test(m.content)), 'the reply was not posted');
};
// The end sound means the session has ended: a transcript without the end word never reopens input; the reply goes (it replaces falseEndWordReopensInputMode)
scenarios.endSoundEndsTheSessionForGood = async ctx => {
  const {fake, app} = await endWordWorld(ctx, 'the weather is nice today');
  await app.page.evaluate(() => window.__voice.vctl.hear.keyword('TOMATO'));
  await app.waitFor('posted', () => /sending now/.test(window.__voice.log.text()), undefined, 25000).catch(async e => { throw new Error(e.message + '\n' + (await app.page.evaluate(() => window.__voice.log.text())).split('\n').slice(-14).join('\n')); });
  await sleep(500);
  assert.ok(!/end word not confirmed|false end word/.test(await app.page.evaluate(() => window.__voice.log.text())), 'input mode was reopened');
  assert.equal(await app.page.evaluate(() => window.__voice.vctl.sessionOpen()), false, 'the session stayed open');
  assert.ok(fake.messages.some(m => m.sender_id === HUMAN && m.subject === 'alpha' && /weather is nice/.test(m.content)), 'the reply was not posted');
};

// Full stops in the middle of dictated sentences: unless `voice2-join` is false, parts cut at pauses are transcribed again as one recording and the draft takes that text; off, nothing is asked again.
// Only while the human talks on: after an end word alone the recognizer is free for the last words.
for (const [name, on, talksOn] of [['partsHeardAgainAsOne', true, true], ['partsHeardOnceWhenJoiningIsOff', false, true], ['partsHeardOnceWhenNothingFollows', true, false]]) scenarios[name] = async ctx => {
  const {fake, app} = await world(ctx, {fakeMic: 'silent', prefs: {'voice2-vc': true, 'voice2-kws': true, 'voice2-autoplay': false, 'voice2-join': on}});
  const answers = ['the kite is above the harbor.', 'Wind holds for now.', 'The kite is above the harbor wind holds for now.'];
  let asked = 0; const behind = []; fake.setStt(req => { behind.push(!!req.background); return answers[Math.min(asked++, 2)]; });
  await app.unlock();
  await app.page.evaluate(async () => {
    const c = window.__voice.vctl; c.hear.on(); c.hear.keyword('ATTENTION');
    for (const id of [901, 902]) await c.hear.clip(new Blob([new Uint8Array(46 + 32000)], {type: 'audio/wav'}), {ms: 2000, speechMs: 1800, piece: {id, seq: 1}, final: true});
  });
  if (talksOn) await app.page.evaluate(() => window.__voice.vctl.hear.speech());
  const want = on && talksOn ? answers[2] : `${answers[0]} ${answers[1]}`;
  await app.waitFor('the draft', w => document.getElementById('draft').value === w, want, 8000);
  await sleep(talksOn ? 500 : 2000);
  assert.deepEqual(behind, on && talksOn ? [false, false, true] : [false, false]);
};
// A piece's preview still being transcribed when the piece ends (the pair can take many seconds): it is marked so that it gives way, and coming last it changes nothing (the core drops it).
scenarios.previewGivesWayToTheFinal = async ctx => {
  const {fake, app} = await world(ctx, {fakeMic: 'silent', prefs: {'voice2-vc': true, 'voice2-kws': true, 'voice2-autoplay': false, 'voice2-join': false}});
  let asked = 0; const marks = []; fake.setStt(req => { marks.push(!!req.preview); return marks.length > 1 ? 'the kite is' : 'The kite is above the harbor.'; });
  fake.holdRelay(req => req.op === 'stt' && (n => n === 1)(++asked));   // the first clip is the preview
  await app.unlock();
  await app.page.evaluate(() => {
    const c = window.__voice.vctl; c.hear.on(); c.hear.keyword('ATTENTION');
    const clip = (seq, final) => c.hear.clip(new Blob([new Uint8Array(46 + 32000 * seq)], {type: 'audio/wav'}), {ms: 1000 * seq, speechMs: 900 * seq, piece: {id: 921, seq}, final});
    clip(1, false).then(() => { window.__previewDone = true; }); setTimeout(() => clip(2, true), 500);
  });
  const want = 'The kite is above the harbor.';
  await app.waitFor('the final text', w => document.getElementById('draft').value === w, want, 8000);
  assert.ok(!await app.page.evaluate(() => window.__previewDone), 'the preview was not held');
  fake.holdRelay(false); await app.waitFor('the late preview', () => window.__previewDone === true, undefined, 8000);
  await sleep(300);
  assert.equal(await app.page.evaluate(() => document.getElementById('draft').value), want, 'a late preview changed the draft');
  assert.deepEqual(marks, [false, true]);
};
// Ending input mode must not scroll the feed: a spoken reply sent while reading further up moves nothing;
// at the end of the thread the page still shows the reply, and a typed message still goes to the end
scenarios.spokenReplyLeavesThePageWhereItIs = async ctx => {
  const seed = f => { for (let i = 1; i <= 12; i++) f.post({topic: 'alpha', content: `[Alpha] Message ${i}. ` + 'It has some more words to read. '.repeat(12), unread: false}); };
  const {fake, app} = await world(ctx, {phone: true, fakeMic: 'silent', seed, prefs: {'voice2-vc': true, 'voice2-kws': true, 'voice2-autoplay': false}});
  await app.unlock();
  const mine = () => fake.messages.filter(m => m.sender_id === HUMAN && m.subject === 'alpha').length;
  const top = () => app.page.evaluate(() => document.getElementById('feed').scrollTop);
  const toEnd = () => app.page.evaluate(() => { const f = document.getElementById('feed'); return f.scrollHeight - f.scrollTop - f.clientHeight; });
  const scroll = to => app.page.evaluate(async y => { const f = document.getElementById('feed'); f.style.scrollBehavior = 'auto'; f.dispatchEvent(new Event('touchmove')); f.scrollTop = y < 0 ? f.scrollHeight : y; await new Promise(r => setTimeout(r, 300)); }, to);
  const speak = async (id, text) => {
    const n = mine(); fake.setStt(text);
    await app.page.evaluate(async id => {
      const c = window.__voice.vctl; c.hear.on(); c.hear.keyword('ATTENTION');
      const clip = seq => c.hear.clip(new Blob([new Uint8Array(46 + 32000)], {type: 'audio/wav'}), {ms: 2000, speechMs: 1800, piece: {id, seq}, final: seq > 1});
      await clip(1); c.hear.keyword('TOMATO'); await clip(2);
    }, id);
    for (let i = 0; i < 80 && mine() === n; i++) await sleep(100);
    assert.equal(mine(), n + 1, 'the reply was not posted');
    await sleep(800);   // it comes back from Zulip and replaces the one shown as being sent
  };
  await scroll(400); const before = await top();
  assert.ok(before > 300 && await toEnd() > 500, `the thread is too short for this test: ${before}, ${await toEnd()}`);
  await speak(911, 'please fix the build');
  assert.equal(await top(), before, 'the page moved after a spoken reply');
  await scroll(-1); await speak(912, 'and the docs');
  assert.ok(await toEnd() < 5, 'at the end of the thread the reply is not in view');
  await scroll(400); const n = mine();
  await app.page.evaluate(() => { document.getElementById('draft').value = 'typed by hand'; document.getElementById('composer').requestSubmit(); });
  for (let i = 0; i < 80 && mine() === n; i++) await sleep(100);
  await sleep(800); assert.ok(await toEnd() < 5, 'a typed message does not show');
};
/** Two tabs of one browser: play pressed in the second takes over, the first pauses and stops listening; a message is read by one tab only, and the tab left alone reads again. */
scenarios.oneTabSpeaksAtATime = async ctx => {
  const {fake, app} = await world(ctx, {fakeMic: 'silent', prefs: {'voice2-vc': true, 'voice2-kws': true}}), first = app.page;
  await app.unlock(); await first.waitForFunction(() => window.__voice.vctl.enabled());
  const second = await first.context().newPage(), errors = []; second.on('pageerror', e => errors.push(e.message));
  await second.goto(first.url()); await second.waitForFunction(() => window.__voice?.events.info().state === 'live' && !window.__voice.events.info().loading); await second.locator('#feed').click();
  const starts = async p => p.isClosed() ? [] : p.evaluate(() => [...window.__voice.log.text().matchAll(/audio\s+start (\d+):0/g)].map(m => +m[1]));
  const wait = async (what, cond, ms = 9000) => { for (const t = Date.now(); !await cond(); await sleep(50)) if (Date.now() - t > ms) throw Error(`timed out: ${what}; first ${await starts(first)}, second ${await starts(second)}\n${(await first.evaluate(() => window.__voice.log.text())).split('\n').slice(-60).join('\n')}`); };
  const on = p => p.evaluate(() => window.__voice.vctl.enabled()), status = p => p.evaluate(() => window.__voice.player.snapshot().status);
  assert.equal(await on(second), false, 'both tabs listen');
  fake.post({topic: 'alpha', content: '[Alpha] Report\n\nThe first report has a few words to read aloud, so that it lasts a while. ' + 'And some more words. '.repeat(30)});
  await wait('the first tab reads', async () => (await starts(first)).length > 0);
  await sleep(3500); assert.deepEqual(await starts(second), [], 'the second tab reads too');
  await second.locator('#play').click();
  await wait('the second tab reads after play', async () => (await status(second)) === 'playing');
  await wait('the first tab is quiet', async () => !['playing', 'loading'].includes(await status(first)) && !await on(first));
  await sleep(2500); assert.ok(!['playing', 'loading'].includes(await status(first)), 'the first tab took the turn back by itself');
  assert.equal(await second.evaluate(() => window.__voice.log.text().includes('another tab of this browser speaks now')), false, 'the second tab lost the turn');
  assert.equal(await first.evaluate(() => JSON.parse(localStorage.getItem('voice2-vc'))), true, 'the saved listening setting was changed');
  await second.close();
  const n = (await starts(first)).length;
  await first.locator('#play').click(); await wait('the first tab reads again', async () => (await status(first)) === 'playing' || (await starts(first)).length > n);
  assert.equal(await first.evaluate(() => window.__voice.log.text().split('another tab of this browser speaks now').length), 2, 'the first tab lost the turn more than once (to itself?)');
  assert.deepEqual(errors, []);
};
// The start and command words must act instantly: a spotted word opens its mode, sounds its tone and
// stops a reading within the word's own step: no transcript, network answer or timer comes first (Neovim: `tests/kws_partial.lua`)
for (const word of ['ATTENTION', 'TORNADO']) scenarios['startWordActsAtOnce' + word] = async ctx => {
  const seed = f => { f.post({topic: 'alpha', content: report('Long'), unread: true}); };   // a body: a title line alone is not read
  const {fake, app} = await world(ctx, {fakeMic: 'silent', seed, prefs: {'voice2-vc': true, 'voice2-kws': true, 'voice2-autoplay': false}});
  await app.unlock();
  const say = () => app.page.evaluate(w => {
    const {vctl: c, player: p} = window.__voice, tone = p.earcon; let tones = 0;
    p.earcon = (...a) => { tones++; return tone.apply(p, a); };
    c.hear.on(); const before = c.sessionOpen(), reading = p.snapshot().status;
    c.hear.keyword(w);
    p.earcon = tone;
    return {before, reading, open: c.sessionOpen(), tones, after: p.snapshot().status};
  }, word);
  fake.holdRelay(req => req.op === 'stt');
  const idle = await say();
  assert.ok(!idle.before && idle.open && idle.tones === 1, 'not at once: ' + JSON.stringify(idle));
  await app.page.evaluate(() => window.__voice.vctl.hear.keyword('POTATO'));
  await app.waitFor('the mode closed', () => !window.__voice.vctl.sessionOpen(), undefined, 12000);
  await app.page.click('#play'); await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing', undefined, 15000);
  await sleep(1700);   // the same word again within 1.5 s is one word heard twice
  const busy = await say();
  assert.ok(busy.reading === 'playing' && !busy.before && busy.open && busy.tones === 1 && busy.after !== 'playing', 'not at once while reading: ' + JSON.stringify(busy));
};
// What is said after a keyword must be kept accurately: the recording was cut where the command word was spotted, in the middle of a command said
// straight through it. One clip holds the word and the command. Switching must be fast: its transcription starts before the 1.1 s of silence is over, and is not made twice.
// The clip ends after a short silence, or at once at the end word.
for (const end of [false, true]) scenarios['commandIsOneClip' + (end ? 'CutAtTheEndWord' : 'HeardBeforeTheSilenceEnds')] = async ctx => {
  const {fake, app} = await world(ctx, {fakeMic: 'silent', seed: f => f.post({topic: 'beta', content: '[beta] Beta\n\nBeta paragraph.', unread: false}), prefs: {'voice2-vc': true, 'voice2-kws': true, 'voice2-autoplay': false}});
  let asked = 0; fake.setStt(() => { asked++; return 'Tornado. Switch to beta.' + (end ? ' Tomato.' : ''); });
  await app.unlock();
  await app.waitFor('microphone open', () => window.__micGain && /ready at/.test(window.__voice.log.text()), undefined, 15000);
  await sleep(1500);
  const t = await app.page.evaluate(async end => {
    const wait = ms => new Promise(r => setTimeout(r, ms)), c = window.__voice.vctl, g = window.__micGain.gain;
    g.value = 1; await wait(700); c.hear.keyword('TORNADO'); await wait(900);   // speech goes on through the word
    if (end) c.hear.keyword('TOMATO');   // and is still going on at the end word
    g.value = 0.0002; const at = performance.now();
    while (window.__voice.current() !== 'beta' && performance.now() - at < 8000) await wait(20);
    return {ms: Math.round(performance.now() - at), at: window.__voice.current()};
  }, end);
  const log = await app.log();
  assert.equal(t.at, 'beta', log.slice(-3000));
  const first = /(?:clip \d+: (\d+)ms audio|heard early .* \((\d+)ms\))/.exec(log);
  assert.ok(Number(first?.[1] ?? first?.[2]) > 2200, 'the command was cut at its word: ' + first?.[0]);
  await sleep(1500);
  assert.equal(asked, 1, 'the command was sent ' + asked + ' times\n' + log.slice(-3000));
  assert.ok(t.ms < (end ? 700 : 800), `the switch came ${t.ms} ms after the last word\n` + log.slice(-3000));
};
// The web app is a progressive web app: a phone or a desktop browser can install it, and the installed app opens with no connection at all, from the files of its last version;
// a newer version arrives through the live update, as in any open page
scenarios.installedAppOpensOffline = async ctx => {
  const w = await world(ctx, {live: true, installed: true}), {page} = w.app;
  const m = await page.evaluate(async () => {
    const m = await (await fetch(document.querySelector('link[rel=manifest]').href)).json(), size = {};
    for (const i of m.icons) { const b = await createImageBitmap(await (await fetch(i.src)).blob()); size[i.src] = b.width + 'x' + b.height; }
    return {...m, size};
  });
  assert.ok(m.display === 'standalone' && m.start_url && m.name && m.icons.every(i => m.size[i.src] === i.sizes), JSON.stringify(m));
  await w.app.waitFor('the service worker keeps the app', async () => !!navigator.serviceWorker?.controller && !!(await (await caches.open((await caches.keys()).find(k => k.startsWith('shell-')))).match('./')), undefined, 20000);
  const build = await page.evaluate(() => window.__voice.build);
    // opening is faster and not blank: with a slow site too the page opens from the kept files
  w.srv.slowPage(15000); const asked = Date.now(); await page.goto(w.srv.url); await page.waitForFunction(b => window.__voice?.build === b, build, {timeout: 20000}); w.srv.slowPage(0);
  assert.ok(Date.now() - asked < 3900, `open after ${Date.now() - asked} ms`);
  await w.srv.close();   // the site is gone
  await page.reload();
  await page.waitForFunction(b => window.__voice?.build === b, build, {timeout: 20000});
};
// Connecting was too slow: opening asked about 12 things one after another here, 20 on the phone; now a few rounds. Each answer takes 0.7 s here: the old way needs 5 s, this one 2.2 s
scenarios.openingTakesFewRounds = async ctx => {
  const {app} = await world(ctx, {prefs: {'voice2-channels': [IDS.URGENT]}, seed: f => { f.setAnswerMs(700); f.post({topic: 'alpha', content: 'Something unread.'}); f.post({topic: 'late', stream: IDS.URGENT, content: 'x'}); }});
  await app.waitFor('live', () => window.__voice.events.info().state === 'live' && !window.__voice.events.info().loading, undefined, 25000);
  const ms = await app.page.evaluate(() => { const at = re => { const m = window.__voice.log.text().split('\n').find(l => re.test(l)).match(/(\d+):(\d+):(\d+)\.(\d+)/); return ((+m[1] * 60 + +m[2]) * 60 + +m[3]) * 1000 + +m[4]; }; return at(/history loaded/) - at(/session start/); });
  if (process.env.SCENARIO_TIMES) console.log(`opening -> history loaded: ${ms} ms`);
  assert.ok(ms < 3800, `history loaded after ${ms} ms`);
  assert.deepEqual(await app.page.evaluate(() => window.__voice.model.topics().map(t => t.name).sort()), ['alpha', 'urgent · late']);
};
// The app opened with no content: long messages did not fit the browser's storage, nothing was kept, and the next opening was empty until the network answered
scenarios.opensWithTheMessagesThoughStorageIsNearlyFull = async ctx => {
  const {app, fake} = await world(ctx, {seed: f => { for (let i = 0; i < 45; i++) f.post({topic: 'alpha', content: `Line ${i}. ` + 'words '.repeat(1000), unread: false}); }});
  await app.waitFor('loaded', () => window.__voice.events.info().state === 'live' && !window.__voice.events.info().loading);
  await app.page.evaluate(async () => { await new Promise(r => setTimeout(r, 1200)); localStorage.removeItem('voice2-cache');
    let n = 1 << 20, i = 0; while (n > 1000) { try { localStorage.setItem('filler' + i, 'x'.repeat(n)); i++; } catch { n >>= 1; } }   // full
    localStorage.removeItem('filler0'); localStorage.setItem('filler0', 'x'.repeat((1 << 20) - 150000)); });   // room for some of the 45 messages, not for all
  fake.post({topic: 'alpha', content: 'The newest.', unread: false});
  await sleep(2500);
  await app.page.evaluate(() => window.__voice.saveCache?.());
  fake.hold((method, path) => path === 'register');   // the network does not answer
  await app.page.reload();
  await app.waitFor('the messages', () => /The newest/.test(document.getElementById('feed').textContent), undefined, 10000);
};
// Switching must be fast: the new thread's speech is asked for at the switch, not when "Now on beta" has ended.
scenarios.switchAsksForTheSpeechAtOnce = async ctx => {
  const {fake, app} = await world(ctx, {fakeMic: 'silent', seed: f => { f.post({topic: 'beta', content: '[beta] Beta\n\nBeta paragraph.'}); for (const n of ['c1', 'c2', 'c3', 'c4']) f.post({topic: n, content: `[${n}] C\n\nOther words.`}); }, prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  const asked = [];
  fake.holdRelay(req => { if (req.op === 'tts') asked.push(req.texts.join(' ')); return req.op === 'tts' && req.texts.join(' ') === 'beta'; });   // the announcement is never there
  await app.page.evaluate(() => { const c = window.__voice.vctl; c.hear.on(); c.hear.keyword('TORNADO'); c.hear.commands('switch to beta'); });
  await app.waitFor('beta', () => window.__voice.current() === 'beta', undefined, 8000);
  for (let i = 0; i < 20 && !asked.some(t => /Beta paragraph/.test(t)); i++) await sleep(50);
  assert.ok(asked.some(t => /Beta paragraph/.test(t)), 'not asked for: ' + JSON.stringify(asked));
  assert.equal(asked.filter(t => /Beta paragraph/.test(t)).length, 1);
};
// The answer to "new chat" can come before the page knows the new thread, while the page is away, or already read elsewhere: it still opens the thread, once.
scenarios.newChatOpensAThreadNotYetKnown = async ctx => {
  const {fake, app} = await world(ctx, {prefs: {'voice2-autoplay': false}});
  await app.unlock();
  setTimeout(() => fake.post({topic: 'chat_new', content: '[chat_new] Reply here to chat.', unread: false}), 1200);
  const id = fake.post({topic: 'alpha', content: '[alpha]\n\nChat opened.\n\n[switch: chat_new]'});
  await app.waitFor('the new chat', () => window.__voice.current() === 'chat_new', undefined, 10000);
  await app.page.evaluate(() => window.__voice.switchTopic('alpha')); await sleep(2000);
  assert.equal(await app.page.evaluate(() => window.__voice.current()), 'alpha', 'redirected twice');
  assert.ok(fake.isRead(id));
};
// After "Which agent?" an answer must be acted on: what was said over the question was thrown away
scenarios.answerOverTheQuestionCounts = async ctx => {
  const {fake, app} = await commandWorld(ctx, {fakeMic: 'silent'});
  fake.setStt('Beta.');
  await app.waitFor('microphone open', () => window.__voice.vctl.recorder.micOpen(), undefined, 15000);
  await inCommand(app, 'Switch to.');
  await app.waitFor('the question', () => window.__voice.player.saying() && /sound \d+: say which/.test(window.__voice.log.text()), undefined, 15000);
  await app.page.evaluate(() => new Promise(done => { window.__micGain.gain.value = 1; setTimeout(() => { window.__micGain.gain.value = 0.0002; done(); }, 600); }));
  await app.waitFor('switched to beta', () => window.__voice.current() === 'beta', undefined, 12000);
};
// Open and retired threads are two lists: the list shows the open threads, however quiet; its last row shows the retired ones; a search finds both
scenarios.retiredThreadsAreInTheSecondList = async ctx => {
  const {app} = await world(ctx, {seed: f => { f.post({topic: 'gone', content: 'x', unread: false}); f.post({topic: 'waiting', content: 'x'}); f.post({topic: 'alpha', content: 'x', unread: false}); f.post({topic: 'beta', content: 'x', unread: false, daysAgo: 30}); f.setPriorities({}, ['gone', 'waiting']); }});
  await app.page.setViewportSize({width: 1200, height: 800});
  const names = () => app.page.evaluate(() => [...document.querySelectorAll('#picker #topics li .name')].map(x => x.textContent).sort().join());
  await app.waitFor('the retired ones are a row', () => /1 retired/.test(document.getElementById('old-threads')?.textContent ?? ''));
  assert.equal(await names(), 'alpha,beta,waiting', 'the unread one stays');
  await app.page.click('#old-threads'); assert.equal(await names(), 'alpha,beta,gone,waiting');
  await app.page.click('#old-threads'); assert.equal(await names(), 'alpha,beta,waiting');
  await app.page.fill('#search', 'gone'); assert.equal(await names(), 'gone');
};
// No large lag after leaving a mode: reading goes on right after the end word, while the last transcript is still on its way; the reply is sent once
scenarios.readingGoesOnAtTheEndWord = async ctx => {
  let first; const {fake, app} = await endWordWorld(ctx, 'the weather is nice today', fake => { first = fake.post({topic: 'alpha', content: report('Alpha work')}); });
  if (fake.isRead(first) || await app.page.evaluate(() => /audio\s+(start \d|idle -> )/.test(window.__voice.log.text()))) { const next = fake.post({topic: 'alpha', content: report('More alpha work')}); await app.waitFor('the new message', id => !!window.__voice.model.find(id), next); }   // Firefox takes seconds to be ready: the first one may be read, or have only its last words left, and then nothing would be playing
  fake.holdRelay(req => req.op === 'stt');
  await app.page.evaluate(() => { window.__micGain.gain.value = 0.0002; window.__voice.vctl.hear.keyword('TOMATO'); });   // the human is silent then (reading waits for a quiet microphone)
  await app.waitFor('reading while the transcript is held', () => window.__voice.player.position().status === 'playing', undefined, 5000);
  const mine = () => fake.messages.filter(m => m.sender_id === HUMAN && m.stream_id === IDS.AMH && /weather is nice/.test(m.content));
  assert.equal(mine().length, 0, 'the transcript was not held: the test shows nothing');
  fake.holdRelay(false);
  await app.waitFor('sent', () => /sending now/.test(window.__voice.log.text()), undefined, 25000);
  await sleep(1500);
  assert.equal(mine().length, 1); assert.equal(mine()[0].subject, 'alpha');
};
// No long lag after input mode ends: at the end word the box closes and the
// reply shows as being sent, however slow its last transcript is; what is typed meanwhile stays in the box and is not part of the reply
scenarios.endWordClosesTheBoxAtOnce = async ctx => {
  const {fake, app} = await endWordWorld(ctx, 'the weather is nice today');
  fake.holdRelay(req => req.op === 'stt');
  const ms = await app.page.evaluate(() => { const d = document.getElementById('draft'); d.value = 'the first words'; const t = performance.now(); window.__voice.vctl.hear.keyword('TOMATO');
    return d.value === '' && /Sending/.test(document.querySelector('#closing-reply .state')?.textContent ?? '') ? performance.now() - t : -1; });
  if (process.env.SCENARIO_TIMES) console.log(`end word -> box closed: ${ms.toFixed(1)} ms`);
  assert.ok(ms >= 0, 'the box did not close within the end word\'s own step (before any transcript)');   // no wall-clock limit: a loaded CI machine would fail it at random
  await app.page.evaluate(() => { document.getElementById('draft').value = 'typed later'; });
  fake.holdRelay(false);
  await app.waitFor('sent', () => /sending now/.test(window.__voice.log.text()), undefined, 25000);
  await app.waitFor('bubble gone', () => !document.getElementById('closing-reply'), undefined, 3000);
  await sleep(500);
  const mine = fake.messages.filter(m => m.sender_id === HUMAN && m.subject === 'alpha' && /weather is nice/.test(m.content));
  assert.equal(mine.length, 1, 'the reply was not posted once');
  assert.ok(!/typed later/.test(mine[0].content), 'the typed text went into the reply');
  assert.equal(await app.page.evaluate(() => document.getElementById('draft').value), 'typed later', 'the typed text was lost');
};

// A reply must not go to a thread opened after its end word: the end word was heard in alpha,
// the human clicked beta while the reply's last transcript was on its way, and the reply was posted in beta. It goes to the thread it was dictated in.
scenarios.clickAfterEndWordKeepsTheReplyInItsThread = async ctx => {
  const {fake, app} = await endWordWorld(ctx, 'the weather is nice today', fake => { fake.post({topic: 'alpha', content: report('Alpha work'), unread: false}); fake.post({topic: 'beta', content: report('Beta work'), unread: false}); });
  await app.page.setViewportSize({width: 1200, height: 800});
  await app.waitFor('sidebar listed', () => document.querySelectorAll('#picker #topics li').length >= 2);
  fake.holdRelay(req => req.op === 'stt');   // the reply's transcripts are slow
  await app.page.evaluate(() => window.__voice.vctl.hear.keyword('TOMATO'));
  await app.waitFor('verifying', () => window.__voice.vctl.verifying?.() ?? /earcon done/.test(window.__voice.log.text()));
  await app.page.click('#picker #topics li:not([aria-current])');
  await app.waitFor('switched', () => document.getElementById('agent-name').textContent === 'beta');
  fake.holdRelay(false);
  await app.waitFor('posted', () => /sending now/.test(window.__voice.log.text()), undefined, 30000);
  await sleep(500);
  const mine = fake.messages.filter(m => m.sender_id === HUMAN && /weather is nice/.test(m.content) && ['alpha', 'beta'].includes(m.subject));   // (not the relay's request)
  assert.ok(mine.length && mine.every(m => m.subject === 'alpha'), 'the reply did not go to alpha: ' + JSON.stringify(mine.map(m => [m.subject, m.content])));
  assert.ok(!/weather is nice/.test(await app.page.evaluate(() => document.getElementById('draft').value)), 'the reply was left in the box of beta');
};
// Input must not be lost: speech began in the reply, the human sent the draft by hand
// while saying it, and its transcript (after the send) went down the start-word path and was dropped. Its words come as a new reply.
scenarios.handSendMidUtteranceKeepsTheWords = async ctx => {
  const {fake, app} = await endWordWorld(ctx, 'and three cups beside it');
  fake.holdRelay(req => req.op === 'stt');   // the utterance is still being transcribed when the human sends
  await app.page.evaluate(() => { const d = document.getElementById('draft'); d.value = 'typed first'; d.dispatchEvent(new Event('input')); });
  await app.page.locator('#send').click({force: true});
  await app.waitLog(/draft sent by hand/);
  await sleep(300);
  fake.holdRelay(false);
  await app.waitFor('kept as a new reply', () => /words said before the draft was sent by hand/.test(window.__voice.log.text()), undefined, 20000)
    .catch(async e => { throw new Error(e.message + '\n' + (await app.page.evaluate(() => window.__voice.log.text())).split('\n').slice(-20).join('\n')); });
  assert.ok(/words said before the draft was sent by hand: a new reply/.test(await app.page.evaluate(() => window.__voice.log.text())), 'the words said before the hand send were not kept as a new reply');
  await app.waitFor('drafted', () => /three cups beside/.test(document.getElementById('draft').value), undefined, 5000);
  assert.ok(fake.messages.some(m => m.sender_id === HUMAN && m.subject === 'alpha' && /typed first/.test(m.content)), 'the hand send did not go');
};

// (found by review): after a hand send and a switch, speech of the first reply that was transcribed late, or could not be transcribed, went to the thread shown then.
for (const fails of [false, true]) scenarios[fails ? 'lateAudioGoesToTheThreadOfTheHandSend' : 'lateWordsGoToTheThreadOfTheHandSend'] = async ctx => {
  const {fake, app} = await endWordWorld(ctx, 'and three cups beside it', fake => { fake.post({topic: 'alpha', content: report('Alpha work'), unread: false}); fake.post({topic: 'beta', content: report('Beta work'), unread: false}); });
  await app.page.setViewportSize({width: 1200, height: 800});
  await app.waitFor('sidebar listed', () => document.querySelectorAll('#picker #topics li').length >= 2);
  // the utterance is still being transcribed when the human sends and switches
  if (fails) await app.page.evaluate(() => { const waiting = []; window.__voice.voice.stt = () => new Promise(r => waiting.push(r)); window.__failStt = () => { const no = {ok: false, error: 'made to fail'}; window.__voice.voice.stt = async () => no; for (const r of waiting) r(no); }; });
  else fake.holdRelay(req => req.op === 'stt');
  await app.page.evaluate(() => { const d = document.getElementById('draft'); d.value = 'typed first'; d.dispatchEvent(new Event('input')); });
  await app.page.locator('#send').click({force: true});
  await app.waitLog(/draft sent by hand while/);
  await app.page.click('#picker #topics li:not([aria-current])');
  await app.waitFor('switched', () => document.getElementById('agent-name').textContent === 'beta');
  if (fails) await app.page.evaluate(() => window.__failStt());
  else fake.holdRelay(false);
  await app.waitLog(/late speech of a reply sent by hand goes to alpha/, 30000);
  const late = () => fake.messages.filter(m => m.sender_id === HUMAN && ['alpha', 'beta'].includes(m.subject) && (fails ? /^\(voice\)$/ : /three cups beside/).test(m.content));   // (not the relay's request)
  for (let i = 0; i < 100 && !late().length; i++) await sleep(100);
  assert.deepEqual(late().map(m => m.subject), ['alpha'], 'the late speech did not go to alpha, once: ' + JSON.stringify(fake.messages.slice(-6).map(m => [m.subject, m.content.slice(0, 90)])));
  assert.ok(!/three cups beside/.test(await app.page.evaluate(() => document.getElementById('draft').value)), 'the late speech is in the box of beta');
};

// Standing rule: input mode and command mode never switch into each other mid-session; a command word said during dictation enters no command mode and is not in the sent text.
// (Reverses 43e1093, which made an on-device POTATO inside dictation enter command mode.)
scenarios.potatoDuringDictationNeverSwitchesMode = async ctx => {
  const {fake, app} = await endWordWorld(ctx, 'please fix the tornado build');   // no end word yet: the fake microphone may finish a clip while we wait below
  await app.page.evaluate(() => window.__voice.vctl.hear.keyword('TORNADO'));
  await sleep(1200);
  assert.ok(!/command mode/.test(await app.page.evaluate(() => window.__voice.log.text())), 'TORNADO in dictation entered command mode');
  assert.equal(await app.page.evaluate(() => window.__voice.vctl.sessionOpen()), true);
  fake.setStt('please fix the tornado build tomato');
  await app.page.evaluate(() => window.__voice.vctl.hear.keyword('TOMATO'));
  await app.waitFor('posted', () => /sending now/.test(window.__voice.log.text()), undefined, 6000);
  await sleep(500);
  const m = fake.messages.find(m => m.sender_id === HUMAN && m.subject === 'alpha');
  assert.ok(m && /fix the build/.test(m.content) && !/tornado/i.test(m.content), 'TORNADO reached the sent text: ' + m?.content);
};
// Words said right after the end word must not be lost: "tomato" ended the reply, the next words ("potato, switch next") began at once, and the confirmed end word dropped that audio.
scenarios.speechRightAfterEndWordIsKept = async ctx => {
  const {app} = await endWordWorld(ctx, 'please fix the build tomato');
  await app.page.evaluate(() => { const r = window.__voice.vctl.recorder, d = r.drop; window.__drops = 0; r.drop = (...a) => { window.__drops++; return d.apply(r, a); }; const c = window.__voice.vctl.hear; c.keyword('TOMATO'); setTimeout(() => c.keyword('TORNADO'), 300); });
  await app.waitFor('posted', () => /sending now/.test(window.__voice.log.text()), undefined, 6000);
  assert.equal(await app.page.evaluate(() => window.__drops), 0, 'the audio spoken after the end word was thrown away');
};

// The live update must not need a manual refresh: text left in the draft (kept reply text) kept the page on the old build for good.
scenarios.liveSwapWithDraftText = async ctx => {
  const {app, swap} = await world(ctx, {live: true});
  await app.page.evaluate(() => { const d = document.getElementById('draft'); d.value = 'half a reply'; d.dispatchEvent(new Event('input')); });
  await swap();
  assert.equal(await app.page.evaluate(() => document.getElementById('draft').value), 'half a reply', 'the draft was lost in the swap');
};

// On a wide screen the agent panel sits on the left and can be hidden, like a sidebar.
const sideSeed = fake => { fake.post({topic: 'alpha', content: report('Here'), unread: false}); fake.post({topic: 'beta', content: report('There')}); };
scenarios.wideScreenDocksAgentSidebar = async ctx => {
  const {app} = await world(ctx, {topic: 'alpha', seed: sideSeed});
  await app.page.setViewportSize({width: 1200, height: 800});
  const state = () => app.page.evaluate(() => { const p = document.getElementById('picker'), r = p.getBoundingClientRect(); return {open: p.open, left: r.left, w: r.width, rows: p.querySelectorAll('#topics li').length, cur: p.querySelector('li[aria-current]')?.textContent ?? '', modal: p.matches(':modal'), agent: document.getElementById('agent-name').textContent, feedLeft: document.getElementById('feed').getBoundingClientRect().left}; });
  await app.waitFor('sidebar listed', () => document.querySelectorAll('#picker #topics li').length >= 2 && document.documentElement.classList.contains('side'));
  let s = await state();
  assert.ok(s.open && s.left === 0 && s.w > 200 && s.feedLeft >= s.w - 1, 'sidebar not docked at left beside the feed: ' + JSON.stringify(s));
  assert.ok(s.cur.startsWith('alpha'), 'current thread not highlighted');
  await app.page.click('#picker #topics li:not([aria-current])');
  await app.waitFor('switched', () => document.getElementById('agent-name').textContent === 'beta');
  s = await state(); assert.ok(s.open && s.cur.startsWith('beta'), 'sidebar closed or highlight stale after a switch');
  assert.equal(await app.page.isVisible('#agent'), false, 'bottom agent chip repeated beside the open sidebar');
  await app.page.click('#side-close');
  s = await state(); assert.ok(!s.open && s.feedLeft < 50, 'close did not hide the sidebar');
  assert.equal(await app.page.isVisible('#agent'), true, 'chip missing while the sidebar is hidden');
  assert.equal(await app.page.evaluate(() => localStorage.getItem('voice2-side')), 'false');
  await app.page.click('#agent');
  s = await state(); assert.ok(s.open && s.left === 0 && !s.modal, 'chip did not reopen the docked sidebar');
};

scenarios.narrowScreenKeepsAgentPickerModal = async ctx => {
  const {app} = await world(ctx, {topic: 'alpha', seed: sideSeed, phone: true});
  await app.waitFor('threads listed', () => window.__voice.model.topics().length >= 2);
  assert.equal(await app.page.evaluate(() => document.getElementById('picker').open || document.documentElement.classList.contains('side')), false, 'picker docked on a phone');
  await app.page.click('#agent');
  assert.equal(await app.page.evaluate(() => document.getElementById('picker').matches(':modal')), true);
  await app.page.click('#picker #topics li:not([aria-current])');
  await app.waitFor('switched and closed', () => document.getElementById('agent-name').textContent === 'beta' && !document.getElementById('picker').open);
};

// An utterance that matches no command but fuzzy-matches an agent name (like "to a weather vis") switches to that agent
scenarios.commandModeBareAgentNameSwitches = async ctx => {
  const {app} = await world(ctx, {topic: 'alpha', prefs: {'voice2-vc': true, 'voice2-kws': true}, seed: fake => {
    fake.post({topic: 'alpha', content: report('Here'), unread: false});
    fake.post({topic: 'weather_viz', content: report('There'), unread: false});
  }});
  await app.waitFor('threads listed', () => window.__voice.model.topics().length >= 2);
  await app.page.evaluate(() => { const c = window.__voice.vctl; c.hear.on(); c.hear.keyword('TORNADO'); });
  await app.waitFor('command session', () => window.__voice.vctl.sessionOpen());
  await app.page.evaluate(() => window.__voice.vctl.hear.commands('to a weather vis'));
  await app.waitFor('switched', () => document.getElementById('agent-name').textContent === 'weather_viz');
};

// An app prompt ("Now on X") and a message must not sound at the same time.
scenarios.messageWaitsForAppSpeech = async ctx => {
  const {fake, app} = await world(ctx, {fakeOpts: {ttsMsPerChunk: 700}});
  await app.unlock();
  await app.page.evaluate(() => {   // sample every 20 ms: was a message playing while the app spoke?
    const p = window.__voice.player; window.__overlap = 0; window.__spoke = 0;
    setInterval(() => { if (p.saying()) { window.__spoke++; if (p.snapshot().status === 'playing') window.__overlap++; } }, 20);
  });
  fake.post({topic: 'alpha', content: report('Wait for me')});
  await app.page.evaluate(() => { window.__voice.player.say('Now on alpha'); });   // the prompt is being made while the message arrives
  await app.waitFor('the message plays', () => window.__voice.player.snapshot().status === 'playing', undefined, 15000);
  await sleep(1500);
  assert.ok(await app.page.evaluate(() => window.__spoke) > 3, 'the prompt was never sampled\n' + (await app.page.evaluate(() => window.__voice.log.text())).split('\n').slice(-60).join('\n'));
  assert.equal(await app.page.evaluate(() => window.__overlap), 0, 'a message played while the app was speaking');
};

// Start and end sounds were sometimes missing: the first tap plays silence on each element to unlock it and paused the element
// afterwards, also when a real sound had started on it by then (seen on GitHub: a prompt "over" after 13 ms).
scenarios.soundRightAfterTheFirstTapIsNotCut = async ctx => {
  const {app} = await world(ctx);
  await app.page.evaluate(() => {
    const proto = HTMLMediaElement.prototype, {play, pause} = proto, p = window.__voice.player; window.__cut = 0; window.__tone = 0;
    proto.pause = function () { if (this.src.startsWith('blob:') && !this.paused && !this.ended) window.__cut++; return pause.call(this); };
    proto.play = function () { const r = play.call(this); if (!this.src.startsWith('data:')) return r;
      return Promise.race([r, new Promise(d => setTimeout(d, 50))]).catch(() => {}).then(() => { if (!window.__tone++) p.earcon([440], 0.5); return r; }); };   // a tone starts as the silence does (Firefox refuses the empty clip)
    p.unlock();
  });
  await app.waitFor('a tone started', () => window.__tone > 0);
  await sleep(400);
  assert.equal(await app.page.evaluate(() => window.__cut), 0, 'the tone was cut off by the unlocking');
};
// Chromium itself pauses a prompt as it starts, 1 in 240 right after the first tap, and it was lost (messageWaitsForAppSpeech): it goes on. One we stop stays stopped
scenarios.promptPausedByTheBrowserGoesOn = async ctx => {
  const {app} = await world(ctx, {fakeOpts: {ttsMsPerChunk: 1500}});
  await app.unlock(); await sleep(500);
  const said = stop => app.page.evaluate(async stop => {
    const p = window.__voice.player, proto = HTMLMediaElement.prototype, play = proto.play; let left = 1;
    proto.play = function () { const r = play.call(this); if (left && !this.src.startsWith('data:')) { left = 0; r.then(() => stop ? p.stopSay() : this.pause()).catch(() => {}); } return r; };
    await p.say('Now on alpha' + (stop ? ' again' : ''));
    const t = performance.now(); while (p.saying() && performance.now() - t < 5000) await new Promise(d => setTimeout(d, 20));
    proto.play = play; return performance.now() - t;
  }, stop);
  const on = await said(false), off = await said(true);
  assert.ok(on > 1000, `the prompt was over after ${on} ms`); assert.ok(off < 1000, `the stopped prompt went on for ${off} ms`);
};
// A stopped sound's `pause` event comes late: it is not the end of the sound started after it on the same element, and the stopped
// one's end does not take away the next one's (Chromium counted that one as playing for 1.5 s after it had ended, and reading waited).
scenarios.lateEventOfAStoppedSoundDoesNotEndTheNext = async ctx => {
  const {app} = await world(ctx);
  await app.unlock(); await sleep(300);
  const over = await app.page.evaluate(async () => {   // a tone's clip is given back when the tone is over
    const p = window.__voice.player, real = URL.revokeObjectURL, made = URL.createObjectURL, urls = [], over = [];
    // the player's own time limit (2.5 s for a tone of 1 s) comes 10 s later: a browser that starts a sound 1.5 s late (Firefox on a slow machine) does not reach it, a lost end does
    const later = window.setTimeout; window.setTimeout = (f, ms, ...a) => later(f, ms > 2300 && ms < 2900 ? ms + 10000 : ms, ...a);
    URL.createObjectURL = b => { const u = made.call(URL, b); urls.push(u); return u; };
    URL.revokeObjectURL = u => { over.push([urls.indexOf(u), Math.round(performance.now() - t0)]); real.call(URL, u); };
    const t0 = performance.now(); p.earcon([440], 1); p.stopSay(); p.earcon([550], 1);
    while (over.length < 2 && performance.now() - t0 < 9000) await new Promise(r => later(r, 50));
    await new Promise(r => later(r, 300));   // nothing is over twice
    window.setTimeout = later;
    return over;
  });
  console.log('tones over [which, ms]: ' + JSON.stringify(over));
  assert.deepEqual(over.map(o => o[0]), [0, 1], 'each tone is over once, in order: ' + JSON.stringify(over));
  assert.ok(over[0][1] < 400 && over[1][1] > 900, 'the stopped tone is over at once, the next at its own end: ' + JSON.stringify(over));
};

// A quiet start word was missed and the server heard something else: a quiet clip keeps the audio from before the barge-in and is brought up to a normal level.
scenarios.quietSpeechClipKeepsItsOnsetAndIsAmplified = async ctx => {
  const {app} = await world(ctx, {fakeMic: 'silent', prefs: {'voice2-vc': true}});
  await app.unlock();
  await app.waitFor('microphone open', () => window.__voice.vctl.recorder.micOpen(), undefined, 15000);
  await sleep(2500);   // the noise floor settles on silence
  await app.page.evaluate(() => { window.__micGain.gain.value = 0.016; });   // sine of rms ~0.011
  await sleep(900);
  await app.page.evaluate(() => { window.__micGain.gain.value = 0.0002; });
  await app.waitFor('the clip', () => /mic\s+clip \d+:/.test(window.__voice.log.text()), undefined, 15000);
  const line = await app.page.evaluate(() => window.__voice.log.text().split('\n').find(l => /mic\s+clip \d+:/.test(l)));
  const [, audio, speech, peak] = /(\d+)ms audio, (\d+)ms speech, peak ([\d.]+)/.exec(line);
  assert.ok(Number(peak) >= 0.1, `a quiet clip went out at peak ${peak}: ${line}`);
  assert.ok(Number(audio) - Number(speech) >= 250, `the clip holds no audio from before the barge-in (${audio} ms audio, ${speech} ms speech): ${line}`);
};

// ---- The daily flows of the end-to-end gate (the same flows as nvim_zulip's tests/e2e/flows.lua): each states the observable timeline it expects. ----
const audioStarts = app => app.logCount(/audio\s+start \d+:\d+/);
/** The human's own messages on the fake server. */
const humanPosts = fake => fake.messages.filter(m => m.sender_id === HUMAN && m.stream_id === IDS.AMH);   // not the requests to the relay
// Timeline: reading -> start word (reading pauses) -> dictation -> end word -> own message posted once, nothing else changed or marked read, reading resumes within 1.5 s of the post.
scenarios.dailyReplyFlowTimeline = async ctx => {
  const {fake, app} = await world(ctx, {fakeMic: 'silent', fakeOpts: {ttsMsPerChunk: 900}, prefs: {'voice2-vc': true, 'voice2-kws': true}});
  fake.setStt('please fix the build tomato');
  await app.unlock();
  const old = fake.post({topic: 'alpha', content: report('Old'), unread: false});
  await app.waitLog(/command spotter: \d+ phrases/, 40000);
  await app.waitFor('microphone open', () => window.__voice.vctl.recorder.micOpen(), undefined, 15000);
  const one = fake.post({topic: 'alpha', content: report('One')});
  await app.waitFor('reading', () => window.__voice.player.snapshot().status === 'playing');
  const agentOf = () => JSON.stringify(fake.messages.filter(m => m.stream_id === IDS.AMH && m.sender_id !== HUMAN).map(m => [m.id, m.content, m.subject]));
  const agentBefore = agentOf();
  await app.page.evaluate(() => { const c = window.__voice.vctl; c.hear.on(); c.hear.keyword('ATTENTION'); window.__micGain.gain.value = 1; });   // the human speaks: the fake microphone turns loud
  await app.waitFor('session open', () => window.__voice.vctl.sessionOpen());
  await app.waitFor('reading paused for the dictation', () => window.__voice.player.snapshot().status !== 'playing');
  await app.waitLog(/speech detected while (idle|paused)/, 20000);   // the recorder holds the dictation
  await app.page.evaluate(() => { window.__voice.vctl.hear.keyword('TOMATO'); window.__micGain.gain.value = 0.0002; });   // the human stops speaking
  await app.page.evaluate(() => { for (let u = 1; u < 400; u++) window.__voice.vctl.hear.failed(u); });   // nothing else is being transcribed
  await app.waitFor('the reply is posted', () => /sending now/.test(window.__voice.log.text()), undefined, 8000);
  const t0 = Date.now();
  while (!humanPosts(fake).length && Date.now() - t0 < 5000) await sleep(20);
  const n0 = await audioStarts(app);
  await sleep(300);
  assert.equal(humanPosts(fake).length, 1, 'the reply was not posted exactly once');
  assert.ok(/please fix the build/.test(humanPosts(fake)[0].content) && !/tomato/i.test(humanPosts(fake)[0].content), 'the reply is not the dictated text without the end word: ' + humanPosts(fake)[0].content);
  assert.equal(agentOf(), agentBefore, 'an agent message changed');
  assert.equal(fake.isRead(one), false, 'the send marked the message being read as read');
  assert.equal(fake.isRead(old), true);
  const resumed = await app.waitFor('reading resumes', n => window.__voice.player.snapshot().status === 'playing' || (window.__voice.log.text().match(/audio\s+start \d+:\d+/g) ?? []).length > n, n0, 4000);
  assert.ok(resumed + 300 <= 1500 + 300, `reading resumed ${resumed + 300} ms after the post`);
  assert.equal(await app.page.evaluate(() => document.querySelectorAll('.msg.mine, .msg.sent').length) <= 1, true, 'the reply is shown more than once');
};
// Timeline: command word + command, each: switch next -> next thread; switch back -> first; pause -> paused; resume -> playing; latest message -> reads the last; help -> the help is spoken.
scenarios.dailyCommandsPauseResumeHelpLatest = async ctx => {
  const {fake, app} = await commandWorld(ctx, {fakeMic: 'silent'});
  const gap = () => sleep(1700);   // past the repeat window of the command word
  await app.page.evaluate(() => { const p = window.__voice.player; window.__said = []; const o = p.say; p.say = (...a) => { window.__said.push(String(a[0])); return o.apply(p, a); }; });
  fake.post({topic: 'alpha', content: report('Fresh')});
  await app.waitFor('reading', () => window.__voice.player.snapshot().status === 'playing');
  await inCommand(app, 'Switch next.');
  await app.waitFor('switched to the unread thread', () => window.__voice.current() === 'gamma'); await gap();
  await inCommand(app, 'Switch back.');
  await app.waitFor('switched back', () => window.__voice.current() === 'alpha'); await gap();
  await app.waitFor('alpha reads again', () => window.__voice.player.snapshot().status === 'playing');
  await inCommand(app, 'Pause.');
  await app.waitFor('paused', () => window.__voice.player.snapshot().status === 'paused'); await gap();
  await inCommand(app, 'Resume.');
  await app.waitFor('playing again', () => window.__voice.player.snapshot().status === 'playing'); await gap();
  await inCommand(app, 'Latest message.');
  await app.waitFor('latest message', () => /navigate .*end|latest/i.test(window.__voice.log.text())); await gap();
  await inCommand(app, 'Help.');
  await app.waitFor('the help is spoken', () => window.__said.some(t => /Reading:/.test(t))); await gap();
  assert.equal(humanPosts(fake).length, 0, 'a command posted a message');
};
// Timeline: an urgent message arrives while a report is read: the pop-up shows, the notice is spoken once, the urgent message is not marked read, nothing is posted.
scenarios.dailyUrgentWhileReading = async ctx => {
  const {fake, app} = await world(ctx, {fakeOpts: {ttsMsPerChunk: 900}, prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  await app.waitLog(/command spotter: \d+ phrases/, 40000);
  fake.post({topic: 'alpha', content: report('Long', ['One', 'Two', 'Three', 'Four', 'Five', 'Six'].map(n => n + ' paragraph of the long report.').join('\n\n'))});
  await app.waitFor('reading', () => window.__voice.player.snapshot().status === 'playing');
  await app.page.evaluate(() => window.__voice.vctl.hear.on());
  await spyUrgentSay(app);
  const urgent = fake.post({topic: 'urgent · beta', content: 'urgent thing', unread: true});
  await app.waitFor('urgent pop-up', () => !document.getElementById('urgent').hidden, undefined, 10000);
  await app.waitFor('the notice is spoken', () => window.__urgentSaid >= 1, undefined, 20000);
  await sleep(1500);
  assert.equal(await urgentSaid(app), 1, 'the urgent notice was spoken more than once');
  assert.equal(fake.isRead(urgent), false, 'the urgent message was marked read by the notice');
  assert.equal(humanPosts(fake).length, 0);
};
// Timeline: the microphone is gone (NotFoundError) when voice control is switched on: the app says so and turns voice control off, nothing crashes; with the microphone back, switching it on opens the mic and the start word opens a session.
scenarios.dailyMicLossAndRecovery = async ctx => {
  const {app} = await world(ctx, {fakeMic: 'tone', prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  await app.waitFor('microphone open', () => window.__voice.vctl.recorder.micOpen(), undefined, 15000);
  await app.page.evaluate(() => {
    const md = navigator.mediaDevices, real = md.getUserMedia.bind(md);
    window.__gone = true; window.__said = [];
    md.getUserMedia = (...a) => window.__gone ? Promise.reject(new DOMException('gone', 'NotFoundError')) : real(...a);
    const p = window.__voice.player, o = p.say; p.say = (...a) => { window.__said.push(String(a[0])); return o.apply(p, a); };
  });
  await app.page.evaluate(() => document.getElementById('set-voice').click());   // off
  await sleep(300);
  await app.page.evaluate(() => document.getElementById('set-voice').click());   // on: the microphone is gone
  await app.waitFor('the loss is told', () => window.__said.some(t => /Microphone stopped/.test(t)), undefined, 8000);
  assert.equal(await app.page.evaluate(() => document.getElementById('set-voice').checked), false, 'voice control stayed on without a microphone');
  await app.page.evaluate(() => { window.__gone = false; });
  await app.page.evaluate(() => document.getElementById('set-voice').click());   // the microphone is back
  await app.waitFor('microphone open again', () => window.__voice.vctl.recorder.micOpen(), undefined, 15000);
  await app.page.evaluate(() => { const c = window.__voice.vctl; c.hear.on(); c.hear.keyword('ATTENTION'); });
  await app.waitFor('the start word opens a session', () => window.__voice.vctl.sessionOpen());
  assert.deepEqual(app.errors, [], 'the page threw');
};
/** Runs the scenarios named in `names` (default all); returns `[{name, error}]` for the failures. */
// The urgent notice must not play over the human's speech (it came back, because the rule lived in the shell): the core releases the notice only in standby while the human is silent.
async function spyUrgentSay(app) {
  await app.page.evaluate(() => { const p = window.__voice.player; window.__urgentSaid = 0; const o = p.say; p.say = (...a) => { if (/urgent/i.test(String(a[0]))) window.__urgentSaid++; return o.apply(p, a); }; });
}
const urgentSaid = app => app.page.evaluate(() => window.__urgentSaid);
scenarios.urgentNoticeWaitsForInputSession = async ctx => {
  const {fake, app} = await world(ctx, {prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  await app.page.evaluate(() => { window.__voice.vctl.hear.on(); window.__voice.vctl.hear.keyword('ATTENTION'); });
  await app.waitFor('input session', () => window.__voice.vctl.sessionOpen());
  await spyUrgentSay(app);
  fake.post({topic: 'urgent · beta', content: 'urgent thing', unread: true});
  await app.waitFor('urgent pop-up', () => !document.getElementById('urgent').hidden, undefined, 10000);
  await sleep(2500);
  assert.equal(await urgentSaid(app), 0, 'the urgent notice was spoken during an input session');
  await app.page.evaluate(() => window.__voice.vctl.hear.keyword('POTATO'));
  await app.waitFor('session closed', () => !window.__voice.vctl.sessionOpen());
  await app.waitFor('the notice after the session', () => window.__urgentSaid === 1, undefined, 8000);
};
scenarios.urgentNoticeWaitsForSpeechInStandby = async ctx => {
  const {fake, app} = await world(ctx, {prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  await app.page.evaluate(() => { window.__voice.vctl.hear.on(); window.__voice.vctl.hear.onset(901); });   // the human starts to speak: no transcript yet
  await spyUrgentSay(app);
  fake.post({topic: 'urgent · beta', content: 'urgent thing', unread: true});
  await app.waitFor('urgent pop-up', () => !document.getElementById('urgent').hidden, undefined, 10000);
  await sleep(2500);
  assert.equal(await urgentSaid(app), 0, 'the urgent notice was spoken over the human\'s speech');
  await app.page.evaluate(() => window.__voice.vctl.hear.failed(901));   // the utterance is over
  await app.waitFor('the notice after the speech', () => window.__urgentSaid === 1, undefined, 8000);
};
scenarios.urgentNoticeWaitsForDictation = async ctx => {
  const {fake, app} = await world(ctx, {live: true, fakeMic: 'silent', prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  await app.page.evaluate(() => window.__voice.vctl.hear.on());
  await app.page.locator('#mic').click();
  await app.waitFor('recording', () => document.getElementById('composer').classList.contains('rec'));
  await app.waitFor('dictation mic ready', () => /dictation mic ready/.test(window.__voice.log.text()));
  await sleep(500);
  await spyUrgentSay(app);
  fake.post({topic: 'urgent · beta', content: 'urgent thing', unread: true});
  await app.waitFor('urgent pop-up', () => !document.getElementById('urgent').hidden, undefined, 10000);
  await sleep(2500);
  assert.equal(await urgentSaid(app), 0, 'the urgent notice was spoken during dictation');
  await app.page.locator('#mic').click();
  await app.waitFor('dictation over', () => !document.getElementById('composer').classList.contains('rec'));
  await app.waitFor('the notice after dictation', () => window.__urgentSaid === 1, undefined, 8000);
};

// Parity probe (not a regression scenario: runs only when PARITY_IN is set): every phrase is spoken in command mode of a fresh app; what changed is written to PARITY_OUT as JSON, so two builds can be diffed.
scenarios.parityCommands = async ctx => {
  if (!process.env.PARITY_IN) return;
  const phrases = readFileSync(process.env.PARITY_IN, 'utf8').split('\n').filter(Boolean), out = {};
  const names = ['alpha', 'weather_viz', 'garden_plan', 'human_mgr', 'ui_client_colors', 'sea_kite', 'main_manager', 'two_red_boats', 'old_maps', 'paper_boat_club'];
  for (const phrase of phrases) {
    const {fake, app} = await world(ctx, {topic: 'alpha', prefs: {'voice2-vc': true, 'voice2-kws': true}, seed: fake => { for (const n of names) for (let i = 0; i < 3; i++) fake.post({topic: n, content: report('Msg ' + i), unread: i > 0}); }});
    await app.unlock();
    await sleep(600);
    await app.page.evaluate(() => { window.__voice.vctl.hear.on(); window.__voice.vctl.hear.keyword('TORNADO'); });
    await sleep(300);
    await app.page.evaluate(p => window.__voice.vctl.hear.commands(p), phrase);
    await sleep(Number(process.env.PARITY_WAIT) || 1800);
    out[phrase] = await app.page.evaluate(() => ({topic: window.__voice.current(), status: window.__voice.player.snapshot().status, suspended: window.__voice.vctl.suspended(), session: window.__voice.vctl.sessionOpen()}));
    await app.close();
  }
  writeFileSync(process.env.PARITY_OUT, JSON.stringify(out, null, 1));
};

// The keep-alive beat plays every 5 s of the session, also while the human is still speaking (the core suppressed it during speech).
scenarios.keepAliveBeatsWhileSpeaking = async ctx => {
  const {app} = await world(ctx, {prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  await app.page.evaluate(() => { const p = window.__voice.player; window.__beats = 0; const o = p.earcon; p.earcon = (notes, ...a) => { if (notes?.[0] === 220) window.__beats++; return o.call(p, notes, ...a); }; window.__voice.vctl.hear.on(); window.__voice.vctl.hear.keyword('ATTENTION'); });
  await app.waitFor('input session', () => window.__voice.vctl.sessionOpen());
  await app.page.evaluate(() => window.__voice.vctl.hear.onset(55));   // the human starts speaking and goes on
  await app.waitFor('a keep-alive beat while speaking', () => window.__beats >= 1, undefined, 9000);
};
/** Longest stretch the page's main thread was unavailable, from a 10 ms heartbeat (Firefox has no long-task API); the page keeps `window.__gaps`. */
const watchBlocking = page => page.evaluate(() => { window.__gaps = {max: 0, last: performance.now()}; setInterval(() => { const n = performance.now(); window.__gaps.max = Math.max(window.__gaps.max, n - window.__gaps.last - 10); window.__gaps.last = n; }, 10); });
// Firefox froze for seconds rebuilding the on-device spotter on the main thread: the spotter lives in a Web Worker, so a rebuild never blocks the page.
scenarios.spotterRebuildNeverBlocksThePage = async ctx => {
  const {app} = await world(ctx, {prefs: {'voice2-vc': true, 'voice2-kws': true}, fakeMic: 'tone'});
  await app.page.evaluate(() => window.__voiceStart = performance.now());
  await watchBlocking(app.page);
  await app.waitFor('spotter ready', () => window.__voice.log.text().includes('kws    ready in'), undefined, 40000);
  const load = await app.page.evaluate(() => Math.round(window.__gaps.max));
  await app.page.evaluate(() => { window.__gaps.max = 0; });
  const ms = await app.page.evaluate(async () => { const k = window.__voice.vctl.kws, t = performance.now(); await k.setCommands([{tag: 'ALPHA_X', text: 'alpha x'}, {tag: 'BETA_X', text: 'beta x'}, {tag: 'GAMMA_X', text: 'gamma x'}]); await new Promise(r => setTimeout(r, 300)); return Math.round(performance.now() - t); });
  const rebuild = await app.page.evaluate(() => Math.round(window.__gaps.max));
  if (process.env.KWS_REPORT) console.log(`${process.env.BROWSER || 'chromium'}: load blocked ${load} ms, rebuild blocked ${rebuild} ms (rebuild took ${ms} ms)`);
  assert.ok(rebuild <= 200, `a spotter rebuild blocked the page for ${rebuild} ms`);
  // (a shared CI machine is slow at times: 245-262 ms several times, with nothing changed here; the freeze this guards against was seconds)
  assert.ok(load <= 500, `loading the spotter blocked the page for ${load} ms`);
};
// No long silence between "Now on X" and reading: the player waited up to 2.5 s (polling every 250 ms) for a service pre-render that was never coming. A thread whose
// message has no bundle is asked for at once: the first audio is there within a second of the switch (the fake relay answers in 10 ms; before the fix: 2.5 s and more).
scenarios.switchReadsWithoutWaitingForPrerender = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: fake => {
    fake.post({topic: 'alpha', content: report('Here'), unread: false});
    fake.post({topic: 'beta', content: '[beta] B\n\nFirst paragraph.\n\nSecond paragraph.\n\nThird paragraph.'});
  }});
  await app.unlock();
  await app.waitFor('threads listed', () => window.__voice.model.topics().length >= 2);
  await app.page.setViewportSize({width: 1200, height: 800});
  await app.waitFor('sidebar listed', () => document.querySelectorAll('#picker #topics li').length >= 2);
  // Timed in the page, from the click to the request for beta's speech: under load the harness's click and polling (and the fake relay, and decoding) add seconds that
  // are not the app's; the bug was the app holding the request back (2.5 s), which this measures alone.
  await app.page.evaluate(() => {
    window.__clickAt = null; window.__askedAt = null;
    document.addEventListener('click', () => { window.__clickAt ??= performance.now(); }, true);
    const real = window.fetch;
    window.fetch = function (url, opts) { if (window.__clickAt !== null && window.__askedAt === null && /First paragraph/.test(decodeURIComponent(String(opts?.body ?? '').replace(/\+/g, ' ')))) window.__askedAt = performance.now(); return real.apply(this, arguments); };
  });
  await app.page.click('#picker #topics li:not([aria-current])');
  await app.waitFor('beta reads', () => /audio\s+start \d+:\d+/.test(window.__voice.log.text()) && document.getElementById('agent-name').textContent === 'beta', undefined, 8000);
  const ms = await app.page.evaluate(() => window.__askedAt === null ? null : Math.round(window.__askedAt - window.__clickAt));
  assert.ok(ms !== null, 'beta read without a speech request seen after the click');
  assert.ok(ms < 1000, `beta's speech asked for ${ms} ms after the switch (no service pre-render exists)`);
  if (process.env.SWITCH_REPORT) console.log(`switch -> speech request ${ms} ms`);
};
// A message that comes in between press and release of a thread's row redrew the list: the pressed row was gone, and the tap did nothing.
scenarios.tapOnAThreadSurvivesANewMessage = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: fake => {
    fake.post({topic: 'alpha', content: report('Here'), unread: false});
    fake.post({topic: 'beta', content: report('There'), unread: false});
  }});
  await app.page.setViewportSize({width: 1200, height: 800});
  await app.waitFor('sidebar listed', () => document.querySelectorAll('#picker #topics li').length >= 2);
  const row = await app.page.locator('#picker #topics li:not([aria-current])').boundingBox();
  await app.page.mouse.move(row.x + row.width / 2, row.y + row.height / 2);
  await app.page.mouse.down();
  fake.post({topic: 'alpha', content: report('Meanwhile'), unread: false});   // (alpha stays first: the rows keep their places)
  await app.waitFor('the message is there', () => document.getElementById('feed').textContent.includes('Meanwhile'));
  await sleep(300);
  await app.page.mouse.up();
  await app.waitFor('beta is open', () => document.getElementById('agent-name').textContent === 'beta', undefined, 3000);
  // the list is redrawn once the finger is up
  await app.waitFor('the list is current', () => document.querySelector('#picker #topics li[aria-current]')?.textContent.includes('beta'), undefined, 3000);
  fake.post({topic: 'gamma', content: report('New')});
  await app.waitFor('a new thread is listed', () => [...document.querySelectorAll('#picker #topics li')].some(l => l.textContent.includes('gamma')), undefined, 5000);
  assert.deepEqual(app.errors, []);
};
// A send must not stay pending: a long dictation made over 50 parts; the relay (cap 40 parts) ignored the request, and the send stayed "Sending..." for ever, blocking every later send.
// The parts are packed (finished transcripts join), so a long reply is one request the relay accepts.
scenarios.longDictationIsPackedAndSent = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  const words = Array.from({length: 54}, (_, i) => `Sentence number ${i + 1}.`);
  await app.page.evaluate(words => window.__voice.sendLocal('long', words.map(text => ({text}))), words);
  await app.waitFor('the long reply is posted', () => document.querySelectorAll('.msg.mine.sending, .msg.mine.failed').length === 0, undefined, 15000);
  const sent = fake.relayRequests.filter(r => r.op === 'send');
  assert.equal(sent.length, 1, `${sent.length} send requests`);
  assert.ok(sent[0].items.length <= 40, `${sent[0].items.length} parts in one request`);
  assert.ok(fake.messages.some(m => m.sender_id === HUMAN && m.content.includes('Sentence number 54.') && m.content.includes('Sentence number 1.')), 'the long reply never reached the topic');
};

// Guarantee: a send ends as sent or failed-with-retry (never "Sending..." for ever), whatever the relay does. The clock of the page jumps (the core counts online time from the page's `Date.now`).
scenarios.sendTheRelayNeverAnswersEndsFailedWithRetry = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  await app.page.evaluate(() => { const real = Date.now.bind(Date); window.__skew = 0; Date.now = () => real() + window.__skew; });
  fake.holdRelay(true);   // a relay that takes the request and never answers
  await app.page.evaluate(() => window.__voice.sendLocal('hello', [{text: 'hello there'}]));
  await app.waitFor('the send is out', () => document.querySelectorAll('.msg.mine.sending').length === 1);
  for (let i = 0; i < 12 && !(await app.page.evaluate(() => document.querySelector('.msg.mine.failed'))); i++) {
    await app.page.evaluate(() => { window.__skew += 100000; window.__voice.sendTick(); });
    await sleep(2000);
  }
  assert.ok(await app.page.evaluate(() => document.querySelector('.msg.mine.failed')), 'a send nobody answered never ended as failed');
  assert.ok(await app.page.evaluate(() => [...document.querySelectorAll('.msg.mine.failed button')].some(b => b.textContent === 'Retry')), 'no retry button on the failed send');
  // a later send is not blocked by it, and the retry works once the relay answers
  fake.holdRelay(false);
  await app.page.evaluate(() => [...document.querySelectorAll('.msg.mine.failed button')].find(b => b.textContent === 'Retry').click());
  await app.waitFor('the retried send is posted', () => document.querySelectorAll('.msg.mine.sending, .msg.mine.failed').length === 0, undefined, 15000);
  assert.ok(fake.messages.some(m => m.sender_id === HUMAN && m.content.includes('hello there')), 'the retried reply never reached the topic');
};

// The waiting sound was missing after a switch or a spoken reply: it
// must actually play (not only be asked for) while the next message's audio loads after a voice switch and after a reply is sent.
const ambientWithin = (app, ms) => app.waitFor('the waiting sound plays', () => window.__voice.player.ambientOn(), undefined, ms);
scenarios.loadingSoundAfterVoiceSwitch = async ctx => {
  const {fake, app} = await commandWorld(ctx);
  await app.page.evaluate(() => { window.__micGain.gain.value = 0; });   // the human is silent after the command (the fake microphone's tone is speech without end)
  await sleep(1500);
  fake.holdRelay(req => req.op === 'tts' && req.texts.join(' ') !== 'gamma');   // the message's speech is slow; the prompt is not
  await inCommand(app, 'Switch to gamma.');
  await app.waitFor('switched to gamma', () => window.__voice.current() === 'gamma');
  await ambientWithin(app, 9000);   // 5.7 s here: the fake microphone's speech never ends, which holds "Now on gamma" for 4 s; a busy machine passed 6 s
  fake.holdRelay(false);
  await app.waitFor('gamma plays', () => /audio\s+start \d+:0/.test(window.__voice.log.text()), undefined, 20000);
  await app.waitFor('waiting sound off', () => !window.__voice.player.ambientOn(), undefined, 3000);
};
// "Now on X" must be said as soon as a thread opens, with the waiting sound while it loads
// (a "Now on X" whose speech was slow was dropped and said after loading; a thread's first fetch was silent).
scenarios.switchSaysWhereBeforeItLoads = async ctx => {
  const {fake, app} = await commandWorld(ctx, {fakeMic: 'silent'});   // a switch by hand over the human's speech says nothing
  await app.page.evaluate(() => { window.__micGain.gain.value = 0; });
  await sleep(1500);
  const loaded = fake.hold((method, path, p) => method === 'GET' && path === 'messages' && JSON.stringify(p.narrow).includes('delta'));
  fake.holdRelay(req => req.op === 'tts' && req.texts.join(' ') === 'delta');
  await app.page.evaluate(() => window.__voice.switchTopic('delta'));
  await app.waitFor('delta is announced at once', () => /sound \d+: announce delta/.test(window.__voice.log.text()), undefined, 1000);
  await ambientWithin(app, 5000);   // the announcement's own speech is slow
  fake.holdRelay(false);
  await app.waitFor('the announcement is said while the thread still loads', () => /announce delta[^]*sound \d+: waiting[^]*announce delta/.test(window.__voice.log.text()), undefined, 3000);
  await app.waitFor('the waiting sound comes back', () => /announce delta[^]*sound \d+: waiting[^]*announce delta[^]*sound \d+: waiting/.test(window.__voice.log.text()), undefined, 8000);
  await app.page.evaluate(() => document.getElementById('listen').click());
  await app.waitFor('voice control off: silent', () => !window.__voice.player.ambientOn(), undefined, 1000);
  await sleep(500);
  assert.equal(await app.page.evaluate(() => window.__voice.player.ambientOn()), false, 'the history is waited for aloud with voice control off');
  await app.page.evaluate(() => document.getElementById('listen').click());
  await ambientWithin(app, 5000);
  loaded();
  await app.waitFor('loaded: the waiting sound ends', () => !window.__voice.player.ambientOn(), undefined, 3000);
  await sleep(1000);
  assert.equal((await app.page.evaluate(() => window.__voice.log.text())).match(/sound \d+: announce delta/g).length, 2, 'said again after loading');
  assert.deepEqual(app.errors, []);
};
// The cause found: a short sound (a cough, a clank, a breath after the reply) gave the core an onset whose clip the recorder dropped (under 250 ms of speech); nothing else followed,
// the core counted the human as speaking for 30 s and refused the waiting sound. The stray onset is replayed here as the core saw it.
scenarios.loadingSoundAfterStraySpeech = async ctx => {
  const {fake, app} = await commandWorld(ctx);
  await app.page.evaluate(() => { window.__micGain.gain.value = 0; });
  await sleep(1500);
  fake.holdRelay(req => req.op === 'tts' && req.texts.join(' ') !== 'gamma');
  await inCommand(app, 'Switch to gamma.');
  await app.waitFor('switched to gamma', () => window.__voice.current() === 'gamma');
  await app.page.evaluate(() => window.__voice.vctl.hear.onset(9999));   // speech began; its clip never comes
  await ambientWithin(app, 6000);   // reading is held for the speech, or loading: either way the human hears that something is coming
  await app.waitFor('loading gamma', () => window.__voice.player.snapshot().status === 'loading', undefined, 20000);
  await ambientWithin(app, 3000);
  fake.holdRelay(false);
  await app.waitFor('gamma plays', () => /audio\s+start \d+:0/.test(window.__voice.log.text()), undefined, 20000);
};
scenarios.loadingSoundAfterVoiceReply = async ctx => {
  const {fake, app} = await endWordWorld(ctx, 'please fix the build tomato');
  await app.page.evaluate(() => window.__voice.vctl.hear.keyword('TOMATO'));
  await app.page.evaluate(() => { for (let u = 1; u < 400; u++) window.__voice.vctl.hear.failed(u); });
  await app.waitFor('posted', () => /sending now/.test(window.__voice.log.text()), undefined, 6000);
  await app.page.evaluate(() => { window.__micGain.gain.value = 0; for (let u = 1; u < 400; u++) window.__voice.vctl.hear.failed(u); });   // the human stopped talking
  fake.holdRelay(true);
  fake.post({topic: 'alpha', content: report('Answer')});
  await ambientWithin(app, 8000);
  fake.holdRelay(false);
};

// Migration step 2 (core/DESIGN.md "Redesign: one owner per state"): the core owns the loading sound, the offline sentence and the end beep; the page reports.
// A tone cut at full level is a click in the speaker: rendered to its samples, a stopped tone never jumps, and it is silent within 30 ms.
scenarios.stoppedToneFadesOut = async ctx => {
  const {app} = await world(ctx, {});
  const r = await app.page.evaluate(async () => {
    const HZ = 48000, STOP_S = 0.5005, ac = new OfflineAudioContext(1, HZ, HZ), buf = ac.createBuffer(1, HZ, HZ), ch = buf.getChannelData(0);
    for (let i = 0; i < HZ; i++) ch[i] = 0.45 * Math.cos(2 * Math.PI * 440 * i / HZ);
    const sound = window.__voice.player.fadingSource(ac, buf);
    sound.src.start();
    sound.stop(STOP_S);   // told ahead: Firefox cannot halt a rendering to stop it there
    const out = (await ac.startRendering()).getChannelData(0), jump = (a, b) => { let m = 0; for (let i = a + 1; i < b; i++) m = Math.max(m, Math.abs(out[i] - out[i - 1])); return m; };
    const at = Math.round(STOP_S * HZ);
    return {tone: jump(1000, at - 1000), stop: jump(at - 500, at + 3000), before: Math.abs(out[at - 200]), after: Math.max(...out.slice(at + HZ * 0.03).map(Math.abs))};
  });
  assert.ok(r.stop <= r.tone * 1.1, 'a jump at the stop: ' + JSON.stringify(r));
  assert.equal(r.after, 0, 'still sounding 30 ms after the stop: ' + JSON.stringify(r));
};
/** Records what the page says and beeps (`window.__said`, `window.__beeps`) and every waiting-sound start (`window.__ambient`). */
const recordSounds = app => app.page.evaluate(() => {
  const p = window.__voice.player, say = p.say.bind(p), earcon = p.earcon.bind(p), ambient = p.ambient.bind(p);
  window.__said = []; window.__beeps = []; window.__ambient = 0;
  p.say = text => { window.__said.push(text); return say(text); };
  p.earcon = (notes, ...a) => { window.__beeps.push(notes.join('/')); return earcon(notes, ...a); };
  p.ambient = on => { if (on) window.__ambient++; return ambient(on); };
});
// A switch must play nothing with autoplay off.
// Cause: the page told the core autoplay=1 always, so after a switch the core's settle asked to play and the page resumed the reading cut off there.
scenarios.switchAutoplayOffPlaysNothing = async ctx => {
  // fakeMic 'silent': Firefox plays the fake tone from the start, so before the gain dropped it was a 5 s utterance that opened a reply ("hello"), and the spoken "resume" rightly started the reading paused inside that open reply
  const {fake, app} = await world(ctx, {topic: 'alpha', fakeMic: 'silent', prefs: {'voice2-vc': true, 'voice2-kws': true, 'voice2-autoplay': false}, fakeOpts: {ttsMsPerChunk: 1500}, seed: fake => {
    fake.post({topic: 'alpha', content: report('Alpha long reading')});
    fake.post({topic: 'beta', content: report('Beta here'), unread: false});
  }});
  await app.unlock();
  await app.waitFor('spotter ready', () => window.__voice.log.text().includes('kws    ready in'), undefined, 30000);
  await app.page.evaluate(() => { window.__micGain.gain.value = 0; window.__voice.vctl.hear.on(); });
  await app.page.setViewportSize({width: 1200, height: 800});
  await app.waitFor('sidebar listed', () => document.querySelectorAll('#picker #topics li').length >= 2);
  await app.page.locator('#play').click();   // the human starts alpha by hand ...
  await app.waitFor('alpha playing', () => window.__voice.player.snapshot().status === 'playing', undefined, 15000);
  await recordSounds(app);
  const click = name => app.page.evaluate(n => [...document.querySelectorAll('#picker #topics li')].find(li => li.textContent.includes(n)).click(), name);
  await click('beta');   // ... and switches away mid-reading: alpha is cut off
  await app.waitFor('on beta', () => window.__voice.current() === 'beta');
  const mark = (await app.log()).length;
  await sleep(1500);
  await click('alpha');   // back by tap
  await app.waitFor('on alpha', () => window.__voice.current() === 'alpha');
  await sleep(2500);
  await inCommand(app, 'Switch to beta.');   // and by voice, away and back
  await app.waitFor('on beta by voice', () => window.__voice.current() === 'beta', undefined, 10000);
  await sleep(1500);
  await inCommand(app, 'Switch to alpha.');
  await app.waitFor('on alpha by voice', () => window.__voice.current() === 'alpha', undefined, 10000);
  await sleep(3000);
  const after = (await app.log()).slice(mark);
  assert.ok(!/audio\s+start \d+:\d+/.test(after), 'autoplay is off, yet a reading started after a switch:\n' + after.split('\n').filter(l => /start|autoplay|play/.test(l)).join('\n'));
  assert.equal(await app.page.evaluate(() => window.__ambient), 0, 'the loading sound played after a switch with autoplay off');
  // a spoken "resume" still plays with autoplay off
  await inCommand(app, 'Resume.');
  await app.waitFor('resume by voice plays', m => /audio\s+start \d+:\d+/.test(window.__voice.log.text().slice(m)), mark, 15000);
};
// A lost connection must not sound like loading: "connection lost" is said once, then silence; "reconnected" when it is back.
// Only with voice control on (the connection and reload sounds are silent with it off).
scenarios.offlineSaysConnectionLostOnce = async ctx => {
  const {fake, app} = await world(ctx, {fakeMic: 'silent', prefs: {'voice2-vc': true}});
  await app.unlock();
  await recordSounds(app);
  fake.setFault('down');
  await app.waitFor('offline', () => window.__voice.events.info().state === 'offline', undefined, 30000);
  await app.waitFor('"Connection lost." said', () => window.__said.includes('Connection lost.'), undefined, 10000);
  await sleep(4000);
  assert.equal(await app.page.evaluate(() => window.__said.filter(t => t === 'Connection lost.').length), 1, 'said once');
  assert.equal(await app.page.evaluate(() => window.__ambient), 0, 'the waiting sound played while offline');
  fake.clearFault();
  await app.waitFor('live', () => window.__voice.events.info().state === 'live' && !window.__voice.events.info().loading, undefined, 30000);
  await app.waitFor('"Reconnected." said', () => window.__said.includes('Reconnected.'), undefined, 10000);
  assert.equal(await app.page.evaluate(() => window.__ambient), 0, 'the waiting sound played around the outage');
};
// The reading that runs out ends with a beep, not words.
scenarios.endOfQueueIsABeep = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  await recordSounds(app);
  fake.post({topic: 'alpha', content: report('Short one', 'Only paragraph.')});
  await app.waitFor('playing', () => /audio\s+start \d+:0/.test(window.__voice.log.text()), undefined, 15000);   // from the log: the short reading's 1.6 s of 'playing' was missed by the poll on a loaded run (chromium)
  await app.waitFor('the end beep', () => window.__beeps.includes('587/440'), undefined, 20000);
  await sleep(1000);
  const said = await app.page.evaluate(() => window.__said);
  assert.deepEqual(said, [], 'words at the end of the reading: ' + JSON.stringify(said));
};

// A switch to a thread whose last message only changed pending items: an unread message that is only an amh footer has nothing to say.
// It played nothing, gave no end sound, and "switch next" kept coming back to it.
// Switching to it says "Now on X", then the end-of-messages beep; the message counts read once reached, so the next "switch next" moves on.
scenarios.footerOnlyMessageIsReadOnSwitch = async ctx => {
  let footer;
  const {fake, app} = await world(ctx, {topic: 'alpha', prefs: {'voice2-vc': true, 'voice2-kws': true}, fakeMic: 'tone', seed: f => {
    f.post({topic: 'alpha', content: report('Here', 'Only paragraph.'), unread: false});
    f.post({topic: 'gamma', content: report('Gamma news', 'Gamma paragraph.')});
    footer = f.post({topic: 'beta', content: '[beta] beta: items\n\npending item created:\n- "check the build"\n\nopen items:\n- "check the build"'});   // the newest: beta is listed first
  }});
  await app.unlock();
  await app.waitFor('spotter ready', () => window.__voice.log.text().includes('kws    ready in'), undefined, 30000);
  await app.page.evaluate(() => { window.__voice.vctl.hear.on(); window.__micGain.gain.value = 0; });
  await recordSounds(app);
  await sleep(1500);
  await inCommand(app, 'Switch next.');
  await app.waitFor('on beta', () => window.__voice.current() === 'beta', undefined, 10000);
  await app.waitFor('beta announced', () => window.__said.some(t => /^beta$/.test(t)), undefined, 10000);
  await app.waitFor('the end beep', () => window.__beeps.includes('587/440'), undefined, 10000);
  for (let i = 0; i < 50 && !fake.isRead(footer); i++) await sleep(100);
  assert.equal(fake.isRead(footer), true, 'the footer-only message stayed unread');
  await sleep(1500);
  await inCommand(app, 'Switch next.');
  await app.waitFor('on gamma', () => window.__voice.current() === 'gamma', undefined, 10000);
};

// The human's sent message must stay in the feed: it vanished and the agent's
// answer showed in its place. The echo of a sent message replaced the local bubble with `local.node.replaceWith`, but a feed redrawn while the bubble waited (here: a switch away and back
// before the echo was shown) had detached that node, so the server copy went nowhere. The server copy is now placed by id like any message and the bubble removed.
scenarios.sentMessageStaysWhenTheFeedIsRedrawnBeforeItsEcho = async ctx => {
  const {fake, app} = await world(ctx, {seed: f => { f.post({topic: 'alpha', content: report('Earlier', 'Only paragraph.'), unread: false}); f.post({topic: 'beta', content: report('Beta', 'Beta paragraph.'), unread: false}); }});
  await app.unlock();
  const feed = () => app.page.evaluate(() => [...document.querySelectorAll('#feed .msg')].map(n => (n.classList.contains('mine') ? 'me: ' : 'agent: ') + n.querySelector('.bubble, .title')?.textContent));
  await app.page.locator('#draft').fill('my question');
  await app.page.evaluate(() => { document.getElementById('composer').requestSubmit(); window.__voice.switchTopic('beta'); });
  await app.waitFor('posted', () => window.__voice.model.messages('alpha').some(m => m.content === 'my question'));
  await app.page.evaluate(() => window.__voice.switchTopic('alpha'));
  fake.post({topic: 'alpha', content: report('Answer', 'The answer.')});
  await sleep(5000);   // past the 4 s a sent bubble waits for its echo
  assert.deepEqual(await feed(), ['agent: Earlier', 'me: my question', 'agent: Answer']);
};

// 667d15e removed the web's `markRead` but `onItemStart` still called it: a reading started past an unread message threw (no highlight, nothing marked). Since migration step 3 the core
// (`read.rs` `Started`) reads every earlier unread message of the thread when a later one starts.
scenarios.tapOnALaterMessageReadsTheEarlierUnread = async ctx => {
  const {fake, app} = await world(ctx, {prefs: {'voice2-autoplay': false}});
  const first = fake.post({topic: 'alpha', content: report('One', 'First one.')}), second = fake.post({topic: 'alpha', content: report('Two', 'Second one.')});
  await app.waitFor('shown', () => document.querySelectorAll('#feed .msg.agent').length === 2);
  await app.page.locator(`#feed .msg[data-id="${second}"] .s`).first().click();
  await app.waitFor('the second message highlighted', id => document.querySelector(`#feed .msg[data-id="${id}"] .s.now`) !== null, second, 15000);
  for (let i = 0; i < 40 && !fake.isRead(first); i++) await sleep(100);
  assert.ok(fake.isRead(first), 'the earlier unread message stayed unread');
};

// Playback resumes when the connection is back, unless the human paused it:
// the tap machine is the core's since migration step 4 (`tap.rs`): a reading the human paused stays paused across a drop; one the drop stopped goes on.
scenarios.pausedByTapStaysPausedAcrossAReconnect = async ctx => {
  const {fake, app} = await world(ctx, {fakeOpts: {ttsMsPerChunk: 3000}});
  await app.unlock();
  fake.post({topic: 'alpha', content: report('Long')});
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing', undefined, 15000);
  await app.page.locator('#play').click();
  await app.waitFor('paused', () => window.__voice.player.snapshot().status === 'paused');
  fake.setFault('down', 3000);
  await app.waitFor('offline', () => window.__voice.events.info().state !== 'live', undefined, 15000);
  await app.waitFor('live again', () => window.__voice.events.info().state === 'live' && !window.__voice.events.info().loading, undefined, 30000);
  await sleep(1500);
  assert.equal(await app.page.evaluate(() => window.__voice.player.snapshot().status), 'paused', 'the reconnect resumed a reading the human paused');
  await app.page.locator('#play').click();
  await app.waitFor('the play tap resumes', () => window.__voice.player.snapshot().status === 'playing');
};

// DESIGN migration step 5 (items 8, 9, 15): a new message arriving and its `[switch: TASK]` line are the core's (`app.rs` `arrival`, `directive.rs`). A guard of the web's rules it kept:
// a reading here goes on through a new message; a directive switches once its message was heard to its end, reads it, and never fires again after coming back.
scenarios.directiveSwitchesAfterItsMessageIsHeardOnce = async ctx => {
  const {fake, app} = await world(ctx, {seed: f => { f.post({topic: 'beta', content: '[beta] Beta\n\nBeta paragraph.', unread: false}); }});
  await app.unlock();
  const first = fake.post({topic: 'alpha', content: report('First', 'Only paragraph.')});
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing', undefined, 15000);
  const second = fake.post({topic: 'alpha', content: report('Go on', 'Read this first.\n\n[switch: beta]')});
  await app.waitFor('switched to beta', () => window.__voice.current() === 'beta', undefined, 30000);
  const log = await app.log();
  assert.ok(new RegExp(`audio\\s+start ${second}:`).test(log), 'switched before its message was heard (it was appended to the reading)');
  for (let i = 0; i < 40 && !(fake.isRead(first) && fake.isRead(second)); i++) await sleep(100);
  assert.ok(fake.isRead(second), 'the directive message stayed unread');
  await app.page.evaluate(() => window.__voice.switchTopic('alpha'));
  await sleep(2500);
  assert.equal(await app.page.evaluate(() => window.__voice.current()), 'alpha', 'the directive fired again after coming back');
  // a directive with nothing to hear fires at once while nothing plays
  fake.post({topic: 'alpha', content: '[alpha] Move\n\n[switch: beta]'});
  await app.waitFor('switched to beta again', () => window.__voice.current() === 'beta', undefined, 15000);
};

// Seen while recording the app: the first agent message after the page opened was read twice in full. With voice control on, the core starts the reading
// while it is told of the message; the page then saw a reading and appended the same message to it.
scenarios.firstMessageIsReadOnce = async ctx => {
  const {fake, app} = await world(ctx, {fakeMic: 'silent', prefs: {'voice2-vc': true}, seed: f => { f.post({sender: IDS.HUMAN, topic: 'alpha', content: 'please do it', unread: false}); }});
  await app.unlock();
  for (const [title, text] of [['First', 'Only paragraph.'], ['Second', 'Another paragraph.']]) {
    await app.waitFor('microphone quiet for a while', () => window.__voice.vctl.micQuietMs() > 2500, undefined, 10000);   // sooner, the core's own start is held back and nothing overlaps
    const id = fake.post({topic: 'alpha', content: report(title, text)});
    await app.waitFor('message queued', id => window.__voice.player.queuedMsgIds().includes(id), id, 15000);
    await app.waitFor('read to its end', () => window.__voice.player.snapshot().status === 'idle', undefined, 30000);
    const ends = (await app.log()).match(new RegExp(`read\\s+message ${id} finished`, 'g')) ?? [];
    assert.equal(ends.length, 1, `${title} message was read ${ends.length} times`);
  }
};

// The relay posted a voice reply at its deadline and added the late clips by an edit;
// the web app kept showing the text before the edit while nvim showed the whole reply.
scenarios.ownMessageEditIsShown = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: fake => { fake.post({topic: 'alpha', content: report('Alpha here'), unread: false}); }});
  const id = fake.post({sender: IDS.HUMAN, topic: 'alpha', content: 'The lamp is green, but.', unread: false});
  await app.waitFor('reply shown', () => document.querySelector('#feed')?.textContent.includes('lamp is green, but.'));
  fake.edit(id, 'The lamp is green, but. The other lamp is still purple.');
  await app.waitFor('edit shown', () => document.querySelector('#feed')?.textContent.includes('is still purple'), undefined, 5000);
};

// Likely cause of a reply shown cut short: a message edited while the page was not running (iOS reloads
// suspended tabs) kept its cached text: a fetch never replaced a message already in the model. The server's newer text wins.
scenarios.editWhileClosedIsShownAfterReload = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: fake => { fake.post({topic: 'alpha', content: report('Alpha here'), unread: false}); }});
  const id = fake.post({sender: IDS.HUMAN, topic: 'alpha', content: 'The lamp is green, but.', unread: false});
  await app.waitFor('reply shown', () => document.querySelector('#feed')?.textContent.includes('lamp is green, but.'));
  await sleep(1200);   // the cache is written 800 ms after a change
  const url = app.page.url();
  await app.page.goto('about:blank');
  fake.edit(id, 'The lamp is green, but. The other lamp is still purple.');
  await app.page.goto(url);
  await app.waitFor('edit shown after reload', () => document.querySelector('#feed')?.textContent.includes('is still purple'), undefined, 10000);
};

// The start sound was sometimes missing: every sound the core asks for, and its end, is in the log, so a missing one can be checked.
scenarios.soundsAreLogged = async ctx => {
  const {app} = await world(ctx, {prefs: {'voice2-vc': true, 'voice2-kws': true}});
  await app.unlock();
  await app.page.evaluate(() => { window.__voice.vctl.hear.on(); window.__voice.vctl.hear.keyword('ATTENTION'); });
  await app.waitLog(/sound \d+: earcon ready/, 5000);
  await app.waitLog(/sound \d+ ended/, 5000);
};

// A switch must be named aloud: a voice switch to a thread
// with something to read says "Now on X" before the reading.
scenarios.voiceSwitchSaysNowOn = async ctx => {
  const {app} = await world(ctx, {topic: 'alpha', prefs: {'voice2-vc': true, 'voice2-kws': true}, fakeMic: 'tone', seed: f => {
    f.post({topic: 'alpha', content: report('Here', 'Only paragraph.'), unread: false});
    f.post({topic: 'beta', content: report('Beta news', 'Beta paragraph.')});
  }});
  await app.unlock();
  await app.waitFor('spotter ready', () => window.__voice.log.text().includes('kws    ready in'), undefined, 30000);
  await app.page.evaluate(() => { window.__voice.vctl.hear.on(); window.__micGain.gain.value = 0; });
  await recordSounds(app);
  await sleep(1500);
  await inCommand(app, 'Switch next.');
  await app.waitFor('on beta', () => window.__voice.current() === 'beta', undefined, 10000);
  await app.waitFor('beta announced', () => window.__said.some(t => /^beta$/.test(t)), undefined, 10000);
  await sleep(1500);
  assert.equal(await app.page.evaluate(() => window.__said.filter(t => /^beta$/.test(t)).length), 1, 'a voice switch says the name once');
};

// A switch by hand (a tap on a thread, the next/previous buttons, a key) says "Now on X" too while voice control is on, as it did before the core (b4f81cd) and as nvim does:
// the web sent the core only the thread change, never the announce (tag 22) the core plays for a switch by hand.
scenarios.handSwitchSaysNowOn = async ctx => {
  // fakeMic 'silent': a tone heard before the gain drops is a long utterance (Firefox starts the fake stream at once; Chromium and WebKit did not), and a hand switch inside the human's speech rightly says nothing
  const {app} = await world(ctx, {topic: 'alpha', prefs: {'voice2-vc': true, 'voice2-kws': true}, fakeMic: 'silent', seed: f => {
    f.post({topic: 'alpha', content: report('Here', 'Only paragraph.'), unread: false});
    f.post({topic: 'beta', content: report('Beta news', 'Beta paragraph.')});
    f.post({topic: 'gamma', content: report('Gamma news', 'Gamma paragraph.'), unread: false});
  }});
  await app.unlock();
  await app.waitFor('spotter ready', () => window.__voice.log.text().includes('kws    ready in'), undefined, 30000);
  await app.page.evaluate(() => { window.__voice.vctl.hear.on(); window.__micGain.gain.value = 0; });
  await recordSounds(app);
  await sleep(1500);
  await app.page.evaluate(() => { const s = document.getElementById('search'); s.value = 'beta'; s.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter'})); });   // typed in the search, Enter
  await app.waitFor('on beta', () => window.__voice.current() === 'beta', undefined, 10000);
  await app.waitFor('beta announced', () => window.__said.some(t => /^beta$/.test(t)), undefined, 10000);
  await sleep(1500);
  await app.page.evaluate(() => document.getElementById('prev-agent').click());   // switch back by hand, to a thread with nothing new
  await app.waitFor('on alpha', () => window.__voice.current() === 'alpha', undefined, 10000);
  await app.waitFor('alpha announced', () => window.__said.some(t => /^alpha$/.test(t)), undefined, 10000);
  assert.equal(await app.page.evaluate(() => window.__said.filter(t => /^beta$/.test(t)).length), 1, 'beta announced once');
};

/**
 * Playwright's WebKit on Linux can deadlock while it unloads a clip (211 of about 3300 repeats; in all 15 stacks taken the main thread was in GStreamer's state change and
 * `wavparse` waited for the main thread). An iPhone has no GStreamer. Only then, when the page answers nothing any more or its process is gone, is a scenario repeated;
 * a page that answers has failed. The other browsers never repeat, so a page our own code blocks still fails there.
 */
const browserHung = async ctx => process.env.BROWSER === 'webkit' && process.platform === 'linux' && !!ctx.page
  && !await Promise.race([ctx.page.evaluate(() => true).catch(() => false), sleep(5000).then(() => false)]);
const HUNG_REPEATS = 2;
/** Where a scenario that timed out stood: a page that does not answer is blocked, one that answers shows its last log lines. */
const lastSeen = async ctx => !ctx.page ? 'no page was open yet'
  : Promise.race([ctx.page.evaluate(() => window.__voice?.log.text().split('\n').slice(-15).join('\n') ?? 'the app had not started').then(t => `the page answers; its log ends:\n${t}`, e => `the page is gone: ${e.message}`),
    sleep(5000).then(() => 'the page does not answer: it is blocked')]);
/** Scenarios that measure how long the page is blocked: they run after the others, one at a time, else they measure the load of three other browsers (223 and 333 ms). */
const ALONE = new Set(['spotterRebuildNeverBlocksThePage']);

export async function runAll(dist, names, {parallel = 4} = {}) {
  const srv = await serve(dist);
  const all = names.length ? names : Object.keys(scenarios), failures = [];
  const worker = async todo => {
    for (let name; (name = todo.shift()) !== undefined;) {
      for (let again = 0, hung = true; hung; again++) {
        hung = false;
        const ctx = {srv, dist, closers: []};
        const start = Date.now();
        try { await Promise.race([scenarios[name](ctx), sleep(90000).then(() => { throw Error('scenario timed out after 90 s'); })]); }
        catch (error) {
          if (again < HUNG_REPEATS && await browserHung(ctx)) { hung = true; console.log(`BROWSER HUNG in ${name} (${String(error.message).split('\n')[0]}): repeated`); }
          else { failures.push({name, error}); console.error(`FAIL ${name}: ${error.message ?? error}`); if (/scenario timed out/.test(error.message)) console.error(await lastSeen(ctx)); }   // at once: a later crash must not hide it
        }
        finally { await Promise.all(ctx.closers.map(c => c().catch(() => {}))); if (process.env.SCENARIO_TIMES) console.log(`${name}: ${Date.now() - start} ms`); }
      }
    }
  };
  const together = all.filter(n => !ALONE.has(n));
  await Promise.all(Array.from({length: parallel}, () => worker(together)));
  await worker(all.filter(n => ALONE.has(n)));
  await srv.close();
  return failures;
}

// A panel of agent keywords as buttons, with an optional message, in English and Chinese
// (where "agent" is 智能体): the agent-keyword panel, its list from the relay.
scenarios.keywordPanelSends = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: f => f.post({topic: 'alpha', content: report('Here', 'Hi.'), unread: false})});
  await app.waitFor('keyword button shown', () => !document.getElementById('kw-open').hidden, undefined, 10000);
    // the keyword panel opens from the agent chooser, not the bar
  const openKw = async () => { if (!await app.page.isVisible('#kw-open')) { await sleep(450); await app.page.click('#agent'); } await app.page.click('#kw-open'); };   // 450 ms: the chip ignores a tap within 400 ms of the chooser closing
  assert.ok(!await app.page.evaluate(() => document.getElementById('bar').contains(document.getElementById('kw-open'))), 'not on the bar');
  assert.ok(await app.page.evaluate(() => document.querySelectorAll('#kw-help dt').length === 5 && document.querySelector('#kw-help').textContent.includes('replace this agent')), 'help lists the keywords');
  await openKw();
  await app.page.click('[data-kw="replace"]');
  await app.page.fill('#kw-tool', 'codex'); await app.page.fill('#kw-effort', 'high'); await app.page.fill('#kw-text', 'start over');
  await app.page.click('#kw-send');
  await app.waitFor('sent', () => !document.getElementById('kw-sheet').open, undefined, 5000);
  const sent = async want => { const deadline = Date.now() + 8000; while (Date.now() < deadline) { if (fake.messages.some(m => m.subject === 'alpha' && m.content === want)) return; await sleep(100); } assert.fail('not sent: ' + JSON.stringify(want) + ' have ' + JSON.stringify(fake.messages.map(m => m.content))); };
  await sent('replace this agent with codex high\nstart over');
  await openKw();
  await app.page.click('[data-kw="status"]');
  assert.ok(await app.page.evaluate(() => document.getElementById('kw-text').hidden), 'status takes no message');
  await app.page.click('#kw-send');
  await sent('report agent status');
  await openKw();
  await app.page.click('[data-kw="for_manager"]');
  assert.ok(await app.page.evaluate(() => document.getElementById('kw-send').disabled), 'for manager needs a message');
  await app.page.keyboard.press('Escape');
  // Chinese: does_zh and the first Chinese spelling; replace says 用
  await app.page.evaluate(() => { const s = document.getElementById('set-lang'); s.value = 'zh'; s.dispatchEvent(new Event('change')); });
  await openKw();
  const labels = await app.page.evaluate(() => [...document.querySelectorAll('.kw-btn b')].map(b => b.textContent));
  assert.deepEqual(labels, ['立即回答', '汇报智能体状态', '替换此智能体', '终止此智能体', '转给经理']);
  assert.ok(await app.page.evaluate(() => document.querySelector('[data-kw="terminate"]').textContent.includes('关闭该任务并停止它的智能体')), 'does_zh shown');
  await app.page.click('[data-kw="replace"]');
  await app.page.fill('#kw-model', 'opus');
  await app.page.click('#kw-send');
  await sent('替换此智能体 用 opus');
};

// Seen at 390x780: the line of what the microphone heard sat at a fixed height and was drawn over the agent button.
scenarios.heardLineCoversNoControl = async ctx => {
  const {app} = await world(ctx, {});
  for (const [width, height] of [[390, 780], [320, 568], [1280, 800]]) {
    await app.page.setViewportSize({width, height});
    const covered = await app.page.evaluate(() => {
      const heard = document.getElementById('heard'); heard.textContent = '[ATTENTION]';
      const a = heard.getBoundingClientRect();
      if (!a.height || a.top < 0) return ['the line is not visible'];
      return [...document.querySelectorAll('button, textarea')].filter(e => { const b = e.getBoundingClientRect(); return b.width && b.height && !e.closest('dialog, #feed') && a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom; }).map(e => e.id);
    });
    assert.deepEqual(covered, [], `at ${width}x${height} the line covers controls`);
  }
};

// With autoplay off, ending input mode must not start reading: an unread message is on screen, the input opens, the human
// touches the message while speaking (or does not), and the input ends: nothing may be read.
scenarios.inputStartsNoReadingWithAutoplayOff = async ctx => {
  for (const touch of [false, true]) {
    const {app} = await world(ctx, {fakeMic: 'silent', prefs: {'voice2-vc': true, 'voice2-kws': true, 'voice2-autoplay': false}, seed: f => { f.post({topic: 'alpha', content: report('Unread', 'Not asked for.')}); }});
    await app.unlock();
    await app.page.evaluate(() => { window.__voice.vctl.hear.on(); window.__voice.vctl.hear.keyword('ATTENTION'); });
    await app.waitFor('input open', () => window.__voice.vctl.sessionOpen());
    if (touch) await app.page.evaluate(() => document.querySelector('.msg.agent .s').click());
    await app.page.evaluate(() => window.__voice.vctl.hear.keyword('POTATO'));
    await app.waitFor('input closed', () => !window.__voice.vctl.sessionOpen());
    await sleep(4000);   // the quiet the page waits for before it reads, and more
    const log = await app.log();
    assert.ok(!/audio\s+(start \d|idle -> )/.test(log), `a reading started after the input (touched: ${touch}):\n${log.split('\n').filter(l => /audio|app  |vc  /.test(l)).slice(-15).join('\n')}`);
  }
};

// A command restores a cancelled input.
scenarios.restoreBringsACancelledReplyBack = async ctx => {
  const {fake, app} = await world(ctx, {fakeMic: 'silent', prefs: {'voice2-vc': true, 'voice2-kws': true, 'voice2-autoplay': false}});
  await app.unlock();
  const hear = (what, arg) => app.page.evaluate(([w, a]) => window.__voice.vctl.hear[w](a), [what, arg]);
  const draft = () => app.page.evaluate(() => document.getElementById('draft').value);
  await hear('on'); await hear('keyword', 'ATTENTION');
  await app.waitFor('input open', () => window.__voice.vctl.sessionOpen());
  await hear('commands', 'Fix the build first.');
  await hear('keyword', 'POTATO');
  await app.waitFor('cancelled', () => !window.__voice.vctl.sessionOpen());
  assert.equal(await draft(), '', 'the cancelled reply left the box');
  await sleep(1700);
  await inCommand(app, 'Restore.');
  await app.waitFor('the reply is back in the box', () => /Fix the build first/.test(document.getElementById('draft').value));
  await hear('commands', 'And tell me. Tomato.');
  await app.waitFor('posted', () => /sending now/.test(window.__voice.log.text()), undefined, 15000);
  await sleep(1000);
  const mine = fake.messages.filter(m => m.sender_id === HUMAN && m.subject === 'alpha').map(m => m.content);   // (not the relay's requests)
  assert.equal(mine.length, 1, 'posted once: ' + JSON.stringify(mine));
  assert.match(mine[0], /Fix the build first\. And tell me\./);
};

// The default words changed in an update: the page's saved state brings the old ones, and this version's words count.
scenarios.stateOfAnOlderVersionTakesTheWordsOfThisOne = async ctx => {
  const {app} = await world(ctx, {fakeMic: 'silent', prefs: {'voice2-vc': true, 'voice2-kws': true, 'voice2-autoplay': false}});
  await app.unlock();
  await app.page.evaluate(() => {
    const v = window.__voice.vctl; v.hear.on();
    const s = v.snapshot(), f = s.core.split('\x1f');
    if (f[2] !== 'tornado' || f[4] !== 'potato') throw new Error('the state does not start with the words: ' + f.slice(0, 5));
    [f[2], f[4]] = ['potato', 'tornado'];
    v.resume({...s, core: f.join('\x1f')});
    v.hear.keyword('TORNADO');
  });
  await app.waitFor('command mode by the word of this version', () => /earcon command|command mode/.test(window.__voice.log.text()) && window.__voice.vctl.sessionOpen());
};

// The keywords are for the human only: a guest's relay answers an empty list, and the page shows no button and no help.
scenarios.keywordsHiddenForGuest = async ctx => {
  const {app} = await world(ctx, {fakeOpts: {keywords: []}});
  await app.waitLog(/kw +0 agent keywords/, 10000);
  assert.ok(await app.page.evaluate(() => document.getElementById('kw-open').hidden && document.getElementById('kw-help').hidden && !document.querySelector('.kw-btn')), 'a guest sees no keywords');
};

// A saved retired end word shows and works as the current default, and the interface names no retired word.
scenarios.retiredEndWordIsNeverShown = async ctx => {
  const {app} = await world(ctx, {prefs: {'voice2-resume-phrase': 'rule'}});
  assert.equal(await app.page.evaluate(() => window.__voice.vctl.shownWord('end')), 'tomato', 'a saved retired end word is still the end word');
  await app.page.evaluate(() => document.getElementById('settings').click());
  const text = await app.page.evaluate(() => document.getElementById('settings-sheet').innerText + ' ' + document.getElementById('mode-hint').textContent);
  for (const word of ['rule', 'roo', 'kangaroo']) assert.ok(!new RegExp(`\\b${word}\\b`, 'i').test(text), `the interface names the retired word "${word}"`);
};

// Phone: the thread picker never scrolls sideways; the search row is at its bottom, the first thread right above it, later ones further up; it sits on the bottom edge.
scenarios.pickerScrollsOnlyUpDownAndGrowsUp = async ctx => {
  const long = 'a_thread_name_without_any_space_that_is_far_wider_than_a_phone_screen_' + 'x'.repeat(80);
  const {app} = await world(ctx, {topic: 'alpha', phone: true, seed: fake => { for (const topic of ['alpha', 'beta', 'gamma', long]) fake.post({topic, content: report('T ' + topic.slice(0, 8)), unread: false}); }});
  await app.waitFor('threads listed', () => window.__voice.model.topics().length >= 4);
  await app.page.click('#agent');
  await app.waitFor('picker listed', () => document.querySelectorAll('#picker #topics li').length >= 4);
  const s = await app.page.evaluate(() => {
    const els = ['#picker', '#picker .sheet', '#picker #topics'].map(q => document.querySelector(q));
    for (const e of els) e.scrollLeft = 200;   // a sideways swipe
    const rows = [...document.querySelectorAll('#picker #topics li')].map(li => li.getBoundingClientRect());
    return {
      wide: els.map(e => e.scrollWidth - e.clientWidth), left: els.map(e => e.scrollLeft), page: document.scrollingElement.scrollWidth - innerWidth,
      rowsBottomUp: rows.every((r, i) => i === 0 || r.bottom <= rows[i - 1].top + 1), searchBelow: document.getElementById('search').getBoundingClientRect().top >= rows[0].bottom - 1,
      gapBelow: innerHeight - document.getElementById('picker').getBoundingClientRect().bottom,
    };
  });
  assert.deepEqual(s.left, [0, 0, 0], 'the picker scrolled sideways: ' + JSON.stringify(s));
  assert.ok(s.wide.every(w => w <= 0) && s.page <= 0, 'something in the picker is wider than the screen: ' + JSON.stringify(s));
  assert.ok(s.searchBelow && s.rowsBottomUp, 'the list does not grow from the search row at the bottom upward: ' + JSON.stringify(s));
  assert.ok(s.gapBelow < 40, 'the picker does not sit on the bottom edge: ' + JSON.stringify(s));
};

// At no moment does a sent message show twice in the feed.
scenarios.sentMessageNeverShowsTwice = async ctx => {
  const {fake, app} = await world(ctx);
  await app.page.evaluate(() => {
    window.__maxCopies = 0;
    const count = () => { const shown = [...document.querySelectorAll('#feed .msg')]; for (let i = 0; i < 3; i++) window.__maxCopies = Math.max(window.__maxCopies, shown.filter(n => n.textContent.includes(`purple kettle ${i}`)).length); };   // copies of each message, not of all three
    new MutationObserver(count).observe(document.getElementById('feed'), {childList: true, subtree: true, characterData: true});
  });
  for (let i = 0; i < 3; i++) {
    await app.page.locator('#draft').fill(`purple kettle ${i}`);
    await app.submit();
    await app.waitFor('posted and shown', i => [...document.querySelectorAll('#feed .msg:not(.sending)')].some(n => n.textContent.includes(`purple kettle ${i}`)) && !document.querySelector('#feed .msg.sending'), i);
  }
  await sleep(1500);   // a late event or refresh of the thread would add the copy now
  assert.equal(fake.messages.filter(m => m.content.startsWith('purple kettle')).length, 3, 'not one post per send');
  assert.equal(await app.page.evaluate(() => [...document.querySelectorAll('#feed .msg')].filter(n => n.textContent.includes('purple kettle')).length), 3, 'the feed does not show each send once');
  assert.equal(await app.page.evaluate(() => window.__maxCopies), 1, 'a sent message showed twice for a moment');
};

// The names of closed threads no longer fit into one message (amh): the ping points to further messages, each read once
scenarios.closedThreadsInFurtherMessagesAreHidden = async ctx => {
  const {fake, app} = await world(ctx, {seed: f => { for (const topic of ['alpha', 'beta', 'gamma', 'delta']) f.post({topic, content: 'old', unread: false}); f.setPriorities({}, ['beta']); f.setClosedMore([['gamma'], ['delta']]); }});
  const names = () => app.page.evaluate(() => window.__voice.model.topics().map(t => t.name).sort());
  await app.waitFor('only the open thread listed', () => window.__voice.model.topics().map(t => t.name).join() === 'alpha');
  await app.page.click('#dbg-ping', {force: true}).catch(() => app.page.evaluate(() => document.getElementById('dbg-ping').click()));
  for (let i = 0; i < 100 && fake.relayRequests.filter(r => r.op === 'ping').length < 2; i++) await sleep(50);
  await sleep(500);
  assert.deepEqual(await names(), ['alpha']);
  assert.deepEqual(await app.page.evaluate(() => window.__voice.model.threads().filter(t => t.closed).map(t => t.name).sort()), ['beta', 'delta', 'gamma']);
  assert.equal(fake.calls.filter(c => c.method === 'GET' && /^messages\/\d+$/.test(c.path)).length, 2, 'each further message is read once');
};

// A voice reply waits on the relay with its state on its bubble; the send button spins only for a typed post.
scenarios.voiceReplyNeverSpinsTheSendButton = async ctx => {
  const {fake, app} = await world(ctx);
  await app.unlock();
  fake.holdRelay(true);   // the relay takes the reply and does not answer yet
  await app.page.evaluate(() => { window.__spun = false; new MutationObserver(() => { if (document.getElementById('send').classList.contains('busy')) window.__spun = true; }).observe(document.getElementById('send'), {attributes: true}); });
  await app.page.evaluate(() => window.__voice.sendLocal('hello', [{text: 'seven quiet lanterns'}]));
  await app.waitFor('the reply is on its way', () => document.querySelectorAll('.msg.mine.sending').length === 1);
  await sleep(3000);
  assert.equal(await app.page.evaluate(() => window.__spun || document.getElementById('send').classList.contains('busy')), false, 'the send button spins while a voice reply waits on the relay');
  fake.holdRelay(false);
  await app.waitFor('the reply is posted', () => document.querySelectorAll('.msg.mine.sending, .msg.mine.failed').length === 0, undefined, 15000);
};

if (import.meta.url === `file://${process.argv[1]}`) {
  const dist = process.env.DIST ?? (() => { const d = mkdtempSync(tmpdir() + '/zv-scn-'); process.on('exit', () => rmSync(d, {recursive: true, force: true})); execFileSync('node', [new URL('../build.mjs', import.meta.url).pathname, d], {stdio: 'ignore'}); return d; })();
  const failures = await runAll(dist, process.argv.slice(2));
  for (const {name, error} of failures) console.error(`FAIL ${name}: ${error.stack ?? error}`);
  process.exit(failures.length ? 1 : 0);
}
