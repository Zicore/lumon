//! Measure ETW capture rates and overhead for short-lived processes (ADR 0001).
//!
//! Run the full suite with `spike-etw run --suite full --out <file>`. Each scenario
//! runs the consumer in a separate process to isolate its CPU use from the load generator.

#[cfg(windows)]
mod bench;
#[cfg(windows)]
mod collector;
#[cfg(windows)]
mod ferris;
#[cfg(windows)]
mod hog;
#[cfg(windows)]
mod monitor;
#[cfg(windows)]
mod orchestrate;
#[cfg(windows)]
mod own;
#[cfg(windows)]
mod storm;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    orchestrate::main()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This benchmark runs only on Windows");
}
