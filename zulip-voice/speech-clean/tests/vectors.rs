//! The shared vectors, on the defaults and with a user config over them.
use serde_json::Value;
use speech_clean::{ends_with_question, split_paragraph_mark, Cleaner};

fn cases(json: &str) -> Vec<Value> {
    let doc: Value = serde_json::from_str(json).expect("vectors are JSON");
    doc["cases"].as_array().expect("cases").clone()
}

fn check(user: &str, json: &str) {
    let (cleaner, problems) = Cleaner::new(user);
    assert!(problems.is_empty(), "{problems:?}");
    let wrong: Vec<_> = cases(json)
        .iter()
        .filter_map(|c| {
            let got = cleaner.clean(c["in"].as_str().expect("in"));
            (got != c["out"]).then(|| format!("{}: got {got:?}, want {}", c["in"], c["out"]))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn defaults() {
    check("", include_str!("../../speech-clean-vectors.json"));
}

#[test]
fn user_config() {
    check(include_str!("../../wtts-clean-user-config.toml"), include_str!("../../speech-clean-user-vectors.json"));
}

#[test]
fn pauses() {
    let (default, _) = Cleaner::new("");
    let (user, _) = Cleaner::new(include_str!("../../wtts-clean-user-config.toml"));
    assert_eq!((default.question_ms, default.paragraph_ms, user.question_ms, user.paragraph_ms), (1500, 800, 700, 0));
    for c in cases(include_str!("../../pause-vectors.json")) {
        let (text, paragraph) = split_paragraph_mark(c["in"].as_str().expect("in"));
        assert_eq!((text, paragraph, ends_with_question(text)), (c["text"].as_str().expect("text"), c["paragraph"] == true, c["question"] == true));
    }
    assert_eq!(default.split_questions("Is it? Yes. Why? 你好吗？好的。 Ok"), ["Is it?", "Yes. Why?", "你好吗？", "好的。 Ok"]);
}

#[test]
fn broken_user_config_keeps_the_defaults_and_says_so() {
    let (cleaner, problems) = Cleaner::new("[clean\nbroken");
    assert_eq!((cleaner.clean("Wait... what").as_str(), problems.len()), ("Wait, what", 1));
}
