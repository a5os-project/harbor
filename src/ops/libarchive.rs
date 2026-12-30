//! Narrow Linux binding to Debian's libarchive runtime. Only allowlisted
//! readers are enabled. The library never creates filesystem entries, runs
//! a command, or chooses a destination. Rust owns every file descriptor.
pub(crate) mod browse;
use super::*;
use std::{
    ffi::{CStr, c_char, c_int, c_uint, c_void},
    io,
    os::fd::AsRawFd,
    ptr::NonNull,
};

type Handle = *mut c_void;

// libarchive converts some member names via the calling thread's C locale.
// Setting this thread only avoids changing unrelated GTK/UI threads and
// prevents non-ASCII names being silently written as empty in a C locale.
unsafe extern "C" {
    fn newlocale(mask: c_int, name: *const c_char, base: Handle) -> Handle;
    fn uselocale(locale: Handle) -> Handle;
    fn freelocale(locale: Handle);
}

struct Utf8Locale {
    old: Handle,
    active: Handle,
}
impl Utf8Locale {
    fn enter() -> Result<Self> {
        // SAFETY: Linux LC_CTYPE_MASK is 1. This private locale is installed
        // only for this synchronous invocation and never crosses threads.
        unsafe {
            let active = newlocale(1, c"C.UTF-8".as_ptr(), std::ptr::null_mut());
            ensure!(!active.is_null(), "Cannot allocate a UTF-8 locale.");
            let old = uselocale(active);
            if old.is_null() {
                freelocale(active);
                bail!("Cannot enable a UTF-8 locale.");
            }
            Ok(Self { old, active })
        }
    }
}
impl Drop for Utf8Locale {
    fn drop(&mut self) {
        // SAFETY: reinstate the previous locale before freeing our own.
        unsafe {
            if !uselocale(self.old).is_null() {
                freelocale(self.active);
            }
        }
    }
}

const REGULAR: c_uint = 0o100000;
const DIRECTORY: c_uint = 0o040000;
const EOF: c_int = 1;

#[link(name = "libarchive.so.13", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn archive_error_string(a: Handle) -> *const c_char;
    fn archive_read_new() -> Handle;
    fn archive_read_support_format_zip(a: Handle) -> c_int;
    fn archive_read_support_format_7zip(a: Handle) -> c_int;
    fn archive_read_support_format_rar(a: Handle) -> c_int;
    fn archive_read_support_format_rar5(a: Handle) -> c_int;
    fn archive_read_support_format_cab(a: Handle) -> c_int;
    fn archive_read_support_format_cpio(a: Handle) -> c_int;
    fn archive_read_support_format_ar(a: Handle) -> c_int;
    fn archive_read_support_format_iso9660(a: Handle) -> c_int;
    fn archive_read_support_format_lha(a: Handle) -> c_int;
    fn archive_read_support_format_xar(a: Handle) -> c_int;
    fn archive_read_support_format_tar(a: Handle) -> c_int;
    fn archive_read_support_format_raw(a: Handle) -> c_int;
    fn archive_read_support_filter_gzip(a: Handle) -> c_int;
    fn archive_read_support_filter_bzip2(a: Handle) -> c_int;
    fn archive_read_support_filter_lzip(a: Handle) -> c_int;
    fn archive_read_support_filter_lz4(a: Handle) -> c_int;
    fn archive_read_support_filter_lzma(a: Handle) -> c_int;
    fn archive_read_support_filter_xz(a: Handle) -> c_int;
    fn archive_read_support_filter_zstd(a: Handle) -> c_int;
    fn archive_read_support_filter_compress(a: Handle) -> c_int;
    fn archive_filter_code(a: Handle, index: c_int) -> c_int;
    fn archive_read_open_fd(a: Handle, fd: c_int, size: usize) -> c_int;
    fn archive_read_set_seek_callback(
        a: Handle,
        seek: unsafe extern "C" fn(Handle, Handle, i64, c_int) -> i64,
    ) -> c_int;
    fn archive_read_open(
        a: Handle,
        data: Handle,
        open: Option<unsafe extern "C" fn(Handle, Handle) -> c_int>,
        read: unsafe extern "C" fn(Handle, Handle, *mut *const c_void) -> isize,
        close: Option<unsafe extern "C" fn(Handle, Handle) -> c_int>,
    ) -> c_int;
    fn archive_read_next_header(a: Handle, entry: *mut Handle) -> c_int;
    fn archive_read_data(a: Handle, data: *mut c_void, len: usize) -> isize;
    fn archive_read_free(a: Handle) -> c_int;
    fn archive_entry_filetype(entry: Handle) -> c_uint;
    fn archive_entry_size(entry: Handle) -> i64;
    fn archive_entry_pathname_utf8(entry: Handle) -> *const c_char;
    fn archive_entry_hardlink(entry: Handle) -> *const c_char;
    fn archive_entry_symlink(entry: Handle) -> *const c_char;
    fn archive_entry_is_encrypted(entry: Handle) -> c_int;
}

