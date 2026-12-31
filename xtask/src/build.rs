//! Keep Cargo artifacts separate from running programs. Publish only successful builds.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
const PROGRAMS: &[&str] = &["lumon", "collectord", "mon", "mon-scenario", "mon-runner"];
#[cfg(windows)]
const PACKAGES: &[&str] = &[
    "mon-desktop",
    "mon-collectord",
    "mon-cli",
    "mon-scenarios",
    "mon-runner",
];
/// Linux builds include the app and runner. The background service, CLI and
/// scenario tool are Windows-only.
#[cfg(not(windows))]
const PROGRAMS: &[&str] = &["lumon", "mon-runner"];
#[cfg(not(windows))]
const PACKAGES: &[&str] = &["mon-desktop", "mon-runner"];
/// Remove obsolete executable names so old shortcuts cannot start outdated builds.
const RETIRED: &[&str] = &["mon-desktop"];
/// Build bundled extensions first so the app can embed their hashes.
const PLUGIN_PACKAGES: [&str; 3] = ["mon-plugin", "mon-remote-plugin", "mon-agents-plugin"];

fn unique_id() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

pub(crate) fn build_lock(target: &Path) -> io::Result<File> {
    fs::create_dir_all(target)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(target.join(".xtask-build.lock"))?;
    println!("Waiting for the build lock …");
    file.lock()?;
    Ok(file) // The OS releases the lock even if the process crashes.
}

pub fn run(args: &[String]) -> io::Result<()> {
    let profile = match args {
        [] => "release",
        [arg] if arg == "--release" => "release",
        [arg] if arg == "--debug" => "debug",
        _ => {
            return Err(io::Error::other(
                "Usage: cargo xtask build [--release|--debug]",
            ));
        }
    };
    let root = &crate::workspace();
    let _lock = build_lock(&root.join("target"))?;
    build_locked(root, profile, &build_id(root), &[])
}

/// Folders of this computer that must not appear in a package, with the names that replace them.
pub(crate) fn private_folders(root: &Path) -> Vec<(PathBuf, &'static str)> {
    let tool = |variable: &str, folder: &str| {
        env::var_os(variable)
            .map(PathBuf::from)
            .or_else(|| Some(env::home_dir()?.join(folder)))
    };
    let tools = [
        (tool("CARGO_HOME", ".cargo"), "cargo"),
        (tool("RUSTUP_HOME", ".rustup"), "rustup"),
    ];
    std::iter::once((root.to_path_buf(), "lumon"))
        .chain(
            tools
                .into_iter()
                .filter_map(|(path, name)| Some((path?, name))),
        )
        .collect()
}

/// Compiler flags in Cargo's encoding that replace the folders in panic messages and debug info.
fn without_private_folders(folders: &[(PathBuf, &str)]) -> String {
    let mut flags: Vec<String> = folders
        .iter()
        .map(|(path, name)| format!("--remap-path-prefix={}={name}", path.display()))
        .collect();
    if cfg!(windows) {
        // Executables name their PDB. Keep the file name only.
        flags.push("-Clink-arg=/PDBALTPATH:%_PDB%".to_string());
    }
    flags.join("\x1f")
}

