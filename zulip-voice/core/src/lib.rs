//! Logic shared by the amh voice web app (WASM) and nvim_zulip (native library).
//! Pure state machines: events in, actions out; no I/O, no clock, no randomness.
pub mod conn;
pub mod outbox;
pub mod play;
pub mod ratecap;
#[cfg(target_arch = "wasm32")]
pub mod wasm;
