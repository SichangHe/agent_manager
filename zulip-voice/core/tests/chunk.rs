//! Message chunking and speech text, one implementation for the web app, the relay and nvim_zulip (`src/chunk.rs`). The cases come from the web's `test/unit.mjs`
//! and nvim's `tests/{voice,local_tts,quote_reading,run}.lua`, which each tested their own copy until 2026-12-19.
use voice_core::chunk::*;

const MARK: &str = "\u{2029}";
fn said(body: &str) -> Vec<String> { message_chunks(body, 0).chunks.into_iter().filter(|c| c.idx >= 0).map(|c| c.speech).collect() }
fn said_plain(body: &str) -> Vec<String> { said(body).into_iter().map(|s| s.replace(MARK, "")).collect() }

#[test]
fn sentences() {
    assert_eq!(split_sentences("One. Two! Three?").len(), 3);
    assert_eq!(split_sentences("Mac vs. Linux is 63.7 vs. 68.4 FPS on v2.0 at 0.12.1. Ok?"), ["Mac vs. Linux is 63.7 vs. 68.4 FPS on v2.0 at 0.12.1. ", "Ok?"], "\"vs. \", decimals and versions are not sentence ends");
    assert_eq!(split_sentences("Use e.g. this one. Next."), ["Use e.g. this one. ", "Next."], "a dot before a lowercase word is no end (the web's ICU rule; nvim's pattern split it)");
    assert_eq!(split_sentences("你好。再见！ Ok."), ["你好。", "再见！ ", "Ok."], "fullwidth ends need no space");
    assert_eq!(split_sentences("She said \"go.\" Then left."), ["She said \"go.\" ", "Then left."]);
    assert!(split_sentences("").is_empty());
    assert_eq!(split_sentences("no end"), ["no end"]);
}

#[test]
fn speech_cleaning() {
    assert_eq!(speech_text("call terminal_viz now"), "call terminal viz now");
    assert_eq!(speech_text("a_b_c"), "a b c");
    assert_eq!(speech_text("> Be careful here."), "quote: Be careful here. unquote");
    assert_eq!(speech_text("First **bold** `code` see [a link](http://x.y). More https://example.com/a?b=1 here"), "First bold code see a link. More link here");
    assert_eq!(speech_text("![alt text](http://x/y.png) done"), "alt text done");
}

#[test]
fn numbers() {
    for (from, to) in [
        ("It allows ~2%/hour.", "It allows about 2 percent per hour."),
        ("Use ~6.0%.", "Use about 6%."),
        ("It costs ~$5.", "It costs about $5."),
        ("Roughly ≈6.0% of cases.", "Roughly about 6% of cases."),
        ("From 1–2% to 6.0–8.0%.", "From 1 to 2% to 6 to 8%."),
        ("Between 50-60% of users.", "Between 50 to 60% of users."),
        ("Went 3%→8% today.", "Went 3% to 8% today."),
        ("It is <6% now, >4% then.", "It is less than 6% now, more than 4% then."),
        ("Gain of +6.0%.", "Gain of +6%."),
        ("Rate 6.0%/hour here.", "Rate 6 percent per hour here."),
        ("10k users, 2.5M events, ratio 3:1, at 12:30.", "10 thousand users, 2.5 million events, ratio 3 to 1, at 12:30."),
        ("On 2026-11-17, v2.0 had 6.5% and 3.5 seconds.", "On 2026-11-17, v2.0 had 6.5% and 3.5 seconds."),
        ("Use <br> tags and a>b, in ~/bin.", "Use <br> tags and a>b, in ~/bin."),
        ("An Apple M1 did 779M routes.", "An Apple M1 did 779 million routes."),
        ("From 6.0 to 8.0%.", "From 6 to 8%."),
        ("1–2–3 steps", "1 to 2 to 3 steps"),
        ("Cost ~−5 now", "Cost about −5 now"),
        ("Went 5% / day and 3 %/Week", "Went 5 percent per day and 3 percent per week"),
    ] {
        assert_eq!(speech_text(from), to, "{from}");
    }
}

#[test]
fn paragraph_marks() {
    assert_eq!(said("Is it? Yes.\n\n- one\n- two?"), [format!("Is it? Yes.{MARK}"), format!("one{MARK}"), format!("two?{MARK}")], "a paragraph or bullet ends with U+2029 (a pause in the speech engine)");
    let long = "Word word word. ".repeat(40);
    let chunks = said(&format!("Intro line.\n\n- first bullet?\n- {long}"));
    assert_eq!(chunks.len(), 5, "{chunks:?}");
    assert!(chunks[0].ends_with(MARK) && chunks[1].ends_with(MARK) && !chunks[2].ends_with(MARK) && !chunks[3].ends_with(MARK) && chunks[4].ends_with(MARK), "only the last chunk of a block: {chunks:?}");
}