/// The caller holds the build lock and supplies the build ID. Packages name the folders to keep out
/// of the programs, other builds none.
pub(crate) fn build_locked(
    root: &Path,
    profile: &str,
    id: &str,
    private: &[(PathBuf, &str)],
) -> io::Result<()> {
    // Keep output local to this worktree regardless of external Cargo settings.
    let target = root.join("target");
    let cache = target.join("build-cache");
    let destination = target.join(profile);
    let names: Vec<String> = PROGRAMS
        .iter()
        .map(|name| format!("{name}{}", env::consts::EXE_SUFFIX))
        .collect();
    cleanup(&destination, &names)?;
    println!("Build ID {id}");
    println!("Building in {}", cache.display());
    let built = cache.join(profile);
    cargo_build(root, &cache, profile, id, private, &PLUGIN_PACKAGES, None)?;
    // Hash the exact manifests and executables that will ship.
    let trusted = trusted_plugins(root, &built)?;
    cargo_build(root, &cache, profile, id, private, PACKAGES, Some(&trusted))?;
    #[cfg(not(windows))]
    let programs = without_debug_sections(&built, &names)?;
    #[cfg(windows)]
    let programs = built.clone();
    publish(&programs, &destination, &names)?;
    cleanup(&destination, &names)?;
    retire(&destination)?;
    #[cfg(windows)]
    publish_sensors(root, &destination.join("sensors"), !private.is_empty());
    publish_plugins(root, &built, &destination)?;
    #[cfg(not(windows))]
    write_desktop_entry(root, &destination)?;
    println!("Build ready: {}", destination.display());
    println!("Running programs will use the new build on their next start.");
    Ok(())
}

fn cargo_build(
    root: &Path,
    cache: &Path,
    profile: &str,
    id: &str,
    private: &[(PathBuf, &str)],
    packages: &[&str],
    trusted: Option<&str>,
) -> io::Result<()> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .current_dir(root)
        // The Hello message in crates/ipc prevents streaming between different builds.
        .env("MON_BUILD_ID", id)
        .args(["build", "--locked", "--bins", "--target-dir"])
        .arg(cache);
    if let Some(trusted) = trusted {
        // The app starts only extensions that match these hashes (crates/plugin, package).
        command.env("MON_TRUSTED_PLUGINS", trusted);
    }
    if !private.is_empty() {
        command.env("CARGO_ENCODED_RUSTFLAGS", without_private_folders(private));
        // Extensions keep the debug info of their C code. MSVC writes it to the PDB.
        #[cfg(not(windows))]
        command.env(
            "CFLAGS",
            private.iter().fold(
                env::var("CFLAGS").unwrap_or_default(),
                |flags, (path, name)| {
                    format!("{flags} -ffile-prefix-map={}={name}", path.display())
                },
            ),
        );
    }
    if profile == "release" {
        command.arg("--release");
    }
    for package in packages {
        command.args(["--package", package]);
    }
    if !command.status()?.success() {
        return Err(io::Error::other(
            "Cargo failed. Existing executables are unchanged.",
        ));
    }
    Ok(())
}

