//! Numbered byte splits, e.g. .7z.001 and .zip.001, are distinct from RAR
//! volumes, each of which has its own headers and must be decoded separately.
use super::*;
use std::io;

pub(super) fn open_regular(path: &Path) -> io::Result<fs::File> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = fs::File::from(open(path, flags, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Choose a regular file."));
    }
    Ok(file)
}

// A volume selected implicitly must never follow a link or block on a FIFO.
pub(super) fn volume(job: &Job, file: &File, staging: &Path) -> Result<Option<fs::File>> {
    job.check()?;
    job.reserve_input(file)?;
    if file.has_uri_scheme("file") {
        return match open_regular(&file.path().context("No local volume path")?) {
            Ok(input) => Ok(Some(input)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        };
    }
    let info = match job.remote_info(file) {
        Ok(info) => info,
        Err(e)
            if e.downcast_ref::<glib::Error>()
                .is_some_and(|e| e.matches(gio::IOErrorEnum::NotFound)) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let mut input = tempfile::tempfile_in(staging)?;
    job.download(file, &info, &mut input)?;
    input.rewind()?;
    Ok(Some(input))
}

pub(super) fn join(job: &Job, file: &File, name: &str, staging: &Path) -> Result<fs::File> {
    let parent = file.parent().context("Cannot locate archive volumes.")?;
    let base = name
        .strip_suffix("001")
        .context("Select the first archive volume.")?;
    let mut output = tempfile::tempfile_in(staging)?;
    for index in 1u64.. {
        let part = parent.child(format!("{base}{index:03}"));
        let Some(input) = volume(job, &part, staging)? else {
            ensure!(index > 1, "The first archive volume is missing.");
            break;
        };
        job.tracker.begin(&part, input.metadata()?.len(), false);
        job.stream(input, &mut output)?;
    }
    output.rewind()?;
    job.progress(file)?;
    Ok(output)
}
