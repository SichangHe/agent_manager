# STT eval
(authored by agents unless marked 🧑)

🧑 "Make dictation and commands come out in the right language with sensible punctuation, and prove it with numbers on real audio." The human speaks mostly English, sometimes Mandarin, sometimes both in one sentence, never another language.

Status 2026-12-10: unfinished, paused for quota. Baseline partly measured; no fix written yet.

Both paths run one model: Qwen3-ASR-1.7B in works-stt (`wstt record` for nvim; `wstt transcribe` behind the relay, MLX 8-bit on the M1). Here the reference PyTorch weights on a GPU stand in for it (`run_qwen.py`); that the Mac conversions behave the same is assumed, not checked.

All audio and text stay in `data/` (a link to local storage, never committed).

## Scripts
- `fetch.py`: public speech: ASCEND test (1315, labelled zh, en, mixed), LibriSpeech test-clean (300), FLEURS Mandarin and English (300 each, with punctuation)
- `real.py`: the human's real transcripts from a relay `client.log` (nvim finals and partials, web finals) and kept recordings
- `tts.py`: the human's own prose messages spoken by Kokoro
- `derive.py`: partial snapshots, cut-off word fragments, noise, and replies cut in two at a pause
- `run_qwen.py`: three decodes per clip (language detected, forced English, forced Chinese) and the model's probability of each language, so any language policy is scored without decoding again
- `lib.py`: the metrics: wrong language and other-script text by script counts, punctuation faults by rule (`punct_faults`) and against a punctuated reference (`punct_vs_ref`), error rate over words and Han characters
- Split: `dev` or `test` by a hash of the id; tune on `dev`, report on `test`

## Numbers so far
Real output before any fix (deduplicated final transcripts of the relay client log, 2026-11-26 to 12-09):

- nvim, 423 utterances: 2.1 % hold another script (Thai, Devanagari); 34 % have a punctuation fault: 16 % a full stop after a word no sentence ends on (`the. App`), 16 % a full stop or comma on one or two words, 3.8 % Chinese punctuation on English
- web, 262 utterances: 0.4 % another script; 26 % a punctuation fault: 21 % a mark on one or two words, 5 % after a function word, 2.7 % Chinese punctuation on English

Stand-in model, language detected (works-stt's default), on the 728 shortest public clips only (the run was stopped; short clips are the hard ones, so these are not the rates of the whole set):

- the model names a language other than English or Chinese for 2.2 % of clips
- ASCEND Chinese (478): 2.3 % in another script; 0.2 % when a clip whose language is neither English nor Chinese is decoded again as English
- ASCEND English (157): 13.4 % come out with Chinese characters; decoding again as English does not change it, since the model said "Chinese"

## Next
1. Finish `run_qwen.py` over all sets (it resumes), then `tts.py` and `derive.py`
2. Score language policies on `dev`: allowed set {en, zh} with a fallback, the probability margin, stickiness to the previous utterance
3. Engine: an allowed-language set in works-stt (both back ends report the detected language, so a clip in another language can be decoded again)
4. Core: one text policy for both apps (other-script letters dropped, punctuation matched to the script before it, no full stop after a function word or on a one- or two-word utterance), with traces and a guarantee in `../core/DESIGN.md`; the relay's `assembleReply` posts web replies itself, so it needs the same policy
