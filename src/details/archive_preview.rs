//! Read names and sizes only. No member is opened, extracted or used as a path.
use gtk::{gio, glib, prelude::*};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const ROWS: usize = 5;
const MAX_READ: u64 = 4 << 20;
const HEADER_MIB: usize = 16;

#[derive(Default)]
struct Contents {
    rows: Vec<(String, Option<u64>)>,
    count: usize,
    partial: bool,
}

impl Contents {
    fn add(&mut self, name: &str, directory: bool, size: u64) {
        self.count += 1;
        if self.rows.len() == ROWS {
            return;
        }
        let name: String = name
            .trim_start_matches("./")
            .trim_end_matches(['/', '\\'])
            .chars()
            .take(256)
            .map(|c| match c {
                '\\' => '/',
                '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '�',
                c if c.is_control() => '�',
                c => c,
            })
            .collect();
        self.rows.push((name, (!directory).then_some(size)));
    }

    fn widget(self) -> gtk::Widget {
        let panel = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .spacing(10)
            .margin_start(12)
            .margin_end(12)
            .margin_top(10)
            .margin_bottom(10)
            .build();
        panel.append(
            &gtk::Label::builder()
                .label("Archive contents")
                .css_classes(["heading"])
                .xalign(0.)
                .build(),
        );
        for (name, size) in self.rows {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 9);
            let image = if size.is_none() {
                gtk::Image::from_icon_name("folder")
            } else {
                let (kind, _) = gio::content_type_guess(Some(&name), None);
                gtk::Image::from_gicon(&gio::content_type_get_icon(&kind))
            };
            image.set_pixel_size(21);
            row.append(&image);
            row.append(
                &gtk::Label::builder()
                    .label(&name)
                    .tooltip_text(&name)
                    .hexpand(true)
                    .xalign(0.)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .max_width_chars(24)
                    .build(),
            );
            if let Some(size) = size {
                row.append(
                    &gtk::Label::builder()
                        .label(glib::format_size(size))
                        .css_classes(["dim-label", "caption", "numeric"])
                        .build(),
                );
            }
            panel.append(&row);
        }
        let note = if self.partial {
            Some("Partial preview".to_owned())
        } else if self.count > ROWS {
            Some(format!("+ {} more", self.count - ROWS))
        } else if self.count == 0 {
            Some("Empty archive".to_owned())
        } else {
            None
        };
        if let Some(note) = note {
            panel.append(
                &gtk::Label::builder()
                    .label(note)
                    .xalign(0.)
                    .css_classes(["caption", "dim-label"])
                    .build(),
            );
        }
        panel.upcast()
    }
}

// Bound both physical reads and the amount decompressed while skipping over
// TAR members. A budget error must not look like the end of the archive.
struct Limited<R> {
    stream: io::Take<R>,
    start: Instant,
}
impl<R: Read> Limited<R> {
    fn new(inner: R) -> Self {
        Self {
            stream: inner.take(MAX_READ),
            start: Instant::now(),
        }
    }
}
impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.stream.limit() == 0 || self.start.elapsed() > Duration::from_secs(1) {
            return Err(io::Error::other("Preview limit reached"));
        }
        self.stream.read(buf)
    }
}
impl<R: Read + Seek> Seek for Limited<R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.stream.get_mut().seek(position)
    }
}

// A ZIP central directory has a count and a seekable table. Read only the
// first five names, even if the archive claims millions of members.
fn zip(mut file: Limited<File>) -> Option<Contents> {
    let length = file.seek(SeekFrom::End(0)).ok()?;
    let tail_len = length.min(22 + u16::MAX as u64);
    file.seek(SeekFrom::Start(length - tail_len)).ok()?;
    let mut tail = vec![0; tail_len as usize];
    file.read_exact(&mut tail).ok()?;
    let word = |x: &[u8], i| u16::from_le_bytes([x[i], x[i + 1]]) as usize;
    let int = |x: &[u8], i| u32::from_le_bytes([x[i], x[i + 1], x[i + 2], x[i + 3]]) as u64;
    let (position, end) = tail
        .windows(22)
        .enumerate()
        .rev()
        .find(|(i, h)| h.starts_with(b"PK\x05\x06") && i + 22 + word(h, 20) == tail.len())?;
    if int(end, 4) != 0 || word(end, 8) != word(end, 10) {
        return None;
    }
    let count = word(end, 10);
    let mut offset = int(end, 16);
    let limit = offset + int(end, 12);
    if limit > length - tail_len + position as u64 || count as u64 * 46 > int(end, 12) {
        return None;
    }
    let mut result = Contents::default();
    for _ in 0..count.min(ROWS) {
        let mut header = [0; 46];
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut header).ok()?;
        let n = word(&header, 28);
        offset += (46 + n + word(&header, 30) + word(&header, 32)) as u64;
        if !header.starts_with(b"PK\x01\x02") || n == 0 || offset > limit {
            return None;
        }
        let mut name = vec![0; n];
        file.read_exact(&mut name).ok()?;
        let name = String::from_utf8_lossy(&name);
        result.add(&name, name.ends_with(['/', '\\']), int(&header, 24));
    }
    result.count = count;
    result.partial = count == u16::MAX as usize;
    Some(result)
}

fn tar<R: Read>(entries: tar::Entries<'_, R>) -> Option<Contents> {
    let mut result = Contents::default();
    for entry in entries {
        let Ok(entry) = entry else {
            if result.count == 0 {
                return None;
            }
            result.partial = true;
            break;
        };
        let path = entry.path().ok()?;
        if path.file_name().is_none() {
            continue;
        }
        result.add(
            &path.to_string_lossy(),
            entry.header().entry_type().is_dir(),
            entry.size(),
        );
    }
    Some(result)
}

