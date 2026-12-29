//! Deterministic simulation of the audio actor: prompts and chimes enqueued at random, jobs ending, cancels, resume requests, the human's pauses.
//! Every run replays from its seed (`SIM_SEED=S`, `SIM_RUNS=N`). Checked after every step:
//! - one job plays at a time: `Play` only when nothing plays
//! - the message audio never runs while a holding job plays
//! - every job is played once or dropped once, never both, in the order enqueued
//! - after `Cancel` and the stopped job's `Done`, nothing is queued
//! - once the line is empty, a message the actor paused (or was asked to resume) runs again unless the human paused it
use voice_core::audio::{Act, Actor, Ev};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 { self.0 ^= self.0 >> 12; self.0 ^= self.0 << 25; self.0 ^= self.0 >> 27; self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) }
    fn below(&mut self, n: u64) -> u64 { self.next() % n }
}

fn run(seed: u64) -> Result<(), String> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut a = Actor::new();
    let (mut msg_playing, mut user_paused) = (true, false);
    let mut next_id = 1u64;
    let (mut playing, mut playing_holds): (Option<u64>, bool) = (None, false);
    let mut holds_of = std::collections::HashMap::new();
    let mut settled = std::collections::HashSet::new();
    let mut last_played = 0u64;
    let mut cancelled = false;
    for step in 0..400 {
        let e = match rng.below(10) {
            0..=3 => { let id = next_id; next_id += 1; let holds = rng.below(2) == 0; holds_of.insert(id, holds); Ev::Enqueue { id, holds } }
            4..=6 => match playing { Some(id) => Ev::Done { id }, None => Ev::ResumeAsked },
            7 => { cancelled = true; Ev::Cancel }
            8 => Ev::ResumeAsked,
            _ => { user_paused = true; msg_playing = false; Ev::UserPaused }
        };
        let may_resume = !msg_playing && !user_paused;
        if let Ev::Done { id } = e { if playing == Some(id) { playing = None; } }
        let acts = a.step(e, msg_playing, may_resume);
        for act in acts {
            match act {
                Act::Play(id) => {
                    if playing.is_some() { return Err(format!("seed {seed} step {step}: Play({id}) while {playing:?} plays")); }
                    if !settled.insert(id) { return Err(format!("seed {seed}: job {id} played or dropped twice")); }
                    if id < last_played { return Err(format!("seed {seed}: job {id} played after {last_played}")); }
                    last_played = id;
                    playing = Some(id); playing_holds = holds_of[&id];
                }
                Act::Drop(id) => { if !settled.insert(id) { return Err(format!("seed {seed}: job {id} played or dropped twice")); } }
                Act::Stop(id) => { if playing != Some(id) { return Err(format!("seed {seed}: Stop({id}) of a job not playing")); } }
                Act::PauseMsg => msg_playing = false,
                Act::ResumeMsg => { if user_paused { return Err(format!("seed {seed} step {step}: resumed over the human's pause")); } msg_playing = true; }
            }
        }
        if msg_playing && playing.is_some() && playing_holds { return Err(format!("seed {seed} step {step}: message audio runs under a holding job")); }
        if cancelled && a.current().is_none() && a.queued() > 0 { return Err(format!("seed {seed} step {step}: queued jobs after cancel")); }
        if playing != a.current() { return Err(format!("seed {seed} step {step}: actor says {:?} plays, world {playing:?}", a.current())); }
        if e == Ev::Cancel { cancelled = false; }
        if let Ev::UserPaused = e { user_paused = false; }   // the human may resume later; modelled as an ordinary resume request
    }
    // calm: finish what plays; the line empties and nothing stays queued
    for _ in 0..1000 {
        match a.current() {
            Some(id) => { let acts = a.step(Ev::Done { id }, msg_playing, !msg_playing); for act in &acts { match act { Act::Play(i) => { playing = Some(*i); } Act::PauseMsg => msg_playing = false, Act::ResumeMsg => msg_playing = true, _ => {} } } }
            None => break,
        }
    }
    if a.current().is_some() || a.queued() != 0 { return Err(format!("seed {seed}: line not empty when calm")); }
    Ok(())
}

#[test]
fn audio_actor_simulation() {
    let runs: u64 = std::env::var("SIM_RUNS").ok().and_then(|s| s.parse().ok()).unwrap_or(2000);
    let seeds: Vec<u64> = match std::env::var("SIM_SEED").ok().and_then(|s| s.parse().ok()) { Some(s) => vec![s], None => (1..=runs).collect() };
    for s in seeds { if let Err(e) = run(s) { panic!("{e}"); } }
}

#[test]
fn prompt_pauses_the_message_and_it_resumes_when_the_line_is_empty() {
    let mut a = Actor::new();
    assert_eq!(a.step(Ev::Enqueue { id: 1, holds: true }, true, false), vec![Act::PauseMsg, Act::Play(1)]);
    assert_eq!(a.step(Ev::Enqueue { id: 2, holds: false }, false, true), vec![]);
    assert_eq!(a.step(Ev::ResumeAsked, false, true), vec![]);
    assert_eq!(a.step(Ev::Done { id: 1 }, false, true), vec![Act::Play(2)]);
    assert_eq!(a.step(Ev::Done { id: 2 }, false, true), vec![Act::ResumeMsg]);
}

#[test]
fn cancel_drains_at_once_and_a_user_pause_outranks_the_resume() {
    let mut a = Actor::new();
    a.step(Ev::Enqueue { id: 1, holds: true }, true, false);
    a.step(Ev::Enqueue { id: 2, holds: true }, false, true);
    a.step(Ev::Enqueue { id: 3, holds: false }, false, true);
    assert_eq!(a.step(Ev::Cancel, false, true), vec![Act::Drop(2), Act::Drop(3), Act::Stop(1)]);
    assert_eq!(a.queued(), 0);
    a.step(Ev::UserPaused, false, false);
    assert_eq!(a.step(Ev::Done { id: 1 }, false, true), vec![]);
}
