/** What was read aloud, as `alias: words`: following chunks of one message are one line; a jump, a repeat or another message starts a new one. */
export function joinHeard(starts, alias, texts) {
  const out = [];
  let last;
  for (const {id, idx} of starts) {
    const text = texts.get(id)?.[idx] ?? `(chunk ${idx}?)`;
    if (last && last.id === id && last.idx + 1 === idx) out[out.length - 1] += ' ' + text; else out.push(`${alias(id)}: ${text}`);
    last = {id, idx};
  }
  return out;
}
/** The expectations of a scenario that `got` does not meet. `said` lists what must be among the prompts, `not_said` what must not; everything else must be equal. */
export function checks(expect, got) {
  const wrong = [];
  for (const [k, want] of Object.entries(expect)) {
    if (k === 'said') { for (const t of want) if (!got.said.some(x => x.includes(t))) wrong.push(`never said "${t}": ${JSON.stringify(got.said)}`); }
    else if (k === 'not_said') { for (const t of want) if (got.said.some(x => x.includes(t))) wrong.push(`said "${t}": ${JSON.stringify(got.said)}`); }
    else if (JSON.stringify(want) !== JSON.stringify(got[k])) wrong.push(`${k}: wanted ${JSON.stringify(want)}, got ${JSON.stringify(got[k])}`);
  }
  return wrong;
}
