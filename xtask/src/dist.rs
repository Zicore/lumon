//! Package only the files needed to run Lumon on another machine, as a directory and an archive.
//! Keep stale files, symbols and tools in the `target/release` build directory.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::build;
#[cfg(windows)]
use sha2::{Digest, Sha256};

/// Exclude the scenario test tool and, on Windows, the runner.
/// The Windows runner has no uplink.
#[cfg(windows)]
const PROGRAMS: &[&str] = &["lumon", "collectord", "mon"];
#[cfg(not(windows))]
const PROGRAMS: &[&str] = &["lumon", "mon-runner"];

/// The demo extension is a test tool. Ship only the remote extension.
const PLUGINS: &[&str] = &["remote"];

/// Base name for the directory and archive.
const NAME: &str = "lumon";

pub fn run(args: &[String]) -> io::Result<()> {
    if !args.is_empty() {
        return Err(io::Error::other("Usage: cargo xtask dist"));
    }
    let root = crate::workspace();
    #[cfg(windows)]
    validate_notices(&root)?;
    let target = root.join("target");
    // Lock the entire build, assembly and archiving process so another build cannot
    // replace executables or extensions after the app has embedded their hashes.
    let _lock = build::build_lock(&target)?;
    let id = build::build_id(&root);
    build::build_locked(&root, "release", &id)?;
    let release = target.join("release");
    let platform = format!("{}-{}", env::consts::OS, env::consts::ARCH);
    let name = format!("{NAME}-{}-{id}-{platform}", env!("CARGO_PKG_VERSION"));
    let dist = target.join("dist");
    let folder = dist.join(&name);
    let programs: Vec<String> = PROGRAMS
        .iter()
        .map(|program| format!("{program}{}", env::consts::EXE_SUFFIX))
        .collect();
    assemble(&release, &folder, &programs, PLUGINS)?;
    // Linux desktop entries need a separate icon file.
    if cfg!(not(windows)) {
        fs::copy(
            root.join("apps/desktop/assets/lumon.png"),
            folder.join("lumon.png"),
        )?;
    }
    let sensors = add_sensors(&root, &dist, &folder)?;
    #[cfg(windows)]
    copy_tree(
        &root.join("packaging/third-party"),
        &folder.join("third-party"),
    )?;
    fs::write(folder.join("README.txt"), readme(&id, sensors))?;
    let archive = pack(&dist, &name)?;
    println!("Package ready: {}", folder.display());
    println!("Archive: {}", archive.display());
    Ok(())
}

/// Rebuild the directory with the executables and each extension's manifest and binary.
/// Abort if any required file is missing.
fn assemble(
    release: &Path,
    folder: &Path,
    programs: &[String],
    plugins: &[&str],
) -> io::Result<()> {
    if folder.exists() {
        fs::remove_dir_all(folder)?;
    }
    fs::create_dir_all(folder)?;
    for program in programs {
        copy_file(&release.join(program), &folder.join(program))?;
    }
    for id in plugins {
        let source = release.join("plugins").join(id);
        let manifest = source.join("manifest.txt");
        let text = fs::read_to_string(&manifest).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", manifest.display()))
        })?;
        let program = entry(&text).ok_or_else(|| {
            io::Error::other(format!("{}: invalid entry field", manifest.display()))
        })?;
        // Exclude old copies of running extensions.
        let target = folder.join("plugins").join(id);
        fs::create_dir_all(&target)?;
        copy_file(&manifest, &target.join("manifest.txt"))?;
        copy_file(&source.join(program), &target.join(program))?;
    }
    Ok(())
}

/// As in `mon_plugin::manifest`, require a plain filename in the extension directory.
fn entry(manifest: &str) -> Option<&str> {
    let entry = manifest
        .lines()
        .find_map(|line| Some(line.strip_prefix("entry=")?.trim()))?;
    let plain = Path::new(entry).file_name().and_then(|name| name.to_str()) == Some(entry)
        && !entry.starts_with('.')
        && !entry.contains(['/', '\\', ':']);
    plain.then_some(entry)
}

/// Publish a fresh sensor helper without symbols. If publishing fails, abort packaging
/// to avoid shipping a stale copy from `target/release`.
#[cfg(windows)]
fn add_sensors(root: &Path, dist: &Path, folder: &Path) -> io::Result<bool> {
    let staging = dist.join(".sensors");
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    if !build::publish_sensors(root, &staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(io::Error::other(
            "Incomplete Windows release: failed to build the sensor helper",
        ));
    }
    copy_tree(&staging, &folder.join("sensors"))?;
    fs::remove_dir_all(&staging)?;
    Ok(true)
}

