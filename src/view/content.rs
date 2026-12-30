//! Bounded, opt-in content search for files that are outside the desktop index.
use gtk::{gio, glib, prelude::*};
use std::{
    ffi::OsStr,
    fs::File,
    io::Read,
    path::Path,
    time::{Duration, Instant},
};

const MAX_OFFICE_XML: u64 = 8 * 1024 * 1024;
const MAX_OFFICE: u64 = 32 * 1024 * 1024;
const MAX_STREAM: u64 = 128 * 1024 * 1024;
const BLOCK: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Text,
    Office,
    Pdf,
}

fn format(mime: &str) -> Option<Format> {
    if mime == "application/pdf" {
        Some(Format::Pdf)
    } else if mime.starts_with("application/vnd.oasis.opendocument.")
        || mime.starts_with("application/vnd.openxmlformats-officedocument.")
    {
        Some(Format::Office)
    } else if mime.starts_with("text/") || gio::content_type_is_a(mime, "text/plain") {
        Some(Format::Text)
    } else {
        None
    }
}

fn open(path: &Path, limit: u64) -> Option<File> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = File::from(rustix::fs::open(path, flags, Mode::empty()).ok()?);
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.len() <= limit).then_some(file)
}

pub(crate) fn office_document(mime: &str) -> bool {
    format(mime) == Some(Format::Office)
}

pub(crate) async fn office_preview(file: &gio::File, limit: usize) -> Option<String> {
    if !file.has_uri_scheme("file") {
        return None;
    }
    let path = file.path()?;
    gio::spawn_blocking(move || {
        let mut text = office_text(open(&path, MAX_OFFICE)?)?;
        if text.trim().is_empty() {
            return None;
        }
        if text.len() > limit {
            let mut end = limit;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push_str("\n\n… Preview truncated");
        }
        Some(text)
    })
    .await
    .ok()?
}

fn office_text(file: File) -> Option<String> {
    let mut archive = zip::ZipArchive::new(file).ok()?;
    if archive.len() > 4096 {
        return None;
    }
    let mut remaining = MAX_OFFICE_XML;
    let mut text = String::new();
    for i in 0..archive.len() {
        let entry = archive.by_index(i).ok()?;
        let name = entry.name().ok()?;
        if !matches!(
            name.as_ref(),
            "content.xml" | "word/document.xml" | "xl/sharedStrings.xml"
        ) && !(name.ends_with(".xml")
            && (name.starts_with("ppt/slides/slide") || name.starts_with("xl/worksheets/sheet")))
        {
            continue;
        }
        if entry.size() > remaining {
            return None;
        }
        let mut xml = String::new();
        entry.take(remaining + 1).read_to_string(&mut xml).ok()?;
        remaining = remaining.checked_sub(xml.len() as u64)?;
        let doc = roxmltree::Document::parse_with_options(
            &xml,
            roxmltree::ParsingOptions {
                nodes_limit: 150_000,
                ..Default::default()
            },
        )
        .ok()?;
        for node in doc.descendants().filter(|n| n.is_text()) {
            text.push_str(node.text()?);
            text.push(' ');
        }
    }
    Some(text)
}

// Dropping a tab or changing the query also ends the in-flight parser.
struct Parser(gio::Subprocess);
impl Drop for Parser {
    fn drop(&mut self) {
        if self.0.identifier().is_some() {
            self.0.force_exit();
        }
    }
}

