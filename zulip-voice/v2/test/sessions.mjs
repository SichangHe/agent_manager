/**
 * Five human-like sessions in the built page (see interruptions.mjs, rig.mjs). Each prints a timeline in ms and flags problems it can see:
 * a sound over reading, speech with no keyword that vanished, a message that was never read, a reply that went out wrong.
 * Usage: node test/sessions.mjs OUT.json [name ...]    BROWSER=firefox for firefox
 */
import {writeFileSync} from 'node:fs';
import {buildDist, rig, report, sleep} from './rig.mjs';

const stamp = (r, what) => r.ev(w => window.__tl.push({t: Math.round(performance.now() - window.__t0), what: '>>> ' + w}), what);
const SESSIONS = {
  // 1. cooking: reading goes on, the human cannot touch the phone, says pause, stirs, says play, then asks for the next agent
  async cooking(r, note) {
    await r.until(/reading: playing/); await sleep(2500);
    await r.hear.kw('TORNADO'); await sleep(500); await r.hear.say('pause');
    await sleep(6000); await stamp(r, 'human stirs the pot for 6 s'); 
    await r.hear.kw('TORNADO'); await sleep(500); await r.hear.say('play');
    await sleep(5000); await r.hear.kw('TORNADO'); await sleep(500); await r.hear.say('next agent');
    await sleep(9000);
  },
  // 2. quick replies to two agents: reply to alpha, switch, reply to beta; a new message comes while the second reply is dictated
  async twoReplies(r, note) {
    await r.until(/reading: playing/); await sleep(1500);
    await r.hear.kw('ATTENTION'); await sleep(1200); await r.hear.reply('looks good ship it'); await sleep(2500);
    await r.hear.kw('TORNADO'); await sleep(500); await r.hear.say('switch to beta'); await sleep(3500);
    await r.hear.kw('ATTENTION'); await sleep(1200); r.fake.post({topic: 'alpha', content: '[alpha] Another\n\nA later message in alpha.'}); await stamp(r, 'AGENT alpha posts while the reply to beta is dictated');
    await r.hear.reply('no hold off until monday', 2500); await sleep(6000);
    await sleep(2500); note.sent = r.fake.messages.filter(m => m.sender_id === 1 && !m.content.startsWith('{')).map(m => `${m.subject}: ${m.content}`);
  },
  // 3. remembering something mid-reading: speaks without the start word, then (a second later) with it
  async remember(r, note) {
    await r.until(/reading: playing/); await sleep(2000);
    await stamp(r, 'human suddenly remembers: talks with no start word');
    await r.hear.talk('oh I need to tell it to also run the linter', 2500); await sleep(1500);
    await stamp(r, 'human tries again with the start word');
    await r.hear.kw('ATTENTION'); await sleep(1200); await r.hear.reply('also run the linter'); await sleep(5000);
  },
  // 4. a noisy room: a steady noise on the mic, other people talking (onsets and transcripts with no keyword), the human gives one command
  async noisy(r, note) {
    await r.until(/reading: playing/);
    for (let i = 0; i < 3; i++) { await sleep(1800); await r.hear.talk(['can you pass the salt', 'is the game on', 'turn that down'][i], 1200); }
    await stamp(r, 'human says the command word');
    await r.hear.kw('TORNADO'); await sleep(500); await r.hear.say('pause'); await sleep(5000);
  },
  // 5. switching and going back: read alpha, switch to beta (it has messages), listen a while, switch back; is the position kept?
  async switchBack(r, note) {
    await r.until(/reading: playing/); await sleep(5000);
    await r.hear.kw('TORNADO'); await sleep(500); await r.hear.say('switch to beta'); await sleep(8000);
    await r.hear.kw('TORNADO'); await sleep(500); await r.hear.say('switch back'); await sleep(9000);
  },
};
const OPTS = {noisy: {mic: 'noise'}};
export async function runSession(dist, name, browserName) {
  const r = await rig(dist, {seed: f => { f.post(report('alpha', 'Alpha build report', 8)); f.post(report('beta', 'Beta deploy report', 5)); }, browserName, ...(OPTS[name] ?? {})});
  const note = {};
  try {
    await r.hear.on(); await r.mark();
    await SESSIONS[name](r, note);
    const tl = await r.tl();
    return {name, events: tl.map(e => ({t: e.t, what: e.what})), note, errors: r.app.errors, log: (await r.app.log()).split('\n').filter(l => /vc |audio|read |voice/.test(l)).slice(-60)};
  } finally { await r.close(); }
}
if (import.meta.url === `file://${process.argv[1]}`) {
  const [out, ...names0] = process.argv.slice(2), names = names0.length ? names0 : Object.keys(SESSIONS), dist = process.env.DIST ?? buildDist(), res = {};
  await Promise.all(names.map(async n => { try { res[n] = await runSession(dist, n, process.env.BROWSER); } catch (e) { res[n] = {name: n, error: String(e.message).slice(0, 1500)}; } console.error('done', n); }));
  writeFileSync(out, JSON.stringify(res, null, 1) + '\n');
}
