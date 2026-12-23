//! The check that the work for a long line stays linear.

use std::time::{Duration, Instant};

/// The long line is this number of times longer than the short line.
const GROWTH: usize = 16;
/// The check reads the short line [`GROWTH`] times. So linear work needs about
/// the same time for the two, and quadratic work needs up to [`GROWTH`] times
/// more for the long line.
const LIMIT: u32 = 3;
/// Other programs can stop the process for some time. So the check uses the best
/// time of up to this number of runs. The check stops at the first good run, so
/// linear work usually needs one run.
///
/// A CPU quota, for example in a container, stops the process in each period.
/// This can stop each long measurement and not the short one. So the number is
/// high: then one long measurement can be without a stop.
const MAX_RUNS: usize = 150;
/// The check does at least this number of runs.
const MIN_RUNS: usize = 15;
/// After this time, the check does no run more than [`MIN_RUNS`]. Thus work
/// that is not linear fails in a short time.
const MAX_TIME: Duration = Duration::from_secs(20);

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
        let start = Instant::now();
        let is_linear = (1..=MAX_RUNS)
            .take_while(|&run| run <= MIN_RUNS || start.elapsed() < MAX_TIME)
            .any(|_| {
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
