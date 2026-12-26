//! What writing down the title's list calls costs its recording threads ([`Front::put`]), a
//! measurement. Nothing translates the words here: they are given back after each frame.
//!
//! `cargo test --profile quick -p victory-gpu --lib -- --ignored --nocapture list_put_cost`
use super::*;
use std::hint::black_box;

/// A frame of the title's: lists, and calls in each.
const LISTS: usize = 228;
const CALLS: usize = 220;
const FRAMES: usize = 200;

#[test]
#[ignore = "a measurement"]
fn list_put_cost() {
    let mut front = Front::default();
    let view = [0x5au8; 16];
    let mut lists = Vec::with_capacity(LISTS);
    let mut frames = Vec::with_capacity(FRAMES);
    for _ in 0..FRAMES {
        let from = std::time::Instant::now();
        for _ in 0..LISTS {
            let recording = Arc::new(Recording::new(0, false));
            lists.push(recording.clone());
            front.recording = Some(recording);
            front.closed = false;
            front.submitted = true;
            for call in 0..CALLS {
                let call = black_box(call as u64);
                // Tables and constants most, draws, a pipeline, a vertex view.
                match call % 10 {
                    0..=3 => front.put(1, &[call, call << 5]),
                    4 | 5 => front.put(2, &[call, call, 0]),
                    6 => front.put(3, &[36, 1, 0, 0, 0]),
                    7 => front.put(4, &[call]),
                    8 => front.put_with(5, &[0, 1], &[black_box(&view)]),
                    _ => front.put(6, &[call]),
                }
            }
            front.close();
        }
        frames.push(from.elapsed());
        // Dropped, the recordings give their words back.
        held(&READY).entries.clear();
        lists.clear();
    }
    frames.sort();
    let calls = (LISTS * CALLS) as f64;
    let ns = |d: std::time::Duration| d.as_nanos() as f64 / calls;
    eprintln!(
        "{calls} calls in {LISTS} lists a frame: median {:.1} ns a call ({:.1} to {:.1}), {:.2} thread ms a frame",
        ns(frames[FRAMES / 2]),
        ns(frames[FRAMES / 10]),
        ns(frames[FRAMES * 9 / 10]),
        frames[FRAMES / 2].as_secs_f64() * 1e3
    );
}
