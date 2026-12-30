//! Optional file attributes supplied by local filesystems and GVfs.
use gtk::gio;

// GFileInfo::size logs a critical for missing sizes. Keep unknown separate
// from empty, and avoid a typed getter when a backend supplies the wrong type.
pub(crate) fn size(info: &gio::FileInfo) -> Option<u64> {
    (info.attribute_type("standard::size") == gio::FileAttributeType::Uint64)
        .then(|| info.attribute_uint64("standard::size"))
}

// gio-rs returns a GString from attribute_byte_string(), but Unix paths
// need not be UTF-8. Its PathBuf getter needs GIO 2.78 (GTK 4.16 allows 2.76).
pub(crate) fn path(info: &gio::FileInfo, key: &str) -> Option<std::path::PathBuf> {
    use gtk::glib::translate::{ToGlibPtr, from_glib_none};

    if info.attribute_type(key) != gio::FileAttributeType::ByteString {
        return None;
    }
    // SAFETY: GIO owns this NUL-terminated byte string. Copy it into an
    // owned native path while info is borrowed, preserving every byte.
    unsafe {
        from_glib_none(gio::ffi::g_file_info_get_attribute_byte_string(
            info.to_glib_none().0,
            key.to_glib_none().0,
        ))
    }
}

#[test]
fn byte_paths_preserve_native_filenames() {
    use std::os::unix::ffi::OsStrExt;

    let info = gio::FileInfo::new();
    for key in ["trash::orig-path", "thumbnail::path"] {
        assert_eq!(path(&info, key), None);
        info.set_attribute_string(key, "not a byte string");
        assert_eq!(path(&info, key), None);
        info.set_attribute(key, c"/folder/\xff.jpg");
        assert_eq!(
            path(&info, key).unwrap().as_os_str().as_bytes(),
            b"/folder/\xff.jpg"
        );
    }
}
