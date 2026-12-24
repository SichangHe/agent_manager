//! The gate of the mark-read policy: `reads.rs` marks messages read only through `allowed`.
//! Verus proves that sending, a message arriving and a failed mark never mark anything read; only hearing, the cursor passing, a hand mark, a replacement, the human's own message and the server's watermark do.
//! Not proved, only tested (`tests/reads_sim.rs`), because `reads.rs` picks the messages: a replacement is of a read message, the own message marks itself only, the watermark marks what is
//! older than a message the server calls read.
use vstd::prelude::*;

verus! {

/// Why the core wants to mark messages read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Why { Heard, CursorPast, Hand, Replacement, Own, Watermark, Sent, Arrived, Failed }

/// Whether `why` may mark a message read.
pub fn allowed(why: Why) -> (r: bool)
    ensures
        r <==> (why == Why::Heard || why == Why::CursorPast || why == Why::Hand || why == Why::Replacement || why == Why::Own || why == Why::Watermark),
        why == Why::Sent ==> !r,
{
    match why { Why::Heard | Why::CursorPast | Why::Hand | Why::Replacement | Why::Own | Why::Watermark => true, Why::Sent | Why::Arrived | Why::Failed => false }
}

} // verus!
