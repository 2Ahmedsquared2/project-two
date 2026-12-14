//! Percentiles with a sample floor: under [`FLOOR`] there are none to print.

use std::fmt;

/// Fewest blocks a percentile is reported from (docs/bench/METHOD.md, B1).
pub const FLOOR: usize = 200;

/// Integer nearest-rank percentile of sorted `v`, `per_mille` in 1..=1000.
#[must_use]
pub fn percentile(sorted: &[u64], per_mille: u64) -> Option<u64> {
    let n = u64::try_from(sorted.len()).ok()?;
    let rank = (per_mille * n).div_ceil(1000).max(1);
    sorted.get(usize::try_from(rank - 1).ok()?).copied()
}

/// One column's numbers, ns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    /// Median.
    pub p50: u64,
    /// p90.
    pub p90: u64,
    /// p99.
    pub p99: u64,
    /// Worst.
    pub max: u64,
    /// Integer mean (never the headline).
    pub mean: u64,
}

impl Stats {
    /// `None` when `blocks`, the number of different blocks behind `v`, is
    /// under [`FLOOR`]: running 20 blocks ten times is not 200 samples.
    #[must_use]
    pub fn of(mut v: Vec<u64>, blocks: usize) -> Option<Self> {
        if blocks < FLOOR {
            return None;
        }
        v.sort_unstable();
        let sum: u128 = v.iter().map(|&x| u128::from(x)).sum();
        Some(Self {
            p50: percentile(&v, 500)?,
            p90: percentile(&v, 900)?,
            p99: percentile(&v, 990)?,
            max: v.last().copied()?,
            mean: u64::try_from(sum / u128::try_from(v.len()).ok()?).ok()?,
        })
    }
}

impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "median {} p90 {} p99 {} max {} mean {}",
            self.p50, self.p90, self.p99, self.max, self.mean
        )
    }
}

/// What every report prints instead of percentiles.
#[must_use]
pub fn not_measured(blocks: usize) -> String {
    format!("not measured ({blocks} blocks, fewer than {FLOOR})")
}
