//! On Linux, the child gets its own process group and a memory limit before launch. It exits with
//! the app and cannot create other processes. The host verifies and executes the same sealed,
//! immutable copy in memory.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use super::COMMIT_LIMIT;

pub const ELEVATED: &str = "the app runs as root; extensions start only without root rights";

/// The extension's process group. Terminate it as a unit.
pub struct Contained {
    group: libc::pid_t,
}

/// Whether this process runs as root.
pub fn is_elevated() -> Result<bool, String> {
    Ok(unsafe { libc::geteuid() } == 0)
}

/// Copies the executable into an anonymous memory file and seals it against changes. Verification
/// and execution use this copy, so later changes to the disk file have no effect.
pub fn open_entry(path: &Path) -> std::io::Result<File> {
    use std::io::{Seek, SeekFrom};
    use std::os::fd::FromRawFd;
    /// Request an executable file explicitly on Linux 6.3 and later, where `vm.memfd_noexec` can
    /// change the default.
    const MFD_EXEC: libc::c_uint = 0x0010;
    let mut source = File::open(path)?;
    let name = c"mon-plugin";
    let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
    let mut fd = unsafe { libc::memfd_create(name.as_ptr(), flags | MFD_EXEC) };
    if fd < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL) {
        // Older kernels lack this flag and create executable memory files by default.
        fd = unsafe { libc::memfd_create(name.as_ptr(), flags) };
    }
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut copy = unsafe { File::from_raw_fd(fd) };
    std::io::copy(&mut source, &mut copy)?;
    let seals = libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
    if unsafe { libc::fcntl(copy.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    copy.seek(SeekFrom::Start(0))?;
    Ok(copy)
}

/// `struct sock_filter` from `linux/filter.h`.
#[repr(C)]
#[derive(Clone, Copy)]
struct SockFilter {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

/// `struct sock_fprog`.
#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

/// `BPF_LD | BPF_W | BPF_ABS`. The first two constants are zero.
const BPF_LD_W_ABS: u16 = 0x20;
const BPF_JMP_JEQ_K: u16 = 0x05 | 0x10;
const BPF_JMP_JSET_K: u16 = 0x05 | 0x40;
const BPF_JMP_JGE_K: u16 = 0x05 | 0x30;
const BPF_RET_K: u16 = 0x06;
const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
const SECCOMP_MODE_FILTER: libc::c_ulong = 2;
/// Fields of `struct seccomp_data` for the syscall number, architecture and low word of the first
/// argument.
const DATA_NR: u32 = 0;
const DATA_ARCH: u32 = 4;
const DATA_ARG0: u32 = 16;
const CLONE_THREAD: u32 = 0x0001_0000;

const fn load(offset: u32) -> SockFilter {
    SockFilter {
        code: BPF_LD_W_ABS,
        jt: 0,
        jf: 0,
        k: offset,
    }
}

const fn jeq(value: u32, jt: u8, jf: u8) -> SockFilter {
    SockFilter {
        code: BPF_JMP_JEQ_K,
        jt,
        jf,
        k: value,
    }
}

const fn ret(value: u32) -> SockFilter {
    SockFilter {
        code: BPF_RET_K,
        jt: 0,
        jf: 0,
        k: value,
    }
}

/// The seccomp filter allows threads but blocks new processes. It permits `clone` only with
/// `CLONE_THREAD` and denies `fork` and `vfork`. Returning `ENOSYS` for `clone3` makes libc fall
/// back to `clone` for threads so the filter can check the flags. An architecture mismatch
/// terminates the process immediately. The filter also rejects x32 calls, which share the
/// architecture ID but set bit 30 in the syscall number.
fn filter() -> Option<Vec<SockFilter>> {
    let deny = ret(SECCOMP_RET_ERRNO | libc::EPERM as u32);
    let enosys = ret(SECCOMP_RET_ERRNO | libc::ENOSYS as u32);
    let allow = ret(SECCOMP_RET_ALLOW);
    let thread_only = SockFilter {
        code: BPF_JMP_JSET_K,
        jt: 0,
        jf: 1,
        k: CLONE_THREAD,
    };
    #[cfg(target_arch = "x86_64")]
    {
        const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;
        const X32_SYSCALL_BIT: u32 = 0x4000_0000;
        Some(vec![
            load(DATA_ARCH),
            jeq(AUDIT_ARCH_X86_64, 1, 0),
            ret(SECCOMP_RET_KILL_PROCESS),
            load(DATA_NR),
            SockFilter {
                code: BPF_JMP_JGE_K,
                jt: 8,
                jf: 0,
                k: X32_SYSCALL_BIT,
            },
            jeq(libc::SYS_clone3 as u32, 8, 0),
            jeq(libc::SYS_clone as u32, 3, 0),
            jeq(libc::SYS_fork as u32, 5, 0),
            jeq(libc::SYS_vfork as u32, 4, 0),
            allow,
            load(DATA_ARG0),
            thread_only,
            allow,
            deny,
            enosys,
        ])
    }
    #[cfg(target_arch = "aarch64")]
    {
        const AUDIT_ARCH_AARCH64: u32 = 0xC000_00B7;
        Some(vec![
            load(DATA_ARCH),
            jeq(AUDIT_ARCH_AARCH64, 1, 0),
            ret(SECCOMP_RET_KILL_PROCESS),
            load(DATA_NR),
            jeq(libc::SYS_clone3 as u32, 6, 0),
            jeq(libc::SYS_clone as u32, 1, 0),
            allow,
            load(DATA_ARG0),
            thread_only,
            allow,
            deny,
            enosys,
        ])
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = (deny, enosys, allow, thread_only);
        None
    }
}

/// Executes the open, verified file. Before execution, the child sets up its process group,
/// parent death signal, memory limit, no-new-privileges flag and filter.
pub fn command(path: &Path, entry: &File) -> Result<Command, String> {
    let filter = filter().ok_or("extensions are not supported on this processor architecture")?;
    let parent = unsafe { libc::getpid() };
    let mut command = Command::new(format!("/proc/self/fd/{}", entry.as_raw_fd()));
    command.arg0(path).process_group(0);
    // Use only operations permitted after `fork`. Avoid allocation and locking.
    unsafe {
        command.pre_exec(move || {
            let fail = || Err(std::io::Error::last_os_error());
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return fail();
            }
            // If the app exited before the signal was configured, no parent remains to clean up.
            if libc::getppid() != parent {
                libc::_exit(1);
            }
            let limit = libc::rlimit {
                rlim_cur: COMMIT_LIMIT as libc::rlim_t,
                rlim_max: COMMIT_LIMIT as libc::rlim_t,
            };
            if libc::setrlimit(libc::RLIMIT_DATA, &limit) != 0 {
                return fail();
            }
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return fail();
            }
            let program = SockFprog {
                len: filter.len() as u16,
                filter: filter.as_ptr(),
            };
            if libc::prctl(
                libc::PR_SET_SECCOMP,
                SECCOMP_MODE_FILTER,
                &raw const program,
            ) != 0
            {
                return fail();
            }
            Ok(())
        });
    }
    Ok(command)
}

