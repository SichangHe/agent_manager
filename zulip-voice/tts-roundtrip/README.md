# TTS round-trip harness

Finds pronunciation problems by speaking real text and listening to it again: text -> `speech_clean.clean` -> Kokoro (CPU, the `Speech.speak` path of `audio-service.py`: same cleanup, voices `af_heart` / `zf_xiaoxiao`, G2P, pauses) -> WAV -> faster-whisper (`small`, int8, CPU) -> normalized text -> word diff and error rate against the cleaned text TTS received (or an `expected` spoken form if the line has one).

It is a standalone batch: it never starts `zulip-voice-audio` / `zulip-voice-stt` and uses no GPU. Run it under `cpu-run LOW`.

## Setup (once)
venv at `/ssd1/sichangheagent/tts_roundtrip/venv` (python 3.12, CPU torch 2.9.1, kokoro 0.9.4, misaki[zh], faster-whisper, whisper-normalizer, spacy en_core_web_sm). Data lives in `.../tts_roundtrip/data/` and is never committed (it is real message text).

## Pipeline
1. `fetch.py`: read-only Zulip API, stream AMH, with `~/.config/zulip-voice/zuliprc`.
2. `extract.mjs`: runs `service/text.mjs` `speechPieces` over agent messages: exactly the strings the relay sends to TTS.
3. `sample.py pieces.jsonl N > lines.jsonl`: stratified sample, rare features first (abbreviations, paths, files, identifiers, versions, units, dates, hashes, URLs, symbols, Chinese ...).
4. `run.py lines.jsonl out.jsonl --workers 8 --threads 2 [--wav-dir DIR]`: each worker loads Kokoro and Whisper once and keeps them warm for its shard. Prints mean error rate.
5. `judge.py out.jsonl judged.jsonl`: lines with `err >= 0.25` go in batches of 25 to `claude -p --model claude-haiku-5-5` with an empty `CLAUDE_CONFIG_DIR`; verdict `real | stt_artifact | ok`, category, what it should say, and whether a simple rule would fix it.
6. `report.py judged.jsonl`: problems ranked by frequency.

`err` is word error rate after Whisper's English normalizer (numbers, spelling variants), Han characters compared one by one. Known STT noise: version numbers ("0.4.5" heard "45"), names, hashes. The judge separates these from real problems.

## Runtime
About 12 s of CPU TTS and 5 s of STT per line at 2 threads; 400 lines on 8 workers x 2 threads take roughly 15-20 min.
