/**
 * Regression scenarios: the built page in a headless browser against a fake Zulip (`fake-zulip.mjs`, `harness.mjs`). Prints only failures.
 * Usage: DIST=<build dir> node test/scenarios.mjs [name...]   (no DIST: builds into a temp dir first). BROWSER=webkit|chromium (default chromium).
 * Every reported bug gets a scenario here (see README.md): it must fail on the code before its fix.
 */
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {mkdtempSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {createFake, IDS} from './fake-zulip.mjs';
import {openApp, serve, sleep} from './harness.mjs';

const {HUMAN, BOT} = IDS;
const PARAGRAPHS = ['First paragraph of the report.', 'Second paragraph of the report.', 'Third paragraph of the report.', 'Fourth paragraph of the report.'].join('\n\n');
const report = (title, body = PARAGRAPHS) => `[alpha] ${title}\n\n${body}`;
export const scenarios = {};

/** Starts a fake, a page on it, and the first gesture; `seed(fake)` runs before the page loads. `topic` is the open thread. */
async function world(ctx, {seed = () => {}, topic = 'alpha', fakeOpts, prefs} = {}) {
  const fake = createFake(fakeOpts);
  seed(fake);
  const app = await openApp({srv: ctx.srv, fake, prefs: {'voice2-topic': topic, ...prefs}});
  ctx.closers.push(app.close);
  await app.waitFor('app live', () => window.__voice?.events.info().state === 'live', undefined, 15000);
  return {fake, app};
}

// (a) 2026-11-29 e65dcbb: a reply arriving while a message is read aloud cut the reading off.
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
  await sleep(500);   // the read flag goes out after the last chunk
  assert.equal(fake.isRead(id), true, 'read once heard');
};

// 2026-11-30: 🧑 "The switch next command on the web app is also broken. It doesn't switch to the next urgent unread message": it took the first unread thread
// after the current one in list order, not the most important unread thread.
scenarios.switchNextTakesTopUnread = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'alpha', seed: fake => {
    fake.post({topic: 'alpha', content: report('Here'), unread: false});
    fake.post({topic: 'gamma', content: report('Top')});
    fake.post({topic: 'beta', content: report('Later')});
    fake.setPriorities({gamma: 1, alpha: 2, beta: 3});
  }});
  await app.waitFor('threads listed', () => window.__voice.model.topics().length === 3);
  const top = await app.page.evaluate(() => window.__voice.model.topics().find(t => t.unread > 0 && t.name !== 'alpha').name);   // the first unread thread as listed (urgent ones come first)
  await app.page.click('#next-unread');
  await app.waitFor('switched', () => document.getElementById('agent-name').textContent !== 'alpha');
  assert.equal(await app.page.evaluate(() => document.getElementById('agent-name').textContent), top);
};

// (b) 2026-11-29 b13da3e: Zulip lists the human's own API posts as unread and omits `sender_ids`, so threads counted them unread and sorted by unread instead of by priority.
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

// (c) 2026-11-28 4d01756: a reply of the human's marks the thread's earlier agent messages read (here: replayed from a recorded sequence).
scenarios.replyMarksEarlierRead = async ctx => {
  const {fake, app} = await world(ctx, {topic: 'beta', seed: fake => fake.post({topic: 'beta', content: report('Else'), unread: false})});
  const steps = [{at: 0, do: 'post', topic: 'alpha', content: report('One')}, {at: 100, do: 'post', topic: 'alpha', content: report('Two')}];
  await fake.replay(steps);
  await app.waitFor('two unread in alpha', () => window.__voice.model.unreadAgentMessages('alpha').length === 2);
  await fake.replay([{at: 0, do: 'post', sender: HUMAN, topic: 'alpha', content: 'reply from the neovim client'}]);
  await app.waitFor('alpha read', () => window.__voice.model.unreadAgentMessages('alpha').length === 0);
  await sleep(300);
  assert.ok(fake.messages.filter(m => m.subject === 'alpha').every(m => fake.isRead(m.id)), 'earlier messages are not read on the server');
};