/// Use the manifest platform name from `mon_plugin::manifest::this_platform`.
fn this_platform() -> String {
    format!("{}-{}", env::consts::OS, env::consts::ARCH)
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Look for `manifest.<platform>.txt` first, then `manifest.txt`.
/// Use a manifest only if it matches this platform.
fn plugin_manifest(dir: &Path) -> Option<(PathBuf, Vec<u8>)> {
    let specific = dir.join(format!("manifest.{}.txt", this_platform()));
    let path = if specific.is_file() {
        specific
    } else {
        dir.join("manifest.txt")
    };
    let bytes = fs::read(&path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let platform = text
        .lines()
        .find_map(|line| Some(line.strip_prefix("platform=")?.trim()));
    (platform == Some(this_platform().as_str())).then_some((path, bytes))
}

/// Strip debug sections from copies, as we omit PDBs on Windows. Keep line tables
/// for perf in the build directory. If `strip` is unavailable, keep full copies.
#[cfg(not(windows))]
fn without_debug_sections(built: &Path, names: &[String]) -> io::Result<PathBuf> {
    let staging = built.join("published");
    fs::create_dir_all(&staging)?;
    for name in names {
        let copy = staging.join(name);
        fs::copy(built.join(name), &copy)?;
        match Command::new("strip")
            .arg("--strip-debug")
            .arg(&copy)
            .status()
        {
            Ok(status) if status.success() => {}
            _ => eprintln!("{name}: strip unavailable, keeping debug sections"),
        }
    }
    Ok(staging)
}

/// Write an XDG desktop entry and icon next to the app. Users can copy the entry
/// to `~/.local/share/applications`. The build leaves the system configuration intact.
#[cfg(not(windows))]
fn write_desktop_entry(root: &Path, destination: &Path) -> io::Result<()> {
    let program = fs::canonicalize(destination.join("lumon"))?;
    let icon = destination.join("lumon.png");
    fs::copy(root.join("apps/desktop/assets/lumon.png"), &icon)?;
    let icon = fs::canonicalize(icon)?;
    fs::write(
        destination.join("lumon.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName=Lumon\nComment=Processes, \
             resources and their history\nExec=\"{}\"\nIcon={}\nTerminal=false\n\
             Categories=System;Monitor;\nStartupWMClass=lumon\n",
            program.display(),
            icon.display()
        ),
    )
}

/// Encode bundled extension hashes for `mon_plugin::package::parse_trusted` as
/// `id:manifest:executable` entries separated by `;`.
fn trusted_plugins(root: &Path, built: &Path) -> io::Result<String> {
    let Ok(entries) = fs::read_dir(root.join("plugins")) else {
        return Ok(String::new());
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let Some((_, manifest)) = plugin_manifest(&entry.path()) else {
            continue;
        };
        let text = String::from_utf8_lossy(&manifest);
        let field = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
                .map(str::trim)
        };
        let (Some(id), Some(program)) = (field("id"), field("entry")) else {
            continue;
        };
        let program = fs::read(built.join(program))?;
        items.push(format!(
            "{id}:{}:{}",
            sha256_hex(&manifest),
            sha256_hex(&program)
        ));
    }
    items.sort();
    Ok(items.join(";"))
}

/// Copy each bundled executable and its manifest from the repository's `plugins/`
/// tree into `plugins/<id>/`. Users enable extensions in the app.
fn publish_plugins(root: &Path, built: &Path, destination: &Path) -> io::Result<()> {
    let Ok(entries) = fs::read_dir(root.join("plugins")) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        // Skip extensions for other platforms.
        let Some((manifest, bytes)) = plugin_manifest(&entry.path()) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let Some(program) = text.lines().find_map(|line| line.strip_prefix("entry=")) else {
            continue;
        };
        let target = destination.join("plugins").join(entry.file_name());
        let names = vec![program.trim().to_string()];
        cleanup(&target, &names)?;
        publish(built, &target, &names)?;
        cleanup(&target, &names)?;
        fs::copy(&manifest, target.join("manifest.txt"))?;
    }
    Ok(())
}

