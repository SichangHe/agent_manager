// Compact text of one cell, shared by the judge and the HTML page.
export function renderCell(k, {limit = 20000} = {}) {
  const L = [];
  for (const i of k.during) L.push(`before the action: ${i.text} (started ${-i.startedMs} ms earlier; ${i.endsMs === null ? 'still going at the end' : `ended ${i.endsMs >= 0 ? '+' : ''}${i.endsMs} ms, ${i.how === 'cut' ? 'CUT' : i.how === 'paused' ? 'PAUSED' : 'finished by itself'}`})`);
  for (const e of k.events) if (e.dt <= limit && e.who !== 'END') L.push(`${e.dt >= 0 ? '+' : ''}${e.dt} ms ${e.who} ${e.text}`);
  if (k.talkedOver.length) L.push(`overlap with the human's speech: ${k.talkedOver.map(i => `${i.text} ${i.ms} ms`).join('; ')}`);
  if (k.lost.length) L.push(`never happens although it would without the action: ${k.lost.join(' | ')}`);
  L.push(`final: ${k.end}`);
  return L.join('\n');
}
