//! The three modes of voice control and the only moves between them.
//! 🧑 (Dec 2, via the coordinator) "exactly three modes: Standby, Input, Command. The only transitions are Standby→Input, Standby→Command, Input→Standby, Command→Standby." Reading is not a mode: it is state orthogonal to this one.
//! Verus proves that no move can take Input to Command or back: `voice.rs` changes its mode only through `step`.
use vstd::prelude::*;

verus! {

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode { Standby, Input, Command }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Move { OpenInput, OpenCommand, Close }

/// A step from `from` to `to` that changes the mode goes through Standby.
pub open spec fn legal(from: Mode, to: Mode) -> bool {
    from == to || from == Mode::Standby || to == Mode::Standby
}

/// Opening works only from Standby (the start word or the command word); closing goes back to Standby from anywhere; anything else changes nothing.
pub fn step(m: Mode, mv: Move) -> (r: Mode)
    ensures
        r == step_spec(m, mv),
        legal(m, r),
        m == Mode::Input ==> r != Mode::Command,
        m == Mode::Command ==> r != Mode::Input,
        mv == Move::Close ==> r == Mode::Standby,
        m == Mode::Standby && mv == Move::OpenInput ==> r == Mode::Input,
        m == Mode::Standby && mv == Move::OpenCommand ==> r == Mode::Command,
        m != Mode::Standby && mv != Move::Close ==> r == m,
{
    match (m, mv) {
        (_, Move::Close) => Mode::Standby,
        (Mode::Standby, Move::OpenInput) => Mode::Input,
        (Mode::Standby, Move::OpenCommand) => Mode::Command,
        _ => m,
    }
}

/// Idempotent: closing twice is closing once; opening again while open changes nothing.
proof fn idempotent(m: Mode, mv: Move)
    ensures
        step_spec(step_spec(m, mv), mv) == step_spec(m, mv),
{
}

/// Spec twin of `step`, which the proof above and `step` itself are held to.
pub open spec fn step_spec(m: Mode, mv: Move) -> Mode {
    match (m, mv) {
        (_, Move::Close) => Mode::Standby,
        (Mode::Standby, Move::OpenInput) => Mode::Input,
        (Mode::Standby, Move::OpenCommand) => Mode::Command,
        _ => m,
    }
}

/// Input and Command are never adjacent: a move from one to the other takes two steps through Standby.
proof fn no_direct_switch(m: Mode, mv: Move)
    ensures
        (m == Mode::Input ==> step_spec(m, mv) != Mode::Command),
        (m == Mode::Command ==> step_spec(m, mv) != Mode::Input),
{
}

} // verus!
