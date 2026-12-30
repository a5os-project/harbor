//! Keep decoding and filename validation on a private local filesystem.
//! A remote output only acquires its final name after every stream closes.
use super::*;
use std::path::PathBuf;

// Local output must stage on the destination filesystem for no-replace
// renames. Never treat a GVfs FUSE path as a native destination.
pub(super) fn workspace(target: &File) -> Result<(PathBuf, Option<tempfile::TempDir>)> {
    let parent = target.parent().context("No archive destination")?;
    check_destination(&parent)?;
    if target.has_uri_scheme("file") {
        return Ok((parent.path().context("No local destination")?, None));
    }
    let stage = private_stage(&std::env::temp_dir())?;
    Ok((stage.path().to_owned(), Some(stage)))
}

fn empty(file: &File) -> bool {
    file.enumerate_children("standard::name", NOFOLLOW, Cancellable::NONE)
        .and_then(|entries| entries.next_file(Cancellable::NONE))
        .is_ok_and(|item| item.is_none())
}

impl Job {
    pub(super) fn publish_file(
        &self,
        staging: tempfile::NamedTempFile,
        target: &File,
    ) -> Result<()> {
        staging.as_file().sync_all()?;
        self.check()?;
        if target.has_uri_scheme("file") {
            staging.persist_noclobber(target.path().context("No local output path")?)?;
            Ok(())
        } else {
            self.publish_remote(staging.path(), target)
        }
    }

    pub(super) fn publish_remote(&self, output: &Path, target: &File) -> Result<()> {
        let parent = target.parent().context("No archive destination")?;
        let stage = parent.child(format!(".harbor-{}", glib::uuid_string_random()));
        self.reserve_target(&stage)?;
        let mut created = vec![];
        let result = self
            .upload(output, &stage, target, &mut created, 0)
            .and_then(|_| {
                self.check()?;
                // A copy-and-delete fallback would expose an incomplete result.
                // Never authorize replacement, including after a conflict prompt.
                stage
                    .move_(
                        target,
                        CopyFlags::NOFOLLOW_SYMLINKS | CopyFlags::NO_FALLBACK_FOR_MOVE,
                        Some(&self.cancel),
                        None,
                    )
                    .context("The remote folder could not rename the uploaded item")
            });
        if let Err(error) = result {
            // Remove only items this job created, children first. Cleanup
            // must still run when the transfer's cancellable has fired.
            let mut leftovers = false;
            for (file, directory) in created.iter().rev() {
                if *directory && !empty(file) {
                    // A remote DELETE can remove a whole collection. Never
                    // include untracked files that appeared in the meantime.
                    leftovers = true;
                    continue;
                }
                if let Err(e) = file.delete(Cancellable::NONE)
                    && !e.matches(gio::IOErrorEnum::NotFound)
                {
                    leftovers = true;
                }
            }
            if leftovers {
                return Err(error.context(format!(
                    "Could not fully remove the temporary upload at {}",
                    stage.parse_name()
                )));
            }
            return Err(error);
        }
        Ok(())
    }