struct Archive {
    handle: NonNull<c_void>,
    // The address passed to libarchive stays stable until archive_read_free.
    source: Option<Box<browse::Input>>,
}
impl Drop for Archive {
    fn drop(&mut self) {
        // SAFETY: this wrapper owns the live handle and its matching destructor.
        unsafe {
            archive_read_free(self.handle.as_ptr());
        }
    }
}

impl Archive {
    fn error(&self) -> io::Error {
        // SAFETY: copy the library-owned message before the next operation.
        unsafe {
            let message = archive_error_string(self.handle.as_ptr());
            if message.is_null() {
                return io::Error::other("Archive operation failed");
            }
            io::Error::other(CStr::from_ptr(message).to_string_lossy().into_owned())
        }
    }
    fn check(&self, status: c_int) -> Result<()> {
        // Decline warnings too, particularly filters requiring external tools.
        if status != 0 {
            return Err(self.error().into());
        }
        Ok(())
    }
}

struct Reader(Archive);
impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: the live reader receives only the writable slice's capacity.
        let n = unsafe {
            archive_read_data(self.0.handle.as_ptr(), buf.as_mut_ptr().cast(), buf.len())
        };
        usize::try_from(n).map_err(|_| self.0.error())
    }
}

pub(super) fn raw(suffix: &str) -> bool {
    matches!(
        suffix,
        ".gz" | ".bz2" | ".xz" | ".lz" | ".lzma" | ".lz4" | ".zst" | ".z"
    )
}

fn reader(input: &fs::File, suffix: &str) -> Result<Reader> {
    open_reader(input, suffix, None)
}

