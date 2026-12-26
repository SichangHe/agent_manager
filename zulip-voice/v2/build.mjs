/** Builds the static client into OUTPUT_DIRECTORY. Never uploads or publishes. Every module URL carries a content hash so a phone never mixes versions. */
import {createHash} from 'node:crypto';
import {mkdir, readFile, writeFile} from 'node:fs/promises';
import {resolve} from 'node:path';
import {execFileSync} from 'node:child_process';
import {icon} from './icon.mjs';

const output = process.argv[2];
if (!output) throw Error('Usage: node build.mjs OUTPUT_DIRECTORY');
const files = ['index.html', 'using.html', 'latency.mjs', 'playwait.mjs', 'kws.mjs', 'test.html', 'selftest.mjs', 'app.css', 'boot.mjs', 'app.mjs', 'log.mjs', 'model.mjs', 'player.mjs', 'recorder.mjs', 'view.mjs', 'voice.mjs', 'zulip.mjs', 'text.mjs', 'zhpinyin.mjs', 'bpe.mjs', 'store.mjs', 'account.mjs', 'chrome.mjs', 'reads.mjs', 'grammar.mjs', 'gate.mjs', 'turn.mjs', 'ratecap.mjs', 'voicecontrol.mjs', 'vcore.mjs', 'dictation.mjs', 'i18n.mjs', 'recent.mjs', 'keywords.mjs', 'photos.mjs'];
const here = name => new URL('./' + name, import.meta.url);
const nm = name => new URL('./node_modules/' + name, import.meta.url);
const sources = Object.fromEntries(await Promise.all(files.map(async name => [name, await readFile(here(name), 'utf8')])));
// The Rust core (../core) as WASM: built here from source, never committed.
const coreDir = new URL('../core/', import.meta.url);
execFileSync('cargo', ['build', '--release', '--quiet', '--target', 'wasm32-unknown-unknown'], {cwd: coreDir, stdio: 'inherit'});
const coreWasm = await readFile(new URL('target/wasm32-unknown-unknown/release/voice_core.wasm', coreDir));
// Keyword spotter assets (sherpa-onnx WebAssembly, pinned in package.json; `npm install` first; model from research-kws/) in a content-hashed directory.
// The npm wasm build targets Node: the two patches below let it run in a browser with the in-memory file system.
const kwsModel = new URL('../research-kws/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01/', import.meta.url);
const kwsModelZh = new URL('../research-kws/sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01/', import.meta.url);   // Chinese keywords (research-kws/zh/candidates.md)
const kwsFiles = [['kws-shim.js', 'shim.js', here('kws-shim.js')], ['kws-worker.js', 'worker.js', here('kws-worker.js')], ['sherpa-onnx-wasm-nodejs.wasm', 'sherpa-onnx-wasm.wasm', nm('sherpa-onnx/sherpa-onnx-wasm-nodejs.wasm')], ['sherpa-onnx-kws.js', 'sherpa-onnx-kws.js', nm('sherpa-onnx/sherpa-onnx-kws.js')],
  ...['encoder', 'decoder', 'joiner'].map(n => [n, n + '.int8.onnx', new URL(`${n}-epoch-12-avg-2-chunk-16-left-64.int8.onnx`, kwsModel)]),
  ...['encoder', 'decoder', 'joiner'].map(n => ['zh-' + n, 'zh-' + n + '.int8.onnx', new URL(`${n}-epoch-12-avg-2-chunk-16-left-64.int8.onnx`, kwsModelZh)]), ['zh-tokens', 'zh-tokens.txt', new URL('tokens.txt', kwsModelZh)], ['tokens', 'tokens.txt', new URL('tokens.txt', kwsModel)], ['bpe', 'bpe.model', new URL('bpe.model', kwsModel)]];
