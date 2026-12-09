//! The gate of the mark-read policy: `reads.rs` marks messages read only through `allowed`.
//! Verus proves that sending, a message arriving and a failed mark never mark anything read; only hearing, the cursor passing, a hand mark and a replacement of a read message do.
use vstd::prelude::*;

verus! {

/// Why the core wants to mark messages read.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Why { Heard, CursorPast, Hand, Replacement, Sent, Arrived, Failed }

/// Whether `why` may mark a message read.
pub fn allowed(why: Why) -> (r: bool)
    ensures
        r <==> (why == Why::Heard || why == Why::CursorPast || why == Why::Hand || why == Why::Replacement),
        why == Why::Sent ==> !r,
{
    match why { Why::Heard | Why::CursorPast | Why::Hand | Why::Replacement => true, Why::Sent | Why::Arrived | Why::Failed => false }
}

} // verus!
