//! The ledger of dictated replies: which reply is open, whose words it holds, and the one decision that sends it, keeps it or discards it.
//! `voice.rs` opens, cancels, restores, closes and finishes every session only through `step`; it computes the facts about the text (`Text`) and carries out the verdict.
//!
//! The rules, from how the program should behave (not from the code):
//! - R1 a reply is sent at most once: the words of one reply (its lineage, kept across a false cancel word that is undone) never go out twice
//!   (🧑 "reply sent 3-4 times per utterance (each partial with the end word re-sent)")
//! - R2 nothing is sent without the end word (in the transcript, or heard on the device and the reply then checked) or the silence timer;
//!   a reply brought back after a false cancel word is sent only by the end word (🧑 review of 1c49371 #3)
//! - R3 never drop dictated words: an open reply with words, ended by the end word or the timer, is sent or (restored reply, timer) kept as a draft;
//!   it is discarded only by a cancel (the cancel word), or when it holds nothing or the cancel word, or when it is the very words of the last reply sent again
//!   (🧑 lost speech 2026-12-01 "when unsure, keep the text"; 🧑 task list 2026-12-18 "never send twice, never drop dictated words")
//! - R4 a false cancel word is rolled back: the reply it discarded comes back with the same words (lineage), unless another session opened since
//!   (🧑 task list 2026-12-18 "roll back if not confirmed")
//! Verus proves them on `step` (with `inv`, kept by every step). R1 over a whole run follows by induction from `step`'s contract: a send of lineage L sets `sent_hi` to L,
//! `sent_hi` never falls, and every reply that can be sent later has a lineage above `sent_hi`. What `Text` says of the words is `voice.rs`'s and is checked by the simulation (`tests/voice_sim.rs`).
use vstd::prelude::*;

verus! {

/// What ended the reply.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    /// The end word in a transcript of the reply.
    EndWord,
    /// The end word heard on the device; the reply was checked (`EndHeard`) and the wait for its last words is over.
    EndHeard,
    /// A start or command word right after the end word was heard on the device.
    ControlAfterEnd,
    /// The silence timer.
    Timer,
}