// The parent view drops the search future on every new query. A detached
// spawn_blocking task otherwise keeps reading the previous file to completion.
struct Scan(gio::Cancellable);
impl Drop for Scan {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn scan(
    input: impl Read,
    terms: Vec<String>,
    cancel: &gio::Cancellable,
    deadline: Instant,
) -> bool {
    let mut pending = terms.into_iter().map(glib::casefold).collect::<Vec<_>>();
    let overlap = pending
        .iter()
        .map(|t| t.len())
        .max()
        .unwrap_or(0)
        .saturating_sub(1);
    let mut input = input.take(MAX_STREAM);
    let mut bytes = vec![0; BLOCK + 3];
    let mut carry = 0;
    let mut window = String::new();
    loop {
        if cancel.is_cancelled() || Instant::now() >= deadline {
            return false;
        }
        let Ok(n) = input.read(&mut bytes[carry..carry + BLOCK]) else {
            return false;
        };
        if n == 0 || cancel.is_cancelled() {
            return false;
        }
        let len = carry + n;
        // Hold an incomplete UTF-8 sequence for the next block. Invalid
        // encoded bytes elsewhere keep the previous lossy text behavior.
        let end = match std::str::from_utf8(&bytes[..len]) {
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            _ => len,
        };
        let chunk = String::from_utf8_lossy(&bytes[..end]);
        if chunk.is_ascii() {
            let from = window.len();
            window.push_str(&chunk);
            window[from..].make_ascii_lowercase();
        } else {
            // Unicode case folding is independent of the block boundary,
            // including final sigma and characters that expand to two letters.
            for (i, part) in chunk.split('\0').enumerate() {
                if i > 0 {
                    window.push('\0');
                }
                window.push_str(&glib::casefold(part));
            }
        }
        pending.retain(|term| !window.contains(term.as_str()));
        if pending.is_empty() {
            return !cancel.is_cancelled() && Instant::now() < deadline;
        }
        let first = window.floor_char_boundary(window.len().saturating_sub(overlap));
        window.drain(..first);
        bytes.copy_within(end..len, 0);
        carry = len - end;
    }
}

async fn stream_matches(input: impl Read + Send + 'static, terms: Vec<String>) -> bool {
    let guard = Scan(gio::Cancellable::new());
    let cancel = guard.0.clone();
    let deadline = Instant::now() + TIMEOUT;
    let worker = gio::spawn_blocking(move || scan(input, terms, &cancel, deadline));
    matches!(
        glib::future_with_timeout(TIMEOUT, worker).await,
        Ok(Ok(true))
    )
}

async fn pdf_matches(file: File, terms: Vec<String>) -> Option<bool> {
    let (reader, writer) = std::io::pipe().ok()?;
    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::STDERR_SILENCE);
    launcher.take_stdin_fd(Some(file.into()));
    launcher.take_stdout_fd(Some(writer.into()));
    // Only the child is limited. Keep the post-fork setup free of allocations.
    launcher.set_child_setup(|| {
        use rustix::process::{Resource, Rlimit, setrlimit};
        for (resource, maximum) in [
            (Resource::Cpu, TIMEOUT.as_secs()),
            (Resource::As, 512 << 20),
        ] {
            let limit = Some(maximum);
            let _ = setrlimit(
                resource,
                Rlimit {
                    current: limit,
                    maximum: limit,
                },
            );
        }
    });
    let args = ["pdftotext", "-enc", "UTF-8", "-", "-"].map(OsStr::new);
    let _parser = Parser(launcher.spawn(&args).ok()?);
    drop(launcher); // Release the parent's pipe writer so the worker sees EOF.
    Some(stream_matches(reader, terms).await)
}

