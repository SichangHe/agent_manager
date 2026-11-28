# Chinese control words for the on-device spotter: candidates, measured
(authored by agents unless marked 🧑)

🧑 (relayed from zh_input_check.md) "如果模型大小是类似的，那我们应该可以支持中文。 要像之前测试英文的那些个。 关键词测试一样，测试那些。 关键词应该是有四个关键词，对吧？"

Four roles, as in English: start (opens input mode, "attention"), command (opens command mode, "potato"), end (sends, "tomato"), cancel (discards, "tornado").

## The Chinese model (fact)
- `sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01`, release tag `kws-models` of k2-fsa/sherpa-onnx
  - file `sherpa-onnx-kws-zipformer-wenetspeech-3.3M-2024-01-01.tar.bz2`, 32,654,866 bytes (it holds both fp32 and int8 files and two checkpoints)
  - README (modelscope pkufool): "训练数据为 wenetspeech L （10000 小时）数据，模型大小约为 3.3 M， 建模单元为拼音（声母 + 韵母）"
- files the browser needs, as for English (`...-epoch-12-avg-2-chunk-16-left-64.int8.onnx`): encoder 4,777,666 B, decoder 181,069 B, joiner 65,242 B, tokens.txt 1,627 B; total 5.03 MB
  - English (gigaspeech): 4,807,159 + 277,985 + 163,380 + 5,006 + bpe.model 244,837 = 5.50 MB
  - so the Chinese model is about 0.5 MB smaller: no re-download problem, similar size
- same architecture and same WebAssembly build: tested in the app's own wasm (`node_modules/sherpa-onnx`, `wasm_zh.mjs`): a Mandarin clip of 发送完毕 and one of 番茄 were detected with `modelingUnit: 'bpe'` and with `'cjkchar'`
- difference in use: tokens are pinyin pieces (initial, toned final: `f ā s òng w án b ì`), not BPE pieces. The keyword line is `TOKENS :boost @TAG`. Making tokens from Chinese text needs a pinyin table in the browser (no `bpe.model`); sherpa-onnx's `text2token --tokens-type ppinyin` (pypinyin) is the reference
- inference: Chinese words can be added at runtime like the English command spotter does, if the app ships a character-to-pinyin table (GB2312 characters, about 61 KB; made and checked in `mkpy.py`)

## Method (facts)
- as `research-kws/trig/cancelstudy10.py`: the app's two-stream live simulation (AGC, continuous stream plus a stream primed at each speech onset), 100 ms chunks, `int8` model, 1 thread
- positives: each word said alone after a pause, 8 Mandarin Kokoro voices (zf_xiaoxiao, zf_xiaobei, zf_xiaoni, zf_xiaoyi, zm_yunjian, zm_yunxi, zm_yunxia, zm_yunyang) x 13 conditions = 104 clips per word
  - conditions: normal, fast 1.4x, slow 0.8x, quiet -20 dB, noisy (white, std 0.03), pitch +15%, pitch -13%, white and pink noise at 10, 5, 0 dB SNR
  - the server TTS (`POST :8770/tts`) has one Mandarin voice (zf_xiaoxiao), so the other 7 voices came from the same Kokoro pipeline and `zh_g2p.py` run on the CPU (no GPU, so no `gpu-gate`); `srvtts.py` also fetched the server's clips as a check
- false positives: all 31 candidate words in one spotter at once
  - 3.2 h of real human speech: Google FLEURS cmn_hans_cn test set (945 clips, many speakers, read news sentences)
  - 2.1 h of text read aloud: 450 FLEURS train sentences, read by zf_xiaoxiao and zm_yunxi (`gen_corpus.py`)
  - most sensitive setting (threshold 0.15, boost 2.0); the app's English setting is threshold 0.25
- in-sentence check: 12 words, each said at the end of 12 FLEURS sentences (zf_xiaoxiao), `ctx.py`
- data: `tp.json`, `tp2.json`, `final.json`, `ctx.json`, `fa_all_fa_real_*.json`; code in this directory; big files stayed in /tmp

Limits (facts)
- all voices are synthetic (one engine); real speakers will differ, likely worse (the English studies found the same direction)
- 8 voices; 104 clips per word, so one clip is about 1 point
- words said alone, plus one in-sentence check with one voice
- false-positive exposure is 5.3 h; not tested: room noise, speakers bleeding into the microphone, agent speech played in a room
- FLEURS is news and encyclopedia speech, not the household's chat

## Candidates and true positives (% of 104 clips heard as the right word; threshold 0.15, boost 2.0)
Columns: word | all 13 conditions | 6 clean conditions | white and pink noise 10/5/0 dB | noise 0 dB only

