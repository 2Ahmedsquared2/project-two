//! The memory of a streamed replay does not grow with the number of blocks.
//! A counting allocator reads the peak of live bytes during a run. This file
//! holds one test so no other test's allocations are counted.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use p2_node::engines::NullEngine;
use p2_node::replay::{load_native_diffs, Replay, ReplayBlock};
use p2_node::source::Files;
use p2_node::timing::{run_passes_from, TimingConfig};

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator and only counts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let now = LIVE.fetch_add(l.size(), Relaxed) + l.size();
            PEAK.fetch_max(now, Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        LIVE.fetch_sub(l.size(), Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            let now = if new >= l.size() {
                LIVE.fetch_add(new - l.size(), Relaxed) + (new - l.size())
            } else {
                LIVE.fetch_sub(l.size() - new, Relaxed) - (l.size() - new)
            };
            PEAK.fetch_max(now, Relaxed);
        }
        q
    }
}

#[global_allocator]
static A: Counting = Counting;

/// Peak live bytes above the level at the start of `f`.
fn peak_of<T>(f: impl FnOnce() -> T) -> (usize, T) {
    let base = LIVE.load(Relaxed);
    PEAK.store(base, Relaxed);
    let r = f();
    (PEAK.load(Relaxed).saturating_sub(base), r)
}

fn write(name: &str, n: u64, actions: u64) -> (String, String) {
    let (b, d) = p2_node::gen::generate(n, actions, 3);
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    let (bp, dp) = (
        dir.join(format!("p2n-mem-{name}-{pid}.b")),
        dir.join(format!("p2n-mem-{name}-{pid}.d")),
    );
    std::fs::write(&bp, b).unwrap();
    std::fs::write(&dp, d).unwrap();
    (bp.to_str().unwrap().to_owned(), dp.to_str().unwrap().to_owned())
}

fn in_memory_run(bp: &str, dp: &str) {
    let lines: Vec<String> = std::fs::read_to_string(bp)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let diffs = load_native_diffs(std::io::BufReader::new(std::fs::File::open(dp).unwrap()))
        .unwrap();
    let blocks: Vec<ReplayBlock> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let h = 1 + u64::try_from(i).unwrap();
            ReplayBlock::new(h, hl_block::decode_block(l).unwrap(), diffs.get(&h).cloned())
                .unwrap()
        })
        .collect();
    let r = Replay::run(&mut NullEngine, &blocks, 0).unwrap();
    assert_eq!(r.blocks, u64::try_from(blocks.len()).unwrap());
}

fn streamed_run(bp: &str, dp: &str) -> (Replay, usize) {
    let files = Files::scan(bp, dp, 0, false).unwrap();
    let r = Replay::run_from(&mut NullEngine, &files, 0).unwrap();
    (r, files.ids().len())
}

#[test]
fn peak_memory_does_not_grow_with_the_number_of_blocks() {
    let (small, large) = (200u64, 2000u64);
    let extra = usize::try_from(large - small).unwrap();
    let (sb, sd) = write("small", small, 20);
    let (lb, ld) = write("large", large, 20);

    // The probe sees the problem: the in-memory run grows with every block.
    let (m_small, ()) = peak_of(|| in_memory_run(&sb, &sd));
    let (m_large, ()) = peak_of(|| in_memory_run(&lb, &ld));
    let per_block = (m_large - m_small) / extra;
    assert!(per_block > 8_000, "in-memory run: {per_block} B per block");

    // The streamed run does not.
    let (s_small, (r, n)) = peak_of(|| streamed_run(&sb, &sd));
    assert_eq!((r.blocks, n), (small, 200));
    let (s_large, (r, n)) = peak_of(|| streamed_run(&lb, &ld));
    assert_eq!((r.blocks, n), (large, 2000));
    let growth = s_large.saturating_sub(s_small) / extra;
    assert!(
        growth < 200,
        "streamed run: {growth} B per block (peak {s_small} -> {s_large})"
    );

    // Timed passes keep one small fixed-size row per block and pass, not blocks.
    let cfg = TimingConfig {
        passes: 5,
        prewarm_passes: 0,
        window_blocks: 2,
    };
    let timed = |bp: &str, dp: &str| {
        let files = Files::scan(bp, dp, 0, false).unwrap();
        run_passes_from(&mut || NullEngine, &files, 0, &cfg).unwrap();
    };
    let (t_small, ()) = peak_of(|| timed(&sb, &sd));
    let (t_large, ()) = peak_of(|| timed(&lb, &ld));
    let growth = t_large.saturating_sub(t_small) / extra;
    assert!(
        growth < 1_000,
        "timed passes: {growth} B per block (peak {t_small} -> {t_large})"
    );
}