type Request = (Command, std::sync::mpsc::Sender<std::io::Result<Child>>);

/// Launch from a dedicated thread that lives as long as the host. `PR_SET_PDEATHSIG` tracks the
/// creating thread, so an early thread exit would also terminate the extension.
pub fn spawn(command: Command) -> std::io::Result<Child> {
    static SPAWNER: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<Request>>> =
        std::sync::OnceLock::new();
    let spawner = SPAWNER.get_or_init(|| {
        let (sender, requests) = std::sync::mpsc::channel::<Request>();
        std::thread::Builder::new()
            .name("plugin-spawner".to_string())
            .spawn(move || {
                // A static variable holds the sender, so this loop never ends.
                while let Ok((mut command, reply)) = requests.recv() {
                    let _ = reply.send(command.spawn());
                }
            })
            .expect("Thread starten");
        std::sync::Mutex::new(sender)
    });
    let (reply, answer) = std::sync::mpsc::channel();
    spawner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .send((command, reply))
        .map_err(|_| std::io::Error::other("spawner ended"))?;
    answer
        .recv()
        .map_err(|_| std::io::Error::other("spawner ended"))?
}

/// The process joined its group and set limits before executing the extension.
pub fn contain(child: &Child) -> Result<Contained, String> {
    let group = libc::pid_t::try_from(child.id()).map_err(|error| error.to_string())?;
    Ok(Contained { group })
}

fn kill_group(contained: &Contained) {
    unsafe { libc::killpg(contained.group, libc::SIGKILL) };
}

