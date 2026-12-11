# macOS volume reduction research
(authored by agents unless marked 🧑)

2026-12-11; source retrieval from Linux, no access to the affected Mac

confirmed mechanisms
- AirPods Personalized Volume
  - Apple: "Personalized Volume adjusts the media volume on your AirPods based on environmental conditions and your volume preferences."
  - [Apple, About Personalized Volume](https://support.apple.com/en-us/104979#personalized-volume)
- AirPods Conversation Awareness
  - Apple: "When you start talking while you're wearing your AirPods, Conversation Awareness seamlessly lowers your media volume and enhances voices in front of you."
  - [Apple, About Conversation Awareness](https://support.apple.com/en-us/104979#conversation)
- app voice processing can lower other audio according to detected speech
  - Apple: "Enables advanced ducking which ducks other audio based on the presence of voice activity from local and remote chat participants."
  - [Apple, enableAdvancedDucking](https://developer.apple.com/documentation/avfaudio/avaudiovoiceprocessingotheraudioduckingconfiguration/enableadvancedducking)
  - Apple: "Applies minimum ducking to other audio."
  - [Apple, Level.min](https://developer.apple.com/documentation/avfaudio/avaudiovoiceprocessingotheraudioduckingconfiguration/level/min)
  - inference: minimum is not a documented promise of zero reduction; this API applies to the app configuring voice processing

reversible diagnosis
- first identify output device and whether noise alone or speaking causes the drop
- with AirPods, disable Personalized Volume and Conversation Awareness; use Noise Cancellation instead of Adaptive for a comparison
  - Apple documents the Mac controls: "Click Sound, then click your AirPods."
  - [Apple, Turn on Adaptive Audio features on Mac](https://support.apple.com/en-us/104979)
  - verify exact available settings on the affected Mac; no global preference command established
- compare microphone capture off versus on, keeping output device fixed
  - hypothesis: a drop tied to capture rather than ambient sound suggests voice-processing ducking or Bluetooth profile switching
  - Bluetooth profile explanation still needs a successfully retrieved source
- no diagnosis confirmed and no settings changed remotely

application source check
- works-stt `Recorder.swift` already configures `enableAdvancedDucking: false, duckingLevel: .min`
  - [source, MicrophoneCapture.attempt](https://github.com/SichangHe/works-stt/blob/main/Sources/WSTTCore/Recorder.swift)
  - same source documents: "`WSTT_NO_AEC=1` turns echo cancellation off even where it is asked for."
- next diagnostic: compare the same output with the recorder started under `WSTT_NO_AEC=1`
  - removes voice processing temporarily; restart without the variable to restore
  - installed binary version and whether capture actually runs on the Mac remain unverified
- inference: source-level advanced ducking is already disabled; another identical patch would accomplish nothing

research gaps
- browser search helper refused its connection; reported to manager
- Apple Bluetooth audio article returned HTTP 429
- broader online search and hardware-specific instructions remain pending

## online research (2026-12-11)
Question: what lowers Mac playback volume when it is noisy, and how to disable each. Status tags: CONFIRMED (documented by Apple or measured), REPORTED (third party), SPECULATIVE (inference).

### 1. AirPods Personalized Volume (best match for "volume drops when noisy") -- CONFIRMED
- Apple: "Personalized Volume adjusts the media volume on your AirPods based on environmental conditions and your volume preferences." https://support.apple.com/en-us/104979
- Apple: "It learns your listening preferences over time to fine-tune your media volume in response to your surrounding environment." (same URL)
- Direction: raises OR lowers with ambient noise (secondary source, https://sounddial.eu/blog/mac-volume-keeps-changing-by-itself). Apple does not say which; learned from your past volume fiddling, so can lower in noise.
- Disable (Mac): System Settings > [your AirPods name in sidebar] > (Audio & Routing if hidden) > Personalized Volume off. Also Control Center > Sound > AirPods. Setting syncs across devices.
- Models: AirPods 4 ANC, Pro 2, Pro 3, Max 2 (REPORTED, sounddial).

### 2. AirPods Conversation Awareness (lowers when YOU speak, or loud voices near) -- CONFIRMED
- Apple: "Conversation Awareness seamlessly lowers your media volume and enhances voices in front of you." https://support.apple.com/en-us/104979
- Triggers on the wearer's own speech; in a noisy room or if you talk to the voice app, TTS drops. May also be fooled by nearby voices (SPECULATIVE).
- Disable: System Settings > AirPods > Conversation Awareness off (or Control Center > Sound > AirPods).
- Adaptive Audio mode bundles both; they can be turned off while keeping Adaptive on (REPORTED). Alternative: set Listening mode to Off/ANC/Transparency instead of Adaptive.

### 3. Bluetooth HFP switch when any app opens the AirPods mic -- CONFIRMED mechanism, REPORTED details
- Opening the BT mic moves headphones from A2DP to HFP/call mode: "playback quality and volume can drop" (summary of https://swissmacuser.ch/airpods-suddenly-change-to-low-quality-audio-in-macos/ , https://apps.kopiro.me/soundanchor/bluetooth-earphones-lose-quality-during-calls-mac.html).
- Not noise-triggered, but happens exactly when the voice app starts recording. Sounds quiet/muffled. Persistent until mic is released.
- FIX (strongest, removes whole class): System Settings > Sound > Input > pick MacBook built-in mic (or USB mic); keep AirPods as OUTPUT only. macOS tends to re-pick AirPods mic on reconnect; pin it with free https://github.com/david-ns/airpodssoundqualityfixer (forces built-in mic), SoundAnchor, or ToothFairy.
- In code: capture from built-in mic device explicitly (AVAudioEngine: set inputNode AUAudioUnit deviceID via kAudioOutputUnitProperty_CurrentDevice; browser: getUserMedia({audio:{deviceId}}) with built-in mic id).
- Check Audio MIDI Setup output rate = 48 kHz (REPORTED).

### 4. AVAudioEngine voice processing (VPIO) ducks all other audio -- CONFIRMED API, but only reduces
- Mechanism: setVoiceProcessingEnabled(true) uses Apple's voice-processing IO unit, which ducks other audio. WWDC23 10235 https://wwdcnotes.com/documentation/wwdc23-10235-whats-new-in-voice-processing/ ; Apple doc https://developer.apple.com/documentation/avfaudio/avaudiovoiceprocessingotheraudioduckingconfiguration/enableadvancedducking (page text did not fetch; semantics from WWDC notes).
- API (macOS 14+): inputNode.voiceProcessingOtherAudioDuckingConfiguration = .init(enableAdvancedDucking: false, duckingLevel: .min). Already set in Recorder.swift. `.min` is least ducking, not zero (REPORTED: "These settings only reduce ducking; they don't turn it off").
- Ducking applies to audio NOT routed through the VPIO output. Fix options: (a) play TTS through the SAME engine's output node (so it is "voice" not "other audio") -- REPORTED in forum/PR https://github.com/imRahul05/vela/pull/8 ; (b) WSTT_NO_AEC=1 (no VPIO, no ducking, no AEC) and handle echo differently (push-to-talk, mute mic during TTS, or headphones); (c) apply the ducking config AFTER enabling VP and BEFORE engine start (SPECULATIVE ordering; verify).
- Caution: if TTS plays from a different process/engine than the recorder, the TTS IS "other audio" and is ducked even with .min.
- Also a lower-level AUVoiceIO property: kAUVoiceIOProperty_OtherAudioDuckingConfiguration (REPORTED).
- Test: run with WSTT_NO_AEC=1; if the drop vanishes, VPIO is the culprit (cheap, decisive).

### 5. Browser getUserMedia echoCancellation -- PARTLY CONFIRMED (WebKit only)
- Qiita (measured, macOS 26.5.1, WKWebView/Tauri): with echoCancellation true WebKit uses VoiceProcessingIO, else HALOutput. https://qiita.com/Karentia/items/005429bad6b88e607b0a
- Quote: "`echoCancellation` が `true` なら VoiceProcessingIO、`false` なら HALOutput です"
- Measured effect: OTHER processes' mic INPUT level drops ~29 dB while stream held. "Output-side ducking was not reproduced" -- so this is input, not playback, in that test.
- Bare `{audio:true}` defaults echoCancellation to true: "指定を省くことは「VPIO を使う」と同じ意味になります".
- Fix: set echoCancellation:false, noiseSuppression:false, autoGainControl:false explicitly. If you need another track use track.clone(), not a second getUserMedia.
- Chrome/Chromium: no source found showing Chrome getUserMedia ducks Mac playback. Closest: Concord-Voice issue says Chromium's WebRTC stack does not use AUVoiceIO https://github.com/Concord-Voice/Desktop/issues/27 -> Chrome likely does not duck via VPIO (SPECULATIVE). Safari/WKWebView/Tauri on mac DO use VPIO when AEC true (CONFIRMED by Qiita).
- Chrome side effect: "if the echoCancellation constraint is enabled, hardware noise suppression will be turned off" https://github.com/GoogleChrome/developer.chrome.com/blob/main/site/en/blog/disabling-hardware-noise-suppression/index.md
- New Chromium default: system-loopback AEC reference on macOS>=14.2 needs System Audio Recording permission https://issues.chromium.org/issues/513765687 and 'all' mode flaky https://issues.chromium.org/issues/479234114 -- unrelated to volume.
- If the web app is the tiny app in Safari/Tauri WKWebView, this is a prime suspect; if Chrome, less likely.

### 6. Other candidates checked
- macOS "Reduce Loud Sounds"/Headphone Safety: iOS only; "macOS does not include a dedicated loud-sound limiter" (low-authority, https://www.my-ux.com/en/settings/reduce-loud-sounds). No Apple source for Mac. REPORTED/unverified.
- AirPods Pro "Loud Sound Reduction": separate limiter on Pro models (REPORTED sounddial); Mac: System Settings > AirPods > Loud Sound Reduction. Caps loud peaks, not noise-dependent; Apple page 104979 does not mention it.
- No macOS "ambient loudness" auto-volume feature found for non-AirPods outputs (negative result; built-in speakers have none).
- Not found: any Apple doc that says Mac auto-lowers volume by room noise other than AirPods Personalized Volume.

### Ranked steps for the human
1. System Settings > AirPods > turn OFF Personalized Volume and Conversation Awareness (and consider Listening mode not Adaptive). Directly matches "quiet when noisy / when I talk".
2. System Settings > Sound > Input: choose built-in mic, so AirPods stay in A2DP (no HFP volume/quality collapse). Pin with airpodssoundqualityfixer.
3. Run voice app with WSTT_NO_AEC=1: if fixed, VPIO ducking is it; then route TTS through the same engine, or accept no AEC with push-to-talk/mute-during-TTS.
4. Web app: set echoCancellation:false, noiseSuppression:false, autoGainControl:false explicitly (matters for Safari/WKWebView).
5. A/B to isolate: test with wired headphones or built-in speakers. If the drop disappears, it is AirPods features (1-2); if it stays, it is VPIO/app (3-4).
