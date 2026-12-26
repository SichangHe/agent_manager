/**
 * Pure text logic shared by the browser client and the relay. Message chunking and speech text are the Rust core's (`core/src/chunk.rs`, one implementation for the web app,
 * the relay's pre-render and nvim_zulip); this file calls it: `useCore(core)` (the page's `loadCore()`, or `loadNodeCore()` in Node) before any chunking.
 */
import {P as ZH_PINYIN, A as ZH_ALT} from './zhpinyin.mjs';

/** U+2029 PARAGRAPH SEPARATOR, appended to the speech of a paragraph's last chunk; speech_clean.split_paragraph_mark and wtts read it. */
export const PARAGRAPH_END = '\u2029';
/** The relay renders at most this many chunks of a message ahead. */
const MAX_CHUNKS_PER_MESSAGE = 20;

let core = null;
const enc = new TextEncoder(), dec = new TextDecoder();
/** The Rust core (WASM exports) that chunks messages. */
export function useCore(exports) { core = exports; }
/** Node: loads the core's WASM build (`cargo build --release --target wasm32-unknown-unknown` in `core/`) and uses it. */
export async function loadNodeCore(url = new URL('../core/target/wasm32-unknown-unknown/release/voice_core.wasm', import.meta.url)) {
  const {readFile} = await import('node:fs/promises');
  const hint = `run \`cargo build --release --target wasm32-unknown-unknown\` in zulip-voice/core`;
  let bytes;
  try { bytes = await readFile(url); } catch (e) {
    if (e?.code === 'ENOENT') throw new Error(`text.mjs: the voice core WASM build is missing (${url.pathname ?? url}); ${hint}`);
    throw e;
  }
  const exports = (await WebAssembly.instantiate(bytes)).instance.exports;
  if (typeof exports.msg_chunks !== 'function') throw new Error(`text.mjs: the voice core WASM build is stale (no msg_chunks, it predates ABI 7); ${hint}`);
  useCore(exports);
}
/** Node: the core's WASM build unless one is in use already. */
export async function ensureNodeCore() { if (!core) await loadNodeCore(); }
/** Runs a core function that reads `text` and leaves its answer in `msg_out`: `call(ptr, len)` -> answer length. */
function ask(text, call) {
  if (!core) throw new Error('text.mjs: no core; call useCore(await loadCore()) first');
  const bytes = enc.encode(text), ptr = core.vs_alloc(bytes.length || 1);
  try {
    new Uint8Array(core.memory.buffer, ptr, bytes.length).set(bytes);
    const n = call(ptr, bytes.length);
    return n ? dec.decode(new Uint8Array(core.memory.buffer, core.msg_out(), n)) : '';
  } finally { core.vs_free(ptr, bytes.length || 1); }
}
const CONTENT = 1, FIRST_SHORT = 2, FOOTERS_ONLY = 4;
/** `{blocks, chunks, footers}` of Markdown `text` from the core. `whole`: a message with its `[task] title` first line; `localSpeech`: the first spoken chunk is split short. */
function chunked(text, flags) {
  const out = {blocks: [], chunks: [], footers: []};
  for (const rec of ask(text, (p, n) => core.msg_chunks(p, n, flags)).split('\x1e')) {
    const f = rec.split('\x1f');
    if (f[0] === 'B') {
      const block = {kind: f[1], text: f[2]};
      if (f[3]) block.quote = +f[3];
      if (f[1] === 'att') block.n = +f[6];
      if (f[1] === 'table') { block.head = f[7].split('\x1d'); block.rows = f[8] ? f[8].split('\x1c').map(r => r.split('\x1d')) : []; }
      out.blocks.push(block);
    } else if (f[0] === 'C') {
      const chunk = {block: +f[1], text: f[6], speech: f[7], idx: +f[2]}, bits = +f[5];
      if (f[3] !== '') { chunk.r = +f[3]; chunk.c = +f[4]; }
      if (bits & 1) chunk.endsBlock = true;
      if (bits & 2) chunk.quoteStart = true;
      if (bits & 4) chunk.quoteEnd = true;
      out.chunks.push(chunk);
    } else if (f[0] === 'F') out.footers.push([+f[1], +f[2]]);
  }
  return out;
}
/** The 1-based line ranges `[first, last]` of the amh footer blocks of `content` ("pending item created:" and its bullets and the like); they are never spoken. */
export const footerRanges = content => chunked(content, FOOTERS_ONLY).footers;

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
  const lines = content.split('\n');
  const inFooter = new Set(), footers = [];
  for (const [first, last] of footerRanges(content)) for (let n = first; n <= last; n++) inFooter.add(n);
  const kept = [];
  lines.forEach((line, i) => {
    const match = line.match(/^\[switch: (.+?)\]$/);
    if (match) switchTo = match[1].trim().replace(/\.md$/, '');
    else if (inFooter.has(i + 1)) footers.push(line);
    else kept.push(line);
  });
  const extracted = extractAttachments(kept.join('\n'), true);
  const text = extracted.text;
  const first = text.match(/^\[[^\]\n]+\][^\n]*(?:\n|$)/);
  return {title: first ? first[0].trim() : '', body: (first ? text.slice(first[0].length) : text).trim(), switchTo, attachments: extracted.attachments, footers};
}