/// Terminates the group without waiting. A dedicated thread reaps the child.
pub fn end(contained: Contained, mut child: Child) {
    kill_group(&contained);
    let _ = std::thread::Builder::new()
        .name("plugin-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
}

/// Terminates the group and waits up to `wait` for it to exit.
pub fn end_and_wait(contained: Contained, mut child: Child, wait: Duration) {
    kill_group(&contained);
    let until = Instant::now() + wait;
    while Instant::now() < until {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Evaluates the filter as the kernel would, using the syscall number, architecture and first
    /// argument.
    fn run(program: &[SockFilter], nr: u32, arch: u32, arg0: u32) -> u32 {
        let mut accumulator = 0u32;
        let mut pc = 0usize;
        loop {
            let op = program[pc];
            pc += 1;
            match op.code {
                BPF_LD_W_ABS => {
                    accumulator = match op.k {
                        DATA_NR => nr,
                        DATA_ARCH => arch,
                        DATA_ARG0 => arg0,
                        other => panic!("Feld {other}"),
                    }
                }
                BPF_JMP_JEQ_K | BPF_JMP_JSET_K | BPF_JMP_JGE_K => {
                    let taken = match op.code {
                        BPF_JMP_JEQ_K => accumulator == op.k,
                        BPF_JMP_JSET_K => accumulator & op.k != 0,
                        _ => accumulator >= op.k,
                    };
                    pc += usize::from(if taken { op.jt } else { op.jf });
                }
                BPF_RET_K => return op.k,
                other => panic!("Befehl {other:#x}"),
            }
        }
    }

    #[test]
    fn threads_are_allowed_and_new_processes_are_not() {
        let program = filter().expect("unterstützte Architektur");
        #[cfg(target_arch = "x86_64")]
        let arch = 0xC000_003E;
        #[cfg(target_arch = "aarch64")]
        let arch = 0xC000_00B7;
        let eperm = SECCOMP_RET_ERRNO | libc::EPERM as u32;
        let clone = libc::SYS_clone as u32;
        assert_eq!(
            run(&program, clone, arch, CLONE_THREAD | 0x0f00),
            SECCOMP_RET_ALLOW
        );
        assert_eq!(run(&program, clone, arch, 0x11), eperm, "fork über clone");
        assert_eq!(
            run(&program, libc::SYS_clone3 as u32, arch, 0),
            SECCOMP_RET_ERRNO | libc::ENOSYS as u32
        );
        assert_eq!(
            run(&program, libc::SYS_read as u32, arch, 0),
            SECCOMP_RET_ALLOW
        );
        assert_eq!(
            run(&program, clone, 0x4000_0003, 0),
            SECCOMP_RET_KILL_PROCESS
        );
        #[cfg(target_arch = "x86_64")]
        {
            assert_eq!(run(&program, libc::SYS_fork as u32, arch, 0), eperm);
            assert_eq!(run(&program, libc::SYS_vfork as u32, arch, 0), eperm);
            // x32 shares the architecture ID and sets bit 30 in the syscall number.
            for nr in [clone, libc::SYS_fork as u32, libc::SYS_read as u32] {
                assert_eq!(run(&program, nr | 0x4000_0000, arch, CLONE_THREAD), eperm);
            }
        }
    }

    /// Overwriting the disk file after verification still launches the verified copy.
    #[test]
    fn the_checked_copy_runs_even_if_the_file_changes_afterwards() {
        use std::io::Read;
        let dir = std::env::temp_dir().join(format!("mon-plugin-seal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("program");
        std::fs::copy("/bin/true", &program).unwrap();
        let mut entry = open_entry(&program).unwrap();
        let mut checked = Vec::new();
        entry.read_to_end(&mut checked).unwrap();
        assert_eq!(checked, std::fs::read("/bin/true").unwrap());
        // Overwrite the existing file in place.
        std::fs::write(&program, std::fs::read("/bin/false").unwrap()).unwrap();
        let mut command = Command::new(format!("/proc/self/fd/{}", entry.as_raw_fd()));
        command.arg0(&program);
        let status = spawn(command).unwrap().wait().unwrap();
        assert!(
            status.success(),
            "die geänderte Datei lief statt der geprüften"
        );
        // The copy itself is immutable.
        use std::io::Write;
        assert!(entry.write_all(b"x").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