start word (English: attention)
- 启动口令 qǐ dòng kǒu lìng | 97 | 98 | 96 | 88
- 听我口令 tīng wǒ kǒu lìng | 97 | 100 | 94 | 88
- 听我号令 tīng wǒ hào lìng | 95 | 100 | 94 | 81
- 开始口令 | 92 | 94 | 90 | 88
- 注意注意 zhù yì zhù yì (literal "attention") | 88 | 94 | 83 | 69
- 启动录入 | 88 | 96 | 79 | 62
- 注意听令 | 84 | 100 | 73 | 62
- 开始口述 | 84 | 90 | 79 | 56
- 小智小智 | 80 | 85 | 73 | 56
- 开始听写 | 32 | 29 | 38 | 19  (not usable)

command word (English: potato)
- 发布指令 fā bù zhǐ lìng | 100 | 100 | 100 | 100
- 下达指令 xià dá zhǐ lìng | 98 | 98 | 100 | 100
- 指挥官 zhǐ huī guān | 98 | 98 | 98 | 94
- 指令模式 | 87 | 90 | 85 | 81
- 指挥中心 | 84 | 100 | 71 | 44
- 土豆 tǔ dòu (literal "potato") | 68 | 92 | 52 | 44
- 土豆土豆 | 0: the spotter fires the shorter 土豆 first when both are present; a doubled word works only alone, not tested alone

end word (English: tomato)
- 发射完毕 fā shè wán bì | 97 | 100 | 94 | 81
- 发射出去 | 96 | 100 | 94 | 81
- 发送完毕 | 93 | 98 | 90 | 75
- 说完发送 | 88 | 94 | 81 | 62
- 发射信号 | 88 | 96 | 81 | 69
- 番茄 fān qié (literal "tomato") | 85 | 90 | 81 | 81
- 番茄番茄 | 4: same shadowing by 番茄

cancel word (English: tornado)
- 全部作废 quán bù zuò fèi | 100 | 100 | 100 | 100
- 整个作废 | 100 | 100 | 100 | 100
- 作废重来 | 97 | 100 | 96 | 94
- 龙卷风 lóng juǎn fēng (literal "tornado") | 95 | 96 | 96 | 88
- 全部撤销 | 80 | 90 | 73 | 56
- 撤销重来 | 67 | 73 | 62 | 56
- 取消作废 | 61 | 73 | 50 | 25

Cross-confusion: in the 20 and 11 word spotters no word was reported for a clip of a different word (apart from the shadowing above). Set A below, tested with only its four words: 0 wrong-word hits in 416 clips.

## False positives (all 31 words in one spotter, threshold 0.15, boost 2.0, 5.3 h)
- real speech 3.2 h: 番茄 3, 龙卷风 2, every other word 0. The test sentences really contain 番茄 (2 sentences) and 龙卷风 (3 sentences), so these are probably true hits, not errors (not aligned in time)
- read-aloud text 2.1 h: 龙卷风 4 (the read sentence contains it), 指挥官 1 (a sentence mentions 指挥; I did not check that it says 指挥官), every other word 0
- same real-speech run at threshold 0.25, boost 1: identical counts
- inference: no candidate fires on ordinary speech at this exposure (zero errors in 5.3 h: 95% upper bound about 0.6 per hour per word). The literal words (番茄, 龙卷风, 土豆, 注意) are real Chinese words, so they will fire when you say them in a reply (番茄 and 龙卷风 did in the news text); the invented command words (口令, 指令, 作废, 发射完毕) are not everyday words in a chat with agents

In a sentence (voice zf_xiaoxiao only, 12 sentences per word): each of 12 words was heard 12/12 at the end of a sentence, and no other word was reported.

## Two candidate sets, tested together (104 clips per word, 8 voices x 13 conditions)
- set A (best measured), no confusion between roles
  - start 启动口令: 101/104 (97%)
  - command 发布指令: 104/104 (100%)
  - end 发射完毕: 101/104 (97%)
  - cancel 全部作废: 104/104 (100%)
  - 0 wrong-word hits
- set B (literal translations of attention/potato/tomato/tornado, except start)
  - start 注意注意: 94/104 (90%)
  - command 土豆: 80/104 (77%)
  - end 番茄: 85/104 (82%)
  - cancel 龙卷风: 99/104 (95%)
  - 0 wrong-word hits

## Recommendation (opinion)
- default set A: 启动口令 (start), 发布指令 (command), 发射完毕 (end), 全部作废 (cancel)
  - reasons: among the measured candidates these four have the highest true-positive rates (97 to 100%), 0 confusions between them, and none is an everyday word
  - risks I see: 启动口令 and 发布指令 both end in "口令/指令 (lìng)", and 发布 and 发射 both start with "fā"; a person may mix them up, though the spotter did not (0 confusions)
- a second choice for start is 听我号令 (95%) if 启动口令 sounds too technical; for the cancel word 整个作废 ties 全部作废
- avoid: 开始听写 (32%), 取消作废 (61%), 撤销重来 (67%), 土豆 (68%, and a common word), doubled words (shadowing)
- the human chooses the final words; everything here is provisional until real speakers say them. First live use should check the four words on the human's own voice and phone microphone
