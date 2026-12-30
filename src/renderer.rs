//! A driver update can replace the user-space libraries while Mutter and the
//! loaded NVIDIA module still use the old release. A buffer the compositor
//! can't import can end the whole Wayland connection, before GTK can retry.
use adw::prelude::*;
use gtk::gdk;
use std::{fs, path::Path};

fn version_mismatch(module: &str, library: &Path) -> bool {
    let Some(driver) = library
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("libEGL_nvidia.so."))
    else {
        return false;
    };
    let module = module.trim();
    let version = |s: &str| {
        s.contains('.')
            && s.split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    };
    version(module) && version(driver) && module != driver
}

pub fn configure() {
    // Check at window creation. The portal and FileManager1 can both have
    // been activated before an upgrade, long before their first window.
    if gtk::major_version() == 4
        && gtk::minor_version() == 24
        && std::env::var_os("GSK_RENDERER").is_none()
        && let Some(display) = gdk::Display::default()
        && display.type_().name() == "GdkWaylandDisplay"
        && let Ok(module) = fs::read_to_string("/sys/module/nvidia/version")
        && let Ok(library) = fs::read_link("/usr/lib/x86_64-linux-gnu/libEGL_nvidia.so.0")
        && version_mismatch(&module, &library)
    {
        // Like Lumen, use GTK 4.24's per-display inspector setting. Changing
        // the process environment here is unsafe and affects launched apps.
        // SAFETY: GTK reads a const char*. The display owns the boxed,
        // NUL-terminated byte array and we are on the GTK thread.
        unsafe { display.set_data("gsk-renderer", *b"cairo\0") };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_different_release_versions_trigger_software_rendering() {
        let installed = Path::new("libEGL_nvidia.so.620.85.02");
        assert!(version_mismatch("620.73.04\n", installed));
        assert!(!version_mismatch("620.85.02\n", installed));
        assert!(!version_mismatch("", installed));
        assert!(!version_mismatch("unknown", installed));
        for file in [
            "libEGL_nvidia.so.0",
            "libEGL_nvidia.so.1..2",
            "libEGL.so.1.1.0",
        ] {
            assert!(!version_mismatch("620.73.04", Path::new(file)));
        }
        assert!(version_mismatch(
            "580.82.09",
            Path::new("/usr/lib/libEGL_nvidia.so.580.95.05")
        ));
    }
}