// (d) 2026-11-29 a229bdf: a connection drop while waiting for audio keeps the waiting sound on and playback resumes by itself on reconnect (it used to stop and need a tap).
scenarios.dropWhileLoadingResumesOnReconnect = async ctx => {
  const {fake, app} = await world(ctx, {fakeOpts: {ttsMsPerChunk: 500}});
  await app.unlock();
  fake.post({topic: 'alpha', content: report('First')});
  await app.waitFor('playing', () => window.__voice.player.snapshot().status === 'playing');
  fake.holdRelay(true);   // the relay is slow for the second message
  const second = fake.post({topic: 'alpha', content: report('Second')});
  await app.waitFor('loading the second message', () => window.__voice.player.snapshot().status === 'loading', undefined, 15000);
  fake.setFault('down');
  await app.waitFor('waiting sound on', () => /waiting sound on/.test(window.__voice.log.text()), undefined, 15000);
  assert.ok(await app.page.evaluate(() => document.body.classList.contains('offline')), 'page shows offline');
  // 🧑 "a play tap always changes state or shows feedback": offline and waiting, a tap says so
  await app.page.locator('#play').click();
  assert.ok(await app.page.evaluate(() => !document.getElementById('toast').hidden || document.getElementById('tap-flash').textContent !== ''), 'a play tap while waiting for the connection gave no feedback');
  fake.clearFault(); fake.holdRelay(false);
  await app.waitFor('second message plays after the reconnect', id => new RegExp(`audio\\s+start ${id}:0`).test(window.__voice.log.text()), second, 20000);
};

// (e) 2026-11-28 e4a8946: the page never starts more Zulip calls than its cap in any minute, however many user actions and events ask for them.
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

// (e) 2026-11-28 e4a8946: a 429 closes the gate: nothing leaves the page until Retry-After has passed, then calls resume (no retry storm).
scenarios.rateLimitClosesGate = async ctx => {
  const {fake, app} = await world(ctx);
  fake.setFault('limit', 6000);
  const before = fake.calls.length;
  await app.page.evaluate(async () => { await window.__voice.zulip.call('GET', 'users/me'); for (let i = 0; i < 40; i++) window.__voice.zulip.call('GET', 'users/me'); });
  await sleep(4000);
  const during = fake.calls.length - before;
  assert.ok(during <= 2, `${during} calls reached Zulip while rate limited (expected the first one only)`);
  await app.waitFor('calls resume after the rate limit', async () => (await window.__voice.zulip.call('GET', 'users/me')).ok, undefined, 25000);
};

// (f) 2026-11-28 170fe2c: offline, server-only buttons answer a tap with ✕ and do nothing; sending keeps the draft.
scenarios.offlineButtonsRefuse = async ctx => {
  const {fake, app} = await world(ctx);
  fake.setFault('down');
  await app.waitFor('offline', () => document.body.classList.contains('offline'), undefined, 20000);
  for (const id of ['attach', 'mic', 'send']) assert.equal(await app.page.evaluate(id => document.getElementById(id).hasAttribute('data-needs-server'), id), true, `${id} is not marked server-only`);
  const flashText = () => app.page.evaluate(() => document.getElementById('tap-flash').textContent);
  for (const id of ['attach', 'mic']) {
    await app.page.evaluate(() => { document.getElementById('tap-flash').textContent = ''; });
    await app.page.locator('#' + id).click({force: true});
    assert.equal(await flashText(), '✕', `tap on ${id} while offline gave no ✕`);
    assert.ok(await app.page.evaluate(() => !document.getElementById('toast').hidden), `tap on ${id} while offline showed no message`);
  }
  await app.page.locator('#draft').fill('typed while offline');
  await app.submit();
  await app.waitLog(/send while offline: not sent/, 3000);
  assert.equal(fake.messages.filter(m => m.content === 'typed while offline').length, 0, 'an offline send reached the server');
  assert.equal(await app.page.locator('#draft').inputValue(), 'typed while offline', 'the draft was lost');
};

/** Runs the scenarios named in `names` (default all); returns `[{name, error}]` for the failures. */
export async function runAll(dist, names, {parallel = 4} = {}) {
  const srv = await serve(dist);
  const todo = (names.length ? names : Object.keys(scenarios)), failures = [];
  const worker = async () => {
    for (let name; (name = todo.shift()) !== undefined;) {
      const ctx = {srv, closers: []};
      const start = Date.now();
      try { await Promise.race([scenarios[name](ctx), sleep(90000).then(() => { throw Error('scenario timed out after 90 s'); })]); }
      catch (error) { failures.push({name, error}); }
      finally { await Promise.all(ctx.closers.map(c => c().catch(() => {}))); if (process.env.SCENARIO_TIMES) console.log(`${name}: ${Date.now() - start} ms`); }
    }
  };
  await Promise.all(Array.from({length: parallel}, worker));
  await srv.close();
  return failures;
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const dist = process.env.DIST ?? (() => { const d = mkdtempSync(tmpdir() + '/zv-scn-'); execFileSync('node', [new URL('../build.mjs', import.meta.url).pathname, d], {stdio: 'ignore'}); return d; })();
  const failures = await runAll(dist, process.argv.slice(2));
  for (const {name, error} of failures) console.error(`FAIL ${name}: ${error.stack ?? error}`);
  process.exit(failures.length ? 1 : 0);
}
