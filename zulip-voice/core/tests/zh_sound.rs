//! Chinese control words are matched by sound (toneless pinyin, any reading), as in the web app's `replaceZhWord`; "tomato" is also heard as Han characters read tuo/tou-ma-tuo/tou.
//! The hearings are the ones in the human's logs (草莓头, 偷马头, 托马托, 二天神) and homophones of the Chinese words 发射完毕, 启动口令.
use voice_core::grammar::{canon_zh, split_end, strip_end, tomato_by_sound};

fn zh() -> Vec<(String, String)> { vec![("tomato".into(), "发射完毕".into()), ("attention".into(), "启动口令".into()), ("potato".into(), "发布指令".into())] }

#[test]
fn chinese_words_match_by_sound() {
    assert_eq!(canon_zh("你好。发射完毕。", &zh()), "你好。 tomato 。");
    // homophones the recognizer may write instead (发 -> 法, 射 -> 蛇, 毕 -> 必): same syllables, other characters
    assert_eq!(canon_zh("你好。法蛇完必", &zh()), "你好。 tomato");
    assert_eq!(canon_zh("其动口令，好的", &zh()), "attention ，好的");
    assert_eq!(canon_zh("发布 指令 下一个", &zh()), "potato 下一个");
    // a different sound is left alone
    assert_eq!(canon_zh("发射完了", &zh()), "发射完了");
}

#[test]
fn tomato_heard_as_han() {
    for w in ["草莓头", "偷马头", "托马托", "头马头", "拖马头", "脱马拖", "兔马兔"] {
        let ok = ["草莓头", "偷马头", "托马托"].contains(&w) || tomato_by_sound(w);
        assert!(ok, "{w}");
        assert_eq!(strip_end(&format!("这是回复 {w}。"), "tomato").as_deref(), Some("这是回复"), "{w}");
        assert_eq!(split_end(&format!("This is a reply. {w}"), "tomato", "potato"), Some(("This is a reply.".into(), String::new())), "{w}");
    }
    for w in ["火腿汤", "老天", "葡萄", "你好吗", "发射完毕"] { assert!(!tomato_by_sound(w), "{w}"); }
}