/// The license review covers only the locked dependency versions. Review new versions
/// before distribution. Normalize line endings because they vary across checkouts.
#[cfg(windows)]
fn validate_notices(root: &Path) -> io::Result<()> {
    let notices = root.join("packaging/third-party");
    for (lock, checksum) in [
        ("Cargo.lock", "Cargo.lock.sha256"),
        (
            "sidecars/sensors/packages.lock.json",
            "packages.lock.sha256",
        ),
    ] {
        let text = fs::read_to_string(root.join(lock))?.replace("\r\n", "\n");
        let actual = format!("{:x}", Sha256::digest(text.as_bytes()));
        if fs::read_to_string(notices.join(checksum))?.trim() != actual {
            return Err(io::Error::other(format!(
                "{lock}: update third-party notices with packaging/collect-notices.py"
            )));
        }
    }
    for file in [
        "README.txt",
        "RUST-NOTICES.txt",
        "SENSOR-NOTICES.txt",
        "MPL-2.0.txt",
        "LGPL-2.1.txt",
        "DOTNET-MIT.txt",
        "MONO-LICENSE.txt",
        "SOURCES.txt",
        "PawnIO.Modules-0.2.2.zip",
    ] {
        if !notices.join(file).is_file() {
            return Err(io::Error::other(format!(
                "Missing third-party notice or module source: {file}"
            )));
        }
    }
    Ok(())
}

/// The sensor helper is Windows-only.
#[cfg(not(windows))]
fn add_sensors(_root: &Path, _dist: &Path, _folder: &Path) -> io::Result<bool> {
    Ok(false)
}

fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    fs::copy(from, to)
        .map(drop)
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", from.display())))
}

