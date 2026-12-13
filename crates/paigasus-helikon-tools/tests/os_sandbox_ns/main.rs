//! Harness-free runner for the Linux namespace sandbox tests (SMA-920).
//!
//! The test binary is its own helper. Some tests start `current_exe()` with a special first
//! argument. That dispatch must run before anything else, so this target has no libtest.

#[cfg(not(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn main() {
    println!("SKIP: os_sandbox_ns is Linux-only");
}

#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod d4;

#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod runner {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::path::PathBuf;

    /// The shared state of every test.
    pub struct Ctx {
        /// The test root filesystem, from `HELIKON_TEST_ROOTFS`.
        #[allow(dead_code)]
        pub rootfs: Option<PathBuf>,
        /// `true` when `HELIKON_REQUIRE_NAMESPACES` is `1`. A skip then becomes a failure.
        pub require: bool,
        /// A current-thread runtime. It is built after the dispatch.
        #[allow(dead_code)]
        pub rt: tokio::runtime::Runtime,
    }

    /// The result of a test that did not panic.
    pub enum Outcome {
        /// The test passed.
        Pass,
        /// The test did not run, for the given reason.
        Skip(String),
    }

    /// Skip, unless the run requires namespaces. Then panic with the reason.
    pub fn skip_or_fail(ctx: &Ctx, reason: &str) -> Outcome {
        if ctx.require {
            panic!("{reason} (HELIKON_REQUIRE_NAMESPACES=1)");
        }
        Outcome::Skip(reason.to_string())
    }

    /// The type of a test function. A test panics to fail.
    pub type TestFn = fn(&Ctx) -> Outcome;

    /// Every test. Later tasks add rows here.
    pub const TESTS: &[(&str, TestFn)] = &[("d4_init_order", crate::d4::d4_init_order)];

    /// Find the filter in the arguments. Ignore flags, and ignore `--skip` with its value.
    pub fn parse_filter(args: &[String]) -> Option<String> {
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if a == "--skip" {
                it.next();
            } else if a.starts_with('-') {
                continue;
            } else {
                return Some(a.clone());
            }
        }
        None
    }

    pub fn run_all(filter: Option<String>) -> i32 {
        let rootfs = std::env::var_os("HELIKON_TEST_ROOTFS").map(PathBuf::from);
        let require = std::env::var("HELIKON_REQUIRE_NAMESPACES").is_ok_and(|v| v == "1");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build the tokio runtime");
        let ctx = Ctx {
            rootfs,
            require,
            rt,
        };
        let mut matched = 0;
        let mut failed = 0;
        for (name, test) in TESTS {
            if filter.as_deref().is_some_and(|f| !name.contains(f)) {
                continue;
            }
            matched += 1;
            match catch_unwind(AssertUnwindSafe(|| test(&ctx))) {
                Ok(Outcome::Pass) => println!("test {name} ... ok"),
                Ok(Outcome::Skip(reason)) => println!("test {name} ... SKIP: {reason}"),
                Err(_) => {
                    println!("test {name} ... FAILED");
                    failed += 1;
                }
            }
        }
        if matched == 0 {
            println!("0 tests matched");
        }
        i32::from(failed > 0)
    }
}

#[cfg(all(
    feature = "os-sandbox",
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The dispatch comes first. A child must not build a runtime or read the environment.
    if args.first().map(String::as_str) == Some("__d4") {
        let order = args.get(1).map(String::as_str).unwrap_or("");
        std::process::exit(d4::child(order));
    }
    std::process::exit(runner::run_all(runner::parse_filter(&args)));
}
