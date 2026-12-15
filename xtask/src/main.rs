//! Run `cargo xtask check` locally and in CI. Use `build` and `dist` for binaries and packages.

use std::env;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

mod build;
mod dist;

/// Find the workspace where `cargo xtask` is running. Cargo sets `CARGO_MANIFEST_DIR`
/// at launch. The compile-time path can point to another worktree when Cargo reuses
/// a binary from a shared target directory.
fn workspace() -> PathBuf {
    let manifest = env::var_os("CARGO_MANIFEST_DIR")
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from);
    manifest.parent().map(PathBuf::from).unwrap_or(manifest)
}

const CHECKS: &[(&str, &[&str])] = &[
    ("Formatting", &["fmt", "--all", "--", "--check"]),
    (
        "Clippy",
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
    ),
    ("Tests", &["test", "--workspace", "--locked"]),
];

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("build") {
        return match build::run(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Build failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if args.first().map(String::as_str) == Some("dist") {
        return match dist::run(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Packaging failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if args.as_slice() != ["check"] {
        eprintln!("Usage: cargo xtask check | build [--release|--debug] | dist");
        return ExitCode::from(2);
    }

    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    for (name, args) in CHECKS {
        println!("==> {name}");
        match Command::new(&cargo).args(*args).status() {
            Ok(status) if status.success() => {}
            Ok(_) => {
                eprintln!("{name} failed");
                return ExitCode::FAILURE;
            }
            Err(error) => {
                eprintln!("Could not start {name}: {error}");
                return ExitCode::FAILURE;
            }
        }
    }

    // The service installer test needs a Linux shell environment.
    if cfg!(target_os = "linux") {
        println!("==> Service installer");
        let script = workspace().join("packaging/linux/test-install.sh");
        match Command::new("sh").arg(&script).status() {
            Ok(status) if status.success() => {}
            _ => {
                eprintln!("Service installer test failed");
                return ExitCode::FAILURE;
            }
        }
    }

    println!("All checks passed");
    ExitCode::SUCCESS
}