/** Markdown-ish blocks: `{kind: 'p'|'li'|'h'|'code'|'table'|'att', text} (a table also has `head` and `rows`)`. */
export function parseBlocks(body) { return chunked(body, 0).blocks; }

/** What a speech engine should say for markdown `text`. */
export function speechText(text) { return ask(text, (p, n) => core.msg_speech(p, n)); }

/**
 * Chunks of one message in reading order: `{block, text, speech, idx}`.
 * `idx` numbers spoken chunks (stable request key); `speech` is empty for unspoken ones (`idx` -1).
 * `body` is the message without its title line (`parseAgentMessage`); `localSpeech`: the first chunk is split short.
 */
export function messageChunks(body, localSpeech = false) {
  const {blocks, chunks} = chunked(body, localSpeech ? FIRST_SHORT : 0);
  return {blocks, chunks};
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
const syllables = w => (soundKey(w).match(/a/g) ?? []).length;
/** `w` (lowercase letters) is the cancel word: only itself (the core's `is_cancel_word`). 🧑 2026-12-26 "cancellation words should be strict": "pollute" sounded like "potato" and the reply was thrown away. */
export const isCancelWord = (w, cancel) => !!w && w === cancel;
/** `w` is the command word: itself, or a sound-alike with the same number of syllables (the core's `is_command_word`). */
export function isCommandWord(w, command) { return !!w && (w === command || (soundsLikeWord(command, [w]) && syllables(w) === syllables(command))); }
export function assembleReply(texts, {cancelWord = ROLE_TOKEN.cancel, commandWord = ROLE_TOKEN.command} = {}) {
  const tokens = t => t.split(/\s+/).filter(Boolean), flat = w => w.toLowerCase().replace(/[^a-z]/g, '');
  const parts = [];
  for (const raw of texts) {
    const words = tokens(raw ?? '');
    // 🧑 2026-12-22 "it says reply was cancelled ... fix this bug forever": "we turned a bit off" was taken for the cancel word and the whole reply thrown away. The core's rule (`is_cancel_word`): only the word itself
    if (words.some(w => isCancelWord(flat(w), cancelWord))) return {text: '', discard: true, why: 'cancel word'};
    if (words.some(w => soundsLikeWord('kangaroo', [flat(w)]))) return {text: '', discard: true, why: 'retired end word (command speech)'};   // "kangaroo" no longer ends a reply: hearing it (Cangaroo, Canguro) means control speech, so nothing is sent
    // 🧑 2026-11-30 "the start word being included in the message and being included as Chinese, 二天神": a leading start word (or its Chinese hearing) is never reply text
    if (!parts.length) { while (words.length && START_ZH.test(words[0])) { const rest = words[0].replace(START_ZH, ''); if (rest) { words[0] = rest; break; } words.shift(); } const c = leadingControlCount('attention', words); if (c) words.splice(0, c); }
    const at = words.findIndex(w => isCommandWord(flat(w), commandWord));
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
// 🧑 2026-12-23 "I guess it makes sense to swap" the command and cancel words: the spotter misses "potato" 4 times in 10 and "tornado" 1 in 8, and the command word is said far more often.
export const ROLE_TOKEN = {start: 'attention', command: 'tornado', end: 'tomato', cancel: 'potato'};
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
/** `text` with the Chinese control words in `words` (role -> word, from the settings) replaced by their roles' internal tokens (`tokens`: those the sender of the
 * text uses, role -> token: a page from before or after a change of the default words is read by its own). */
export function canonZh(text, words, tokens = {}) {
  if (!words || !hasHan(text)) return text;
  let t = text;
  for (const [role, w] of Object.entries(words)) if (ROLE_TOKEN[role] && hasHan(w)) t = replaceZhWord(t, w, tokens[role] ?? ROLE_TOKEN[role]);
  return t;
}
