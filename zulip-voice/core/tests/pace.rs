//! Traces of web `player.mjs` `ensureBundle` (BATCH_CHUNKS 12/20, BATCH_CHARS 900/1800), `pause` (HEARD_FRACTION 0.8) and `doStart` (RESUME_BACKUP_MS 2000), and of nvim `get_bundle` (SPEECH_BATCH 6, LOCAL_BATCH 3),, now one rule.
use voice_core::pace::*;

fn batch(lens: &[u32], mode: u32) -> usize { let (c, ch) = batch_params(mode); batch_len(lens, c, ch) }

#[test]
fn batches() {
    assert_eq!(batch(&[100; 30], 0), 9, "900 chars: nine chunks of 100");
    assert_eq!(batch(&[10; 30], 0), 12, "12 chunks");
    assert_eq!(batch(&[10; 30], 1), 20, "tight budget: 20 chunks");
    assert_eq!(batch(&[100; 30], 1), 18, "tight budget: 1800 chars");
    assert_eq!(batch(&[5000, 10], 0), 1, "a chunk longer than the cap goes alone");
    assert_eq!(batch(&[10; 30], 2), 3, "local speech");
    assert_eq!(batch(&[10; 30], 3), 1, "local speech, the chunk played at once");
    assert_eq!(batch(&[], 0), 0);
}

#[test]
fn heard_and_resume() {
    assert!(!heard_done(1700, 1000, 2000), "70% is not most");
    assert!(heard_done(1800, 1000, 2000));
    assert!(!heard_done(1975, 1000, 2000), "within 25 ms of the end the audio clock plays on");
    assert!(!heard_done(2100, 1000, 2000));
    assert_eq!(resume_seek(500, 5000, 9000), 3000, "a little before the pause");
    assert_eq!(resume_seek(4000, 5000, 9000), 4000, "never earlier than asked");
    assert_eq!(resume_seek(500, 1500, 9000), 500);
    assert_eq!(resume_seek(500, 20000, 9000), 500, "paused beyond this chunk: no backup");
}

// ---- how a shell gets audio for a chunk (all of it in the core): web `player.mjs` bundleOf/ensureBundle/prefetch/warmNext/load,
// nvim `player.lua` get_bundle/load/start_process, now one rule each ----

/// Cold start: the chunk the human waits for goes alone, the rest right behind (web, so playback starts soon); nvim had its own mode 3 (local only, nothing behind) and sent the whole service batch at once.
#[test]
fn cold_start_splits_the_first_chunk_off() {
    assert_eq!(first_request(12, true, false), 1, "nothing playing: the waited-for chunk alone");
    assert_eq!(first_request(12, false, false), 12, "playing: one request");
    assert_eq!(first_request(1, true, false), 1);
    assert_eq!(first_request(11, false, true), 1, "the second chunk of a message alone: the short first one is soon over");
    assert_eq!(first_request(0, true, false), 0);
    assert_eq!(batch(&[10; 30], 2), 3, "local speech: one rule for both shells, then split like the service");
}

fn seen(svc: bool, svc_loaded: bool, local: bool, local_loaded: bool, engine: bool, flying: bool) -> Seen {
    Seen { service_fits: svc, service_loaded: svc_loaded, local_fits: local, local_loaded, local_engine: engine, in_flight: flying }
}

/// Which audio a chunk plays from: web bundleOf (a loaded on-demand bundle over an unloaded service one; text must match) and nvim get_bundle (service skipped with local speech).
#[test]
fn source_of_a_chunk() {
    use Source::*;
    assert_eq!(source(seen(true, false, false, false, false, false)), Service);
    assert_eq!(source(seen(true, false, true, true, false, false)), Local, "the loaded bundle keeps the chunk");
    assert_eq!(source(seen(true, true, true, true, false, false)), Service, "both loaded: the service's");
    assert_eq!(source(seen(false, false, true, false, false, false)), Local, "the service's text no longer matches: the on-demand one (web returned nothing)");
    assert_eq!(source(seen(true, false, false, false, true, false)), Request, "local speech: downloading the service's audio is the latency it avoids");
    assert_eq!(source(seen(true, true, false, false, true, false)), Service, "local speech, but the service's audio is already here");
    assert_eq!(source(seen(false, false, false, false, false, true)), Join, "a batch in flight covers it: no request of its own");
    assert_eq!(source(seen(false, false, false, false, false, false)), Request);
}

