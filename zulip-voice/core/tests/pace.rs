//! Traces of web `player.mjs` `ensureBundle` (BATCH_CHUNKS 12/20, BATCH_CHARS 900/1800), `pause` (HEARD_FRACTION 0.8) and `doStart` (RESUME_BACKUP_MS 2000), and of nvim `get_bundle` (SPEECH_BATCH 6, LOCAL_BATCH 3), on 2026-12-10, now one rule.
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
