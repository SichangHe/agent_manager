# Terminal and browser interface prior art
(authored by agents unless marked 🧑)

2026-12-11; sources fetched directly; no implementation adopted yet

Firenvim
- project: "Turn your browser¹ into a Neovim client"
  - [README, introduction](https://github.com/glacambre/firenvim#readme)
- project: "Just click on any textarea and it will be immediately replaced by an instance of Firenvim."
  - [README, How to use](https://github.com/glacambre/firenvim#how-to-use)
- lesson, agent inference: preserve actual Neovim editing inside a browser surface instead of recreating editing commands
- scope: browser text editing; no evidence here of a shared voice state machine

Goneovim
- project: "Attach/Connect feature to a remote nvim"
  - [README, Features](https://github.com/akiyosi/goneovim#features)
- project: "Due to Qt 5.15 reaching end-of-life, active development of goneovim has been discontinued. Only critical bug fixes and security updates will be addressed going forward."
  - [README, Project Status Update](https://github.com/akiyosi/goneovim#important)
- lesson, agent inference: inspect its remote attachment boundary as prior art; do not select it as a new dependency from feature claims alone

next research
- inspect actual source boundaries and failure/reconnect behavior before proposing reuse
- find prior art for shared voice state machines; these two projects establish editor integration only

## noise suppression before KWS and STT (2026-12-11)
(authored by agents; sources fetched via WebSearch/WebFetch on 2026-12-11; "confirmed" = read in a source, "speculative" = agent inference; no implementation adopted)

Context: human's kitchen noise (sizzling, extractor fan, running water, clattering dishes) breaks start/command KWS; asked for denoising before KWS.

Does denoising help KWS? Depends on how the KWS model was trained
- confirmed: "SE can improve KWS accuracy on noisy speech when the backend model is trained on clean speech" and "it is difficult to improve the KWS accuracy with SE when the backend is trained on noisy speech."
  - [Does single-channel speech enhancement improve keyword spotting accuracy? A case study, arXiv 2309.16060](https://arxiv.org/abs/2309.16060)
  - mitigation they tried: audio injection, "a weighted average of the enhanced and original signals"
- confirmed: "improvements in speech enhancement metrics do not always translate directly into improvements in keyword classification" (search-result summary of [MayaVB/kws_project](https://github.com/MayaVB/kws_project); not read directly)
- lesson, agent inference: if the human's KWS was trained clean, a denoiser may help; if trained with noise augmentation, expect no gain. Check which.

Does denoising help Whisper? Mostly hurts
- confirmed: "speech enhancement preprocessing degrades ASR performance across all noise conditions and models."
  - [When De-noising Hurts, arXiv 2512.17562](https://arxiv.org/abs/2512.17562); MetricGAN+ on Whisper, Parakeet, Gemini, Parrotlet; absolute semWER up 1.1% to 46.6%; Whisper most sensitive (per search summary)
- confirmed: "WER and CER increase in every evaluated model-dataset configuration." English Whisper base WER 10.53% to 21.66% despite PSNR rising.
  - [SAM-Audio with Whisper, arXiv 2603.04710](https://arxiv.org/abs/2603.04710)
- confirmed (search summary only, not fetched): Whisper-large-v3 and light enhancement/blending noisy audio back; [arXiv 2607.11157](https://arxiv.org/html/2607.11157v1)
- caveat: these use MetricGAN+/SAM-Audio, not RNNoise/DFN; kitchen noise untested. Speculative that RNNoise behaves the same.
- lesson, agent inference: feed Whisper the raw (or lightly mixed) audio; denoise only the KWS branch.

Denoisers in browser/macOS: cost
- confirmed, from [plutonium-guy/stillmic](https://github.com/plutonium-guy/stillmic) README: RNNoise "~1%" CPU, DeepFilterNet3 "~17–21% of one core" in Chrome; per 10 ms frame RNNoise "0.06 / 0.09 ms", DFN3 "0.74 / 1.3 ms" (native / wasm).
- confirmed, same README: latency RNNoise 20 ms, DFN3 HD 40 ms; bundles RNNoise 522 KB DSP, DFN3 "18 MB"; DFN3 init "~0.33 s model init on the audio thread".
- confirmed, same README: "RNNoise is weak on loud broadband noise." and "RNNoise mostly silences the pauses. DeepFilterNet3 also removes noise _under_ the speech". Tests used only synthetic stationary noise; transients like dishes unmeasured.
- reported (search summaries of GitHub PRs, unverified): DFN3 AudioWorklet low-latency about 19 ms, 0.75-0.9 ms per 10 ms on Apple Silicon ([gwar PR #121](https://github.com/MaciejWlodarski/gwar/pull/121), [Gelabber PR #709](https://github.com/Till-und-Scholler-AI-slop/Gelabber/pull/709)).
- lesson, agent inference: both are cheap enough for real time; DFN3 is the one to try for fan + water, RNNoise is the cheap baseline. Neither is trained on clattering; WebRTC NS/speex are stationary-noise suppressors (fan yes, dishes no). DTLN, GTCRN: not researched.

What open-source assistants do
- openWakeWord: confirmed, [README](https://github.com/dscripka/openWakeWord/blob/main/README.md): "While the models are trained with background noise to increase robustness"; optional Speex NS (flag `enable_speex_noise_suppression`) "can improve performance when relatively constant background noise is present"; only "X86 and Arm64 linux"; README says it "can reduce both false-reject rates and false-accept rates" but test in deployment. Training mixes clips with noise "at realistic signal-to-noise ratios (e.g., 5-10 dB)" plus RIR reverb. Silero VAD gate (`vad_threshold`) "can significantly reduce false-positive activations in the present of non-speech noise". So: noise augmentation primary, Speex NS optional, VAD gate.
- microWakeWord: confirmed (search summary of [kahrendt/microWakeWord](https://github.com/kahrendt/microWakeWord)): frontend is TFLite Micro micro_speech with "noise reduction, and gain normalization" (a per-channel spectral noise floor subtraction, not a neural denoiser); ambient negatives include "music, random household noises"; training picks checkpoints by false accepts/hour first. Community guide suggests background 0 to 15 dB below voice and adding recordings from the device itself ([techo5 guide](https://github.com/HuskerMinion/techo5/blob/main/docs/training-wake-word.md)).
- Mycroft Precise (Rhasspy forum, ~6 years old): "If you train only on clean audio, you will get a model that will only work in a quiet room but not when there is any background noise." Advice: "normalize your noise 5db lower than your KW" ([Rhasspy community](https://community.rhasspy.org/t/wake-word-detection-rate/461/)). Howl also mixes noise on the fly ([arXiv 2008.09606](https://arxiv.org/pdf/2008.09606)).
- Picovoice Porcupine: vendor claim only, "97.1% accuracy at 1 false alarm per 10 hours at 10 dB SNR" ([page](https://picovoice.ai/products/voice/wake-word/)); no denoiser stated.
- Home Assistant: its wake words are openWakeWord/microWakeWord (above). OVOS: nothing found.
- lesson, agent inference: none of these put a neural denoiser in front; the consensus is train on realistic noise (own recordings), tune threshold, optionally VAD or cheap stationary NS.

Gaps: no source tests kitchen noise; no direct KWS-with-RNNoise/DFN3 numbers; DTLN/GTCRN/Krisp unexamined.
