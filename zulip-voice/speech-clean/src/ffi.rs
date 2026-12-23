//! C interface, for the speech server (Python `ctypes`) and wtts (Swift). Text goes in as pointer and length, comes out as a C string to give back to `sc_free_text`.
use crate::Cleaner;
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
