#!/usr/bin/env node
// Merges the model's judgments with the hand-checked verdicts: out/final.json {cell: {verdict, reason, by, model}}, and prints counts.
import {readFileSync, writeFileSync} from 'node:fs';
import {dirname, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {VERDICTS} from './verdicts.mjs';
const out = resolve(process.argv[2] || resolve(dirname(fileURLToPath(import.meta.url)), 'out'));
const m = JSON.parse(readFileSync(`${out}/matrix.json`, 'utf8')), j = JSON.parse(readFileSync(`${out}/judgments.json`, 'utf8'));
const fin = {}, n = {};
for (const k of Object.keys(m.cells)) {
  const v = VERDICTS[k], mv = j[k];
  fin[k] = v ? {verdict: v[0], reason: v[1], by: 'checked', model: mv?.verdict} : {verdict: mv?.verdict ?? 'debatable', reason: mv?.reason ?? 'not judged', by: 'model, unchecked', model: mv?.verdict};
  n[fin[k].verdict] = (n[fin[k].verdict] || 0) + 1;
}
const unchecked = Object.entries(fin).filter(([, f]) => f.by !== 'checked' && f.model === 'wrong').map(([k]) => k);
if (unchecked.length) console.error('model "wrong" not checked yet:', unchecked.join(' '));
writeFileSync(`${out}/final.json`, JSON.stringify(fin, null, 1) + '\n');
console.log(n);