fn open_reader(
    input: &fs::File,
    suffix: &str,
    source: Option<Box<browse::Input>>,
) -> Result<Reader> {
    // SAFETY: the new handle is owned immediately, all functions below are
    // reader configuration calls. The caller retains the fd until reader drop.
    unsafe {
        let handle = NonNull::new(archive_read_new()).context("Cannot allocate archive reader")?;
        let mut reader = Archive { handle, source };
        let a = handle.as_ptr();
        let kind = match suffix {
            ".zip" | ".zipx" => archive_read_support_format_zip(a),
            ".7z" => archive_read_support_format_7zip(a),
            ".rar" => {
                reader.check(archive_read_support_format_rar(a))?;
                archive_read_support_format_rar5(a)
            }
            ".tar" | ".tgz" | ".txz" | ".tbz" | ".tbz2" | ".tzst" => {
                archive_read_support_format_tar(a)
            }
            ".ar" | ".deb" => archive_read_support_format_ar(a),
            ".cab" => archive_read_support_format_cab(a),
            ".iso" => archive_read_support_format_iso9660(a),
            ".lha" | ".lzh" => archive_read_support_format_lha(a),
            ".xar" => archive_read_support_format_xar(a),
            s if s.starts_with(".cpio") => archive_read_support_format_cpio(a),
            s if s.starts_with(".tar.") => archive_read_support_format_tar(a),
            s if raw(s) => archive_read_support_format_raw(a),
            _ => bail!("Unsupported archive format."),
        };
        reader.check(kind)?;
        let filter = match suffix.rsplit('.').next() {
            Some("gz" | "tgz") => archive_read_support_filter_gzip(a),
            Some("bz2" | "tbz" | "tbz2") => archive_read_support_filter_bzip2(a),
            Some("xz" | "txz") => archive_read_support_filter_xz(a),
            Some("lz") => archive_read_support_filter_lzip(a),
            Some("lz4") => archive_read_support_filter_lz4(a),
            Some("lzma") => archive_read_support_filter_lzma(a),
            Some("zst" | "tzst") => archive_read_support_filter_zstd(a),
            Some("z") => archive_read_support_filter_compress(a),
            _ => 0,
        };
        reader.check(filter)?;
        if let Some(source) = reader.source.as_deref_mut() {
            let client = std::ptr::from_mut(source).cast();
            reader.check(archive_read_set_seek_callback(a, browse::seek_input))?;
            reader.check(archive_read_open(a, client, None, browse::read_input, None))?;
        } else {
            reader.check(archive_read_open_fd(a, input.as_raw_fd(), 128 * 1024))?;
        }
        if raw(suffix) {
            ensure!(
                archive_filter_code(a, 0) > 0,
                "The compressed stream does not match the file type."
            );
        }
        Ok(Reader(reader))
    }
}

struct Header {
    path: std::path::PathBuf,
    folder: bool,
    unsupported: bool,
    size: u64,
}

impl Reader {
    fn next_header(&mut self) -> Result<Option<(std::path::PathBuf, bool, u64)>> {
        let Some(header) = self.header()? else {
            return Ok(None);
        };
        ensure!(
            !header.unsupported,
            "Archive contains a link or special file."
        );
        Ok(Some((header.path, header.folder, header.size)))
    }

    fn header(&mut self) -> Result<Option<Header>> {
        // SAFETY: libarchive owns the returned entry until next_header. Copy
        // the name now and never retain the pointer past this method.
        unsafe {
            let mut entry = std::ptr::null_mut();
            let status = archive_read_next_header(self.0.handle.as_ptr(), &mut entry);
            if status == EOF {
                return Ok(None);
            }
            self.0.check(status)?;
            ensure!(!entry.is_null(), "Missing archive header.");
            ensure!(
                archive_entry_is_encrypted(entry) == 0,
                "Encrypted members of this archive format are unsupported."
            );
            let kind = archive_entry_filetype(entry);
            let unsupported = !matches!(kind, REGULAR | DIRECTORY)
                || !archive_entry_hardlink(entry).is_null()
                || !archive_entry_symlink(entry).is_null();
            let path = archive_entry_pathname_utf8(entry);
            ensure!(!path.is_null(), "Archive contains an unreadable file name.");
            let path = CStr::from_ptr(path).to_str()?;
            ensure!(!path.is_empty(), "Archive contains an empty file name.");
            Ok(Some(Header {
                path: path.into(),
                folder: kind == DIRECTORY && !unsupported,
                unsupported,
                size: archive_entry_size(entry).max(0) as u64,
            }))
        }
    }
}

pub(super) fn extract(job: &Job, input: &fs::File, suffix: &str, output: &Path) -> Result<()> {
    let _locale = Utf8Locale::enter()?;
    let mut reader = reader(input, suffix)?;
    while let Some((path, is_directory, size)) = reader.next_header()? {
        job.unpack_entry(output, &path, is_directory, size, &mut reader)?;
    }
    Ok(())
}

pub(super) fn decompress(
    job: &Job,
    input: &fs::File,
    suffix: &str,
    parent: &Path,
) -> Result<tempfile::NamedTempFile> {
    let _locale = Utf8Locale::enter()?;
    let mut reader = reader(input, suffix)?;
    reader.next_header()?.context("The archive is empty.")?;
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    job.stream(&mut reader, &mut output)?;
    Ok(output)
}
