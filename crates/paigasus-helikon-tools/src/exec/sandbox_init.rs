//! The entry function for the sandbox init, on every OS.

/// The first argument that makes the host binary run as the sandbox init.
pub const SANDBOX_INIT_ARG: &str = "__helikon-sandbox-init";

/// Run the sandbox init if this process was started for it.
///
/// The namespace mode of the OS sandbox starts the host binary again with
/// [`SANDBOX_INIT_ARG`] as the first argument. Call this function first in `main`. If the
/// argument is there, the function sets up the sandbox, runs the command and never returns.
/// Otherwise it returns at once.
///
/// `main` must be synchronous, and no thread may start before this call. `#[tokio::main]`
/// starts threads before the body of `main`, so do not use it. Build the runtime after this
/// call:
///
/// ```
/// fn main() -> std::io::Result<()> {
///     paigasus_helikon_tools::run_sandbox_init_if_requested();
///     let runtime = tokio::runtime::Runtime::new()?;
///     runtime.block_on(async { /* the host */ });
///     Ok(())
/// }
/// ```
///
/// Only Linux on x86_64 and aarch64 has the namespace mode. On every other target, the function
/// exits with code 125 if the argument is there.
pub fn run_sandbox_init_if_requested() {
    if std::env::args_os()
        .nth(1)
        .is_none_or(|arg| arg != SANDBOX_INIT_ARG)
    {
        return;
    }
    #[cfg(all(
        feature = "os-sandbox",
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    super::ns::init::main();
    #[cfg(not(all(
        feature = "os-sandbox",
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )))]
    {
        use std::io::Write;
        // `eprintln!` panics when stderr is closed.
        let _ = writeln!(
            std::io::stderr(),
            "helikon sandbox init: this target has no namespace sandbox"
        );
        std::process::exit(125);
    }
}
