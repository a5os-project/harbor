//! Read-only archive inspection. Only the requested member can be saved, under
//! its base name, and it is never published over an existing directory entry.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
};

const MAX_ENTRIES: usize = 50_000;
const MAX_NAMES: usize = 8 * 1024 * 1024;
const MAX_DATA: u64 = 8 << 30;
const MAX_PREVIEW: usize = 256 << 10;

// Even skipping a member can decompress many input blocks. Give libarchive
// a cancellable source, including for seek-based readers such as 7z.
pub(super) struct Input {
    file: fs::File,
    cancel: Cancellable,
    buffer: Vec<u8>,
    remaining: u64,
}

pub(super) unsafe extern "C" fn read_input(
    _: Handle,
    data: Handle,
    output: *mut *const c_void,
) -> isize {
    // SAFETY: open_reader owns this boxed input throughout the synchronous
    // callbacks. libarchive supplies a writable slot for the buffer pointer.
    let input = unsafe { &mut *data.cast::<Input>() };
    if input.cancel.is_cancelled() || input.remaining == 0 {
        return -1;
    }
    let limit = input.remaining.min(input.buffer.len() as u64) as usize;
    let Ok(count) = input.file.read(&mut input.buffer[..limit]) else {
        return -1;
    };
    input.remaining -= count as u64;
    // SAFETY: the buffer stays allocated until after the final callback.
    unsafe { *output = input.buffer.as_ptr().cast() };
    count as isize
}

pub(super) unsafe extern "C" fn seek_input(
    _: Handle,
    data: Handle,
    offset: i64,
    origin: c_int,
) -> i64 {
    // SAFETY: same ownership as read_input. Callbacks run sequentially.
    let input = unsafe { &mut *data.cast::<Input>() };
    if input.cancel.is_cancelled() {
        return -1;
    }
    let pos = match origin {
        0 if offset >= 0 => SeekFrom::Start(offset as u64),
        1 => SeekFrom::Current(offset),
        2 => SeekFrom::End(offset),
        _ => return -1,
    };
    input
        .file
        .seek(pos)
        .ok()
        .and_then(|n| n.try_into().ok())
        .unwrap_or(-1)
}

fn inspect(file: &fs::File, path: &Path, cancel: &Cancellable) -> Result<Reader> {
    check(cancel)?;
    ensure!(
        file.metadata()?.len() <= MAX_DATA,
        "Archive exceeds the 8 GiB inspection limit."
    );
    let input = Box::new(Input {
        file: file.try_clone()?,
        cancel: cancel.clone(),
        buffer: vec![0; 128 * 1024],
        remaining: MAX_DATA + (16 << 20),
    });
    let suffix = archive::suffix(&path.to_string_lossy()).context("Unsupported archive")?;
    open_reader(file, suffix, Some(input))
}

fn budget(total: &mut u64, bytes: u64) -> Result<()> {
    *total = total.saturating_add(bytes);
    ensure!(
        *total <= MAX_DATA,
        "This operation exceeds the 8 GiB inspection limit."
    );
    Ok(())
}

pub(crate) fn supported(name: &str) -> bool {
    matches!(
        archive::suffix(name),
        Some(
            ".zip"
                | ".zipx"
                | ".7z"
                | ".rar"
                | ".tar"
                | ".tgz"
                | ".tar.gz"
                | ".tar.xz"
                | ".txz"
                | ".tar.bz2"
                | ".tbz"
                | ".tbz2"
                | ".tar.zst"
                | ".tzst"
        )
    )
}

fn member_path(path: &Path) -> Result<PathBuf> {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(s) => normal.push(s),
            Component::CurDir => (),
            _ => bail!("The archive contains an unsafe path."),
        }
    }
    ensure!(
        !normal.to_string_lossy().contains(['\\', '\n', '\r']),
        "Unsupported archive path."
    );
    Ok(normal)
}

#[derive(PartialEq)]
struct Identity(u64, u64, u64, i64, i64);

