#!/usr/bin/env node
// Asks a small model (one call per row, 7 cells each) whether each cell would feel right to a human using the app hands-free, eyes busy.
// Usage: node judge.mjs [outdir]   reads out/matrix.json, writes out/judgments.json. Verify every "wrong" yourself before trusting it.
import {execFileSync} from 'node:child_process';
import {mkdtempSync, readFileSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {dirname, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {renderCell} from './render.mjs';
import {ROWS} from './rows.mjs';

const out = resolve(process.argv[2] || resolve(dirname(fileURLToPath(import.meta.url)), 'out'));
const m = JSON.parse(readFileSync(`${out}/matrix.json`, 'utf8'));
const MODEL = process.env.MODEL || 'claude-haiku-5-5';
const GUIDE = `You judge a voice-controlled app that reads messages aloud to a person who is hands-free with busy eyes (cooking, driving). They never look at a screen.
Words: the START word opens a dictation session (a reply they speak). The COMMAND word opens a command session (about 8 s) for commands such as switch to NAME, pause, play, next. The END word (tomato) ends and sends the reply. The CANCEL word (tornado) discards a reply or closes a question. Spoken without a session, plain speech is ignored. A "keyword spotter hears X" line is the moment the word ENDED. Earcons are short beeps (0.3 s). The pulse is a quiet beep every 5 s that says a session is still open. "tap pause" is the pause/play toggle.
Principle for judging: the human's speech always wins immediately; nothing the human said or is waiting for is lost; nothing talks over the human. Something already playing should stop when the human speaks a control word. Interrupted reading should come back where it was.
Timelines: times are ms relative to the human's action (0). "CUT" means the core stopped the sound at that moment. Reading stops only where a READ paused line says so.
Verdicts: right (feels right), wrong (violates the principle or leaves the human confused), debatable (a design choice with a real cost either way). Give a short reason that names the facts in the timeline.`;
const results = (() => { try { return JSON.parse(readFileSync(`${out}/judgments.json`, 'utf8')); } catch { return {}; } })();   // ONLY=row,row redoes those rows and keeps the rest
const only = process.env.ONLY?.split(',');
const dir = mkdtempSync(tmpdir() + '/judge-');
const cfg = mkdtempSync(tmpdir() + '/emptycfg-');
for (const row of m.rows) {
  if (only && !only.includes(row.id)) continue;
  const r = ROWS.find(r => r.id === row.id);
  const cells = m.cols.map(c => `### column "${c.id}": the human ${c.label}\n${renderCell(m.cells[`${row.id}/${c.id}`])}`).join('\n\n');
  const prompt = `${GUIDE}\n\nThe app was in this state: ${row.label}. The human acts ${r.at} ms after that state began.\n\n${cells}\n\nAnswer with only a JSON array, one object per column in order: [{"col":"<id>","verdict":"right|wrong|debatable","reason":"<one sentence>"}].`;
  writeFileSync(`${dir}/${row.id}.txt`, prompt);
  const text = execFileSync('claude', ['-p', '--model', MODEL, '--output-format', 'text'], {input: prompt, encoding: 'utf8', env: {...process.env, CLAUDE_CONFIG_DIR: cfg}, maxBuffer: 1 << 24});
  try { for (const j of JSON.parse(text.slice(text.indexOf('['), text.lastIndexOf(']') + 1))) results[`${row.id}/${j.col}`] = {verdict: j.verdict, reason: j.reason}; }
  catch (e) { console.error(`row ${row.id}: unparsable answer`, text.slice(0, 300)); }
  console.error('judged', row.id);
}
writeFileSync(`${out}/judgments.json`, JSON.stringify(results, null, 1) + '\n');
