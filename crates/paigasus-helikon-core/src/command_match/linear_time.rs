//! The check that the work for a long line stays linear.

use std::time::{Duration, Instant};

/// The large line is this number of times longer than the small line.
const GROWTH: usize = 8;
/// Linear work needs about [`GROWTH`] times the time of the small line, and
/// quadratic work needs about 64 times that time. The limit is between them.
const LIMIT: u32 = 20;
/// Another program can stop the process for some time. So the check uses the
/// best time of a few runs.
const RUNS: usize = 5;

/// Fail when the time of `run` for a line grows faster than the line. `lines`
/// gives the lines for a number of repeats.
///
/// The check compares two times of the same host, so a slow host does not
/// change the result. A limit in seconds would do that.
pub(super) fn assert_linear<T>(
    repeats: usize,
    lines: impl Fn(usize) -> Vec<String>,
    run: impl Fn(&str) -> T,
) {
    let time = |line: &str| {
        let start = Instant::now();
        let result = run(line);
        let time = start.elapsed();
        drop(result);
        time
    };
    for (short, long) in lines(repeats / GROWTH).iter().zip(&lines(repeats)) {
        let (mut small, mut large) = (Duration::MAX, Duration::MAX);
        let is_linear = (0..RUNS).any(|_| {
            small = small.min(time(short));
            large = large.min(time(long));
            large < small * LIMIT
        });
        assert!(
            is_linear,
            "not linear: {small:?} for {} bytes, but {large:?} for {} bytes: {:?}",
            short.len(),
            long.len(),
            long.chars().take(40).collect::<String>()
        );
    }
}