/// Copy a directory without debug symbols.
#[cfg_attr(not(windows), allow(dead_code))]
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if entry
            .path()
            .extension()
            .is_none_or(|extension| extension != "pdb")
        {
            // Leave symbols in the build directory.
            copy_file(&entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Use the system `tar` (bsdtar) for ZIP on Windows. The Git Bash version lacks ZIP support.
/// Use `.tar.gz` elsewhere to preserve execute permissions.
fn pack(dist: &Path, name: &str) -> io::Result<PathBuf> {
    let (archive, mut command) = if cfg!(windows) {
        let tar = env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
            .join("System32")
            .join("tar.exe");
        let archive = dist.join(format!("{name}.zip"));
        let mut command = Command::new(tar);
        command.arg("-a").arg("-c").arg("-f").arg(&archive);
        (archive, command)
    } else {
        let archive = dist.join(format!("{name}.tar.gz"));
        let mut command = Command::new("tar");
        command.arg("-czf").arg(&archive);
        (archive, command)
    };
    if archive.exists() {
        fs::remove_file(&archive)?;
    }
    let status = command.arg("-C").arg(dist).arg(name).status()?;
    if !status.success() {
        return Err(io::Error::other("tar failed"));
    }
    Ok(archive)
}

fn readme(id: &str, sensors: bool) -> String {
    let version = env!("CARGO_PKG_VERSION");
    if cfg!(windows) {
        let sensors = if sensors {
            "The sensor helper in sensors\\ requires the .NET 9 runtime. For CPU temperature\r\n\
             and motherboard fan readings, install the PawnIO driver separately. Set up\r\n\
             sensor access under Settings > Sensor access. Windows asks for administrator\r\n\
             confirmation once during setup.\r\n"
        } else {
            "This package includes no hardware sensor helper. CPU temperature and motherboard\r\n\
             fan readings are unavailable.\r\n"
        };
        format!(
            "Lumon {version} (build {id})\r\n\
             \r\n\
             Run lumon.exe as a regular user. No installation is required. Keep collectord.exe\r\n\
             and plugins\\ next to lumon.exe. You can put the folder in\r\n\
             %LOCALAPPDATA%\\Programs\\Lumon and create a shortcut to lumon.exe.\r\n\
             \r\n\
             Lumon stores settings and recordings in %LOCALAPPDATA%\\monitor-app.\r\n\
             See third-party\\README.txt for third-party licenses and module sources.\r\n\
             \r\n\
             {sensors}\
             \r\n\
             Before moving or deleting this folder, turn off \"Record at sign-in\" in Settings.\r\n\
             This option starts collectord.exe from this folder.\r\n"
        )
    } else {
        format!(
            "Lumon {version} (build {id})\n\
             \n\
             Run ./lumon as a regular user. No installation is required.\n\
             Keep plugins/ next to the executable.\n\
             \n\
             Lumon stores settings and recordings in $XDG_DATA_HOME/monitor-app\n\
             (usually ~/.local/share/monitor-app).\n\
             \n\
             Pair mon-runner with Lumon on another computer to share readings.\n"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new(tag: &str) -> Self {
            let path = env::temp_dir().join(format!("mon-dist-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn files(base: &Path) -> Vec<String> {
        fn walk(base: &Path, dir: &Path, files: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                if entry.path().is_dir() {
                    walk(base, &entry.path(), files);
                } else {
                    let relative = entry.path().strip_prefix(base).unwrap().to_path_buf();
                    files.push(relative.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let mut files = Vec::new();
        walk(base, base, &mut files);
        files.sort();
        files
    }

    /// Simulate a release directory with the app, stale files, symbols and two extensions.
    fn release(sandbox: &Sandbox) -> PathBuf {
        let release = sandbox.0.join("release");
        let remote = release.join("plugins").join("remote");
        let demo = release.join("plugins").join("demo");
        fs::create_dir_all(&remote).unwrap();
        fs::create_dir_all(&demo).unwrap();
        for file in ["app.exe", "app.pdb", "app.previous-1-2-3.exe", "tool.exe"] {
            fs::write(release.join(file), file).unwrap();
        }
        fs::write(remote.join("manifest.txt"), "id=remote\nentry=remote.exe\n").unwrap();
        fs::write(remote.join("remote.exe"), "remote").unwrap();
        fs::write(remote.join("remote.previous-4-5-6.exe"), "old").unwrap();
        fs::write(demo.join("manifest.txt"), "id=demo\nentry=demo.exe\n").unwrap();
        fs::write(demo.join("demo.exe"), "demo").unwrap();
        release
    }

    #[test]
    fn only_programs_and_the_shipped_extension_are_passed_on() {
        let sandbox = Sandbox::new("content");
        let release = release(&sandbox);
        let folder = sandbox.0.join("dist").join("app");
        // Discard stale files from the destination.
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("stale.exe"), "stale").unwrap();
        assemble(&release, &folder, &["app.exe".to_string()], PLUGINS).unwrap();
        assert_eq!(
            files(&folder),
            [
                "app.exe",
                "plugins/remote/manifest.txt",
                "plugins/remote/remote.exe"
            ]
        );
        // Fail packaging if an executable is missing.
        assert!(assemble(&release, &folder, &["missing.exe".to_string()], PLUGINS).is_err());
    }

    #[test]
    fn a_missing_or_unsafe_extension_stops_the_package() {
        let sandbox = Sandbox::new("plugins");
        let release = release(&sandbox);
        let folder = sandbox.0.join("dist").join("app");
        let programs = ["app.exe".to_string()];
        assert!(assemble(&release, &folder, &programs, &["absent"]).is_err());
        let remote = release.join("plugins").join("remote");
        for manifest in [
            "id=remote\n",
            "id=remote\nentry=\n",
            "id=remote\nentry=../app.exe\n",
            "id=remote\nentry=sub/remote.exe\n",
            "id=remote\nentry=.hidden\n",
        ] {
            fs::write(remote.join("manifest.txt"), manifest).unwrap();
            assert!(
                assemble(&release, &folder, &programs, PLUGINS).is_err(),
                "{manifest}"
            );
        }
        fs::write(remote.join("manifest.txt"), "id=remote\nentry=gone.exe\n").unwrap();
        assert!(assemble(&release, &folder, &programs, PLUGINS).is_err());
    }

    #[test]
    fn symbols_stay_behind() {
        let sandbox = Sandbox::new("symbols");
        let from = sandbox.0.join("sensors");
        fs::create_dir_all(from.join("runtimes")).unwrap();
        for file in ["MonSensors.exe", "MonSensors.pdb", "runtimes/native.dll"] {
            fs::write(from.join(file), file).unwrap();
        }
        let to = sandbox.0.join("copy");
        copy_tree(&from, &to).unwrap();
        assert_eq!(files(&to), ["MonSensors.exe", "runtimes/native.dll"]);
    }

    #[test]
    fn the_readme_names_the_sensor_requirements_only_when_they_are_included() {
        let with = readme("abc", true);
        let without = readme("abc", false);
        if cfg!(windows) {
            assert!(with.contains("PawnIO") && with.contains(".NET 9"));
            assert!(!without.contains("PawnIO") && without.contains("no hardware sensor"));
        } else {
            assert_eq!(with, without);
        }
    }

    #[cfg(windows)]
    #[test]
    fn distribution_requires_current_notices_and_module_sources() {
        let root = crate::workspace();
        validate_notices(&root).unwrap();
        let sandbox = Sandbox::new("notices");
        fs::create_dir_all(sandbox.0.join("sidecars/sensors")).unwrap();
        fs::copy(root.join("Cargo.lock"), sandbox.0.join("Cargo.lock")).unwrap();
        fs::copy(
            root.join("sidecars/sensors/packages.lock.json"),
            sandbox.0.join("sidecars/sensors/packages.lock.json"),
        )
        .unwrap();
        copy_tree(
            &root.join("packaging/third-party"),
            &sandbox.0.join("packaging/third-party"),
        )
        .unwrap();
        validate_notices(&sandbox.0).unwrap();
        let lock = sandbox.0.join("Cargo.lock");
        let original = fs::read_to_string(&lock).unwrap();
        fs::write(&lock, format!("{original}\n# changed dependencies\n")).unwrap();
        assert!(validate_notices(&sandbox.0).is_err());
        fs::write(&lock, original.replace('\n', "\r\n")).unwrap();
        validate_notices(&sandbox.0).unwrap();
        fs::remove_file(
            sandbox
                .0
                .join("packaging/third-party/PawnIO.Modules-0.2.2.zip"),
        )
        .unwrap();
        assert!(validate_notices(&sandbox.0).is_err());
    }
}