fn identity(file: &fs::File) -> Result<Identity> {
    let m = file.metadata()?;
    ensure!(m.is_file(), "Choose a regular archive file.");
    Ok(Identity(
        m.dev(),
        m.ino(),
        m.len(),
        m.ctime(),
        m.ctime_nsec(),
    ))
}

fn open(path: &Path) -> Result<fs::File> {
    use rustix::fs::OFlags;
    Ok(fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)?)
}

pub(crate) struct Index {
    file: PathBuf,
    stamp: Identity,
    pub entries: BTreeMap<PathBuf, Option<u64>>,
    pub unsupported: BTreeSet<PathBuf>,
}

fn check(cancel: &Cancellable) -> Result<()> {
    ensure!(!cancel.is_cancelled(), "Cancelled");
    Ok(())
}

impl Index {
    pub fn load(file: PathBuf, cancel: &Cancellable) -> Result<Self> {
        let input = open(&file)?;
        let stamp = identity(&input)?;
        let _locale = Utf8Locale::enter()?;
        let mut reader = inspect(&input, &file, cancel)?;
        let mut unsupported = BTreeSet::new();
        let mut total = 0;
        let mut buffer = vec![0; 128 * 1024];
        let tar = archive::suffix(&file.to_string_lossy()).is_some_and(|s| {
            s.starts_with(".tar.") || matches!(s, ".tgz" | ".txz" | ".tbz" | ".tbz2" | ".tzst")
        });
        let mut entries = BTreeMap::<PathBuf, Option<u64>>::new();
        let mut names = 0;
        let mut count = 0;
        while let Some(header) = reader.header()? {
            check(cancel)?;
            count += 1;
            let path = member_path(&header.path)?;
            let dir = header.folder;
            let size = header.size;
            if header.unsupported {
                unsupported.insert(path.clone());
            }
            if tar && !dir {
                ensure!(
                    size <= MAX_DATA - total,
                    "Archive exceeds the 8 GiB inspection limit."
                );
                loop {
                    check(cancel)?;
                    let n = reader.read(&mut buffer)?;
                    if n == 0 {
                        break;
                    }
                    budget(&mut total, n as u64)?;
                }
            } else {
                budget(&mut total, size)?;
            }
            ensure!(
                count <= MAX_ENTRIES && path.components().count() <= 64,
                "Too many entries to browse."
            );
            if path.as_os_str().is_empty() && dir {
                continue;
            }
            ensure!(path.file_name().is_some(), "Missing file name.");
            for ancestor in path
                .ancestors()
                .skip(1)
                .take_while(|p| !p.as_os_str().is_empty())
            {
                if entries.contains_key(ancestor) {
                    ensure!(entries[ancestor].is_none(), "Conflicting paths in archive.");
                    break;
                }
                names += ancestor.as_os_str().len();
                entries.insert(ancestor.to_owned(), None::<u64>);
            }
            names += path.as_os_str().len();
            ensure!(
                names <= MAX_NAMES && entries.len() < MAX_ENTRIES,
                "Archive listing too large."
            );
            if let Some(previous) = entries.insert(path, (!dir).then_some(size)) {
                ensure!(dir && previous.is_none(), "Conflicting paths in archive.");
            }
        }
        let index = Self {
            file,
            stamp,
            entries,
            unsupported,
        };
        index.verify(&input)?;
        Ok(index)
    }

    fn verify(&self, input: &fs::File) -> Result<()> {
        ensure!(
            self.stamp == identity(input)?,
            "The archive changed. Open it again."
        );
        Ok(())
    }

