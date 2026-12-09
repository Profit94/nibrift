//! Registers the bundled interface and wordmark fonts with GTK's Pango font map.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Once;

const FONTS: &[(&str, &[u8])] = &[
    ("Inter-Variable.ttf", include_bytes!("../dist/fonts/Inter-Variable.ttf")),
    ("KodeMono-Variable.ttf", include_bytes!("../dist/fonts/KodeMono-Variable.ttf")),
];

// Keep explicit bundled font requests ahead of user Fontconfig rules that
// prepend a default font whenever a generic family (e.g. via 48-guessfamily.conf) appears.
const FONTCONFIG_PRIORITY: &std::ffi::CStr = c"<?xml version=\"1.0\"?>
<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">
<fontconfig>
  <match target=\"pattern\">
    <test name=\"family\" qual=\"any\"><string>Kode Mono</string></test>
    <edit name=\"family\" mode=\"prepend_first\" binding=\"strong\"><string>Kode Mono</string></edit>
  </match>
  <match target=\"pattern\">
    <test name=\"family\" qual=\"any\"><string>Inter</string></test>
    <edit name=\"family\" mode=\"prepend_first\" binding=\"strong\"><string>Inter</string></edit>
  </match>
</fontconfig>";

#[link(name = "pangocairo-1.0")]
unsafe extern "C" {
    fn pango_cairo_show_layout(cr: *mut std::ffi::c_void, layout: *mut gtk::pango::ffi::PangoLayout);
    fn pango_cairo_layout_path(cr: *mut std::ffi::c_void, layout: *mut gtk::pango::ffi::PangoLayout);
}

#[link(name = "fontconfig")]
unsafe extern "C" {
    fn FcConfigGetCurrent() -> *mut std::ffi::c_void;
    fn FcConfigParseAndLoadFromMemory(
        config: *mut std::ffi::c_void,
        buffer: *const std::ffi::c_char,
        complain: std::ffi::c_int,
    ) -> std::ffi::c_int;
}

#[link(name = "pangoft2-1.0")]
unsafe extern "C" {
    fn pango_fc_font_map_get_config(fcfontmap: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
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

/// Adds the layout's outlines to the current path so they can also be stroked.
pub fn layout_path(cr: &gtk::cairo::Context, layout: &gtk::pango::Layout) {
    use gtk::glib::translate::ToGlibPtr;
    let layout_ptr: *mut gtk::pango::ffi::PangoLayout = layout.to_glib_none().0;
    unsafe {
        pango_cairo_layout_path(cr.to_raw_none().cast(), layout_ptr);
    }
}

/// Writes the bundled fonts to Nibrift's cache directory if needed and registers
/// them on the font map GTK uses to draw labels.
pub fn register(font_map: &pango::FontMap) {
    use gtk::glib::translate::ToGlibPtr;
    use pango::prelude::FontMapExt;
    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        let fm_ptr: *mut pango::ffi::PangoFontMap = font_map.to_glib_none().0;
        let fc_cfg = pango_fc_font_map_get_config(fm_ptr.cast());
        let target = if fc_cfg.is_null() { FcConfigGetCurrent() } else { fc_cfg };
        if !target.is_null() {
            FcConfigParseAndLoadFromMemory(target, FONTCONFIG_PRIORITY.as_ptr(), 1);
        }
    });
    for path in sync_fonts_to_dir(&cache_font_dir()) {
        if let Err(error) = font_map.add_font_file(&path) {
            eprintln!("nibrift: could not load {}: {error}", path.display());
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_fonts_are_valid_ttf() {
        assert!(!FONTS.is_empty());
        for (name, bytes) in FONTS {
            assert!(name.ends_with(".ttf"), "{name} should be a .ttf font");
            assert!(bytes.starts_with(&[0x00, 0x01, 0x00, 0x00]), "{name} missing TTF header");
        }
    }

    #[test]
    fn sync_replaces_stale_fonts() {
        let dir = std::env::temp_dir().join(format!("nibrift-fonts-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let stale = dir.join("DMSans-Regular.ttf");
        fs::write(&stale, b"stale").unwrap();

        let paths = sync_fonts_to_dir(&dir);
        assert_eq!(paths.len(), FONTS.len());
        assert!(!stale.exists(), "stale font file should be removed");
        for (name, bytes) in FONTS {
            assert_eq!(fs::read(dir.join(name)).unwrap(), *bytes);
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
