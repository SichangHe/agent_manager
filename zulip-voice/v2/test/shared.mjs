/**
 * Runs the scenarios shared with the Neovim plugin (`../../shared-tests/scenarios.json`, format in its README) on the built page, against the fake Zulip.
 * Usage: DIST=<build dir> node test/shared.mjs [name...]   Prints only failures; a scenario listed as known failing on the web must fail.
 */
import {readFileSync} from 'node:fs';
import {IDS} from './fake-zulip.mjs';
import {scenarios as registry, runAll, world} from './scenarios.mjs';
import {sleep} from './harness.mjs';
import {ROLE_TOKEN, loadNodeCore, messageChunks, parseAgentMessage} from '../text.mjs';
import {checks, joinHeard} from '../../shared-tests/check.mjs';

const {HUMAN, AMH, RELAY} = IDS;
const list = JSON.parse(readFileSync(new URL('../../shared-tests/scenarios.json', import.meta.url), 'utf8')).filter(s => (s.only ?? 'web') === 'web');
await loadNodeCore();
const ROLE = /\{(start|command|end|cancel)\}/g;

async function play(ctx, s) {
  const ids = new Map(), heardOf = new Map();   // alias -> id; id -> the texts of its chunks when it was last changed
  let fake, second;
  const learn = (id, text) => heardOf.set(id, messageChunks(parseAgentMessage(text).body).chunks.filter(c => c.speech).map(c => c.speech.replaceAll('\u2029', '')));
  const post = m => {
    const id = fake.post({topic: m.topic ?? 'alpha', content: m.text, sender: m.by === 'human' ? HUMAN : IDS.BOT, unread: m.unread ?? m.by !== 'human', daysAgo: m.days_ago});
    ids.set(m.as, id); learn(id, m.text);
  };
  const w = await world(ctx, {topic: s.open ?? 'alpha', live: s.steps.some(x => x.update), fakeMic: 'silent', fakeOpts: {ttsMsPerChunk: s.slow ? 3000 : 1000},
    prefs: {'voice2-vc': s.voice !== false, 'voice2-kws': false, 'voice2-autoplay': s.autoplay !== false},
    seed: f => { fake = f; f.post({topic: 'alpha', content: 'Hello.', unread: false}); (s.seed ?? []).forEach(post); if (s.retired || s.priorities) f.setPriorities(s.priorities ?? {}, s.retired ?? []); }});
  const {app} = w, {page} = app;
  const spy = () => page.evaluate(() => {
    if (window.__spied === window.__voice.player) return;
    const p = window.__spied = window.__voice.player, say = p.say; window.__said ??= [];
    p.say = (...a) => { window.__said.push(String(a[0])); return say.apply(p, a); };
  });
  await spy();
  const kept = {said: []};   // of the page before a reload (its log survives the reload, so what was heard does too)
  const heardIn = async tab => [...(await tab.evaluate(() => window.__voice.log.text())).matchAll(/audio\s+start (\d+):(\d+)/g)].map(m => ({id: Number(m[1]), idx: Number(m[2])}));
  const heardNow = () => heardIn(page);
  const heard = async () => await heardNow();
  const alias = id => [...ids].find(([, x]) => x === id)?.[0] ?? String(id);
  const posted = () => fake.messages.filter(m => m.sender_id === HUMAN && m.stream_id !== RELAY && ![...ids.values()].includes(m.id));
  const status = () => page.evaluate(() => window.__voice.player.snapshot().status);
  const mode = () => page.evaluate(() => window.__voice.vctl.sessionOpen() ? (window.__voice.vctl.snapshot().command ? 'command' : 'input') : 'none');
  const until = async (what, cond, ms = 12000) => {
    for (const t = Date.now(); !await cond(); await sleep(40)) if (Date.now() - t > ms) throw Error(`timed out waiting for ${what}; heard ${JSON.stringify(joinHeard(await heard(), alias, heardOf))}\n${(await app.log()).split('\n').slice(-Number(process.env.LOG_TAIL || 12)).join('\n')}`);
  };
  const quiet = async () => { let n = -1, since = Date.now(); await until('silence', async () => { const h = (await heard()).length, st = await status(); if (h !== n || st === 'playing' || st === 'loading') { n = h; since = Date.now(); } return Date.now() - since > 2500; }, 60000); };
  const keyword = role => page.evaluate(w => window.__voice.vctl.hear.keyword(w), ROLE_TOKEN[role].toUpperCase());
  const run = {
    post: m => post(m),
    edit: ({as, text}) => { learn(ids.get(as), text); fake.edit(ids.get(as), text); },
    delete: as => fake.remove(ids.get(as)),
    async say(text) {
      const roles = [...text.matchAll(ROLE)], spotted = !s.spotter_misses;
      for (const r of roles) if (spotted) { await keyword(r[1]); await sleep(300); }
      await page.evaluate(t => window.__voice.vctl.hear.commands(t), text.replace(ROLE, (_, r) => ROLE_TOKEN[r]));
      await sleep(700);
    },
    segment() {},   // Neovim only: here every clip is transcribed on its own
    pause: ms => sleep(ms),
    async wait(c) {
      for (const as of [c.started, c.reading]) if (as) await until(`${as} to be read`, async () => alias((await heard()).at(-1)?.id) === as && await status() === 'playing');
      if (c.paused) await until('the reading is paused', async () => await status() === 'paused', 3000);
      if (c.posted) await until(`${c.posted} posts`, () => posted().length >= c.posted);
      if (c.mode) await until(`mode ${c.mode}`, async () => await mode() === c.mode);
      if (c.thread) await until(`thread ${c.thread}`, async () => await page.evaluate(() => window.__voice.current()) === c.thread);
      if (c.quiet) await quiet();
    },
    tap: as => page.evaluate(id => document.querySelector(`.msg[data-id="${id}"] .s`).click(), ids.get(as)),
    key: name => page.evaluate(id => document.getElementById(id).click(), {play: 'play'}[name]),
    open: topic => page.evaluate(t => window.__voice.switchTopic(t, true), topic),
    type: async text => { await page.fill('#draft', text); await app.submit(); },
    net: on => { if (on) fake.clearFault(); else fake.setFault('down'); },
    async update() { await w.swap(undefined, true, true); await spy(); },
    /** A reload of the page by hand; the human's first touch afterwards unlocks audio again. */
    async reload() {
      kept.said.push(...await page.evaluate(() => window.__said));
      await page.reload();
      await app.waitFor('app live again', () => window.__voice?.events.info().state === 'live' && !window.__voice.events.info().loading);
      await spy(); await app.unlock();
    },
    async second_tab() {
      second = await page.context().newPage();
      await second.goto(page.url());
      await second.waitForFunction(() => window.__voice?.events.info().state === 'live' && !window.__voice.events.info().loading);
      await second.locator('#feed').click();
      await sleep(1000);
    },
    autoplay: on => page.evaluate(on => { const e = document.getElementById('set-auto'); if (e.checked !== on) e.click(); }, on),
  };
  // the first gesture unlocks audio; voice control then hears
  await app.unlock();
  if (s.voice !== false) await page.evaluate(() => window.__voice.vctl.hear.on());
  for (const step of s.steps) for (const [what, arg] of Object.entries(step)) {
    if (!run[what]) throw Error(`unknown step ${what}`);
    if (process.env.STEPS) console.log(`${s.name}: ${what} ${JSON.stringify(arg)}`);
    await run[what](arg);
  }
  await quiet();
  const agent = m => m.stream_id === AMH && m.sender_id !== HUMAN;
  const got = {
    heard: joinHeard(await heard(), alias, heardOf),
    said: [...kept.said, ...await page.evaluate(() => window.__said)],
    draft: await page.evaluate(() => document.getElementById('draft').value),
    heard_in_second_tab: second && joinHeard(await heardIn(second), alias, heardOf),
    posted: posted().map(m => `${m.subject}: ${m.content}`),
    unread: fake.messages.filter(m => agent(m) && !m.flags.includes('read')).map(m => alias(m.id)),
    thread: await page.evaluate(() => window.__voice.current()),
    mode: await mode(),
  };
  const wrong = checks(s.expect, got);
  if (process.env.SHOW) console.log(s.name, JSON.stringify(got, null, 1));
  if (wrong.length || app.errors.length) throw Error([...wrong, ...app.errors].join('\n') + '\n' + (await app.log()).split('\n').slice(-Number(process.env.LOG_TAIL || 0) || Infinity).join('\n'));
}

for (const name of Object.keys(registry)) delete registry[name];
for (const s of list) registry[s.name] = ctx => play(ctx, s);
const names = process.argv.slice(2), picked = list.filter(s => !names.length || names.includes(s.name));
const failures = await runAll(process.env.DIST, picked.map(s => s.name), {parallel: Number(process.env.PARALLEL) || 2});
let bad = 0;
for (const s of picked) {
  const known = s.known_failing?.web, failed = failures.find(f => f.name === s.name);
  if (failed && known) console.log(`KNOWN FAILING ${s.name}: ${known}`);
  else if (failed) { bad++; console.error(`FAIL ${s.name}: ${failed.error.message}`); }
  else if (known) { bad++; console.error(`FAIL ${s.name}: passes now; remove its known_failing.web`); }
}
process.exit(bad ? 1 : 0);
