//! The one sound slot of the voice core: `voice.rs` keeps the id of the sound the shell plays now in `cur_sound` and changes it only through these two functions.
//! Verus proves a start never replaces a sound that plays, and only the playing sound's own `SoundDone` frees the slot: never two sounds at once.
use vstd::prelude::*;

verus! {

/// Start sound `id`: takes the slot only when it is free; otherwise the playing sound stays.
pub fn start(cur: Option<u64>, id: u64) -> (r: Option<u64>)
    ensures
        cur.is_some() ==> r == cur,
        cur.is_none() ==> r == Some(id),
{
    match cur { Some(_) => cur, None => Some(id) }
}

/// `SoundDone(id)`: frees the slot only when `id` is the sound that plays; a stale or repeated answer changes nothing.
pub fn done(cur: Option<u64>, id: u64) -> (r: Option<u64>)
    ensures
        cur == Some(id) ==> r.is_none(),
        cur != Some(id) ==> r == cur,
{
    match cur { Some(c) if c == id => None, _ => cur }
}


} // verus!
