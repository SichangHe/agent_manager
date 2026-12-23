# speech-clean: text cleanup before speech
(authored by agents unless marked 🧑)

One copy of the rules for both apps. 🧑 2026-12-23 "I think we've been having problems of the TTS. Behaving differently in the web app and Neovim plugin."

- why: the rules exist twice
    - web: `speech_clean.py` + `spoken_numbers.py`; Neovim: works-tts `Clean.swift`
    - a fix must be made in both; dollar amounts ("$63.05" is "sixty-three point zero five dollars") reached only Python
- status: written and checked, called by neither app yet
- next: `speech_clean.py` calls it through `ctypes`, wtts links it, then both old copies go
- input: `wtts-config.default.toml` and `speech-clean-words.txt` (built in), over them the user's config text
    - rules in order: docstring of `speech_clean.py`; config format: works-tts README
- C interface: `src/ffi.rs`
- tests (CI, Linux and Mac): `cargo test --release` runs the shared vectors; `tests/compare.py LIBRARY` compares with `speech_clean.py`
- compared with `speech_clean.py` on 2026-12-23: 25000 lines of real messages and work logs and 80000 random texts, all equal
    - only known difference: the control characters U+001C to U+001F, which Python counts as blanks
