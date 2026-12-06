/** Pure text logic shared by the browser client and `relay-worker.mjs` (so both chunk a message identically). */
import {P as ZH_PINYIN, A as ZH_ALT} from './zhpinyin.mjs';

const MAX_CHUNK_CHARS = 240;
const MAX_TTS_CHARS = 1800;
/** U+2029 PARAGRAPH SEPARATOR, appended to the speech of a paragraph's last chunk; speech_clean.split_paragraph_mark and wtts read it. */
export const PARAGRAPH_END = '\u2029';
const MAX_CHUNKS_PER_MESSAGE = 20;

/** The sentences of `text`, each with its trailing spaces. "63.7", "v2.0" and "vs. " are not sentence ends. */
export function splitSentences(text) {
  const parts = typeof Intl.Segmenter === 'function'
    ? [...new Intl.Segmenter(undefined, {granularity: 'sentence'}).segment(text)].map(part => part.segment)
    : text.match(/[\s\S]*?[.!?]+(?:\s+|$)|[\s\S]+$/g) || [text];
  return parts.reduce((out, part) => { /\bvs\.\s*$/.test(out.at(-1) ?? '') ? out[out.length - 1] += part : out.push(part); return out; }, []);
}

/**
 * amh footer blocks ("pending item created:", "pending item deleted:", "pending item resolved", "removed open item", "open items:") with their bullet lines.
 * Returns the message lines without them and the footer lines separately; they are never spoken, and the web client folds them on small screens.
 */
export function splitFooters(lines) {
  const body = [], footers = [];
  const heading = /^(pending items?|removed open items?|open items?)\b[^\n]*$/i;
  for (let i = 0; i < lines.length; i++) {
    const t = lines[i].trim();
    if (heading.test(t) && (t.endsWith(':') || /^\s*[-*]\s+/.test(lines[i + 1] ?? ''))) {
      footers.push(lines[i]);
      while (/^\s*[-*]\s+/.test(lines[i + 1] ?? '')) footers.push(lines[++i]);
    } else body.push(lines[i]);
  }
  return {body, footers};
}

/** Zulip uploads linked in `content` as `[name](/user_uploads/...)`; returns the text without them and the list. */
export const ATT_MARK = /^\uE000(\d+)\uE000$/;   // an attachment's place in the text: its own line
export function extractAttachments(content, inline = false) {
  const attachments = [];
  const text = content.replace(/!?\[([^\]]*)\]\((\/user_uploads\/[^)\s]+)\)/g, (_, name, uri) => { attachments.push({name: name || decodeURIComponent(uri.split('/').pop()), uri}); return inline ? `\n\uE000${attachments.length - 1}\uE000\n` : ''; });
  return {text, attachments};
}

/** Splits an agent message into `{title, body, switchTo}`: the `[task] title` first line and `[switch: TASK]` lines are not body text. */
export function parseAgentMessage(content) {
  let switchTo = null;
  const extracted = extractAttachments(content, true);
  content = extracted.text;
  const lines = content.split('\n').filter(line => {
    const match = line.match(/^\[switch: (.+?)\]$/);
    if (match) switchTo = match[1].trim().replace(/\.md$/, '');
    return !match;
  });
  const split = splitFooters(lines);
  const text = split.body.join('\n');
  const first = text.match(/^\[[^\]\n]+\][^\n]*(?:\n|$)/);
  return {title: first ? first[0].trim() : '', body: (first ? text.slice(first[0].length) : text).trim(), switchTo, attachments: extracted.attachments, footers: split.footers};
}