pub(crate) async fn matches(file: &gio::File, info: &gio::FileInfo, terms: &[&str]) -> bool {
    if !file.has_uri_scheme("file")
        || info.boolean("standard::is-symlink")
        || !info.has_attribute("standard::type")
        || !info.has_attribute("standard::content-type")
        || info.file_type() != gio::FileType::Regular
    {
        return false;
    }
    let Some(kind) = info.content_type().and_then(|mime| format(&mime)) else {
        return false;
    };
    let limit = match kind {
        Format::Text => u64::MAX, // Scan a bounded prefix even for larger logs.
        Format::Office => MAX_OFFICE,
        Format::Pdf => MAX_STREAM,
    };
    if terms.len() > 256 || terms.iter().map(|term| term.len()).sum::<usize>() > BLOCK {
        return false;
    }
    // Enumeration may omit these optional attributes. The descriptor check
    // in open() is authoritative even when metadata is missing or stale.
    if crate::file_info::size(info).is_some_and(|size| size > limit) {
        return false;
    }
    let Some(path) = file.path() else {
        return false;
    };
    let Ok(Some(input)) = gio::spawn_blocking(move || open(&path, limit)).await else {
        return false;
    };
    let terms = terms.iter().map(|t| t.to_string()).collect::<Vec<_>>();
    match kind {
        Format::Text => stream_matches(input, terms).await,
        Format::Pdf => pdf_matches(input, terms).await.unwrap_or(false),
        Format::Office => gio::spawn_blocking(move || {
            office_text(input).is_some_and(|text| {
                let lower = text.to_lowercase();
                terms.iter().all(|term| lower.contains(term))
            })
        })
        .await
        .unwrap_or(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Seek, Write},
        os::unix::fs::symlink,
    };

    #[test]
    fn office_search_reads_body_but_skips_properties_and_markup() {
        let mut zip = zip::ZipWriter::new(tempfile::tempfile().unwrap());
        for (name, data) in [
            ("docProps/core.xml", "<author>private</author>"),
            ("word/document.xml", "<doc><p>Harbor &amp; Sea</p></doc>"),
            ("ppt/slides/slide1.xml", "<slide>Fjord</slide>"),
            ("xl/sharedStrings.xml", "<cell>Waves</cell>"),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        let mut file = zip.finish().unwrap();
        file.rewind().unwrap();
        assert_eq!(office_text(file).unwrap(), "Harbor & Sea Fjord Waves ");
    }

    #[test]
    fn content_scan_rechecks_type_and_size_when_opening() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("note");
        let link = dir.path().join("link");
        std::fs::write(&data, b"example").unwrap();
        symlink(&data, &link).unwrap();
        assert!(open(&data, 7).is_some());
        assert!(open(&data, 6).is_none());
        assert!(open(&link, 7).is_none());
        assert!(open(dir.path(), 7).is_none());
    }

    #[test]
    fn streams_split_unicode_terms_and_stops_early() {
        let mut data = vec![b' '; BLOCK - 3];
        data.extend_from_slice("Harbor".as_bytes());
        data.resize(BLOCK * 2 - 5, b' ');
        // The two bytes of ß are in different blocks.
        data.extend_from_slice("Straße ⛵".as_bytes());
        data.resize(BLOCK * 4, b' ');
        let mut input = std::io::Cursor::new(data);
        assert!(scan(
            &mut input,
            vec!["⛵".into(), "STRASSE".into(), "harbor".into()],
            &gio::Cancellable::new(),
            Instant::now() + TIMEOUT,
        ));
        assert_eq!(input.position(), 3 * BLOCK as u64);
    }

    #[test]
    fn large_text_matches_after_eight_mib() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.seek(std::io::SeekFrom::Start(9 << 20)).unwrap();
        file.write_all("Øresund".as_bytes()).unwrap();
        let info = gio::FileInfo::new();
        info.set_file_type(gio::FileType::Regular);
        info.set_content_type("text/plain");
        // Some directory enumerators omit both size and is-symlink.
        let source = gio::File::for_path(file.path());
        assert!(glib::MainContext::new().block_on(matches(&source, &info, &["øresund"])));
    }

    #[test]
    fn cancelling_a_query_stops_a_worker_after_the_in_flight_read() {
        use std::{
            sync::mpsc,
            task::{Context, Waker},
        };
        struct BusyReader {
            reads: mpsc::Sender<()>,
            release: mpsc::Receiver<()>,
        }
        impl Read for BusyReader {
            fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
                self.reads.send(()).unwrap();
                self.release.recv_timeout(TIMEOUT).unwrap();
                data[0] = b'x';
                Ok(1)
            }
        }
        let (reads, observed) = mpsc::channel();
        let (resume, release) = mpsc::channel();
        glib::MainContext::new()
            .with_thread_default(|| {
                let mut query = Box::pin(stream_matches(
                    BusyReader { reads, release },
                    vec!["unseen".to_owned()],
                ));
                assert!(
                    query
                        .as_mut()
                        .poll(&mut Context::from_waker(Waker::noop()))
                        .is_pending()
                );
                observed.recv_timeout(TIMEOUT).unwrap();
                drop(query);
                resume.send(()).unwrap();
                assert!(matches!(
                    observed.recv_timeout(TIMEOUT),
                    Err(mpsc::RecvTimeoutError::Disconnected)
                ));
            })
            .unwrap();
    }

    #[test]
    fn pdf_matches_after_page_one_hundred() {
        if glib::find_program_in_path("pdftotext").is_none() {
            return;
        }
        let mut file = tempfile::tempfile().unwrap();
        let mut offsets = Vec::new();
        writeln!(file, "%PDF-1.4").unwrap();
        let mut object = |body: &str| {
            offsets.push(file.stream_position().unwrap());
            writeln!(file, "{} 0 obj\n{body}\nendobj", offsets.len()).unwrap();
        };
        object("<< /Type /Catalog /Pages 2 0 R >>");
        let kids = (6..=106).map(|id| format!("{id} 0 R ")).collect::<String>();
        object(&format!(
            "<< /Type /Pages /Count 101 /Kids [{kids}] /MediaBox [0 0 300 300] /Resources << /Font << /F1 3 0 R >> >> >>"
        ));
        object("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
        for text in ["Early", "Lighthouse"] {
            let stream = format!("BT /F1 12 Tf 25 100 Td ({text}) Tj ET\n");
            object(&format!(
                "<< /Length {} >>\nstream\n{stream}endstream",
                stream.len()
            ));
        }
        for page in 1..=101 {
            let id = if page == 101 { 5 } else { 4 };
            object(&format!(
                "<< /Type /Page /Parent 2 0 R /Contents {id} 0 R >>"
            ));
        }
        let xref = file.stream_position().unwrap();
        writeln!(file, "xref\n0 107\n0000000000 65535 f ").unwrap();
        for offset in offsets {
            writeln!(file, "{offset:010} 00000 n ").unwrap();
        }
        writeln!(
            file,
            "trailer\n<< /Size 107 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
        )
        .unwrap();
        file.rewind().unwrap();
        let result = glib::MainContext::new()
            .block_on(pdf_matches(file, vec!["lighthouse".into(), "early".into()]));
        assert_eq!(result, Some(true));
    }
}