#[test]
fn long_text_splits_at_sentence_ends() {
    let line = "Word word word. ";
    assert_eq!(said_plain(&line.repeat(40)).len(), 3);
    let line = "This is one sentence of text. ";
    let m = message_chunks(&line.repeat(10), 0);
    assert_eq!(m.chunks.len(), 2);
    assert!(m.chunks.iter().all(|c| len(&c.speech) <= MAX_CHUNK_CHARS + 1), "{:?}", m.chunks.iter().map(|c| c.speech.len()).collect::<Vec<_>>());
    assert_eq!(said_plain("63.7 vs 68.4 FPS on v2.0 and 0.12.1"), ["63.7 vs 68.4 FPS on v2.0 and 0.12.1"], "decimals and versions stay in the chunk");
}
fn len(s: &str) -> usize { s.chars().count() }

#[test]
fn speech_over_the_engine_limit_is_split_not_cut() {
    let one = "word ".repeat(500);   // one sentence of 2500 characters
    let m = message_chunks(&one, 0);
    let parts: Vec<&Chunk> = m.chunks.iter().filter(|c| c.idx >= 0).collect();
    assert_eq!(parts.len(), 2);
    assert_eq!(len(&parts[0].speech), MAX_TTS_CHARS);
    assert_eq!(parts[1].text, "");
    assert_eq!(parts.iter().map(|c| c.idx).collect::<Vec<_>>(), [0, 1]);
    assert!(parts[1].speech.ends_with(MARK));
}

#[test]
fn the_limit_counts_speech_not_markdown() {
    let link = format!("[see](http://example.com/{})", "x".repeat(300));
    let m = message_chunks(&format!("{link} one. Two."), 0);
    assert_eq!(m.chunks.len(), 1, "a long link target does not split");
}

#[test]
fn title_footers_switch_code_attachments() {
    let real = "[terminal_viz] Zulip voice: Claude agent now steering\n\nGot these three.\n\"Why does autoplay turn off by itself?\" The code switches it off.\n\n- first point, e.g. this one\n- second `code` point with **bold**\n\n```js\nconst x = 1;\n```\n\n[switch: other_task]";
    let m = message_chunks(real, CONTENT);
    let spoken: Vec<&Chunk> = m.chunks.iter().filter(|c| c.idx >= 0).collect();
    assert_eq!(spoken.iter().map(|c| c.idx).collect::<Vec<_>>(), (0..spoken.len() as i64).collect::<Vec<_>>(), "idx runs 0..n");
    assert!(!spoken.iter().any(|c| c.speech.contains("const x") || c.speech.contains("terminal viz") || c.speech.contains("other task")), "title, switch and code are not spoken");
    assert!(!spoken.iter().any(|c| c.speech.contains("**") || c.speech.contains('`') || c.speech.contains("http")));
    assert!(m.blocks.iter().any(|b| b.kind == Kind::Code));
    // the title is only a title for a whole message
    assert!(said("[note] kept as text").iter().any(|s| s.contains("note")));
    // footers
    let f = "[t] x\n\nDone with the relay change.\n\npending item created:\n- \"Do you get the debug log I sent\"\n- \"second item\"\npending item deleted:\n- \"old one\"\n\nRemoved open item\n- \"gone\"\n\nStill speaking here.";
    let m = message_chunks(f, CONTENT);
    let all = m.chunks.iter().map(|c| c.speech.clone()).collect::<String>();
    assert!(!all.contains("pending") && !all.contains("debug log") && !all.contains("gone") && !all.contains("second item"), "footers are never spoken: {all}");
    assert!(all.contains("Done with the relay") && all.contains("Still speaking here"));
    assert_eq!(m.footers, [(5, 7), (8, 9), (11, 12)].to_vec(), "footer line ranges");
    assert_eq!(message_chunks(f, FOOTERS_ONLY).footers, m.footers);
    assert!(message_chunks("Open items are fine.\nNext.", 0).footers.is_empty());
    assert_eq!(message_chunks("Pending items resolved:\n- a", 0).footers, [(1, 2)]);
    // attachments keep their place and are never spoken
    let m = message_chunks("[t] x\n\nLook [shot.png](/user_uploads/1/ab/shot.png) here.", CONTENT);
    assert_eq!(m.blocks.iter().map(|b| b.kind).collect::<Vec<_>>(), [Kind::P, Kind::Att, Kind::P]);
    assert!(!m.chunks.iter().any(|c| c.speech.contains("shot")));
    let m2 = message_chunks("Look\n\u{e000}0\u{e000}\nhere.", 0);
    assert_eq!(m2.blocks.iter().map(|b| (b.kind, b.n)).collect::<Vec<_>>(), [(Kind::P, 0), (Kind::Att, 0), (Kind::P, 0)], "the web's already-extracted marks");
}

#[test]
fn lines_of_blocks() {
    let m = message_chunks("[task] Title\nFirst **bold** see.\nSecond line.\n\n```\nskipped\n```\n- item_one here\n[switch: other]\n# Head", CONTENT);
    let b: Vec<(Kind, usize, usize, &str)> = m.blocks.iter().map(|b| (b.kind, b.first, b.last, b.text.as_str())).collect();
    assert_eq!(b, [(Kind::P, 2, 3, "First **bold** see. Second line."), (Kind::Code, 5, 7, "skipped"), (Kind::Li, 8, 8, "item_one here"), (Kind::H, 10, 10, "Head")]);
    let spoken = said_plain("[task] Title\nFirst **bold** see.\n\n- item_one here");
    assert!(spoken.iter().any(|s| s == "item one here"));
}

