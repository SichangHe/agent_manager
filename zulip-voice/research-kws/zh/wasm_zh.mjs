import {createRequire} from 'node:module';
import {readFileSync} from 'node:fs';
const require = createRequire('/ssd1/sichangheagent/agent_managers/zulip-voice/v2/');
const sherpa = require('sherpa-onnx');
const M = '/tmp/zhkws/sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01/', c = 'epoch-12-avg-2-chunk-16-left-64.int8.onnx';
const keywords = process.argv[3];
const kws = sherpa.createKws({
  featConfig: {samplingRate: 16000, featureDim: 80},
  modelConfig: {transducer: {encoder: M + 'encoder-' + c, decoder: M + 'decoder-' + c, joiner: M + 'joiner-' + c}, tokens: M + 'tokens.txt', provider: 'cpu', modelType: '', numThreads: 1, debug: 0, modelingUnit: 'bpe', bpeVocab: ''},
  maxActivePaths: 4, numTrailingBlanks: 1, keywordsScore: 1.0, keywordsThreshold: 0.15, keywords,
});
const buf = readFileSync(process.argv[2]); const n = (buf.length - 44) / 2; const x = new Float32Array(n);
for (let i = 0; i < n; i++) x[i] = buf.readInt16LE(44 + 2 * i) / 32768;
const s = kws.createStream(); const hits = [];
for (let i = 0; i < x.length; i += 1600) { s.acceptWaveform(16000, x.subarray(i, i + 1600)); while (kws.isReady(s)) { kws.decode(s); const r = kws.getResult(s); if (r.keyword) { hits.push(r.keyword); kws.reset(s); } } }
s.acceptWaveform(16000, new Float32Array(8000)); s.inputFinished(); while (kws.isReady(s)) { kws.decode(s); const r = kws.getResult(s); if (r.keyword) { hits.push(r.keyword); kws.reset(s); } }
console.log(JSON.stringify(hits));
