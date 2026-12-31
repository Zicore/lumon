//! Single-machine runner (ADR 0005, section 5).
//!
//! On Linux, the runner samples `/proc` once per second and diagnoses locally. It can keep a
//! bounded recording and use `--uplink DIR` to send data to the paired host computer. On Windows,
//! it follows the local collector (the app or `collectord`). Windows has no uplink yet.
//!
//! ```text
//! mon-runner [--seconds N] [--every N] [--record DIR] [--uplink DIR [--share-commands]] [--names TAG]
//! mon-runner --show DIR
//! ```
//!
//! `--show` lists one recording per boot.

use std::process::ExitCode;
use std::time::Duration;

mod recording;
mod window;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

pub struct Options {
    /// Stop after this many seconds. By default, run until stopped.
    pub seconds: Option<u64>,
    /// Interval between status lines.
    pub every: Duration,
    /// Recording directory on Linux. On Windows, the collector handles recording.
    pub record: Option<std::path::PathBuf>,
    /// Custom Windows object names for following a test capture (`mon capture --names TAG`).
    pub names: Option<String>,
    /// Key and pairing directory used to connect to the host computer.
    pub uplink: Option<std::path::PathBuf>,
    /// Send command lines, working directories and agent sessions. Requires opt-in because they can
    /// contain secrets.
    pub share_commands: bool,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        seconds: None,
        every: Duration::from_secs(5),
        record: None,
        names: None,
        uplink: None,
        share_commands: false,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--seconds" => {
                options.seconds = Some(value()?.parse().map_err(|_| "--seconds: number")?);
            }
            "--every" => {
                let seconds: u64 = value()?.parse().map_err(|_| "--every: number")?;
                options.every = Duration::from_secs(seconds.max(1));
            }
            "--record" => options.record = Some(value()?.into()),
            "--names" => options.names = Some(value()?.clone()),
            "--uplink" => options.uplink = Some(value()?.into()),
            "--share-commands" => options.share_commands = true,
            "--version" => {
                println!("mon-runner {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if options.share_commands && options.uplink.is_none() {
        return Err("--share-commands needs --uplink".to_string());
    }
    Ok(options)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, dir] = args.as_slice()
        && flag == "--show"
    {
        let lines = recording::overview(std::path::Path::new(dir));
        if lines.is_empty() {
            println!("no recording in {dir}");
        }
        for line in lines {
            println!("{line}");
        }
        return ExitCode::SUCCESS;
    }
    let options = match parse(&args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("Error: {error}");
            eprintln!(
                "Usage: mon-runner [--seconds N] [--every N] [--record DIR] \
                 [--uplink DIR [--share-commands]] [--names TAG]"
            );
            eprintln!("       mon-runner --show DIR");
            return ExitCode::FAILURE;
        }
    };
    match run(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn run(options: &Options) -> Result<(), String> {
    linux::run(options)
}

#[cfg(windows)]
fn run(options: &Options) -> Result<(), String> {
    if options.record.is_some() {
        return Err("--record: on Windows the capturing app or collectord records".to_string());
    }
    if options.uplink.is_some() {
        return Err("--uplink: not available on Windows yet".to_string());
    }
    windows::run(options)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn run(_options: &Options) -> Result<(), String> {
    Err("only Linux and Windows are supported".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn arguments_have_defaults_and_are_checked() {
        let options = parse(&[]).unwrap();
        assert_eq!(options.seconds, None);
        assert_eq!(options.every, Duration::from_secs(5));
        let options = parse(&args("--seconds 60 --every 0 --record /tmp/rec")).unwrap();
        assert_eq!(options.seconds, Some(60));
        assert_eq!(options.every, Duration::from_secs(1));
        assert!(options.record.is_some());
        assert!(parse(&args("--seconds")).is_err());
        assert!(parse(&args("--seconds x")).is_err());
        assert!(parse(&args("--port 80")).is_err());
        let options = parse(&args("--uplink /var/lib/x --share-commands")).unwrap();
        assert!(options.uplink.is_some() && options.share_commands);
        assert!(!parse(&args("--uplink /var/lib/x")).unwrap().share_commands);
        assert!(parse(&args("--share-commands")).is_err());
    }
}