let wasmJs = await readFile(nm('sherpa-onnx/sherpa-onnx-wasm-nodejs.js'), 'utf8');
const rawFsGuard = 'if(!ENVIRONMENT_IS_NODE){throw new Error("NODERAWFS is currently only supported on Node.js environment.")}', rawFsLoop = 'for(var _key in NODERAWFS){FS[_key]=_wrapNodeError(NODERAWFS[_key])}';
if (!wasmJs.includes(rawFsGuard) || !wasmJs.includes(rawFsLoop)) throw Error('sherpa-onnx wasm loader changed; the browser patch no longer applies');
wasmJs = wasmJs.replace(rawFsGuard, '').replace(rawFsLoop, 'if(ENVIRONMENT_IS_NODE)' + rawFsLoop);
const syncInit = 'wasmExports=createWasm();run();';
if (!wasmJs.includes(syncInit)) throw Error('sherpa-onnx wasm loader changed; the async instantiate patch no longer applies');
wasmJs = wasmJs.replace(syncInit, 'wasmExports=await createWasm();run();');   // the factory is an async function: awaiting lets the browser compile the module asynchronously (Chrome refuses a synchronous compile over 8 MB)
const kwsBlobs = await Promise.all(kwsFiles.map(async ([, , url]) => readFile(url)));
const kwsHash = createHash('sha1').update(wasmJs); for (const b of kwsBlobs) kwsHash.update(b);
const kwsDir = 'kws-' + kwsHash.digest('hex').slice(0, 10);
// what makes it an installable app: the manifest, its icons, and the service worker, which keeps the files of this version
const sw = await readFile(here('sw.js'), 'utf8'), manifest = await readFile(here('manifest.webmanifest'), 'utf8'), icons = [180, 192, 512].map(n => [`icon-${n}.png`, icon(n)]);
// the spotter's files count too: a spotter-only change (2026-12-17 ce7b03d) kept the old version, so open pages never learned of it
const version = createHash('sha1').update(files.map(n => sources[n]).join('\0')).update(coreWasm).update(kwsDir).update(sw).update(manifest).update(icons.map(i => i[1]).reduce((h, b) => h.update(b), createHash('sha1')).digest()).digest('hex').slice(0, 10);
await mkdir(resolve(output, kwsDir), {recursive: true});
await writeFile(resolve(output, kwsDir, 'sherpa-onnx-wasm-web.js'), wasmJs);
for (const [i, [, to]] of kwsFiles.entries()) await writeFile(resolve(output, kwsDir, to), kwsBlobs[i]);
await mkdir(output, {recursive: true});
const early = [], follow = name => { if (early.includes(name)) return; early.push(name); for (const [, next] of sources[name].matchAll(/^(?:import|export)[^;]*? from '\.\/([\w-]+\.mjs)'/gm)) follow(next); };
follow('boot.mjs'); follow('app.mjs');
for (const name of files) {
  let text = sources[name];
  if (name.endsWith('.mjs')) text = text.replace(/(from '\.\/[\w-]+\.mjs)'/g, `$1?v=${version}'`).replace(/(import\('\.\/[\w-]+\.mjs)'\)/g, `$1?v=${version}')`);
  if (name === 'test.html') text = text.replace('src="selftest.mjs"', `src="selftest.mjs?v=${version}"`);
  if (name === 'index.html') text = text.replace('href="app.css"', `href="app.css?v=${version}"`).replace('src="boot.mjs" data-app="app.mjs" data-kws="./kws/"', `src="boot.mjs?v=${version}" data-app="app.mjs?v=${version}" data-kws="./${kwsDir}/"`);
  if (name === 'zulip.mjs') text = text.replace("'./voice_core.wasm'", `'./voice_core.wasm?v=${version}'`);
  if (name === 'kws.mjs') text = text.replace("const KWS_BASE = './kws/';", `const KWS_BASE = './${kwsDir}/';`);
  if (name === 'app.mjs') text = text.replace("const BUILD = 'v2.0'", `const BUILD = 'v2.0-${version}'`);
  // every script and the core are asked for with the page, not one import level after another
  if (name === 'index.html') text = text.replace('</head>', [...text.includes('modulepreload') ? [] : early.map(n => `<link rel="modulepreload" href="${n}?v=${version}">`), `<link rel="preload" as="fetch" crossorigin href="voice_core.wasm?v=${version}">`, '</head>'].join('\n'));
  await writeFile(resolve(output, name), text);
}
await writeFile(resolve(output, 'voice_core.wasm'), coreWasm);
for (const [name, png] of icons) await writeFile(resolve(output, name), png);
await writeFile(resolve(output, 'manifest.webmanifest'), manifest);
const swHead = "const VERSION = 'dev', FILES = [];";
if (!sw.includes(swHead)) throw Error('sw.js changed: its version and files cannot be filled in');
const kept = [...files.filter(n => /\.(mjs|css)$/.test(n) && n !== 'selftest.mjs').map(n => `${n}?v=${version}`), `voice_core.wasm?v=${version}`, 'manifest.webmanifest', ...icons.map(i => i[0])];
await writeFile(resolve(output, 'sw.js'), sw.replace(swHead, `const VERSION = '${version}', FILES = ${JSON.stringify(kept)};`));
await writeFile(resolve(output, 'version.txt'), version + '\n');   // the page polls this to tell the user a newer build exists
console.log(`Built ${files.length} files, version ${version}, into ${output}; nothing published.`);
