/** Agent-name ranking and the on-device command phrases. The voice-control grammar (start/end/cancel words, navigation, Chinese hearings) is in the Rust core (`../core/src/grammar.rs`). No DOM, no state. */

export const LONG_SILENCE_DEFAULT_S = 20;   // the end word is the main end signal; a short silence cut replies off while the user was still thinking
export const SWITCH_MIN_SCORE = 0.8;

// keeps Chinese characters: dropping them made an all-Chinese piece look empty, and it was wiped from the reply (🧑 log 2026-11-29 02:04)
export const normalize = t => t.toLowerCase().replace(/[^a-z0-9\u3400-\u9fff ]+/g, ' ').replace(/\s+/g, ' ').trim();

export function editDistance(a, b) {
  const d = Array.from({length: a.length + 1}, (_, i) => [i, ...Array(b.length).fill(0)]);
  for (let j = 1; j <= b.length; j++) d[0][j] = j;
  for (let i = 1; i <= a.length; i++) for (let j = 1; j <= b.length; j++) d[i][j] = Math.min(d[i - 1][j] + 1, d[i][j - 1] + 1, d[i - 1][j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
  return d[a.length][b.length];
}

// ---- agent names ----
const ABBREVIATIONS = {mgr: 'manager', manager: 'mgr', viz: 'visualization', impl: 'implementation', cfg: 'config', config: 'cfg', dev: 'developer', ops: 'operations', eval: 'evaluation', exp: 'experiment', doc: 'documentation', docs: 'documentation', repo: 'repository', infra: 'infrastructure', ui: 'uiclient', pr: 'pullrequest', ci: 'continuous', ml: 'machinelearning', db: 'database'};
/** 0..1: how well every spoken word matches some word of the topic name ("human manager" ~ human_mgr), allowing abbreviations, prefixes and initials. */
export function tokenScore(query, name) {
  const qs = normalize(query).split(' ').filter(Boolean), ns = normalize(name.replace(/[_-]/g, ' ')).split(' ').filter(Boolean);
  if (!qs.length || !ns.length) return 0;
  const same = (a, b) => a === b || ABBREVIATIONS[a] === b || ABBREVIATIONS[b] === a || (a.length >= 3 && b.startsWith(a)) || (b.length >= 3 && a.startsWith(b)) || (ABBREVIATIONS[b] && ABBREVIATIONS[b].startsWith(a) && a.length >= 3) || (ABBREVIATIONS[a] && ABBREVIATIONS[a].startsWith(b) && b.length >= 3) || (a.length >= 4 && editDistance(a, b) <= 1);
  const matched = qs.filter(q => ns.some(n => same(q, n))).length / qs.length;
  const cover = ns.filter(n => qs.some(q => same(q, n))).length / ns.length;
  return matched === 1 ? 0.7 + 0.3 * cover : matched * 0.7;
}
/** `topics` (`{name, maxId}`) ranked by how well they match `query` ("terminal viz" finds terminal_viz); all, in the given order, when the query is empty. */
export function rankTopics(topics, query) {
  const q = normalize(query), qFlat = q.replace(/ /g, '');
  if (!qFlat) return topics.map(t => ({t, score: 1}));
  return topics.map(t => {
    const name = normalize(t.name.replace(/[_-]/g, ' ')), flat = name.replace(/ /g, ''), ts = tokenScore(query, t.name);
    const score = ts >= 0.85 ? ts : flat === qFlat ? 1 : flat.includes(qFlat) ? 0.9 : q.split(' ').every(w => name.includes(w)) ? 0.8 : 1 - editDistance(flat.slice(0, qFlat.length + 2), qFlat) / Math.max(qFlat.length, 1);
    return {t, score};
  }).filter(x => x.score >= 0.4).sort((a, b) => b.score - a.score || b.t.maxId - a.t.maxId).filter((x, _, all) => {
    // 🧑 "If I say switch to paper writeup, it shouldn't give me the option of urgent paper writeup, because otherwise I would just say urgent paper":
    // an urgent-channel thread is a candidate only when "urgent" was said, or when nothing else matches
    if (!/^urgent · /.test(x.t.name) || /\burgent\b|紧急/.test(query)) return true;
    return !all.some(y => !/^urgent · /.test(y.t.name));
  });
}
/** Is the top match clearly better than the next? */
export const clearWinner = ranked => ranked.length > 0 && ranked[0].score >= SWITCH_MIN_SCORE && (ranked.length === 1 || ranked[0].score - ranked[1].score >= 0.15);

const SPOKEN_EXPANSIONS = {mgr: 'manager', impl: 'implementation', cfg: 'config', dev: 'developer', eval: 'evaluation', exp: 'experiment', ops: 'operations'};
/** How an agent name is said: underscores and dashes become spaces, abbreviations are spelled out ("human_mgr" -> "human manager"). */
export const spokenName = topic => normalize(topic.replace(/[_-]/g, ' ')).split(' ').filter(Boolean).map(w => SPOKEN_EXPANSIONS[w] ?? w).join(' ');

// ---- On-device command phrases (command mode only). The study (research-kws/trig/cmdstudy.py) found only these reliable: "switch to <agent>" (78-98% hit, no confusions, 0 false accepts in 4.9 h),
// "cancel" (98%), "stop" (82%). next/back/skip/again/play/yes/no and number chains are confused with each other, so the server transcript stays their path. ----
const LOCAL_CMD_THRESHOLD = 0.3;
/** Keyword-spotter phrases for command mode, given the raw topic names (most recent first). */
export function commandPhrases(topics) {
  const names = topics.map(spokenName).filter(n => /[a-z]/.test(n));   // 🧑 2026-12-02: "switch to 聊天" (no Latin piece to tell it apart) fired on every command; Chinese names take the server path
  const unique = [...new Set(names)].filter(n => !names.some(o => o !== n && o.startsWith(n + ' ')));   // "alpha" is left out while "alpha beta" exists: it would fire first
  // no on-device 'stop': it fired on 'stock' in 'switch to stock loss swap' (🧑 2026-11-30); stop/pause come from the transcript
  const fixed = [['CANCEL', 'cancel'], ['POSITIVE', 'positive'], ['NEGATIVE', 'negative'], ['NUMBER_ONE', 'number one'], ['NUMBER_TWO', 'number two'], ['NUMBER_THREE', 'number three']];
  return [...fixed.map(([tag, text]) => ({tag, text, threshold: LOCAL_CMD_THRESHOLD})),
    // 🧑 2026-12-03 (log 00:17: a 1.2 s rebuild blocked the page right after the command word): the on-device phrase list never depends on the agent names, so the spotter is built once, at load,
    // and never again while voice control listens. "Switch to NAME" is read from the transcript.
    ...[].map(n => ({tag: 'SWITCH_TO_' + n.toUpperCase().replace(/[^A-Z0-9]+/g, '_'), text: 'switch to ' + n, threshold: LOCAL_CMD_THRESHOLD, say: 'switch to ' + n}))];
}

/** Near-identical texts (word-set Jaccard >= 0.8 over words longer than 2 letters). */
export function similarText(a, b) {
  const words = t => new Set(normalize(t).split(' ').filter(w => w.length > 2));
  const x = words(a), y = words(b);
  if (!x.size || !y.size) return false;
  let n = 0; for (const w of x) if (y.has(w)) n++;
  return n / (x.size + y.size - n) >= 0.8;
}

/** STT prompt for command-mode clips in Chinese: names the commands so the model writes Chinese (and digits), not English ("下四个", not "下for个"). */
export const ZH_COMMAND_PROMPT = '下一个，上一个，下四个，上两条，后退三条，快进两条，暂停，继续，从头开始，第一条未读，切换到，取消';