    fn stream(
        &self,
        wanted: Option<&Path>,
        preview: bool,
        mut out: impl Write,
        cancel: &Cancellable,
    ) -> Result<()> {
        let input = open(&self.file)?;
        self.verify(&input)?;
        let _locale = Utf8Locale::enter()?;
        let mut reader = inspect(&input, &self.file, cancel)?;
        let mut buffer = vec![0; 128 * 1024];
        let mut total = 0;
        while let Some(header) = reader.header()? {
            check(cancel)?;
            let path = member_path(&header.path)?;
            let size = header.size;
            if header.folder || header.unsupported || wanted.is_some_and(|p| p != path) {
                budget(&mut total, size)?;
                continue;
            }
            ensure!(
                self.entries.get(&path) == Some(&Some(size)),
                "Archive entry changed."
            );
            let mut done = 0;
            loop {
                check(cancel)?;
                let n = reader.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                budget(&mut total, n as u64)?;
                done += n as u64;
                out.write_all(&buffer[..n])?;
                if preview && done >= MAX_PREVIEW as u64 {
                    break;
                }
            }
            ensure!(preview || done == size, "An archive entry is incomplete.");
            if wanted.is_some() {
                return self.verify(&input);
            }
        }
        ensure!(wanted.is_none(), "The selected file was not found.");
        self.verify(&input)
    }

    pub fn test(&self, cancel: &Cancellable) -> Result<()> {
        self.stream(None, false, io::sink(), cancel)
    }

    pub fn preview(&self, path: &Path, cancel: &Cancellable) -> Result<String> {
        let mut data = Vec::new();
        self.stream(Some(path), true, &mut data, cancel)?;
        data.truncate(MAX_PREVIEW);
        ensure!(
            !data.contains(&0),
            "Text preview is unavailable for binary files."
        );
        Ok(String::from_utf8_lossy(&data).into_owned())
    }

    pub fn extract(&self, path: &Path, folder: &Path, cancel: &Cancellable) -> Result<PathBuf> {
        let dest = folder.join(path.file_name().context("Missing file name")?);
        match fs::symlink_metadata(&dest) {
            Ok(_) => bail!("A file with this name already exists."),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        let mut tmp = tempfile::NamedTempFile::new_in(folder)?;
        self.stream(Some(path), false, &mut tmp, cancel)?;
        tmp.flush()?;
        check(cancel)?;
        tmp.persist_noclobber(&dest).map_err(|e| e.error)?;
        Ok(dest)
    }
}

impl Ops {
    // Use the same reservations, guarded Undo and window notifications as
    // ordinary extraction. The archive dialog owns cancellation and progress.
    pub(crate) async fn extract_member(
        &self,
        index: std::sync::Arc<Index>,
        member: PathBuf,
        folder: PathBuf,
        cancel: Cancellable,
    ) -> Result<PathBuf> {
        let session = &self.0.session;
        let dir = File::for_path(&folder);
        let source = File::for_path(&index.file);
        let activity = session.start("extract", std::slice::from_ref(&source), &dir)?;
        let lease = activity.lease.clone();
        let _hold = gio::Application::default().map(|app| app.hold());
        let (output, file, stamp) = gio::spawn_blocking(move || -> Result<_> {
            let file = dir.child(member.file_name().context("Missing file name")?);
            lease.reserve_member(&source, &file)?;
            let output = index.extract(&member, &folder, &cancel)?;
            let stamp = Stamp::read(&file).filter(|s| s.kind == gio::FileType::Regular);
            Ok((output, file, stamp))
        })
        .await
        .map_err(|_| anyhow!("The extraction worker stopped."))??;
        session.redo.borrow_mut().clear();
        if let Some(stamp) = stamp {
            session.undo.borrow_mut().push(vec![Step::Trash {
                file: file.clone(),
                stamp,
                tree: None,
            }]);
        } else {
            session.undo.borrow_mut().clear();
        }
        (self.0.done)(Changes {
            created: vec![file],
            ..Changes::default()
        });
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn zip(path: &Path, member: &str) {
        let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
        zip.start_file(member, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"hello").unwrap();
        zip.finish().unwrap();
    }
    #[test]
    fn inspect_one_member_without_overwriting_other_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("archive.zip");
        let p = Path::new("folder/doc.txt");
        zip(&input, "folder/doc.txt");
        let c = Cancellable::new();
        let idx = Index::load(input.clone(), &c)?;
        assert_eq!(idx.entries.get(Path::new("folder")), Some(&None));
        assert_eq!(idx.preview(p, &c)?, "hello");
        idx.test(&c)?;
        let output = idx.extract(p, dir.path(), &c)?;
        fs::write(&output, "keep")?;
        assert!(idx.extract(p, dir.path(), &c).is_err());
        assert_eq!(fs::read(output)?, b"keep");
        fs::write(&input, "changed")?;
        assert!(idx.test(&c).is_err());
        Ok(())
    }
    #[test]
    fn inspection_stops_during_member_reads_and_rejects_oversize_data() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("sample.tar");
        let mut tar = tar::Builder::new(fs::File::create(&path)?);
        let mut regular = tar::Header::new_gnu();
        regular.set_size(1024 * 1024);
        tar.append_data(&mut regular, "large", io::repeat(0).take(1024 * 1024))?;
        tar.finish()?;
        let cancel = Cancellable::new();
        let file = open(&path)?;
        let mut reader = inspect(&file, &path, &cancel)?;
        assert!(reader.header()?.is_some());
        cancel.cancel();
        assert!(io::copy(&mut reader, &mut io::sink()).is_err());
        let mut total = MAX_DATA - 1;
        budget(&mut total, 1)?;
        assert!(budget(&mut total, u64::MAX).is_err());
        Ok(())
    }