/** Markdown-ish blocks: `{kind: 'p'|'li'|'h'|'code'|'table', text} (a table also has `head` and `rows`)`. */
export function parseBlocks(body) {
  const blocks = [];
  let paragraph = [], code = null, table = [];
  let quoted = false, quoteId = 0;   // the current line is inside a block quote (its `>` markers are stripped before parsing); `quoteId` numbers the quotes
  const push = block => blocks.push(quoted ? {...block, quote: quoteId} : block);
  const flush = () => { if (paragraph.length) push({kind: 'p', text: paragraph.join(' ')}); paragraph = []; };
  const cells = line => line.trim().replace(/^\|/, '').replace(/\|$/, '').split('|').map(c => c.trim());
  /** Pipe lines are a table only when the second one is a separator row (`|---|:--:|`); otherwise they are plain text. */
  const flushTable = () => {
    if (!table.length) return;
    if (table.length >= 2 && /^[\s|:-]+$/.test(table[1]) && table[1].includes('-')) blocks.push({kind: 'table', head: cells(table[0]), rows: table.slice(2).map(cells), text: ''});
    else paragraph.push(...table.map(l => l.trim()));
    table = [];
  };
  for (let line of body.split('\n')) {
    const wasQuoted = quoted;
    quoted = /^\s*>/.test(line);
    if (quoted && !wasQuoted) quoteId++;
    if (quoted) line = line.replace(/^\s*(?:>\s?)+/, '');
    if (quoted !== wasQuoted && !code) { const now = quoted; quoted = wasQuoted; flushTable(); flush(); quoted = now; }   // a quote starts or ends: close the open paragraph
    if (!code && ATT_MARK.test(line.trim())) { flushTable(); flush(); blocks.push({kind: 'att', n: +line.trim().slice(1, -1), text: ''}); continue; }
    if (!code && /^\s*\|.*\|\s*$/.test(line)) { flush(); table.push(line); continue; }
    flushTable();
    if (/^\s*```/.test(line)) {
      if (code) { push({kind: 'code', text: code.join('\n')}); code = null; } else { flush(); code = []; }
    } else if (code) code.push(line);
    else if (!line.trim()) flush();
    else if (/^\s*(?:[-*+]|\d+[.)])\s+/.test(line)) { flush(); push({kind: 'li', text: line.replace(/^\s*(?:[-*+]|\d+[.)])\s+/, '')}); }
    else if (/^#{1,6}\s/.test(line)) { flush(); push({kind: 'h', text: line.replace(/^#{1,6}\s+/, '')}); }
    else paragraph.push(line.trim());
  }
  if (code) push({kind: 'code', text: code.join('\n')});
  flushTable();
  flush();
  return blocks;
}

/** What a speech engine should say for markdown `text`. */
const UNIT_WORDS = {hr: 'hour', h: 'hour', mo: 'month', yr: 'year', min: 'minute', sec: 'second', s: 'second'};

/**
 * Spoken form of numbers next to symbols. The speech engine DROPS or garbles a number in these cases (measured with the production TTS
 * and STT workers, 2026-11-17): "~2%/hour" is spoken as "hour", "≈6.0%" as "percent", "~$5" as nothing, "6.0–8.0%" as "six zero eight zero percent",
 * "+6.0%" as "plus six zero percent", "3%→8%" as "three percent. Tried eight percent"; "<6%" and ">6%" lose the comparison.
 */
export function speakNumbers(text) {
  return text
    .replace(/[~≈∼]\s?(?=[$+\-−]?\d)/g, 'about ')
    .replace(/\s?(?:→|⇒|->)\s?/g, ' to ')
    .replace(/(^|[\s(])<\s?(?=\$?\d)/g, '$1less than ')
    .replace(/(^|[\s(])>\s?(?=\$?\d)/g, '$1more than ')
    .replace(/(\d)\s?[–—]\s?(?=[-+]?\$?\d)/g, '$1 to ')                            // en/em dash between numbers is a range
    .replace(/(\d+(?:\.\d+)?)\s?-\s?(?=\d+(?:\.\d+)?\s?%)/g, '$1 to ')            // "50-60%" (a hyphen between plain numbers may be a date or an id: left alone)
    .replace(/(\d)\.0+(?=\s?%|\s+to\s+[-+]?\d)/g, '$1')                             // "6.0%" and "6.0 to 8.0%": the spoken ".0" garbles
    .replace(/(\d(?:\.\d+)?)\s?[kK]\b(?![-\w])/g, '$1 thousand')                       // "10k", "$1.5k" (spoken as the letter K otherwise)
    .replace(/(\d(?:\.\d+)?)M\b(?![-\w])/g, '$1 million')                                // "2.5M", "779M"; "M1" (a chip) has no digit before the M
    .replace(/\b(\d{1,3}):(\d)\b(?![:\d])/g, '$1 to $2')                                   // ratio "3:1"; a time such as 12:30 has two digits after the colon
    .replace(/%\s?\/\s?(hour|hr|h|day|week|month|mo|year|yr|minute|min|second|sec|s)\b/gi, (_, u) => ' percent per ' + (UNIT_WORDS[u.toLowerCase()] ?? u.toLowerCase()));
}

export function speechText(text) {
  return speakNumbers(text
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/https?:\/\/\S+/g, 'link')
    .replace(/`([^`]*)`/g, '$1')
    .replace(/(\*\*|__|\*|~~)/g, '')
    .replace(/(\w)_(?=\w)/g, '$1 ')
    .replace(/^>\s?([\s\S]*)$/, 'quote: $1 unquote'))
    .replace(/\s+/g, ' ')
    .trim();
}

/**
 * Chunks of one message in reading order: `{block, text, speech, idx}`.
 * `idx` numbers spoken chunks (stable request key); `speech` is empty for unspoken ones.
 */
export function messageChunks(body) {
  const chunks = [];
  const blocks = parseBlocks(body);
  blocks.forEach((block, b) => {
    if (block.kind === 'code' || block.kind === 'att') return;   // not read aloud
    if (block.kind === 'table') {   // "Table start.", then per row "Row N." and every cell as its own chunk (its own audio clip: long pauses between cells)
      chunks.push({block: b, text: 'Table start.', r: -1, c: -1});
      [block.head, ...block.rows].forEach((row, r) => {
        if (r > 0) chunks.push({block: b, text: `Row ${r}.`, r, c: -1});   // the header is read right after "Table start." and is not a numbered row
        block.head.forEach((_, c) => { const text = (row[c] ?? '').trim(); if (text) chunks.push({block: b, text: /[.!?]$/.test(text) ? text : text + '.', r, c}); });
      });
      return;
    }
    let group = '';
    const emit = () => { if (group) chunks.push({block: b, text: group}); group = ''; };
    for (const sentence of splitSentences(block.text)) {
      if (group && group.length + sentence.length > MAX_CHUNK_CHARS) emit();
      group += sentence;
    }
    emit();
    if (chunks.length && chunks[chunks.length - 1].block === b) chunks[chunks.length - 1].endsBlock = true;
  });
  // a whole block quote (all its paragraphs, lists and headings) is spoken "quote: " once at its start and " unquote" once at its end
  const quoteOf = chunk => blocks[chunk.block]?.quote;
  chunks.forEach((chunk, i) => {
    if (quoteOf(chunk) && quoteOf(chunks[i - 1] ?? {}) !== quoteOf(chunk)) chunk.quoteStart = true;
    if (quoteOf(chunk) && quoteOf(chunks[i + 1] ?? {}) !== quoteOf(chunk)) chunk.quoteEnd = true;
  });
  let idx = 0;
  const spoken = [];
  for (const chunk of chunks) {
    const said = (chunk.quoteStart ? 'quote: ' : '') + speechText(chunk.text) + (chunk.quoteEnd ? ' unquote' : '');
    const parts = said.match(new RegExp(`[\\s\\S]{1,${MAX_TTS_CHARS}}`, 'g')) || [];
    if (!parts.length) { spoken.push({...chunk, speech: '', idx: -1}); continue; }
    // the last chunk of a paragraph, bullet or heading ends with PARAGRAPH_END: the speech engine adds a pause there ([pauses] paragraph_ms in the wtts config)
    parts.forEach((speech, k) => spoken.push({...chunk, text: k ? '' : chunk.text, speech: chunk.endsBlock && k === parts.length - 1 ? speech + PARAGRAPH_END : speech, idx: idx++}));
  }
  return {blocks, chunks: spoken};
}

/** Speech strings the relay pre-renders for an agent message; index = chunk `idx`. */
export function speechPieces(content) {
  return messageChunks(parseAgentMessage(content).body).chunks.filter(c => c.speech).map(c => c.speech).slice(0, MAX_CHUNKS_PER_MESSAGE);
}

const escapeHtml = s => s.replace(/[&<>"]/g, c => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;'}[c]));

/** Inline markdown to safe HTML (code, bold, italic, http links). */
export function inlineHtml(text) {
  return escapeHtml(text)
    .replace(/`([^`]+)`/g, '<code>$1</code>')
    .replace(/\*\*([^*]+)\*\*/g, '<b>$1</b>')
    .replace(/(^|[\s(])\*([^*\s][^*]*)\*/g, '$1<i>$2</i>')
    .replace(/\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g, '<a href="$2" target="_blank" rel="noopener">$1</a>');
}

/* ---- Control words (shared by the client and the relay): matched by sound, not from a fixed list of spellings. ---- */

/** A rough phonetic key: letters only, c/q/ck -> k, doubled letters collapsed, every vowel run -> "a" ("Cangaroo", "Canguro", "kanguru" all become "kangara"). */
export function soundKey(word) {
  return word.toLowerCase().replace(/[^a-z]/g, '').replace(/ck/g, 'k').replace(/[cq]/g, 'k').replace(/([a-z])\1+/g, '$1').replace(/[aeiouy]+/g, 'a');
}
function distance(a, b) {
  let row = Array.from({length: b.length + 1}, (_, j) => j);
  for (let i = 1; i <= a.length; i++) {
    const next = [i];
    for (let j = 1; j <= b.length; j++) next[j] = Math.min(row[j] + 1, next[j - 1] + 1, row[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
    row = next;
  }
  return row[b.length];
}
/** Per control word: its key, the allowed edit distance on keys, and a sanity check on the heard key that keeps ordinary words ("Canada", "tension") out. */
const CONTROL = {
  kangaroo: {key: soundKey('kangaroo'), max: 2, ok: k => /^ka?n?g/.test(k) && k.includes('r') && k.length >= 5},   // the previous end word: still removed from replies
  tomato: {key: soundKey('tomato'), max: 1, ok: k => /^t/.test(k) && k.includes('m') && !/s$/.test(k) && k.length >= 5},   // the end word; plurals ("tomatoes") are ordinary text
  attention: {key: soundKey('attention'), max: 1, multi: 1, ok: (k, raw) => /^a/.test(raw) && /^a/.test(k) && k.includes('t') && k.includes('n') && k.length >= 6},
};
/** Whether the spoken words `parts` (1 to 3 adjacent words, e.g. "kanga" "roo") sound like the control word `name`. */
export function soundsLike(name, parts) {
  const c = CONTROL[name], raw = parts.join('').toLowerCase().replace(/[^a-z]/g, ''), k = soundKey(raw);
  return !!c && c.ok(k, raw) && distance(k, c.key) <= (parts.length > 1 ? c.multi ?? 0 : c.max);   // split forms must match exactly, so "tomato is" stays text
}
/** How many trailing words of `words` form a control word (0 when none); tries 1, 2 and 3 words ("kanga roo", "can guru"). */
function endCount(name, words) {
  for (const k of [1, 2, 3]) if (words.length >= k && soundsLike(name, words.slice(-k))) return k;
  return 0;
}
/** `words` without trailing control words (repeats too: "tomato tomato"); the number removed is `words.length - result.length`. */
export function stripTrailingControl(words, name = 'tomato', extra = []) {
  let n = words.length;
  const flat = w => w.toLowerCase().replace(/[^a-z]/g, '');
  for (;;) {
    const k = extra.includes(flat(words[n - 1] ?? '')) ? 1 : endCount(name, words.slice(0, n));
    if (!k) break;
    n -= k;
  }
  return words.slice(0, n);
}
/** Leading start word(s) removed: how many leading words of `words` are "attention" (also split, e.g. "a tension"). */
export function leadingControlCount(name, words) {
  let i = 0;
  for (;;) {
    let k = 0;
    for (const m of [1, 2, 3]) if (i + m <= words.length && soundsLike(name, words.slice(i, i + m))) { k = m; break; }
    if (!k) return i;
    i += k;
  }
}

/** Domain words for reply dictation (the speech model's context prompt): the assistant, model and tool names this household says a lot. */
export const DOMAIN_PROMPT = 'Claude, Codex, Haiku, Sonnet, Opus, quota, Zulip, nvim, Neovim, agent, topic, GPU, GitHub, Anthropic, OpenAI';
/** The same hint for the Chinese interface language: the product names stay in Latin letters, the common nouns are Chinese. At most 200 characters (the relay's limit). */
export const DOMAIN_PROMPT_ZH = 'Claude, Codex, Haiku, Sonnet, Opus, Zulip, nvim, Neovim, GPU, GitHub, Anthropic, OpenAI, 智能体, 配额, 主题, 模型';

/** `words` without any word that sounds like the end word, wherever it stands: a stray "Tomato." in the middle of a dictation is never content. */
export function removeControlWords(words, name = 'tomato') { return words.filter(w => !soundsLike(name, [w])); }

/** Whether the spoken words `parts` sound like an arbitrary configured keyword (single words: one edit on the sound key; split forms: exact key). */
export function soundsLikeWord(word, parts) {
  const target = soundKey(word), k = soundKey(parts.join(''));
  return target.length >= 3 && k.length >= 3 && distance(k, target) <= (parts.length > 1 ? 0 : target.length >= 5 ? 1 : 0);
}

/** The last word of a reply that the on-device spotter just confirmed as the end word: a clipped start of it ("Tomat" for "tomato") is within 2 edits of its sound key. */
// 🧑 "The system picked up garbage" (log 2026-11-22): "... by tomorrow." lost its real last word "tomorrow", which sounds close to the end word. Real words are never dropped.
const NOT_CLIPPED = new Set(['tomorrow', 'tomorrows', 'tomatoes']);
export function looksLikeClippedEndWord(word) { if (NOT_CLIPPED.has(word.toLowerCase().replace(/[^a-z]/g, ''))) return false; const k = soundKey(word); return k.length >= 5 && distance(k, CONTROL.tomato.key) <= 2; }

/* ---- Reply assembly rules shared by the client and the relay's `send` ---- */
const COMMAND_VOCAB = new Set('attention potato tornado katana tomato macaroni bamboo cancel never mind skip jump forward backward back next previous message messages again stop play resume switch to agent agents number one two three four five six seven eight nine ten positive negative yes no over send pencil'.split(' '));
/**
 * `texts` (one transcript per clip, in order) -> `{text, discard}`. Rules: a transcript containing the cancel word ("bamboo", phonetic: "Rambo") discards everything; "cancel"/"never mind"
 * as the last utterance discards everything; in each clip the command word and all that follows it is dropped; stray end words go; a reply made only of control words is empty.
 */
/** Chinese hearings of the start word "attention" by the server's recognizer (2026-11-30 logs: 二天神). */
export const START_ZH = /^(二天神|二天身|爱天神|阿天神|额天神|艾天神|阿腾神|二腾神)[。.,，!！、]*/;
export function assembleReply(texts, {cancelWord = 'tornado', commandWord = 'potato'} = {}) {
  const tokens = t => t.split(/\s+/).filter(Boolean), flat = w => w.toLowerCase().replace(/[^a-z]/g, '');
  const parts = [];
  for (const raw of texts) {
    const words = tokens(raw ?? '');
    if (words.some(w => flat(w) === cancelWord || soundsLikeWord(cancelWord, [flat(w)]))) return {text: '', discard: true, why: 'cancel word'};
    if (words.some(w => soundsLikeWord('kangaroo', [flat(w)]))) return {text: '', discard: true, why: 'retired end word (command speech)'};   // "kangaroo" no longer ends a reply: hearing it (Cangaroo, Canguro) means control speech, so nothing is sent
    // 🧑 2026-11-30 "the start word being included in the message and being included as Chinese, 二天神": a leading start word (or its Chinese hearing) is never reply text
    if (!parts.length) { while (words.length && START_ZH.test(words[0])) { const rest = words[0].replace(START_ZH, ''); if (rest) { words[0] = rest; break; } words.shift(); } const c = leadingControlCount('attention', words); if (c) words.splice(0, c); }
    const at = words.findIndex(w => flat(w) === commandWord || soundsLikeWord(commandWord, [flat(w)]));
    const kept = stripTrailingControl(removeControlWords(stripTrailingControl(at >= 0 ? words.slice(0, at) : words, 'tomato', ['over'])), 'kangaroo');
    if (kept.length) parts.push(kept.join(' '));
  }
  const last = (parts.at(-1) ?? '').toLowerCase().replace(/[^a-z ]+/g, ' ').replace(/\s+/g, ' ').trim();
  if (/^(cancel|cancel that|never mind|scratch that|forget it)$/.test(last) || /(^| )(cancel that|never mind)$/.test(last)) return {text: '', discard: true, why: 'cancel as the last utterance'};
  const text = parts.join(' ').trim();
  // 🧑 got a voice message that was only "。": punctuation left after the Chinese control words were removed is not a reply
  const content = tokens(text).filter(w => /[\p{L}\p{N}]/u.test(w));
  if (!content.length || content.every(w => COMMAND_VOCAB.has(flat(w)))) return {text: '', discard: false, why: 'only control words'};
  return {text: text.replace(/^[\s\p{P}]+/u, ''), discard: false};   // punctuation left in front by a removed start word ("。It's not…")
}


// ---- Chinese control words ----
// 🧑 "switching to 中文 uses the Chinese defaults (启动口令/发布指令/发射完毕/全部作废)". In Chinese, a control word is matched by sound (toneless pinyin, any reading of a
// polyphone), then replaced by its role's internal token, so the rest of the voice logic (written for "attention"/"potato"/"tomato"/"tornado") works unchanged.
export const ROLE_TOKEN = {start: 'attention', command: 'potato', end: 'tomato', cancel: 'tornado'};
export const ZH_DEFAULTS = {start: '启动口令', command: '发布指令', end: '发射完毕', cancel: '全部作废'};
export const hasHan = t => /[\u3400-\u9fff]/.test(t ?? '');
const ZH_MAIN = new Map(), ZH_ALL = new Map();
for (const [k, chars] of Object.entries(ZH_PINYIN)) for (const c of chars) { if (!ZH_MAIN.has(c)) ZH_MAIN.set(c, k); }
for (const table of [ZH_PINYIN, ZH_ALT]) for (const [k, chars] of Object.entries(table)) for (const c of chars) { const set = ZH_ALL.get(c) ?? new Set(); set.add(k.normalize('NFD').replace(/[\u0300-\u036f]/g, '').replace(/ /g, '').replace(/ü/g, 'v')); ZH_ALL.set(c, set); }
const toneless = k => k.normalize('NFD').replace(/[\u0300-\u036f]/g, '').replace(/ /g, '').replace(/ü/g, 'v');
/** The keyword model's tokens for Chinese `word` (initial, toned final per character), e.g. 发射 -> ['f', 'ā', 'sh', 'è']; null if a character is unknown. */
export function zhKwsTokens(word) {
  const out = [];
  for (const c of word) { if (!hasHan(c)) continue; const k = ZH_MAIN.get(c); if (!k) return null; out.push(...k.split(' ')); }
  return out.length ? out : null;
}
/** `text` with every spoken occurrence of Chinese `word` (same syllables, tones ignored) replaced by ` token `. */
export function replaceZhWord(text, word, token) {
  const want = [...word].filter(hasHan).map(c => toneless(ZH_MAIN.get(c) ?? c));
  if (!want.length) return text;
  const chars = [...text], out = [];
  for (let i = 0; i < chars.length;) {
    // match want[] against the next Han characters, skipping spaces and punctuation between them
    let j = i, n = 0;   // every syllable must match (🧑 on allowing one misheard syllable: "Don't.")
    if (hasHan(chars[i])) {
      while (j < chars.length && n < want.length) {
        if (hasHan(chars[j])) { if (!(ZH_ALL.get(chars[j]) ?? new Set([chars[j]])).has(want[n])) break; n++; j++; }
        else if (/[\s，,、。.！!？?]/.test(chars[j]) && n > 0) j++;
        else break;
      }
    }
    if (n === want.length) { out.push(' ' + token + ' '); i = j; } else { out.push(chars[i]); i++; }
  }
  return out.join('').replace(/ +/g, ' ').trim();
}
/** `text` with the Chinese control words in `words` (role -> word, from the settings) replaced by their roles' internal tokens. */
export function canonZh(text, words) {
  if (!words || !hasHan(text)) return text;
  let t = text;
  for (const [role, w] of Object.entries(words)) if (ROLE_TOKEN[role] && hasHan(w)) t = replaceZhWord(t, w, ROLE_TOKEN[role]);
  return t;
}