/// Use the commit as the build ID. Builds of the same clean commit share an ID.
/// Add a timestamp to distinguish builds with uncommitted changes.
pub(crate) fn build_id(root: &Path) -> String {
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    let commit = git(&["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let changed = git(&["status", "--porcelain", "--untracked-files=no"])
        .is_none_or(|status| !status.is_empty());
    if changed {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        format!("{commit}-changed-{seconds}")
    } else {
        commit
    }
}

/// Publish the .NET sensor helper to `sensors/` next to the executables. Without the
/// .NET SDK the app still runs, but CPU and motherboard sensors are unavailable.
/// The installed helper runs from Program Files, leaving the build files unlocked.
/// For a package, leave out the local path of its symbols and the commit.
/// Return whether this run published a fresh copy to `output`.
#[cfg(windows)]
pub(crate) fn publish_sensors(root: &Path, output: &Path, package: bool) -> bool {
    let project = root.join("sidecars").join("sensors");
    let status = Command::new("dotnet")
        .current_dir(&project)
        .args([
            "publish",
            "--configuration",
            "Release",
            "--nologo",
            "--verbosity",
            "quiet",
            // Persistent build servers can prevent worktree removal.
            "--disable-build-servers",
        ])
        .args(
            [
                format!("-p:PathMap={}=lumon", root.display()),
                "-p:IncludeSourceRevisionInInformationalVersion=false".to_string(),
            ]
            .into_iter()
            .filter(|_| package),
        )
        .arg("--output")
        .arg(output)
        .status();
    match status {
        Ok(status) if status.success() => {
            println!("Sensor helper ready");
            true
        }
        Ok(_) => {
            eprintln!("Could not build the sensor helper: dotnet publish failed");
            false
        }
        Err(_) => {
            eprintln!("Could not build the sensor helper: .NET SDK not found");
            false
        }
    }
}

fn side_path(directory: &Path, name: &str, kind: &str, id: &str) -> PathBuf {
    let path = Path::new(name);
    let stem = path.file_stem().unwrap().to_string_lossy();
    let suffix = path
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_default();
    directory.join(format!("{stem}.{kind}-{id}{suffix}"))
}

struct Replacement {
    destination: PathBuf,
    incoming: PathBuf,
    previous: PathBuf,
    had_previous: bool,
    installed: bool,
}

/// Copy files. With hard links the next linker run could modify a running executable.
fn publish(source: &Path, destination: &Path, names: &[String]) -> io::Result<()> {
    fs::create_dir_all(destination)?;
    let id = unique_id();
    let mut replacements: Vec<Replacement> = Vec::new();
    let result = (|| -> io::Result<()> {
        // Stage all files first so missing artifacts or a full disk leave launch paths intact.
        for name in names {
            match fs::symlink_metadata(destination.join(name)) {
                Ok(metadata) if !metadata.is_file() => {
                    return Err(io::Error::other(format!(
                        "Launch path is not a regular file: {name}"
                    )));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let item = Replacement {
                destination: destination.join(name),
                incoming: side_path(destination, name, "incoming", &id),
                previous: side_path(destination, name, "previous", &id),
                had_previous: false,
                installed: false,
            };
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&item.incoming)?;
            replacements.push(item);
            let mut input = File::open(source.join(name))?;
            io::copy(&mut input, &mut output)?;
            output.sync_all()?;
            // Preserve execute permissions on Unix.
            fs::set_permissions(
                &replacements.last().unwrap().incoming,
                input.metadata()?.permissions(),
            )?;
        }
        for item in &mut replacements {
            match fs::rename(&item.destination, &item.previous) {
                Ok(()) => item.had_previous = true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(io::Error::new(
                        error.kind(),
                        format!("Could not rename {}: {error}", item.destination.display()),
                    ));
                }
            }
            fs::rename(&item.incoming, &item.destination)?;
            item.installed = true;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let mut recovery_errors = Vec::new();
        for item in replacements.iter().rev() {
            if item.installed {
                // If the new executable has already started, it keeps running under the temporary name.
                if let Err(failure) = fs::rename(&item.destination, &item.incoming) {
                    recovery_errors.push(format!("{}: {failure}", item.destination.display()));
                    continue;
                }
            }
            if item.had_previous
                && let Err(failure) = fs::rename(&item.previous, &item.destination)
            {
                recovery_errors.push(format!(
                    "Restoring from {}: {failure}",
                    item.previous.display()
                ));
            }
            let _ = fs::remove_file(&item.incoming);
        }
        return Err(io::Error::other(format!(
            "{error}{}",
            if recovery_errors.is_empty() {
                String::new()
            } else {
                format!("; {}", recovery_errors.join("; "))
            }
        )));
    }
    Ok(())
}

/// Retire old executable names. Rename running binaries as during replacement and
/// remove them on a later build.
///
/// On Linux, leave a symlink to `lumon` so existing autostart and desktop entries
/// that reference the previous executable still launch the current app.
/// On Windows, sign-in starts `collectord` instead.
fn retire(destination: &Path) -> io::Result<()> {
    let names: Vec<String> = RETIRED
        .iter()
        .map(|name| format!("{name}{}", env::consts::EXE_SUFFIX))
        .collect();
    cleanup(destination, &names)?;
    for name in &names {
        let path = destination.join(name);
        // The link already exists.
        if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            continue;
        }
        let previous = side_path(destination, name, "previous", &unique_id());
        match fs::rename(&path, &previous) {
            Ok(()) => {
                println!("Replaced {name}. The app is now called lumon.");
                let _ = fs::remove_file(&previous);
                #[cfg(unix)]
                std::os::unix::fs::symlink(format!("lumon{}", env::consts::EXE_SUFFIX), &path)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => eprintln!("Keeping {}: {error}", path.display()),
        }
    }
    Ok(())
}

/// Only remove our own uniquely named leftovers. Windows locks executables still in use.
fn cleanup(directory: &Path, names: &[String]) -> io::Result<()> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = names.iter().any(|artifact| {
            let path = Path::new(artifact);
            let stem = path.file_stem().unwrap().to_string_lossy();
            let suffix = path
                .extension()
                .map(|ext| format!(".{}", ext.to_string_lossy()))
                .unwrap_or_default();
            ["previous", "incoming"].iter().any(|kind| {
                name.strip_prefix(&format!("{stem}.{kind}-"))
                    .and_then(|rest| rest.strip_suffix(&suffix))
                    .is_some_and(|id| {
                        !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit() || c == b'-')
                    })
            })
        });
        if ours && entry.file_type()?.is_file() {
            // Retry locked files on the next build.
            if let Err(error) = fs::remove_file(entry.path()) {
                eprintln!("Keeping {}: {error}", entry.path().display());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Stdio};
    use std::time::Duration;

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            let path = env::temp_dir().join(format!("mon-build-test-{}", unique_id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn directory(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    struct Running(Child);
    impl Drop for Running {
        fn drop(&mut self) {
            if let Some(mut input) = self.0.stdin.take() {
                let _ = input.write_all(b"stop\n");
            }
            let _ = self.0.wait();
        }
    }

    fn helper(directory: &Path, version: &str, name: &str) {
        let source = directory.join("helper.rs");
        fs::write(
            &source,
            format!(
                r#"fn main() {{
            println!("{version}");
            if std::env::args().any(|arg| arg == "--hold") {{
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).unwrap();
            }}
        }}"#
            ),
        )
        .unwrap();
        let result = Command::new("rustc")
            .arg(&source)
            .arg("-o")
            .arg(directory.join(name))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    fn quiet_command(executable: &Path) -> Command {
        let mut command = Command::new(executable);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        command
    }

    #[test]
    fn two_changed_builds_keep_the_original_process_running() {
        let sandbox = Sandbox::new();
        let source = sandbox.directory("cache");
        let destination = sandbox.directory("published");
        let name = format!("app{}", env::consts::EXE_SUFFIX);
        let names = vec![name.clone()];
        helper(&source, "version-one", &name);
        publish(&source, &destination, &names).unwrap();
        let mut old = Running(
            quiet_command(&destination.join(&name))
                .arg("--hold")
                .spawn()
                .unwrap(),
        );
        let mut greeting = String::new();
        BufReader::new(old.0.stdout.take().unwrap())
            .read_line(&mut greeting)
            .unwrap();
        assert_eq!(greeting.trim(), "version-one");
        for version in ["version-two", "version-three"] {
            helper(&source, version, &name);
            publish(&source, &destination, &names).unwrap();
            cleanup(&destination, &names).unwrap();
            assert!(
                old.0.try_wait().unwrap().is_none(),
                "the old process exited"
            );
            let current = quiet_command(&destination.join(&name)).output().unwrap();
            assert!(current.status.success());
            assert_eq!(String::from_utf8_lossy(&current.stdout).trim(), version);
        }
        #[cfg(windows)]
        assert!(
            fs::read_dir(&destination).unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".previous-")),
            "keep the old executable while it is running"
        );
        drop(old);
        cleanup(&destination, &names).unwrap();
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
    }

    #[test]
    fn missing_artifact_preserves_all_existing_programs() {
        let sandbox = Sandbox::new();
        let source = sandbox.directory("cache");
        let destination = sandbox.directory("published");
        fs::write(source.join("first"), b"new").unwrap();
        fs::write(destination.join("first"), b"old-first").unwrap();
        fs::write(destination.join("second"), b"old-second").unwrap();
        assert!(publish(&source, &destination, &["first".into(), "second".into()]).is_err());
        assert_eq!(fs::read(destination.join("first")).unwrap(), b"old-first");
        assert_eq!(fs::read(destination.join("second")).unwrap(), b"old-second");
        assert_eq!(fs::read_dir(destination).unwrap().count(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn locked_second_destination_rolls_back_the_first() {
        use std::os::windows::fs::OpenOptionsExt;
        let sandbox = Sandbox::new();
        let source = sandbox.directory("cache");
        let destination = sandbox.directory("published");
        for name in ["first", "second"] {
            fs::write(source.join(name), b"new").unwrap();
            fs::write(destination.join(name), b"old").unwrap();
        }
        let _locked = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(destination.join("second"))
            .unwrap();
        assert!(publish(&source, &destination, &["first".into(), "second".into()]).is_err());
        assert_eq!(fs::read(destination.join("first")).unwrap(), b"old");
        drop(_locked);
        assert_eq!(fs::read(destination.join("second")).unwrap(), b"old");
        assert_eq!(fs::read_dir(destination).unwrap().count(), 2);
    }

    #[test]
    fn build_lock_serializes_callers_and_releases_on_drop() {
        let sandbox = Sandbox::new();
        let first = build_lock(&sandbox.0).unwrap();
        let path = sandbox.0.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _second = build_lock(&path).unwrap();
            sender.send(()).unwrap();
        });
        assert!(receiver.recv_timeout(Duration::from_millis(100)).is_err());
        drop(first);
        receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        worker.join().unwrap();
    }

    /// A desktop entry from before the rename launches `mon-desktop`.
    #[test]
    fn a_program_under_its_former_name_gives_way_to_lumon() {
        let sandbox = Sandbox::new();
        let suffix = env::consts::EXE_SUFFIX;
        let old = sandbox.0.join(format!("mon-desktop{suffix}"));
        let new = sandbox.0.join(format!("lumon{suffix}"));
        fs::write(&old, b"old").unwrap();
        fs::write(&new, b"new").unwrap();
        let entry = format!("[Desktop Entry]\nExec=\"{}\"\n", old.display());
        retire(&sandbox.0).unwrap();
        let exec = entry
            .lines()
            .find_map(|line| line.strip_prefix("Exec=\""))
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap();
        if cfg!(unix) {
            // The old path launches the new app.
            assert_eq!(fs::read(exec).unwrap(), b"new");
            assert_eq!(
                fs::canonicalize(exec).unwrap(),
                fs::canonicalize(&new).unwrap()
            );
        } else {
            assert!(!Path::new(exec).exists());
        }
        // A second build changes nothing and leaves no extra files.
        retire(&sandbox.0).unwrap();
        assert_eq!(
            fs::read_dir(&sandbox.0).unwrap().count(),
            if cfg!(unix) { 2 } else { 1 }
        );
        // A fresh install needs no compatibility link.
        let fresh = Sandbox::new();
        fs::write(fresh.0.join(format!("lumon{suffix}")), b"new").unwrap();
        retire(&fresh.0).unwrap();
        assert_eq!(fs::read_dir(&fresh.0).unwrap().count(), 1);
    }

    #[test]
    fn cleanup_leaves_unrelated_files_and_directories_alone() {
        let sandbox = Sandbox::new();
        let names = vec!["app.exe".to_string()];
        fs::write(sandbox.0.join("app.previous-1-2-3.exe"), b"old").unwrap();
        fs::write(sandbox.0.join("app.previous-notes.exe"), b"keep").unwrap();
        fs::create_dir(sandbox.0.join("app.previous-4-5-6.exe")).unwrap();
        cleanup(&sandbox.0, &names).unwrap();
        assert!(!sandbox.0.join("app.previous-1-2-3.exe").exists());
        assert!(sandbox.0.join("app.previous-notes.exe").exists());
        assert!(sandbox.0.join("app.previous-4-5-6.exe").is_dir());
    }
}
