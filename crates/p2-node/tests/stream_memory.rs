//! The memory of a streamed replay does not grow with the number of blocks.
//! The probe is the number of streamed items (a raw line or its prepared block)
//! alive at once; the in-memory run keeps every block, the stream a few. The
//! workspace forbids `unsafe`, so there is no counting allocator here; the
//! peak resident memory of the real command is in the PR's table. This file
//! holds one test: the probe is a process-wide counter.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use p2_node::engines::NullEngine;
use p2_node::replay::Replay;
use p2_node::source::{alive_peak, reset_alive_peak, Files, Source};
use p2_node::timing::{run_passes_from, TimingConfig};

fn write(name: &str, n: u64) -> (String, String) {
    let (b, d) = p2_node::gen::generate(n, 20, 3);
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    let (bp, dp) = (
        dir.join(format!("p2n-mem-{name}-{pid}.b")),
        dir.join(format!("p2n-mem-{name}-{pid}.d")),
    );
    std::fs::write(&bp, b).unwrap();
    std::fs::write(&dp, d).unwrap();
    (
        bp.to_str().unwrap().to_owned(),
        dp.to_str().unwrap().to_owned(),
    )
}

/// The most items alive at once while `f` runs.
fn peak_items<T>(f: impl FnOnce() -> T) -> (usize, T) {
    reset_alive_peak();
    let r = f();
    (alive_peak(), r)
}

#[test]
fn items_alive_at_once_do_not_grow_with_the_number_of_blocks() {
    let (small, large) = (50u64, 1000u64);
    let (sb, sd) = write("small", small);
    let (lb, ld) = write("large", large);

    // The probe sees growth: holding every item, as the in-memory run did,
    // makes the peak the number of blocks.
    let files = Files::scan(&lb, &ld, 0, false).unwrap();
    let (held, kept) = peak_items(|| {
        files
            .open()
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
    });
    assert_eq!((held, kept.len()), (1000, 1000));
    drop(kept);

    // A plain streamed run holds one.
    for (bp, dp, n) in [(&sb, &sd, small), (&lb, &ld, large)] {
        let files = Files::scan(bp, dp, 0, false).unwrap();
        let (peak, r) = peak_items(|| Replay::run_from(&mut NullEngine, &files, 0).unwrap());
        assert_eq!(r.blocks, n);
        assert!(peak <= 2, "plain run, {n} blocks: {peak} items alive");
    }

    // Timed passes read one ahead: the block in the pass and the next one.
    let cfg = TimingConfig {
        passes: 5,
        prewarm_passes: 1,
        window_blocks: 2,
    };
    for (bp, dp, n) in [(&sb, &sd, small), (&lb, &ld, large)] {
        let files = Files::scan(bp, dp, 0, false).unwrap();
        let (peak, t) =
            peak_items(|| run_passes_from(&mut || NullEngine, &files, 0, &cfg).unwrap());
        assert_eq!(t.passes[0].rows.len(), usize::try_from(n).unwrap());
        assert!(peak <= 2, "timed passes, {n} blocks: {peak} items alive");
    }
}
