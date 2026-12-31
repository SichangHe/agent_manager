# speech-clean: text cleanup before speech
(authored by agents unless marked 🧑)

One copy of the rules for both apps. The web app and the Neovim plugin must speak text the same way.

- why: the rules used to exist twice (Python for the web, Swift for Neovim); a fix for dollar amounts reached only the web
- web: the speech server's `speech_clean.py` calls it through `ctypes`, and builds it at start when it is missing or older than its sources
- Neovim: wtts links it (from release v0.4.9 on; older ones have their own Swift copy), built from a pinned commit (works-tts `scripts/speech-clean`): a new rule reaches Neovim with the next wtts release that moves the pin
- input: `wtts-config.default.toml` and `speech-clean-words.txt` (built in), over them the user's config text; config format: works-tts README
- rules, in this order:
    - the user's `[[clean.replace]]` rules, on the raw text.
        - `with_han` replaces `with` for a match next to Han (blanks and marks between do not count), or when the rest of its sentence is Chinese: at least as many Han characters as Latin words (the rest of the text, then the whole text, when no word is outside); an English sentence in a Chinese message is read in English
        - quotes use it: `他说“你好”` is read without "quote" and "unquote", two English words in another voice; a Chinese block quote is `引用：…，引用完`; `The word "你好"` keeps the English words
    - `drop` characters are removed; `space` characters (Unicode spaces, bullets, dingbats, `·`, CJK brackets) become spaces.
    - fullwidth digits, letters, `％`, `．` become ASCII; the Chinese pause marks `，。！？；：、` stay (see pauses below).
    - `‐‑‒` become `-`; a dash between digits is `range` (` to `); other dashes (`—–―`) become `dash` (`dash_han` beside Han).
    - ellipses (`…`, `⋯`, 2+ dots outside words, numbers, paths): dropped beside other punctuation ("Really…?" is "Really?"); `ellipsis_han` after Han; `ellipsis_end` at the end; else `ellipsis`.
    - `[clean.symbols]`: arrows `→` `->` `=>` are ` to `, `←` is ` from `, `↔` is ` and `. The engine has words only for `% & + @` and currency before a number, so every other symbol needs one here or in a `[[clean.replace]]` rule (`<`, `#`, `~`, `×`, `²`, ... depend on what is beside them); `Settings > Sound` is a pause, `Vec<T>` has silent brackets.
    - slash: beside Han it is `、`; alone it is `, `; inside a word or path each `/` is ` slash ` and `\` is ` backslash `, a URL scheme is dropped, and `.` inside a path is ` dot ` (not between digits, not a final period).
    - numbers (`src/numbers.rs`): a decimal ("41.2" is "forty-one point two"), a percent and a number with a `[clean.units]` unit after it ("53.9 FPS") are spelled as words; plain integers stay digits.
    - identifiers and codes (`spell_codes`): in-word `-` and `_` are spaces, camelCase and letter-digit runs are split; a word the engine's lexicon lacks is split into known words or spelled letter by letter with pauses ("A" as "eh", or it is read as the article "uh"); a spelled plural keeps its s ("RCUs" is "R, C, U's"); letters before a known word that no English word starts with are spelled ("btop" is "B top").
    - `quotes` are dropped (apostrophes inside words stay) and whitespace is collapsed.
    - last, every character left that is no letter, digit or punctuation the engines know becomes a space (`unsayable`): emoji, box lines, brackets like `[`. To have one read, give it a word in `[clean.symbols]`
- pauses and joining, `src/pace.rs`: the text is cut into English and Chinese runs, Chinese runs into clauses, runs into questions; the engine speaks each piece, the silence it
  makes around each is trimmed, and fixed pauses are put between (350 ms between sentences, `question_ms` after a question, 40 to 200 ms more after Chinese marks, 450 ms or `paragraph_ms` at the end)
    - an English run beside Chinese gets its Chinese marks in ASCII and the pause of its last mark (`Rust，` 70 ms, `server。` 200 ms more)
    - a bracket whose partner is in another piece is dropped: Kokoro makes a syllable-like noise of it (`很快（` was heard as `很快语`)
- C interface: `src/ffi.rs`
- tests (CI, Linux and Mac): `cargo test --release` runs the shared vectors, `../speech-clean-test.py` runs them the way the speech server calls it
