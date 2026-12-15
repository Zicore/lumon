//! Acceptance tests for diagnosing workloads with known causes.
//!
//! Each workload limits its duration and size and cleans up after itself. The memory pressure test
//! in `spikes/etw` requires supervision and runs separately.

#[cfg(windows)]
mod scenarios;

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    {
        scenarios::main()
    }
    #[cfg(not(windows))]
    {
        eprintln!("The scenarios run on Windows only");
        std::process::ExitCode::SUCCESS
    }
}
