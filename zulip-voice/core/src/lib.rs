//! Logic shared by the amh voice web app (WASM) and nvim_zulip (native library).
//! Pure state machines: events in, actions out; no I/O, no clock, no randomness.
#[cfg(not(verus_keep_ghost))]
pub mod audio;
pub mod conn;
pub mod hold;
pub mod marks;
pub mod mode;
#[cfg(not(verus_keep_ghost))]
pub mod grammar;
pub mod zhpinyin;
pub mod outbox;
pub mod play;
pub mod ratecap;
#[cfg(not(verus_keep_ghost))]
pub mod reads;
pub mod sound;
#[cfg(not(verus_keep_ghost))]
pub mod send;
pub mod stream;
#[cfg(not(verus_keep_ghost))]
pub mod voice;
/// Not verified: plain glue that converts numbers and keeps handles; Verus skips it.
#[cfg(not(verus_keep_ghost))]
pub mod ffi;
