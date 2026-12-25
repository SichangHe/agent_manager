//! Logic shared by the amh voice web app (WASM) and nvim_zulip (native library).
//! Pure state machines: events in, actions out; no I/O, no clock, no randomness.
#[cfg(not(verus_keep_ghost))]
pub mod audio;
#[cfg(not(verus_keep_ghost))]
pub mod app;
#[cfg(not(verus_keep_ghost))]
pub mod chunk;
pub mod conn;
#[cfg(not(verus_keep_ghost))]
pub mod directive;
#[cfg(not(verus_keep_ghost))]
pub mod flags;
pub mod hold;
pub mod marks;
#[cfg(not(verus_keep_ghost))]
pub mod nav;
pub mod mode;
#[cfg(not(verus_keep_ghost))]
pub mod grammar;
pub mod retire;
pub mod zhpinyin;
pub mod outbox;
#[cfg(not(verus_keep_ghost))]
pub mod plan;
pub mod pace;
pub mod play;
pub mod ratecap;
pub mod reply;
#[cfg(not(verus_keep_ghost))]
pub mod reads;
#[cfg(not(verus_keep_ghost))]
pub mod recent;
#[cfg(not(verus_keep_ghost))]
pub mod read;
pub mod sound;
#[cfg(not(verus_keep_ghost))]
pub mod send;
pub mod stream;
#[cfg(not(verus_keep_ghost))]
pub mod tap;
#[cfg(not(verus_keep_ghost))]
pub mod voice;
/// Not verified: plain glue that converts numbers and keeps handles; Verus skips it.
#[cfg(not(verus_keep_ghost))]
pub mod ffi;
