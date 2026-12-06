#!/usr/bin/env node
// Generates the interruption matrix by driving the real core through the playtest driver.
// Usage: node gen.mjs [outdir]    (default: ./out)   `node gen.mjs --setups` prints the row setups' timelines.
// Writes matrix.json (all data) and matrix.txt (compact, stable: diff it after a core change).
import {execFileSync} from 'node:child_process';
import {mkdirSync, writeFileSync, mkdtempSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {dirname, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {ROWS, COLS} from './rows.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const core = resolve(here, '../..');
const BIN = process.env.PLAYTEST_BIN || resolve(core, 'target/release/examples/playtest');
const TAIL_MS = 15000;
const tmp = mkdtempSync(tmpdir() + '/matrix-');
let n = 0;
const run = script => {
  const f = `${tmp}/${++n}.pt`; writeFileSync(f, script);
  return execFileSync(BIN, [f], {env: {...process.env, PT_TRACE: '1', PT_REALISTIC: '1'}, encoding: 'utf8'}).split('\n').filter(Boolean).map(parse);
};
const parse = l => { const m = /^\s*(\d+)\.(\d{3}) (\S+)\s+(.*)$/.exec(l); return m ? {t: Number(m[1]) * 1000 + Number(m[2]), who: m[3], text: m[4]} : {t: 0, who: '?', text: l}; };
const key = e => e.who + ' ' + e.text;
const noise = e => e.who === 'log' || e.who === 'CORE' || e.who === 'END' || (e.who === 'SOUND' && e.text === 'ended');

/** Sounds and reading as intervals: {kind, text, from, to, how} (to: when it ended; how: cut, paused, done). */
function intervals(tl) {
  const out = []; let snd = null, rd = null;
  for (const e of tl) {
    if (e.who === 'SOUND' && e.text !== 'ended') { snd = {kind: 'sound', text: e.text, from: e.t, to: null, how: 'done'}; out.push(snd); }
    else if (e.who === 'STOP' && snd && snd.to === null) { snd.how = 'cut'; snd.cutAt = e.t; }
    else if (e.who === 'SOUND' && e.text === 'ended' && snd) { snd.to = e.t; snd = null; }
    else if (e.who === 'READ' && /^(starts|resumes)/.test(e.text)) { rd = {kind: 'read', text: 'reading', from: e.t, to: null, how: 'done'}; out.push(rd); }
    else if (e.who === 'READ' && rd && /^(paused|stopped)/.test(e.text)) { rd.to = e.t; rd.how = 'paused'; rd = null; }
    else if (e.who === 'READ' && rd && /^finished/.test(e.text)) { rd.to = e.t; rd = null; }
  }
  return out;
}
const cells = {}, rows = [];
for (const row of ROWS) {
  const setup = row.head + row.setup + '\n';
  const probe = run(setup + `${row.setup ? '' : '1 silence 1\n'}`);
  const TAIL = '\n' + (80000) + ' silence 1\n';
  const anchor = probe.find(e => row.anchor.test(e.who === 'START' ? 'START' : `${e.who.padEnd(6)} ${e.text}`)) ;
  if (process.argv[2] === '--setups') { console.log('==', row.id, 'anchor', anchor && anchor.t); console.log(probe.map(e => `${e.t} ${e.who} ${e.text}`).join('\n')); continue; }
  if (!anchor) { console.error(`row ${row.id}: anchor ${row.anchor} not found`); process.exit(1); }
  const T = anchor.t + row.at;
  const lastSetup = Math.max(...setup.split('\n').map(l => parseInt(l) || 0));
  // baseline: the same row, the human does nothing (a silent marker at T keeps the run as long as the cells')
  const base = run(setup + `${T} silence 1\n` + TAIL).filter(e => !noise(e));
  rows.push({id: row.id, label: row.label, note: row.note, anchorT: anchor.t, anchorText: anchor.text, T});
  for (const col of COLS) {
    const tl = run(setup + col.ev(T) + TAIL);
    const after = tl.filter(e => e.t >= T).filter(e => !noise(e) || e.who === 'SOUND' && e.text === 'ended');
    const mine = tl.filter(e => !noise(e));
    // what the baseline did after T that this timeline never does (same who+text, counted)
    const have = new Map(); for (const e of mine.filter(e => e.t >= T)) have.set(key(e), (have.get(key(e)) || 0) + 1);
    const lost = [];
    for (const e of base.filter(e => e.t >= T && !['HUMAN', 'AGENT', 'SOUND ended'].includes(e.who) && !(e.who === 'SOUND' && e.text === 'ended'))) { const c = have.get(key(e)) || 0; if (c > 0) have.set(key(e), c - 1); else lost.push(e.text); }
    const events = after.filter(e => !(e.who === 'HUMAN' && /^is silent/.test(e.text))).map(e => ({dt: e.t - T, who: e.who, text: e.text})).filter((e, i, a) => i === 0 || e.dt !== a[i - 1].dt || e.who !== a[i - 1].who || e.text !== a[i - 1].text);
    const stop = events.find(e => e.who === 'STOP');
    const flags = events.filter(e => e.who === '!!').map(e => e.text);
    const end = tl.find(e => e.who === 'END');
    // what was playing at T (from the row's anchor: a sound that started before T and has not ended)
    const iv = intervals(tl).filter(i => i.from <= T && (i.to ?? Infinity) > T - 1).map(i => ({kind: i.kind, text: i.text, startedMs: i.from - T, endsMs: i.to === null ? null : i.to - T, how: i.how}));
    const speechEnd = col.id === 'talk' ? 1500 : 0;   // the human's own speech: the interval [0, speechEnd]
    const over = col.id === 'talk' ? intervals(tl).map(i => ({kind: i.kind, text: i.text, ms: Math.max(0, Math.min(i.to ?? Infinity, T + speechEnd) - Math.max(i.from, T))})).filter(i => i.ms > 0) : [];
    cells[`${row.id}/${col.id}`] = {row: row.id, col: col.id, T, during: iv, talkedOver: over, events, stopMs: stop ? stop.dt : null, lost, flags, end: end?.text ?? ''};
  }
}
if (process.argv[2] === '--setups') process.exit(0);
const out = resolve(process.argv[2] || resolve(here, 'out')); mkdirSync(out, {recursive: true});
writeFileSync(`${out}/matrix.json`, JSON.stringify({rows, cols: COLS.map(c => ({id: c.id, label: c.label})), cells}, null, 1) + '\n');
const txt = [];
for (const r of rows) for (const c of COLS) {
  const k = cells[`${r.id}/${c.id}`];
  txt.push(`## ${r.id} x ${c.id}  (human acts at ${(k.T / 1000).toFixed(3)} s)`);
  for (const e of k.events) if (e.who !== 'END') txt.push(`  ${e.dt >= 0 ? '+' : ''}${e.dt} ${e.who} ${e.text}`);
  if (k.lost.length) txt.push(`  LOST: ${k.lost.join(' | ')}`);
  if (k.during.length) txt.push(`  PLAYING AT ACTION: ${k.during.map(i => `${i.text} (since ${i.startedMs}, ${i.endsMs === null ? 'to the end' : 'ends ' + (i.endsMs >= 0 ? '+' : '') + i.endsMs + ' ' + i.how})`).join('; ')}`);
  if (k.talkedOver.length) txt.push(`  OVER THE HUMAN'S SPEECH: ${k.talkedOver.map(i => `${i.text} ${i.ms} ms`).join('; ')}`);
  txt.push(`  END: ${k.end}`, '');
}
writeFileSync(`${out}/matrix.txt`, txt.join('\n'));
console.log(`${Object.keys(cells).length} cells -> ${out}`);