    fn upload(
        &self,
        path: &Path,
        dest: &File,
        display: &File,
        created: &mut Vec<(File, bool)>,
        depth: usize,
    ) -> Result<()> {
        self.check()?;
        ensure!(depth < 256, "The extracted folder hierarchy is too deep.");
        let meta = fs::symlink_metadata(path)?;
        if meta.is_dir() {
            dest.make_directory(Some(&self.cancel))?;
            created.push((dest.clone(), true));
            for child in fs::read_dir(path)? {
                let child = child?;
                let base = child.file_name();
                validate(base.to_str().context("Invalid remote filename")?)?;
                let file = dest.child(base);
                self.upload(&child.path(), &file, &file, created, depth + 1)?;
            }
            return Ok(());
        }
        let mut source = multipart::open_regular(path)?;
        self.tracker.begin(display, meta.len(), false);
        let output = dest.create(gio::FileCreateFlags::PRIVATE, Some(&self.cancel))?;
        created.push((dest.clone(), false));
        let mut buf = vec![0; 128 * 1024];
        loop {
            self.check()?;
            let n = source.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let (sent, error) = output.write_all(&buf[..n], Some(&self.cancel))?;
            if let Some(error) = error {
                return Err(error.into());
            }
            ensure!(sent == n, "The remote upload was incomplete.");
            self.tracker.advance(sent);
        }
        output.close(Some(&self.cancel))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tests::job;

    fn read(file: &File) -> Result<Vec<u8>> {
        let (data, _) = file.load_contents(Cancellable::NONE)?;
        Ok(data.to_vec())
    }

    #[test]
    #[ignore = "requires tests/jobs.sh with a private WebDAV mount"]
    fn webdav_archive_output() -> Result<()> {
        let uri = std::env::var("HARBOR_JOBS_DAV")?;
        assert!(uri.starts_with("dav://127.0.0.1:"));
        let remote = File::for_uri(&uri);
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir_all(root.join("folder/sub"))?;
        fs::write(root.join("folder/sub/read me.txt"), b"payload")?;
        let mut writer = job();
        writer.perform(
            "compress",
            vec![
                File::for_path(root.join("folder")),
                remote.child("remote.txt"),
            ],
            remote.clone(),
            "bundle.zip".into(),
            vec![],
        )?;
        assert!(writer.moves.is_empty() && writer.incomplete_history);
        let archive = remote.child("bundle.zip");
        assert!(read(&archive)?.starts_with(b"PK"));
        let mut reader = job();
        reader.extract(&archive, &remote)?;
        assert!(reader.moves.is_empty() && reader.incomplete_history);
        assert_eq!(
            read(&remote.child("bundle/folder/sub/read me.txt"))?,
            b"payload"
        );
        assert_eq!(
            read(&remote.child("bundle/remote.txt"))?,
            b"Harbor remote test\n"
        );

        let raw = root.join("single.gz");
        let mut gzip =
            flate2::write::GzEncoder::new(fs::File::create(&raw)?, flate2::Compression::fast());
        gzip.write_all(b"single file")?;
        gzip.finish()?;
        job().extract(&File::for_path(raw), &remote)?;
        assert_eq!(read(&remote.child("single"))?, b"single file");

        // A server-side rename failure or a late arrival must never expose
        // partial output or clobber the existing destination.
        let source = File::for_path(root.join("folder"));
        let late = remote.child("late.zip");
        assert!(
            job()
                .compress(std::slice::from_ref(&source), &late, ".zip")
                .is_err()
        );
        assert_eq!(read(&late)?, b"created during upload");
        for name in ["blocked", "failure"] {
            if name == "failure" {
                fs::write(root.join("folder/denied.txt"), b"reject me")?;
            }
            let archive = File::for_path(root.join(format!("{name}.zip")));
            job().compress(std::slice::from_ref(&source), &archive, ".zip")?;
            assert!(job().extract(&archive, &remote).is_err());
            assert!(!remote.child(name).query_exists(Cancellable::NONE));
        }
        let cancel_path = root.join("cancel.txt");
        fs::write(&cancel_path, b"interrupted")?;
        let source_archive = File::for_path(root.join("cancel.zip"));
        job().compress(&[File::for_path(cancel_path)], &source_archive, ".zip")?;
        let mut reader = job();
        let cancel = reader.cancel.clone();
        let marker = PathBuf::from(std::env::var_os("HOME").unwrap()).join("cancel-upload");
        let monitor = std::thread::spawn(move || {
            for _ in 0..500 {
                if marker.exists() {
                    cancel.cancel();
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("Upload did not reach the server")
        });
        assert!(reader.extract(&source_archive, &remote).is_err());
        monitor.join().unwrap();
        assert!(reader.cancel.is_cancelled());
        assert!(!remote.child("cancel").query_exists(Cancellable::NONE));
        assert!(
            !job()
                .children(&remote)?
                .iter()
                .any(|file| name(file).unwrap().starts_with(".harbor-"))
        );
        Ok(())
    }
}