fn inspect(path: &Path) -> Option<Contents> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = File::from(open(path, flags, Mode::empty()).ok()?);
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let file = Limited::new(file);
    let mut result = Contents::default();
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "zip" | "zipx" | "jar" | "cbz" => return zip(file),
        "7z" | "cb7" => {
            use sevenz_rust2::{ArchiveReader, Password};
            let reader =
                ArchiveReader::new_with_memory_limit(file, Password::empty(), HEADER_MIB * 1024)
                    .ok()?;
            for entry in reader.archive().files.iter().take(ROWS) {
                result.add(entry.name(), entry.is_directory(), entry.size());
            }
            result.count = reader.archive().files.len();
        }
        "rar" | "cbr" => {
            let options = rars::ArchiveReadOptions::new()
                .with_max_header_bytes(MAX_READ)
                .with_max_header_count(8192)
                .with_max_reader_workspace_bytes((HEADER_MIB << 20) as u64);
            let archive = rars::ArchiveReader::read_reader_with_options(file, options).ok()?;
            for entry in archive.members() {
                let meta = entry.meta;
                result.add(
                    &String::from_utf8_lossy(&meta.name),
                    meta.is_directory,
                    meta.unpacked_size,
                );
            }
            result.partial = archive.is_volume();
        }
        "tar" | "gtar" => return tar(tar::Archive::new(file).entries_with_seek().ok()?),
        suffix => {
            if matches!(suffix, "gz" | "bz2" | "zst")
                && !path
                    .file_stem()?
                    .to_str()?
                    .to_ascii_lowercase()
                    .ends_with(".tar")
            {
                return None;
            }
            let stream: Box<dyn Read> = match suffix {
                "gz" | "tgz" => Box::new(flate2::read::MultiGzDecoder::new(file)),
                "bz2" | "tb2" | "tbz" | "tbz2" => Box::new(bzip2::read::MultiBzDecoder::new(file)),
                "zst" | "tzst" => {
                    let mut reader = zstd::Decoder::new(file).ok()?;
                    reader.window_log_max(24).ok()?;
                    Box::new(reader)
                }
                _ => return None,
            };
            return tar(tar::Archive::new(Limited::new(stream)).entries().ok()?);
        }
    }
    Some(result)
}

pub(crate) async fn preview(path: PathBuf) -> Option<gtk::Widget> {
    let contents = gio::spawn_blocking(move || inspect(&path)).await.ok()??;
    Some(contents.widget())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};
    use tempfile::tempdir;

    #[test]
    fn zip_names_and_count_are_bounded_and_display_only() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("assets.ZIP");
        let mut writer = ::zip::ZipWriter::new(File::create(&path)?);
        let options = ::zip::write::SimpleFileOptions::default();
        writer.add_directory("folder/", options)?;
        for i in 0..7 {
            writer.start_file(format!("folder/text\n{i}.txt"), options)?;
            writer.write_all(b"hello")?;
        }
        writer.finish()?;
        let listing = inspect(&path).unwrap();
        assert_eq!(listing.count, 8);
        assert_eq!(listing.rows.len(), ROWS);
        assert_eq!(listing.rows[0], ("folder".to_owned(), None));
        assert_eq!(listing.rows[1], ("folder/text�0.txt".to_owned(), Some(5)));
        assert_eq!(fs::read_dir(root.path())?.count(), 1);
        assert!(!listing.partial);
        fs::write(&path, b"PK\x05\x06malformed")?;
        assert!(inspect(&path).is_none());
        Ok(())
    }

    #[test]
    fn tar_seeks_past_large_members_and_bounds_streaming_reads() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("data.tar");
        let mut archive = ::tar::Builder::new(File::create(&path)?);
        for (name, size) in [("large", MAX_READ + 512), ("small", 5)] {
            let mut header = ::tar::Header::new_gnu();
            header.set_size(size);
            header.set_mode(0o644);
            archive.append_data(&mut header, name, io::repeat(0).take(size))?;
        }
        archive.finish()?;
        let listing = inspect(&path).unwrap();
        assert_eq!(listing.count, 2);
        assert_eq!(listing.rows[1].1, Some(5));
        let gz = path.with_extension("tgz");
        let mut encoder =
            flate2::write::GzEncoder::new(File::create(&gz)?, flate2::Compression::fast());
        io::copy(&mut File::open(path)?, &mut encoder)?;
        encoder.finish()?;
        let limited = inspect(&gz).unwrap();
        assert!(limited.partial);
        assert_eq!(limited.rows, [("large".to_owned(), Some(MAX_READ + 512))]);
        Ok(())
    }

    #[test]
    fn seven_zip_and_rar_metadata_need_no_extraction() -> anyhow::Result<()> {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        let root = tempdir()?;
        let seven = root.path().join("sample.7z");
        let mut writer = ArchiveWriter::new(File::create(&seven)?)?;
        writer.push_archive_entry(
            ArchiveEntry::new_file("payload"),
            Some(b"fixture".as_slice()),
        )?;
        writer.finish()?;
        let rar = root.path().join("sample.rar");
        let mut builder = rars::Builder::new(rars::ArchiveVersion::Rar50).store(true);
        builder.add_bytes(b"payload".to_vec(), b"fixture".to_vec(), None, None)?;
        fs::write(&rar, builder.to_bytes()?)?;
        for path in [seven, rar] {
            let listing = inspect(&path).unwrap();
            assert_eq!(listing.rows, [("payload".to_owned(), Some(7))]);
            assert_eq!(listing.count, 1);
        }
        assert_eq!(fs::read_dir(root.path())?.count(), 2);
        Ok(())
    }
}
