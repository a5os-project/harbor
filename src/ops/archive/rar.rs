//! RAR readers can request a password either while parsing the headers or
//! when a member is encrypted. Keep it scoped to one archive and its parts.
use super::*;
use rars::{
    Archive, ArchiveReadOptions, ArchiveReader, AttrSource, ErrorKind, ReadCancellation,
    volume_name,
};
use std::io;

pub(super) fn set_name(filename: &str) -> Option<&str> {
    let name = volume_name::parse(Path::new(filename))?;
    (name.naming == volume_name::VolumeNaming::Part)
        .then(|| std::str::from_utf8(name.base).ok())
        .flatten()
}

fn options<'a>(secret: &'a Option<Secret>, cancel: &'a ReadCancellation) -> ArchiveReadOptions<'a> {
    ArchiveReadOptions::with_optional_password(secret.as_ref().map(|s| s.as_bytes()))
        .with_cancellation(cancel)
        .with_max_header_bytes(64 << 20)
        .with_max_header_count(1_000_000)
        .with_max_rar50_dictionary_bytes(256 << 20)
        .with_max_reader_workspace_bytes(512 << 20)
        .with_strict_member_sizes(true)
}

fn parse(
    job: &Job,
    mut input: fs::File,
    filename: &str,
    secret: &mut Option<Secret>,
    cancel: &ReadCancellation,
) -> Result<Archive> {
    let archive = match ArchiveReader::read_reader_with_options(
        input.try_clone()?,
        options(secret, cancel),
    ) {
        Err(e) if secret.is_none() && e.kind() == ErrorKind::PasswordRequired => {
            *secret = Some(job.request_password(filename)?);
            input.rewind()?;
            ArchiveReader::read_reader_with_options(input, options(secret, cancel))
                .context("Could not unlock this RAR file")?
        }
        result => result?,
    };
    for member in archive.members() {
        job.check()?;
        let meta = member.meta;
        let special = match meta.attr_source() {
            AttrSource::Unix => !matches!(meta.file_attr & 0o170000, 0 | 0o100000 | 0o040000),
            AttrSource::Dos => meta.file_attr & 0x400 != 0,
            _ => false,
        };
        ensure!(
            !special && !meta.is_redirection,
            "Archive contains a link or special file."
        );
        if meta.is_encrypted && secret.is_none() {
            *secret = Some(job.request_password(filename)?);
        }
    }
    Ok(archive)
}

pub(super) fn extract(
    job: &Job,
    input: fs::File,
    file: &File,
    filename: &str,
    output: &Path,
) -> Result<()> {
    let cancel = ReadCancellation::new();
    let token = cancel.clone();
    let handler = job.cancel.connect_cancelled(move |_| token.cancel());
    let result = extract_set(job, input, file, filename, output, &cancel);
    if let Some(handler) = handler {
        job.cancel.disconnect_cancelled(handler);
    }
    result
}

fn extract_set(
    job: &Job,
    input: fs::File,
    file: &File,
    filename: &str,
    output: &Path,
    cancel: &ReadCancellation,
) -> Result<()> {
    let mut secret = None;
    let first = parse(job, input, filename, &mut secret, cancel)?;
    ensure!(
        first.is_first_volume() != Some(false),
        "Select the first RAR volume."
    );
    let mut volumes = vec![first];
    while let Some(last) = volumes.last() {
        if last.has_next_volume() == Some(false) {
            break;
        }
        let path = volumes[0]
            .volume_path(Path::new(filename), volumes.len())
            .context("Unsupported RAR volume name.")?;
        let name = path.to_str().context("Invalid RAR volume name.")?;
        validate(name)?;
        let part = file
            .parent()
            .context("Cannot locate RAR volumes.")?
            .child(name);
        let Some(input) = multipart::volume(job, &part, output)? else {
            ensure!(
                last.has_next_volume().is_none(),
                "Missing RAR volume “{name}”."
            );
            break;
        };
        let next = parse(job, input, filename, &mut secret, cancel)?;
        ensure!(next.is_volume(), "Invalid RAR volume “{name}”.");
        volumes.push(next);
    }
    rars::extract_volumes_to_with_options(&volumes, options(&secret, cancel), |entry| {
        let file = open_entry(job, output, entry).map_err(io::Error::other)?;
        Ok(match file {
            Some(file) => Box::new(Writer {
                file,
                tracker: job.tracker.clone(),
            }),
            None => Box::new(io::sink()),
        })
    })?;
    Ok(())
}

fn open_entry(
    job: &Job,
    output: &Path,
    entry: &rars::ExtractedEntryMeta,
) -> Result<Option<fs::File>> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let mut name = entry.name.clone();
    name.iter_mut()
        .filter(|b| **b == b'\\')
        .for_each(|b| *b = b'/');
    ensure!(name.get(1) != Some(&b':'), "Invalid archive path.");
    job.create_entry(
        output,
        Path::new(OsStr::from_bytes(&name)),
        entry.is_directory,
        0,
    )
}

struct Writer {
    file: fs::File,
    tracker: progress::Tracker,
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.file.write(buf)?;
        self.tracker.advance(n);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
