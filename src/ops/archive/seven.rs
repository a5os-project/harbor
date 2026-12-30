//! 7z data and headers can be encrypted independently. Only the worker gets
//! the password, and the decoder has no access to the output path.
use super::*;
use sevenz_rust2::{
    ArchiveEntry, ArchiveReader, ArchiveWriter, Error, Password,
    encoder_options::{AesEncoderOptions, Lzma2Options},
};

pub(super) fn compress(job: &Job, output: &mut fs::File, files: &[File]) -> Result<()> {
    let mut archive = ArchiveWriter::new(output)?;
    let mut methods = Vec::new();
    if let Some(password) = &job.password {
        ensure!(!password.is_empty(), "Choose a non-empty password.");
        methods.push(AesEncoderOptions::new(password.as_str().into()).into());
        archive.set_encrypt_header(true);
    }
    methods.push(Lzma2Options::from_level(3).into());
    archive.set_content_methods(methods);
    for file in files {
        append(
            job,
            &mut archive,
            &file.path().context("Choose a local file")?,
            &file.basename().context("No filename")?,
        )?;
    }
    archive.finish()?;
    Ok(())
}

fn append(
    job: &Job,
    archive: &mut ArchiveWriter<&mut fs::File>,
    source: &Path,
    relative: &Path,
) -> Result<()> {
    job.progress(&File::for_path(source))?;
    let name = relative.to_str().context("7z requires UTF-8 filenames")?;
    let metadata = fs::symlink_metadata(source)?;
    if metadata.is_dir() {
        archive.push_archive_entry(ArchiveEntry::new_directory(name), None::<fs::File>)?;
        for entry in fs::read_dir(source)? {
            let item = entry?;
            append(job, archive, &item.path(), &relative.join(item.file_name()))?;
        }
    } else {
        ensure!(
            metadata.is_file(),
            "Choose regular files and folders to compress."
        );
        let input = multipart::open_regular(source)?;
        job.tracker.set_size(metadata.len());
        let entry = archive.push_archive_entry(
            ArchiveEntry::new_file(name),
            Some(progress::Counted { job, source: input }),
        )?;
        ensure!(
            entry.size() == metadata.len(),
            "File size changed during compression."
        );
    }
    Ok(())
}

pub(super) fn extract(job: &Job, input: fs::File, filename: &str, output: &Path) -> Result<()> {
    // Limit both the metadata reader and each decoder dictionary to 256 MiB.
    const LIMIT_KIB: usize = 256 * 1024;
    let open = |source, password| ArchiveReader::new_with_memory_limit(source, password, LIMIT_KIB);
    let mut reader = match open(&input, Password::empty()) {
        Ok(reader)
            if !(0..reader.archive().files.len())
                .any(|i| reader.archive().is_file_encrypted(i)) =>
        {
            reader
        }
        Ok(_) | Err(Error::PasswordRequired) => {
            let secret = job.request_password(filename)?;
            (&input).rewind()?;
            open(&input, secret.as_str().into()).context("Could not unlock this 7z file")?
        }
        Err(e) => return Err(e.into()),
    };
    reader.set_thread_count(2);
    reader.for_each_entries(|entry, data| {
        let attr = entry.windows_attributes();
        let kind = (attr >> 16) & 0o170000;
        // Unix creators store the POSIX mode in the high word. The low
        // word carries Windows attributes, including FILE_ATTRIBUTE_REPARSE_POINT.
        if entry.is_anti_item() || attr & 0x400 != 0 || !matches!(kind, 0 | 0o100000 | 0o040000) {
            return Err(Error::Other(
                "Archive contains a link or special file.".into(),
            ));
        }
        job.unpack_entry(
            output,
            Path::new(entry.name()),
            entry.is_directory(),
            entry.size(),
            data,
        )
        .map_err(std::io::Error::other)?;
        Ok(true)
    })?;
    Ok(())
}
