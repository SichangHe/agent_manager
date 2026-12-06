// usage: node extract.mjs data/amh_raw.json > data/pieces.jsonl : the exact strings the relay sends to TTS (speechPieces), agent messages only
import {readFileSync} from 'node:fs';
import {speechPieces, parseAgentMessage} from '/shagent/agent_managers/zulip-voice/service/text.mjs';
for (const m of JSON.parse(readFileSync(process.argv[2]))) {
  if (m.sender === 'Sichang He') continue;   // the human's own messages are not read aloud
  let pieces; try { pieces = speechPieces(m.content); } catch { continue; }
  pieces.forEach((text, i) => console.log(JSON.stringify({msg: m.id, i, text})));
}
