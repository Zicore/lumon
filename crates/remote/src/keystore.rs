//! Protected storage for private keys (ADR 0005 §3).
//!
//! On Windows, DPAPI binds the key to the signed-in user. A copy is unusable on another account
//! or computer. On Linux, only the service account can read the key (`0600` file in a `0700`
//! directory). Write a new file and rename it to avoid partial writes.

use std::io;
use std::path::Path;

/// Reads the key, returning `None` if it does not exist yet.
pub fn load(file: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(file) {
        Ok(bytes) => unprotect(&bytes).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn store(file: &Path, secret: &[u8]) -> io::Result<()> {
    let protected = protect(secret)?;
    if let Some(dir) = file.parent() {
        create_private_dir(dir)?;
    }
    let temporary = file.with_extension("new");
    let _ = std::fs::remove_file(&temporary);
    write_private(&temporary, &protected)?;
    std::fs::rename(&temporary, file)
}

/// Writes a new file accessible only to its owner.
pub fn write_private(file: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options.open(file)?;
    output.write_all(bytes)?;
    output.sync_all()
}

pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(windows)]
fn protect(secret: &[u8]) -> io::Result<Vec<u8>> {
    dpapi::run(secret, true)
}

#[cfg(windows)]
fn unprotect(bytes: &[u8]) -> io::Result<Vec<u8>> {
    dpapi::run(bytes, false)
}

#[cfg(not(windows))]
fn protect(secret: &[u8]) -> io::Result<Vec<u8>> {
    Ok(secret.to_vec())
}

#[cfg(not(windows))]
fn unprotect(bytes: &[u8]) -> io::Result<Vec<u8>> {
    Ok(bytes.to_vec())
}

#[cfg(windows)]
mod dpapi {
    use std::io;

    use windows_sys::Win32::Foundation::{HLOCAL, LocalFree};
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    pub fn run(input: &[u8], protect: bool) -> io::Result<Vec<u8>> {
        let blob = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(input.len()).map_err(io::Error::other)?,
            pbData: input.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: Both blobs are valid and LocalFree releases the output.
        let ok = unsafe {
            if protect {
                CryptProtectData(
                    &blob,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &blob,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            }
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: Windows wrote `cbData` bytes to `pbData`.
        let bytes =
            unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
        unsafe { LocalFree(output.pbData as HLOCAL) };
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_secret_reads_back_and_is_not_kept_in_the_clear_on_windows() {
        let dir = std::env::temp_dir().join(format!("mon-keystore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("hub.key");
        assert_eq!(load(&file).unwrap(), None);
        store(&file, b"secret key material").unwrap();
        assert_eq!(load(&file).unwrap().unwrap(), b"secret key material");
        let raw = std::fs::read(&file).unwrap();
        if cfg!(windows) {
            assert!(
                !raw.windows(6).any(|window| window == b"secret"),
                "DPAPI schützt den Inhalt"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        // Overwriting replaces the file atomically.
        store(&file, b"other").unwrap();
        assert_eq!(load(&file).unwrap().unwrap(), b"other");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