#[test]
fn quotes() {
    assert_eq!(said_plain("> Be careful here."), ["quote: Be careful here. unquote"]);
    assert_eq!(said_plain("> ```\n> const x = 1;\n> y > 2\n> ```\nAfter it."), ["After it."], "quoted code is skipped");
    assert_eq!(said_plain("> First line\n> second line."), ["quote: First line second line. unquote"], "a quoted paragraph is one quote");
    assert_eq!(said_plain("> a\n> > b\n> >c"), ["quote: a b c unquote"], "nested markers are stripped");
    assert_eq!(said_plain("> a\n\n> b"), ["quote: a unquote", "quote: b unquote"], "two quotes");
    assert_eq!(said_plain("> 请小心"), ["引用：请小心，引用完"], "a Chinese quote has no English words");
    assert_eq!(said_plain("> 请用 Neovim 打开。\n>\n> OK then."), ["引用：请用 Neovim 打开。", "OK then.引用完"], "the whole quote decides");
    assert_eq!(said_plain("> She said 你好 to me."), ["quote: She said 你好 to me. unquote"], "more English words than Chinese characters");
    assert_eq!(speech_text("> 请小心。"), "引用：请小心。引用完");
    let m = message_chunks("> a\n>\n> - b\n> # c\nafter", 0);
    let marks: Vec<(bool, bool)> = m.chunks.iter().map(|c| (c.quote_start, c.quote_end)).collect();
    assert_eq!(marks, [(true, false), (false, false), (false, true), (false, false)], "one quote around all its blocks");
    assert_eq!(said_plain("> a\n>\n> - b\n> # c\nafter"), ["quote: a", "b", "c unquote", "after"]);
}

#[test]
fn tables() {
    let m = message_chunks("Intro\n\n| a | b |\n|---|:-:|\n| 1 | **x** |\n| 2 |\n\n| not | table |\nafter", 0);
    let t = m.blocks.iter().find(|b| b.kind == Kind::Table).expect("a table");
    assert_eq!((t.head.clone(), t.rows.len(), t.rows[0][1].as_str()), (vec!["a".to_string(), "b".to_string()], 2, "**x**"));
    assert_eq!(m.blocks.iter().filter(|b| b.kind == Kind::Table).count(), 1, "pipe lines without a separator row stay text");
    assert!(m.blocks.iter().any(|b| b.kind == Kind::P && b.text.contains("| not | table | after")));
    assert_eq!(said_plain("| a | b |\n|---|---|\n| 1 | 2 |"), ["Table start.", "a.", "b.", "Row 1.", "1.", "2."]);
}

#[test]
fn only_letters_and_digits_are_spoken() {
    assert_eq!(said_plain("Before.\n\n---\n\nAfter."), ["Before.", "After."]);
    assert_eq!(said_plain("你好,世界。"), ["你好,世界。"], "Chinese is speech (nvim's ASCII-only check dropped it)");
    let m = message_chunks("Before.\n\n---", 0);
    assert!(m.blocks.iter().any(|b| b.text == "---") && m.chunks.iter().any(|c| c.idx == -1), "shown, not spoken");
}

#[test]
fn local_speech_splits_the_first_chunk_short() {
    let long = "Sentence number one is here. Sentence number two is here. Sentence number three is here. Sentence number four is here. Sentence number five is here.";
    let m = message_chunks(long, FIRST_SHORT);
    assert_eq!(m.chunks.len(), 2, "{:?}", m.chunks);
    assert_eq!(m.chunks[0].block, m.chunks[1].block);
    assert!(len(&m.chunks[0].speech) <= FIRST_CHUNK_CHARS && m.chunks[0].speech.ends_with("two is here."), "{:?}", m.chunks[0].speech);
    assert!(m.chunks[1].speech.ends_with(MARK) && !m.chunks[0].speech.ends_with(MARK));
    assert_eq!(message_chunks(long, 0).chunks.len(), 1, "service speech leaves the chunk alone");
    assert!(split_first("One long sentence without a boundary inside it at all, so no split happens here whatsoever.").is_none());
    assert!(split_first("Short one. Two.").is_none(), "short chunk is not split");
    let (h, r) = split_first(&"X".repeat(100)).map_or((String::new(), String::new()), |x| x);
    assert!(h.is_empty() && r.is_empty());
    let one_long = format!("{}. Tail here.", "x".repeat(200));
    let (h, r) = split_first(&one_long).expect("a head of at least one sentence");
    assert!(len(&h) > 80 && r == "Tail here.");
}

#[test]
fn quote_markers_survive_unspeakable_edges() {
    assert_eq!(said_plain("> ---\n>\n> hello there"), ["quote: hello there unquote"]);
    assert_eq!(said_plain("> hello there\n>\n> ---"), ["quote: hello there unquote"]);
    assert!(said_plain("> ---").is_empty(), "an all-unspeakable quote says nothing");
}
