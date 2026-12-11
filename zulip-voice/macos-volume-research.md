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
