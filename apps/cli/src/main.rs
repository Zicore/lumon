//! The `mon` command-line interface.

#[cfg(windows)]
mod commands;

use std::env;
use std::process::ExitCode;

const USAGE: &str = "\
Usage:
  mon why [--since <duration>] [--json]   Current diagnosis, optionally from the recording
  mon tree [--all]                        Process tree by application
  mon incidents [--since <duration>]      Incidents from the recording
  mon record                              Record in the foreground, Ctrl+C stops
  mon doctor                              Check what works on this machine
  mon --version

Durations such as 90s, 10m or 2h.";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    match args.as_slice() {
        ["--version"] => {
            println!("mon {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        #[cfg(windows)]
        ["why", rest @ ..] => commands::report(commands::why(rest)),
        #[cfg(windows)]
        ["tree", rest @ ..] => commands::report(commands::tree(rest)),
        #[cfg(windows)]
        ["incidents", rest @ ..] => commands::report(commands::incidents(rest)),
        #[cfg(windows)]
        ["record"] => commands::report(commands::record()),
        #[cfg(windows)]
        ["doctor"] => commands::report(commands::doctor()),
        #[cfg(windows)]
        ["capture", rest @ ..] => commands::report(commands::capture(rest)),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