/// Facts about the reply's text, computed by `voice.rs`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Text {
    /// No words left once control words are cleaned out.
    pub empty: bool,
    /// The cancel word is in it.
    pub cancel_word: bool,
    /// The same words as the reply sent last, within the replay window.
    pub same_as_last: bool,
    /// Some of its words came from an utterance newer than any the last sent reply used: the human said them anew.
    pub new_speech: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ev {
    /// A session opens (start word, command word, speech in the grace after an empty timeout).
    Open,
    /// The end word was heard on the device: the reply is checked before it goes.
    EndHeard,
    /// The end word was false (its transcript did not carry it): the reply stays open.
    Reopen,
    /// The reply ends and goes, or not (`Verdict`).
    Finish(Why, Text),
    /// The cancel word: the reply is discarded (it may be restored by `Undo` if the word turns out false).
    Cancel,
    /// The cancel word was false: the reply it discarded comes back.
    Undo,
    /// The session ends without a send (sent by hand, an empty timeout, a command session over, a false start or command word, voice control off).
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// Nothing to do with a reply (none open, or the event does not apply).
    None,
    Send,
    /// The reply is closed and its draft stays where it is, unsent.
    Keep,
    /// The reply is discarded: a cancel, or nothing to send (no words, or the cancel word in it).
    Discard,
    /// The very words of the last reply again (a replay of an utterance already sent): not sent twice.
    Duplicate,
    /// A session opened or came back.
    Opened,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ledger {
    /// Sessions opened so far (a restored reply counts as a new session).
    pub n: u64,
    pub open: bool,
    /// The session whose words the open reply holds: a restored reply keeps the lineage of the one the false cancel discarded.
    pub lineage: u64,
    /// The end word was heard on the device and the reply is being checked.
    pub verifying: bool,
    /// The open reply was brought back after a false cancel word.
    pub restored: bool,
    /// The newest lineage sent (0: none).
    pub sent_hi: u64,
    /// A reply was discarded by a cancel word and may come back: its lineage and the session count then.
    pub cancelled: bool,
    pub cancelled_lineage: u64,
    pub cancelled_at: u64,
}

impl Ledger {
    pub fn new() -> (r: Ledger)
        ensures inv(r), !r.open,
    {
        Ledger { n: 0, open: false, lineage: 0, verifying: false, restored: false, sent_hi: 0, cancelled: false, cancelled_lineage: 0, cancelled_at: 0 }
    }
}

/// What every reachable ledger satisfies: an open reply's words (and a cancelled one's) have not been sent; nothing newer than the sessions opened was sent.
pub open spec fn inv(l: Ledger) -> bool {
    &&& l.sent_hi <= l.n
    &&& l.open ==> l.sent_hi < l.lineage && l.lineage <= l.n
    &&& l.cancelled ==> l.sent_hi < l.cancelled_lineage && l.cancelled_lineage <= l.cancelled_at && l.cancelled_at <= l.n
    &&& !l.open ==> !l.verifying && !l.restored
    &&& l.open ==> !l.cancelled
}

/// The ending `why` may send the open reply: the end word in a transcript, the end word heard on the device once checked, the timer (not for a restored reply).
pub open spec fn may_end(l: Ledger, why: Why) -> bool {
    match why {
        Why::EndWord => true,
        Why::EndHeard | Why::ControlAfterEnd => l.verifying,
        Why::Timer => !l.verifying,
    }
}

fn closed(l: Ledger) -> (r: Ledger)
    ensures r == (Ledger { open: false, verifying: false, restored: false, cancelled: false, ..l }),
{
    Ledger { open: false, verifying: false, restored: false, cancelled: false, ..l }
}

pub fn step(l: Ledger, e: Ev) -> (r: (Ledger, Verdict))
    requires inv(l),
    ensures
        inv(r.0),
        // R1: a send takes an open reply whose words were never sent, closes it, and marks its lineage sent; every later reply has a newer lineage
        r.1 == Verdict::Send ==> l.open && l.sent_hi < l.lineage && !r.0.open && r.0.sent_hi == l.lineage,
        r.0.sent_hi >= l.sent_hi,
        r.0.open && r.1 != Verdict::None ==> r.0.lineage > r.0.sent_hi,
        r.1 != Verdict::Send ==> r.0.sent_hi == l.sent_hi,
        // R2: only the end word or the timer sends, never an empty reply or one with the cancel word; the timer never sends a restored reply
        (r.1 == Verdict::Send) ==> (e matches Ev::Finish(why, t) && may_end(l, why) && !t.empty && !t.cancel_word && !(why == Why::Timer && l.restored)),
        // R3: dictated words are never dropped: words said anew in an open reply that ends by the end word or the timer are sent, or kept as a draft
        (e matches Ev::Finish(why, t) && l.open && may_end(l, why) && !t.empty && !t.cancel_word && t.new_speech) ==> (r.1 == Verdict::Send || r.1 == Verdict::Keep),
        //     a reply is discarded only by a cancel or when nothing in it can be sent; a duplicate is a replay, never new speech
        r.1 == Verdict::Discard ==> (e == Ev::Cancel && l.open) || (e matches Ev::Finish(_, t) && (t.empty || t.cancel_word)),
        r.1 == Verdict::Duplicate ==> (e matches Ev::Finish(_, t) && t.same_as_last && !t.new_speech),
        //     the reply's words stay with it while it is open: only an end (`Finish`), a cancel or a close closes it, and nothing else changes whose words it holds
        l.open && r.1 == Verdict::None && e != Ev::Close ==> r.0.open && r.0.lineage == l.lineage && r.0.restored == l.restored,
        // R4: a false cancel word brings back the very reply it discarded, as long as no session opened since
        (e == Ev::Undo && l.cancelled && l.cancelled_at == l.n && !l.open && l.n < u64::MAX) ==> r.0.open && r.0.lineage == l.cancelled_lineage && r.0.restored && r.1 == Verdict::Opened,
        // a cancelled reply comes back only through `Undo`
        r.0.open && !l.open ==> (e == Ev::Open && r.0.lineage == r.0.n) || (e == Ev::Undo && r.0.lineage == l.cancelled_lineage),
{
    match e {
        Ev::Open => {
            if l.n == u64::MAX { (l, Verdict::None) }
            else {
                let n = l.n + 1;
                (Ledger { n, open: true, lineage: n, verifying: false, restored: false, sent_hi: l.sent_hi, cancelled: false, cancelled_lineage: 0, cancelled_at: 0 }, Verdict::Opened)
            }
        }
        Ev::EndHeard => if l.open { (Ledger { verifying: true, ..l }, Verdict::None) } else { (l, Verdict::None) },
        Ev::Reopen => if l.open { (Ledger { verifying: false, ..l }, Verdict::None) } else { (l, Verdict::None) },
        Ev::Cancel => {
            if l.open { (Ledger { cancelled: true, cancelled_lineage: l.lineage, cancelled_at: l.n, ..closed(l) }, Verdict::Discard) }
            else { (l, Verdict::None) }
        }
        Ev::Undo => {
            if !l.open && l.cancelled && l.cancelled_at == l.n && l.n < u64::MAX {
                let n = l.n + 1;
                (Ledger { n, open: true, lineage: l.cancelled_lineage, verifying: false, restored: true, sent_hi: l.sent_hi, cancelled: false, cancelled_lineage: 0, cancelled_at: 0 }, Verdict::Opened)
            } else { (l, Verdict::None) }
        }
        Ev::Close => if l.open { (closed(l), Verdict::None) } else { (l, Verdict::None) },
        Ev::Finish(why, t) => {
            let may = match why { Why::EndWord => true, Why::EndHeard | Why::ControlAfterEnd => l.verifying, Why::Timer => !l.verifying };
            if !l.open || !may { (l, Verdict::None) }
            else if t.empty || t.cancel_word { (closed(l), Verdict::Discard) }
            else if (why matches Why::Timer) && l.restored { (closed(l), Verdict::Keep) }
            else if t.same_as_last && !t.new_speech { (closed(l), Verdict::Duplicate) }
            else { (Ledger { sent_hi: l.lineage, ..closed(l) }, Verdict::Send) }
        }
    }
}

} // verus!

#[cfg(not(verus_keep_ghost))]
impl Default for Ledger { fn default() -> Self { Ledger::new() } }
