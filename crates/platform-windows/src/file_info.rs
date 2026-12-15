//! Display names from EXE version resources. This does not verify signatures.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub company: Option<String>,
    pub description: Option<String>,
}

struct Version {
    // DWORD alignment for the Win32 resource structure.
    data: Vec<u32>,
    size: usize,
}

impl Version {
    fn query(&self, name: &str) -> Option<(*mut c_void, usize)> {
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut ptr = null_mut();
        let mut len = 0;
        // SAFETY: GetFileVersionInfoW initialized the block and the name is NUL-terminated.
        (unsafe { VerQueryValueW(self.data.as_ptr().cast(), name.as_ptr(), &mut ptr, &mut len) }
            != 0)
            .then_some((ptr, len as usize))
    }

    fn bytes(&self, ptr: *mut c_void, len: usize) -> Option<&[u8]> {
        let base = self.data.as_ptr().cast::<u8>();
        let offset = (ptr as usize).checked_sub(base as usize)?;
        if offset.checked_add(len)? > self.size {
            return None;
        }
        // SAFETY: The requested range lies entirely within the resource buffer.
        Some(unsafe { std::slice::from_raw_parts(base.add(offset), len) })
    }

    fn text(&self, language: u16, codepage: u16, field: &str) -> Option<String> {
        let (ptr, chars) = self.query(&format!(
            "\\StringFileInfo\\{language:04x}{codepage:04x}\\{field}"
        ))?;
        let bytes = self.bytes(ptr, chars.checked_mul(2)?)?;
        let text = String::from_utf16_lossy(
            &bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .take_while(|c| *c != 0)
                .collect::<Vec<_>>(),
        );
        let text: String = text.chars().filter(|c| !c.is_control()).take(512).collect();
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    }
}

pub fn load(path: &str) -> Option<Info> {
    if path.contains('\0') {
        return None;
    }
    let name: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    // SAFETY: The filename is valid and NUL-terminated. The optional handle output is unused.
    let size = unsafe { GetFileVersionInfoSizeW(name.as_ptr(), null_mut()) } as usize;
    if size == 0 || size > 4 * 1024 * 1024 {
        return None;
    }
    let mut version = Version {
        data: vec![0; size.div_ceil(4)],
        size,
    };
    // SAFETY: The aligned buffer is at least as large as Windows requested.
    if unsafe {
        GetFileVersionInfoW(
            name.as_ptr(),
            0,
            size as u32,
            version.data.as_mut_ptr().cast(),
        )
    } == 0
    {
        return None;
    }
    let mut languages: Vec<(u16, u16)> = version
        .query("\\VarFileInfo\\Translation")
        .and_then(|(ptr, size)| version.bytes(ptr, size))
        .map(|bytes| {
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .take(64)
                .map(|pair| {
                    (
                        u16::from_le_bytes([pair[0], pair[1]]),
                        u16::from_le_bytes([pair[2], pair[3]]),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    // Some files omit the translation table but still include the standard English string table.
    languages.extend([(0x0409, 1200), (0x0409, 1252)]);
    let mut info = Info::default();
    for (language, codepage) in languages {
        if info.company.is_none() {
            info.company = version.text(language, codepage, "CompanyName");
        }
        if info.description.is_none() {
            info.description = version.text(language, codepage, "FileDescription");
        }
        if info.company.is_some() && info.description.is_some() {
            break;
        }
    }
    (info.company.is_some() || info.description.is_some()).then_some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_windows_executable_and_rejects_missing_or_invalid_paths() {
        let root = std::env::var("SystemRoot").expect("Windows directory");
        let info = load(&format!("{root}\\explorer.exe")).expect("Explorer version resource");
        assert!(
            info.company
                .as_ref()
                .is_some_and(|text| text.contains("Microsoft"))
        );
        assert!(info.description.is_some());
        assert!(load(&format!("{root}\\no-such-mon-version-resource.exe")).is_none());
        assert!(load("broken\0path").is_none());
    }

    #[test]
    fn query_bounds_reject_null_overflow_and_outside_pointers() {
        let version = Version {
            data: vec![0; 4],
            size: 16,
        };
        let ptr = version.data.as_ptr() as *mut c_void;
        assert_eq!(version.bytes(ptr, 16).unwrap().len(), 16);
        assert!(version.bytes(ptr, 17).is_none());
        assert!(version.bytes(ptr, usize::MAX).is_none());
        assert!(
            version
                .bytes(std::ptr::null::<u8>() as *mut c_void, 1)
                .is_none()
        );
    }
}