    #[test]
    fn links_can_be_listed_but_never_previewed_or_saved() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("links.tar");
        let mut tar = tar::Builder::new(fs::File::create(&path)?);
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Symlink);
        link.set_size(0);
        tar.append_link(&mut link, "shortcut", "file")?;
        let mut regular = tar::Header::new_gnu();
        regular.set_size(5);
        tar.append_data(&mut regular, "file", &b"hello"[..])?;
        tar.finish()?;
        let c = Cancellable::new();
        let idx = Index::load(path, &c)?;
        let link = Path::new("shortcut");
        assert!(idx.unsupported.contains(link));
        assert!(idx.preview(link, &c).is_err());
        assert!(idx.extract(link, dir.path(), &c).is_err());
        assert_eq!(idx.preview(Path::new("file"), &c)?, "hello");
        idx.test(&c)
    }
    #[test]
    fn inspect_supported_compression_and_rar_versions() -> Result<()> {
        use crate::ops::tests::job;
        use rars::{ArchiveVersion, Builder};

        let root = tempfile::tempdir()?;
        let source = root.path().join("notes.txt");
        fs::write(&source, "Contents")?;
        let cancel = Cancellable::new();
        let check = |archive| -> Result<()> {
            let index = Index::load(archive, &cancel)?;
            assert_eq!(index.preview(Path::new("notes.txt"), &cancel)?, "Contents");
            index.test(&cancel)
        };
        for suffix in [".tar", ".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".7z"] {
            let archive = root.path().join(format!("sample{suffix}"));
            job().compress(
                &[File::for_path(&source)],
                &File::for_path(&archive),
                suffix,
            )?;
            check(archive)?;
        }
        for version in [ArchiveVersion::Rar40, ArchiveVersion::Rar50] {
            let archive = root.path().join("sample.rar");
            let mut rar = Builder::new(version).store(true);
            rar.add_bytes(b"notes.txt".to_vec(), b"Contents".to_vec(), None, None)?;
            fs::write(&archive, rar.to_bytes()?)?;
            check(archive)?;
        }
        Ok(())
    }

    #[test]
    fn browsing_rejects_escaping_paths_and_cancellation() {
        for p in ["/absolute", "../../other", "bad/../path", r"..\other"] {
            assert!(member_path(Path::new(p)).is_err());
        }
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("archive.zip");
        zip(&input, "../file.txt");
        let c = Cancellable::new();
        assert!(Index::load(input.clone(), &c).is_err());
        zip(&input, "allowed.txt");
        c.cancel();
        assert!(Index::load(input, &c).is_err());
    }
}
