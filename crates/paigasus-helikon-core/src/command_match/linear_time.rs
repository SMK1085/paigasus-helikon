//! The check that the work for a long line stays linear.

use std::time::{Duration, Instant};

/// The long line is this number of times longer than the short line.
const GROWTH: usize = 16;
/// The check reads the short line [`GROWTH`] times. So linear work needs about
/// the same time for the two, and quadratic work needs up to [`GROWTH`] times
/// more for the long line.
const LIMIT: u32 = 3;
/// Other programs can stop the process for some time. So the check uses the best
/// time of a few runs. Linear work usually needs one run.
const RUNS: usize = 15;

/// Fail when the time of `run` for a line grows faster than the line. `lines`
/// gives the lines for a number of repeats.
///
/// The check compares two times of the same host, so a slow host does not
/// change the result. A limit in seconds would do that. The two times are about
/// equal, so a host with much other work slows them in the same way.
pub(super) fn assert_linear<T>(
    repeats: usize,
    lines: impl Fn(usize) -> Vec<String>,
    run: impl Fn(&str) -> T,
) {
    let time = |line: &str, times: usize| {
        let start = Instant::now();
        for _ in 0..times {
            std::hint::black_box(run(line));
        }
        start.elapsed()
    };
    for (short, long) in lines(repeats / GROWTH).iter().zip(&lines(repeats)) {
        let (mut many_short, mut one_long) = (Duration::MAX, Duration::MAX);
        let is_linear = (0..RUNS).any(|_| {
            many_short = many_short.min(time(short, GROWTH));
            one_long = one_long.min(time(long, 1));
            one_long < many_short * LIMIT
        });
        assert!(
            is_linear,
            "not linear: {many_short:?} for {GROWTH} lines of {} bytes, but {one_long:?} for {} bytes: {:?}",
            short.len(),
            long.len(),
            long.chars().take(40).collect::<String>()
        );
    }
}
