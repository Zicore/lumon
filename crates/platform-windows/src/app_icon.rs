//! Embedded executable icons. No code from the executable is run.

use std::ptr::null_mut;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows_sys::Win32::UI::Shell::ExtractIconExW;
use windows_sys::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, HICON};

pub const SIZE: usize = 32;
const BYTES: usize = SIZE * SIZE * 4;

#[derive(Clone)]
pub struct Image {
    /// Straight (not premultiplied) RGBA, top row first.
    pub rgba: Vec<u8>,
}

struct Icon(HICON);
impl Drop for Icon {
    fn drop(&mut self) {
        unsafe {
            DestroyIcon(self.0);
        }
    }
}

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u8,
}

impl Surface {
    fn new() -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: SIZE as i32,
                    biHeight: -(SIZE as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            let previous = SelectObject(dc, bitmap);
            if previous.is_null() || previous as isize == -1 {
                DeleteObject(bitmap);
                DeleteDC(dc);
                return None;
            }
            Some(Self {
                dc,
                bitmap,
                previous,
                bits: bits.cast(),
            })
        }
    }

    fn draw(&self, icon: HICON, background: u8) -> Option<Vec<u8>> {
        unsafe {
            // Synchronize GDI before accessing the DIB's memory directly.
            GdiFlush();
            std::ptr::write_bytes(self.bits, background, BYTES);
            let ok = DrawIconEx(
                self.dc,
                0,
                0,
                icon,
                SIZE as i32,
                SIZE as i32,
                0,
                null_mut(),
                DI_NORMAL,
            );
            GdiFlush();
            (ok != 0).then(|| std::slice::from_raw_parts(self.bits, BYTES).to_vec())
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

/// Returns None for missing resources, inaccessible files or extraction failures.
/// Run this off the UI/collector thread: reading an executable can take time.
pub fn load(path: &str) -> Option<Image> {
    if path.contains('\0') {
        return None;
    }
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let mut handle = null_mut();
    unsafe {
        ExtractIconExW(wide.as_ptr(), 0, &mut handle, null_mut(), 1);
    }
    if handle.is_null() {
        return None;
    }
    let icon = Icon(handle);
    let surface = Surface::new()?;
    let black = surface.draw(icon.0, 0)?;
    let white = surface.draw(icon.0, 255)?;
    Some(Image {
        rgba: composite_rgba(&black, &white),
    })
}

/// Two backgrounds recover alpha for both modern alpha icons and legacy AND masks.
fn composite_rgba(black: &[u8], white: &[u8]) -> Vec<u8> {
    black
        .as_chunks::<4>()
        .0
        .iter()
        .zip(white.as_chunks::<4>().0.iter())
        .flat_map(|(b, w)| {
            let transparency = (0..3)
                .map(|i| w[i].saturating_sub(b[i]))
                .max()
                .unwrap_or(255);
            let alpha = 255 - transparency;
            let straight = |value: u8| {
                if alpha == 0 {
                    0
                } else {
                    (u32::from(value) * 255 / u32::from(alpha)).min(255) as u8
                }
            };
            [straight(b[2]), straight(b[1]), straight(b[0]), alpha]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_opaque_transparent_and_translucent_pixels() {
        assert_eq!(
            composite_rgba(&[30, 20, 10, 0], &[30, 20, 10, 0]),
            [10, 20, 30, 255]
        );
        assert_eq!(
            composite_rgba(&[0, 0, 0, 0], &[255, 255, 255, 0]),
            [0, 0, 0, 0]
        );
        assert_eq!(
            composite_rgba(&[0, 0, 128, 0], &[127, 127, 255, 0]),
            [255, 0, 0, 128]
        );
    }

    #[test]
    fn missing_file_and_nul_return_no_icon() {
        assert!(load("\0").is_none());
        assert!(load("Z:\\not-a-real-icon-fixture.exe").is_none());
    }

    #[test]
    fn extracts_a_windows_executable_icon() {
        let root = std::env::var("SystemRoot").expect("Windows directory");
        let image = load(&format!("{root}\\explorer.exe")).expect("Explorer icon");
        assert_eq!(image.rgba.len(), BYTES);
        assert!(image.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        assert!(image.rgba.as_chunks::<4>().0.iter().any(|p| p[3] < 255));
    }
}
