//! C interface, for the speech server (Python `ctypes`) and wtts (Swift). Text goes in as pointer and length, comes out as a C string to give back to `sc_free_text`.
use crate::{split_paragraph_mark, Cleaner, Joiner};
use std::ffi::{c_char, CString};

/// # Safety
/// `ptr` points to `len` readable bytes (or `len` is 0).
unsafe fn text<'a>(ptr: *const u8, len: usize) -> std::borrow::Cow<'a, str> {
    if len == 0 { "".into() } else { String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)) }
}

fn give(text: String) -> *mut c_char {
    CString::new(text.replace('\0', "")).expect("no NUL left").into_raw()
}

/// A cleaner for the user's config text (TOML, may be empty). `problems` (may be null) receives what was skipped, one per line.
/// # Safety
/// `user` points to `len` readable bytes; `problems` is null or writable.
#[no_mangle]
pub unsafe extern "C" fn sc_new(user: *const u8, len: usize, problems: *mut *mut c_char) -> *mut Cleaner {
    let (cleaner, skipped) = Cleaner::new(&text(user, len));
    if !problems.is_null() {
        *problems = give(skipped.join("\n"));
    }
    Box::into_raw(Box::new(cleaner))
}

/// # Safety
/// `c` came from `sc_new` and is not used again.
#[no_mangle]
pub unsafe extern "C" fn sc_free(c: *mut Cleaner) {
    drop(Box::from_raw(c));
}

/// # Safety
/// `c` came from `sc_new`; `ptr` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn sc_clean(c: *const Cleaner, ptr: *const u8, len: usize) -> *mut c_char {
    give((*c).clean(&text(ptr, len)))
}

/// `Cleaner::steps` of a cleaned text, each one `z` (Chinese) or `e`, the pause in ms or `-`, U+001F, the text; U+001E between them.
/// # Safety
/// `c` came from `sc_new`; `ptr` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn sc_steps(c: *const Cleaner, ptr: *const u8, len: usize) -> *mut c_char {
    let steps = (*c).steps(&text(ptr, len));
    let lines = steps.iter().map(|s| format!("{}{}\u{1f}{}", if s.chinese { 'z' } else { 'e' }, s.pause_ms.map_or("-".into(), |ms| ms.to_string()), s.text));
    give(lines.collect::<Vec<_>>().join("\u{1e}"))
}

/// A `Joiner` for audio of `rate` samples a second; ended by `sc_join_finish`.
/// # Safety
/// `c` came from `sc_new`.
#[no_mangle]
pub unsafe extern "C" fn sc_join_new(c: *const Cleaner, rate: u32) -> *mut Joiner {
    Box::into_raw(Box::new(Joiner::new(rate, &*c)))
}

/// # Safety
/// `j` came from `sc_join_new`; `audio` points to `n` samples; `ptr` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn sc_join_sentence(j: *mut Joiner, audio: *const f32, n: usize, ptr: *const u8, len: usize) {
    let audio = if n == 0 { &[] } else { std::slice::from_raw_parts(audio, n) };
    (*j).sentence(audio, &text(ptr, len));
}

/// # Safety
/// `j` came from `sc_join_new`.
#[no_mangle]
pub unsafe extern "C" fn sc_join_end_part(j: *mut Joiner, pause_ms: u32) {
    (*j).end_part(pause_ms);
}

/// The joined audio, `*n` samples, to give back to `sc_free_audio`; `n` 0 when nothing was spoken. `j` is gone after this.
/// # Safety
/// `j` came from `sc_join_new` and is not used again; `n` is writable.
#[no_mangle]
pub unsafe extern "C" fn sc_join_finish(j: *mut Joiner, paragraph: bool, n: *mut usize) -> *mut f32 {
    let audio = Box::from_raw(j).finish(paragraph).into_boxed_slice();
    *n = audio.len();
    Box::into_raw(audio) as *mut f32
}

/// # Safety
/// `audio` and `n` came from `sc_join_finish` and are not used again.
#[no_mangle]
pub unsafe extern "C" fn sc_free_audio(audio: *mut f32, n: usize) {
    drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(audio, n)));
}

/// How many bytes of the text come before its trailing paragraph marks, or -1 when it ends with none. The text must be valid UTF-8.
/// # Safety
/// `ptr` points to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn sc_before_paragraph_mark(ptr: *const u8, len: usize) -> isize {
    let whole = text(ptr, len);
    let (kept, marked) = split_paragraph_mark(&whole);
    if marked { kept.len() as isize } else { -1 }
}

/// # Safety
/// `t` came from this library and is not used again.
#[no_mangle]
pub unsafe extern "C" fn sc_free_text(t: *mut c_char) {
    drop(CString::from_raw(t));
}

/// # Safety
/// `c` came from `sc_new`.
#[no_mangle]
pub unsafe extern "C" fn sc_question_ms(c: *const Cleaner) -> u32 {
    (*c).question_ms
}

/// # Safety
/// `c` came from `sc_new`.
#[no_mangle]
pub unsafe extern "C" fn sc_paragraph_ms(c: *const Cleaner) -> u32 {
    (*c).paragraph_ms
}
