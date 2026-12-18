# On-device spotter on the human's kept clips: thresholds, spellings, gain
(authored by agents unless marked 🧑)

🧑 (Dec 14) "web app: keyword detection is garbage in echoey or quiet rooms"

Setup (facts)
- data: 2084 kept relay clips (keep/clips, private, never copied), 2.75 h; label = the clip's transcript from the local STT worker (Qwen3-ASR, same model as production, no prompt) contains the word
- positives: attention 185, potato 163, tomato 177, tornado 15 (too few to conclude); most are the word said alone
- replay as the app: 85 ms frames, the worker's AGC, continuous stream + onset-primed second stream (0.6 s preroll, 4 s); 1 s lead of mic-floor noise
- "quiet" = clips under the median peak; the clips were peak-normalised by the recorder (to 0.3, up to 8x), so the real quiet-room level is lost; a second run scales every clip by 1/8 (a phone at arm's length)
- code: `trig/keptclips_label.py`, `trig/keptclips_eval.py`, `trig/keptclips_score.py` (aggregates only)

Config changes, no effect (all hit rates within 1-2 clips of the current config; first harness, 0.5 s silent lead)
- global threshold 0.25 -> 0.15 -> 0.10: attention 76/76/76, potato 53/53/53, tomato 90/91/92
- potato per-word threshold 0.05 and boost 4-6: recovers 2-4 of 68 missed "Potato." clips, loses up to 12 of 71 hits
- boost 2 on every word: tomato and tornado worse, attention false alarms 0.8 -> 2/h
- alternative spellings (▁AT T EN TION, ▁A T ENT ION, ▁P O T AT O, ▁PO TA T O, ...): no gain, potato slightly worse
- inference: the misses are not near misses: the model never scores the word (as in noise-robustness.md)

Gain (the change made): the AGC peak decays only while speech goes on (before: also in silence, so after a long pause the gain was 12x and fell to ~1x inside the next word's first syllable)
- hit % (false-alarm clips in ~2.5 h of negatives per word), clips at their level: old -> new
    - attention 89 -> 94 (2 -> 2), potato 62 -> 64 (3 -> 2; cross-fires 2 -> 0), tomato 91 -> 91 (3 -> 2), tornado 87 -> 87
- scaled 1/8: attention 91 -> 94 (1 -> 1), potato 59 -> 62 (5 -> 9, cross-fires 2 -> 4), tomato 86 -> 86, tornado 93 -> 87 (one clip)
- quiet half at clip level: attention 87 -> 91, potato 55 -> 56
- no gain at all: same as the new gain at clip level, but at 1/8 attention 82, potato 48, tomato 70: the gain is needed for quiet speakers
- "new" assumes the previous speech was at the same level (its steady state); the first word ever (cold start) behaves as before

Limits (honest)
- ~170 positives per word: one clip = 0.6 points; differences under ~5 points are within noise; potato false alarms at 1/8 (5 -> 9) may be noise or real
- the result depends on simulation details: with a 0.5 s silent lead the old gain gave attention 76 and the new 94; with a 1 s noise lead 89 vs 94
- echo is not separable in the data; the labels are a model's transcripts, not hand labels

Not fixable by config (evidence above): potato misses about 40% of clear "Potato." clips at every threshold, boost and spelling; needs another word (keyword-alternatives.md) or a fine-tuned/larger model

Public test set (reproducible on any machine, local only, not CI)
- 646 of the kept clips whose transcript is only keywords/control phrases ("Potato.", "Switch next.") or a short non-speech/filler negative ("Oh.", "Okay.", "Hmm."); GitHub release `kws-testset-v1` (prerelease) asset `kws-testset-v1.tar.gz` (audio + labels.json with transcript, keywords, peak)
- run: `research-kws/kws-testset-eval.py` (uv script; caches in ~/.cache/kws-testset, NO_CACHE=1 refetches); takes the keyword lines and threshold from v2/kws.mjs and replays through trig/keptclips_eval.py with the hold AGC
