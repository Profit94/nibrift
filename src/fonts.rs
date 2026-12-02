//! Registers the bundled Manrope fonts with Fontconfig so Nibrift renders with
//! a consistent, self-contained typeface without relying on installed fonts.

use std::fs;
use std::path::{Path, PathBuf};

const FONTS: &[(&str, &[u8])] = &[
    ("Manrope-Regular.ttf", include_bytes!("../dist/fonts/Manrope-Regular.ttf")),
    ("Manrope-Medium.ttf", include_bytes!("../dist/fonts/Manrope-Medium.ttf")),
    ("Manrope-SemiBold.ttf", include_bytes!("../dist/fonts/Manrope-SemiBold.ttf")),
    ("Manrope-Bold.ttf", include_bytes!("../dist/fonts/Manrope-Bold.ttf")),
];

#[cfg(target_os = "linux")]
#[link(name = "fontconfig")]
unsafe extern "C" {
    fn FcConfigAppFontAddFile(
        config: *mut std::ffi::c_void,
        file: *const std::ffi::c_char,
    ) -> i32;
}

#[link(name = "pangocairo-1.0")]
unsafe extern "C" {
    fn pango_cairo_show_layout(cr: *mut std::ffi::c_void, layout: *mut gtk::pango::ffi::PangoLayout);
}

/// Renders a Pango layout onto a Cairo context using the widget's resolved CSS
/// font stack and weights.
pub fn show_layout(cr: &gtk::cairo::Context, layout: &gtk::pango::Layout) {
    use gtk::glib::translate::ToGlibPtr;
    let layout_ptr: *mut gtk::pango::ffi::PangoLayout = layout.to_glib_none().0;
    unsafe {
        pango_cairo_show_layout(cr.to_raw_none().cast(), layout_ptr);
    }
}

/// Writes the bundled fonts to Nibrift's cache directory if needed and registers
/// them for this process's Fontconfig instance.
pub fn register() {
    for path in sync_fonts_to_dir(&cache_font_dir()) {
        add_app_font(&path);
    }
}

fn sync_fonts_to_dir(dir: &Path) -> Vec<PathBuf> {
    if fs::create_dir_all(dir).is_err() {
        return Vec::new();
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !FONTS.iter().any(|(expected, _)| name == *expected) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    let mut paths = Vec::with_capacity(FONTS.len());
    for (name, bytes) in FONTS {
        let path = dir.join(name);
        let up_to_date = fs::read(&path).is_ok_and(|existing| existing == *bytes);
        if !up_to_date && fs::write(&path, bytes).is_err() {
            continue;
        }
        paths.push(path);
    }
    paths
}

fn cache_font_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("nibrift")
        .join("fonts")
}

#[cfg(target_os = "linux")]
fn add_app_font(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // Null selects the current default Fontconfig configuration for this process.
    unsafe { FcConfigAppFontAddFile(std::ptr::null_mut(), c_path.as_ptr()) != 0 }
}

#[cfg(not(target_os = "linux"))]
fn add_app_font(_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_fonts_are_valid_ttf() {
        assert_eq!(FONTS.len(), 4);
        for (name, bytes) in FONTS {
            assert!(name.ends_with(".ttf"), "{name} should be a .ttf font");
            assert!(bytes.starts_with(&[0x00, 0x01, 0x00, 0x00]), "{name} missing TTF header");
        }
    }

    #[test]
    fn sync_replaces_stale_fonts_and_registers() {
        let dir = std::env::temp_dir().join(format!("nibrift-fonts-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let stale = dir.join("DMSans-Regular.ttf");
        fs::write(&stale, b"stale").unwrap();

        let paths = sync_fonts_to_dir(&dir);
        assert_eq!(paths.len(), FONTS.len());
        assert!(!stale.exists(), "stale font file should be removed");
        for path in &paths {
            assert!(path.is_file());
            #[cfg(target_os = "linux")]
            assert!(add_app_font(path), "fontconfig should accept {}", path.display());
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