/// What is loaded ahead while a chunk plays: the next `WARM_AHEAD` distinct bundles that exist (web warmNext; nvim only the next one).
#[test]
fn warm_ahead() {
    assert_eq!(warm_targets(&[5, 5, 6, 6, 0, 7, 8, 9, 10]), vec![2, 5, 6], "distinct, not the playing one, none without a bundle, at most WARM_AHEAD");
    assert_eq!(warm_targets(&[5, 5]), Vec::<usize>::new());
    assert_eq!(warm_targets(&[]), Vec::<usize>::new());
    assert_eq!(warm_targets(&[0, 3, 3]), vec![1]);
}

/// One load timeout for both shells (web 15 s for the element only, nvim 30 s for the whole load); the core's stall stays the backstop above it.
#[test]
fn load_timeout() {
    assert_eq!(LOAD_TIMEOUT_MS, 30_000);
    assert!(LOAD_TIMEOUT_MS < voice_core::play::LOAD_STALL_MS, "a shell's timeout answers before the core's stall");
}

/// What is asked for ahead while a chunk plays: the first `AHEAD` chunks outside the playing bundle, so the chunk after a 12-chunk bundle is asked for when the
/// bundle starts, not 2 chunks before its end (review of ea7a9ad: nvim asked only chunks inside the playing bundle, once per bundle, and lost its old "first chunk after the bundle").
#[test]
fn ask_ahead() {
    let mut keys = vec![1u64; 12];
    keys.extend([0; 8]);
    assert_eq!(ahead_targets(&keys), vec![12, 13], "a 12-chunk bundle: the two chunks after it");
    assert_eq!(ahead_targets(&[0, 0, 0, 0]), vec![1, 2], "no bundle: the next two");
    assert_eq!(ahead_targets(&[1, 1, 2, 2, 0]), vec![2, 3]);
    assert_eq!(ahead_targets(&[1, 1]), Vec::<usize>::new());
}

/// An element load after a late render still gets a floor (review: a 29.5 s render left it 500 ms, it failed, and the good clip was dropped and asked again).
#[test]
fn audio_load_floor() {
    assert_eq!(audio_load_budget(500), MIN_AUDIO_LOAD_MS);
    assert_eq!(audio_load_budget(0), MIN_AUDIO_LOAD_MS);
    assert_eq!(audio_load_budget(20_000), 20_000);
    assert!(MIN_AUDIO_LOAD_MS >= 5_000);
}

#[test]
fn boundary_reported_early_and_contiguity() {
    assert_eq!(boundary(974, 1000, Some(1000)), Boundary::NotYet);
    assert_eq!(boundary(975, 1000, Some(1000)), Boundary::Contiguous);
    assert_eq!(boundary(990, 1000, Some(1060)), Boundary::Contiguous);
    assert_eq!(boundary(990, 1000, Some(1061)), Boundary::Gap, "a gap in the audio: the core pauses");
    assert_eq!(boundary(990, 1000, None), Boundary::Gap, "the next chunk is in other audio");
}

#[test]
fn start_keeps_or_seeks() {
    assert!(keep_position(900, 1000, 2000), "just before the asked start: plays on");
    assert!(!keep_position(879, 1000, 2000));
    assert!(!keep_position(1976, 1000, 2000), "at the chunk's end: start it anew");
    assert!(!must_seek(1000, 1120) && must_seek(1000, 1121));
}

#[test]
fn warming_yields() {
    assert_eq!(warm_wait(Busy::default()), 0);
    for b in [Busy { on_demand: true, ..Default::default() }, Busy { making_prompt: true, ..Default::default() }, Busy { prompt_playing: true, ..Default::default() }, Busy { offline: true, ..Default::default() }] {
        assert_eq!(warm_wait(b), WARM_YIELD_MS);
    }
}
