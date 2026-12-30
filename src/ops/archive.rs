//! Archive readers accept local files and GVfs downloads. Stage output in a
//! private local directory. Reject links and special files on extract.
mod multipart;
mod publish;
mod rar;
mod seven;
mod spanned_zip;
#[cfg(test)]
mod tests;

use super::*;
use std::{io::Seek, os::unix::fs::PermissionsExt};

fn private_stage(parent: &Path) -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix(".harbor-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?)
}

pub(super) fn check_destination(dir: &File) -> Result<()> {
    ensure!(
        !["recent", "starred", "trash", "network", "harbor-tag"]
            .iter()
            .any(|scheme| dir.has_uri_scheme(scheme)),
        "Choose a writable folder for the archive."
    );
    Ok(())
}

type Secret = Zeroizing<String>;

pub(super) fn suffix(filename: &str) -> Option<&'static str> {
    let lower = filename.to_ascii_lowercase();
    [
        ".tar.gz",
        ".tar.bz2",
        ".tar.xz",
        ".tar.zst",
        ".tgz",
        ".tbz",
        ".tbz2",
        ".txz",
        ".tzst",
        ".tar",
        ".gtar",
        ".tb2",
        ".taz",
        ".tlz",
        ".zip",
        ".zipx",
        ".zip.001",
        ".z01",
        ".7z.001",
        ".cbz",
        ".jar",
        ".7z",
        ".cb7",
        ".rar",
        ".cbr",
        ".ar",
        ".deb",
        ".cab",
        ".iso",
        ".lha",
        ".lzh",
        ".xar",
        ".tar.lz",
        ".tar.lz4",
        ".tar.lzma",
        ".tar.z",
        ".cpio.gz",
        ".cpio.xz",
        ".cpio.zst",
        ".cpio.bz2",
        ".cpio",
        ".gz",
        ".xz",
        ".bz2",
        ".lz",
        ".lz4",
        ".lzma",
        ".zst",
        ".z",
    ]
    .into_iter()
    .find(|s| lower.ends_with(s))
}

fn dialog(title: &str, accept: &str) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::builder().heading(title).build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("apply", accept);
    dialog.set_default_response(Some("apply"));
    dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
    dialog.set_close_response("cancel");
    dialog
}

fn password_field(placeholder: &str) -> gtk::PasswordEntry {
    gtk::PasswordEntry::builder()
        .placeholder_text(placeholder)
        .show_peek_icon(true)
        .activates_default(true)
        .build()
}

pub(super) async fn compress_prompt(
    parent: &gtk::Window,
    base: &str,
) -> Option<(String, Option<Secret>)> {
    let dlg = dialog("Create Archive", "Create");
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let name = gtk::Entry::builder()
        .text(base)
        .width_chars(32)
        .activates_default(true)
        .build();
    let formats = gtk::DropDown::from_strings(&[
        "ZIP",
        "ZIP with password (AES-256)",
        "TAR.GZ",
        "TAR.XZ",
        "TAR.BZ2",
        "TAR.ZST",
        "TAR",
        "7z",
        "7z with password (AES-256)",
    ]);
    let password = password_field("Password");
    let confirm = password_field("Confirm password");
    let note = gtk::Label::new(None);
    note.set_wrap(true);
    note.add_css_class("dim-label");
    panel.append(&name);
    panel.append(&formats);
    panel.append(&password);
    panel.append(&confirm);
    panel.append(&note);
    let weak = dlg.downgrade();
    let refresh = {
        let (formats, password, confirm, note, name) = (
            formats.clone(),
            password.clone(),
            confirm.clone(),
            note.clone(),
            name.clone(),
        );
        move || {
            let Some(dlg) = weak.upgrade() else { return };
            let protected = matches!(formats.selected(), 1 | 8);
            note.set_label(if formats.selected() == 8 {
                "File names and contents are encrypted."
            } else {
                "File names remain visible without the password."
            });
            password.set_visible(protected);
            confirm.set_visible(protected);
            note.set_visible(protected);
            dlg.set_response_enabled(
                "apply",
                validate(&name.text()).is_ok()
                    && (!protected
                        || (!password.text().is_empty() && password.text() == confirm.text())),
            );
        }
    };
    refresh();
    // Listeners hold only a weak dialog and widget references through the
    // short-lived callback. Disconnect them before returning.
    let a = name.connect_changed({
        let refresh = refresh.clone();
        move |_| refresh()
    });
    let b = formats.connect_selected_notify({
        let refresh = refresh.clone();
        move |_| refresh()
    });
    let c = password.connect_changed({
        let refresh = refresh.clone();
        move |_| refresh()
    });
    let d = confirm.connect_changed(move |_| refresh());
    dlg.set_extra_child(Some(&panel));
    dlg.set_focus(Some(&name));
    name.connect_map(|e| {
        e.grab_focus();
        e.select_region(0, -1);
    });
    let response = dlg.choose_future(Some(parent)).await;
    name.disconnect(a);
    formats.disconnect(b);
    password.disconnect(c);
    confirm.disconnect(d);
    let index = formats.selected() as usize;
    let secret = (matches!(index, 1 | 8) && response == "apply")
        .then(|| Zeroizing::new(password.text().to_string()));
    password.set_text("");
    confirm.set_text("");
    if response != "apply" {
        return None;
    }
    let ext = [
        ".zip", ".zip", ".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".tar", ".7z", ".7z",
    ][index];
    let mut filename = name.text().to_string();
    if !filename.to_ascii_lowercase().ends_with(ext) {
        filename.push_str(ext);
    }
    Some((filename, secret))
}

pub(super) async fn password_prompt(parent: &gtk::Window, filename: &str) -> Option<Secret> {
    let dlg = dialog("Archive Password", "Extract");
    dlg.set_body(&format!("Enter the password for “{filename}”."));
    let entry = password_field("Password");
    dlg.set_extra_child(Some(&entry));
    dlg.set_focus(Some(&entry));
    let response = dlg.choose_future(Some(parent)).await;
    let secret = (response == "apply").then(|| Zeroizing::new(entry.text().to_string()));
    entry.set_text("");
    secret
}

impl Job {
    pub(super) fn stream(&self, mut read: impl Read, mut write: impl Write) -> Result<()> {
        let mut buf = vec![0; 128 * 1024];
        loop {
            self.check()?;
            let n = read.read(&mut buf)?;
            if n == 0 {
                break;
            }
            write.write_all(&buf[..n])?;
            self.tracker.advance(n);
        }
        Ok(())
    }

    // A GVfs file may expose a FUSE path. Read through GIO instead, so that
    // cancellation reaches the backend and we never require a FUSE mount.
    fn remote_info(&self, file: &File) -> Result<gio::FileInfo> {
        self.check()?;
        let info = file.query_info(
            "standard::type,standard::size,standard::is-symlink",
            NOFOLLOW,
            Some(&self.cancel),
        )?;
        ensure!(
            info.has_attribute("standard::type")
                && matches!(
                    info.file_type(),
                    gio::FileType::Directory | gio::FileType::Regular
                )
                && !(info.has_attribute("standard::is-symlink") && info.is_symlink()),
            "Choose regular files and folders without symbolic links."
        );
        Ok(info)
    }

    fn download(&self, file: &File, info: &gio::FileInfo, output: &mut fs::File) -> Result<()> {
        ensure!(
            info.file_type() == gio::FileType::Regular,
            "Choose a regular file."
        );
        let size = crate::file_info::size(info);
        self.tracker.begin(file, size.unwrap_or(0), false);
        let input = file.read(Some(&self.cancel))?;
        let mut buf = vec![0; 128 * 1024];
        let mut bytes = 0u64;
        loop {
            self.check()?;
            let n = input.read(&mut buf, Some(&self.cancel))?;
            if n == 0 {
                break;
            }
            output.write_all(&buf[..n])?;
            bytes += n as u64;
            self.tracker.advance(n);
        }
        input.close(Some(&self.cancel))?;
        ensure!(
            size.is_none_or(|expected| bytes == expected),
            "The remote file changed or the download was incomplete."
        );
        self.check()
    }

    fn stage_source(&self, file: &File, parent: &Path, depth: usize) -> Result<File> {
        ensure!(depth < 256, "Remote folder hierarchy is too deep.");
        self.progress(file)?;
        let base = file.basename().context("No remote filename")?;
        validate(base.to_str().context("Invalid remote filename")?)?;
        let path = parent.join(base);
        let info = self.remote_info(file)?;
        if info.file_type() == gio::FileType::Directory {
            fs::create_dir(&path)?;
            for child in self.children(file)? {
                self.stage_source(&child, &path, depth + 1)?;
            }
        } else {
            self.download(file, &info, &mut fs::File::create_new(&path)?)?;
        }
        Ok(File::for_path(path))
    }

    pub(super) fn compress(&self, files: &[File], target: &File, suffix: &str) -> Result<()> {
        self.check()?;
        ensure!(
            !files
                .iter()
                .any(|file| target.equal(file) || target.has_prefix(file)),
            "An archive cannot contain itself."
        );
        let (parent, _workspace) = publish::workspace(target)?;
        let parent = parent.canonicalize()?;
        for file in files.iter().filter(|f| f.has_uri_scheme("file")) {
            let from = file.path().context("No local path")?.canonicalize()?;
            ensure!(
                !parent.starts_with(from),
                "An archive cannot contain itself."
            );
        }
        let mut names = std::collections::HashSet::new();
        for file in files {
            ensure!(
                names.insert(file.basename().context("No filename")?),
                "Two selected items have the same name. Rename one before compressing."
            );
        }
        // Preserve original basenames across mixed local/remote selections.
        // Staging stays private and is dropped on every failure or cancel.
        let downloads = files
            .iter()
            .any(|f| !f.has_uri_scheme("file"))
            .then(|| private_stage(&parent))
            .transpose()?;
        let mut sources = files.to_vec();
        if let Some(stage) = &downloads {
            for file in sources.iter_mut().filter(|f| !f.has_uri_scheme("file")) {
                *file = self.stage_source(file, stage.path(), 0)?;
            }
        }
        let files = sources.as_slice();
        let mut staging = tempfile::NamedTempFile::new_in(&parent)?;
        let output = staging.as_file_mut();
        match suffix {
            ".7z" => seven::compress(self, output, files)?,
            ".zip" => {
                let mut archive = zip::ZipWriter::new(output);
                for file in files {
                    self.zip_entry(
                        &mut archive,
                        &file.path().context("No local path")?,
                        &file.basename().context("No file name")?,
                    )?;
                }
                archive.finish()?;
            }
            ".tar" => {
                self.write_tar(output, files)?;
            }
            ".tar.gz" => {
                self.write_tar(
                    flate2::write::GzEncoder::new(output, flate2::Compression::default()),
                    files,
                )?
                .finish()?;
            }
            ".tar.bz2" => {
                self.write_tar(
                    bzip2::write::BzEncoder::new(output, bzip2::Compression::default()),
                    files,
                )?
                .finish()?;
            }
            ".tar.xz" => {
                self.write_tar(
                    lzma_rust2::XzWriter::new(output, lzma_rust2::XzOptions::with_preset(3))?,
                    files,
                )?
                .finish()?;
            }
            ".tar.zst" => {
                self.write_tar(zstd::Encoder::new(output, 3)?, files)?
                    .finish()?;
            }
            _ => bail!("Unsupported output format."),
        }
        self.publish_file(staging, target)
    }

    fn write_tar<W: Write>(&self, writer: W, files: &[File]) -> Result<W> {
        let mut archive = tar::Builder::new(writer);
        archive.follow_symlinks(false);
        for file in files {
            self.tar_entry(
                &mut archive,
                &file.path().context("No local path")?,
                &file.basename().context("No file name")?,
            )?;
        }
        Ok(archive.into_inner()?)
    }

    fn tar_entry<W: Write>(
        &self,
        archive: &mut tar::Builder<W>,
        src: &Path,
        relative: &Path,
    ) -> Result<()> {
        self.progress(&File::for_path(src))?;
        let kind = fs::symlink_metadata(src)?.file_type();
        ensure!(
            kind.is_file() || kind.is_dir(),
            "Choose regular files and folders to compress."
        );
        if kind.is_file() {
            let input = fs::File::open(src)?;
            let info = input.metadata()?;
            self.tracker.set_size(info.len());
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&info);
            archive.append_data(
                &mut header,
                relative,
                progress::Counted {
                    job: self,
                    source: input,
                },
            )?;
        } else {
            archive.append_path_with_name(src, relative)?;
            for item in fs::read_dir(src)? {
                let item = item?;
                self.tar_entry(archive, &item.path(), &relative.join(item.file_name()))?;
            }
        }
        Ok(())
    }

    fn zip_entry(
        &self,
        archive: &mut zip::ZipWriter<&mut fs::File>,
        src: &Path,
        relative: &Path,
    ) -> Result<()> {
        self.progress(&File::for_path(src))?;
        let kind = fs::symlink_metadata(src)?.file_type();
        let options = zip::write::SimpleFileOptions::default();
        ensure!(relative.to_str().is_some(), "ZIP requires UTF-8 filenames");
        if kind.is_dir() {
            archive.add_directory_from_path(relative, options)?;
            for item in fs::read_dir(src)? {
                let item = item?;
                self.zip_entry(archive, &item.path(), &relative.join(item.file_name()))?;
            }
        } else {
            ensure!(
                kind.is_file(),
                "Archives can only contain regular files and directories. Check {}.",
                src.display()
            );
            let size = fs::metadata(src)?.len();
            self.tracker.set_size(size);
            let options = options.large_file(size >= u32::MAX as u64);
            let options = if let Some(password) = &self.password {
                options.with_aes_encryption(zip::AesMode::Aes256, password)
            } else {
                options
            };
            archive.start_file_from_path(relative, options)?;
            self.stream(fs::File::open(src)?, archive)?;
        }
        Ok(())
    }

    fn request_password(&self, filename: &str) -> Result<Secret> {
        self.check()?;
        let (send, recv) = mpsc::channel();
        self.notices
            .send(Notice::Password(filename.to_owned(), send))
            .map_err(|_| anyhow!("Window closed"))?;
        let Some(value) = recv.recv()? else {
            self.cancel.cancel();
            bail!("Cancelled");
        };
        self.check()?;
        Ok(value)
    }

    pub(super) fn extract(&mut self, file: &File, dest: &File) -> Result<()> {
        self.check()?;
        check_destination(dest)?;
        let filename = name(file)?;
        let suffix = suffix(&filename).context("Choose a supported archive.")?;
        let name = rar::set_name(&filename).unwrap_or(&filename[..filename.len() - suffix.len()]);
        // Shared MIME glob aliases. Strip the real suffix before normalizing
        // the reader selection so the output directory keeps the full stem.
        let suffix = match suffix {
            ".gtar" => ".tar",
            ".tb2" => ".tar.bz2",
            ".taz" => ".tar.z",
            ".tlz" => ".tar.lzma",
            ".zipx" => ".zip",
            other => other,
        };
        let target = dest.child(if validate(name).is_ok() {
            name
        } else {
            "Extracted"
        });
        let Some(target) = self.target(target, false)? else {
            return Ok(());
        };
        let (parent, _workspace) = publish::workspace(&target)?;
        let parent = parent.as_path();
        let input = if matches!(suffix, ".zip" | ".z01") {
            spanned_zip::open(self, file, &filename, parent)?
        } else if matches!(suffix, ".zip.001" | ".7z.001") {
            multipart::join(self, file, &filename, parent)?
        } else if file.has_uri_scheme("file") {
            multipart::open_regular(&file.path().context("No local archive path")?)?
        } else {
            let mut input = tempfile::tempfile_in(parent)?;
            self.download(file, &self.remote_info(file)?, &mut input)?;
            input.rewind()?;
            self.progress(file)?;
            input
        };
        if libarchive::raw(suffix) {
            let output = libarchive::decompress(self, &input, suffix, parent)?;
            self.publish_file(output, &target)?;
            self.record_created(&target);
            return Ok(());
        }
        let staging = private_stage(parent)?;
        let output = staging.path();
        if matches!(suffix, ".7z" | ".7z.001" | ".cb7") {
            seven::extract(self, input, &filename, output)?;
        } else if matches!(suffix, ".rar" | ".cbr") {
            rar::extract(self, input, file, &filename, output)?;
        } else if matches!(suffix, ".zip" | ".z01" | ".zip.001" | ".jar" | ".cbz") {
            let mut secret = None;
            let mut archive = zip::ZipArchive::new(input)?;
            for i in 0..archive.len() {
                self.check()?;
                let encrypted = archive.by_index_raw(i)?.encrypted();
                let mut entry = if encrypted {
                    if secret.is_none() {
                        secret = Some(self.request_password(&filename)?);
                    }
                    archive
                        .by_index_decrypt(i, secret.as_ref().unwrap().as_bytes())
                        .context("Could not unlock this ZIP file")?
                } else {
                    archive.by_index(i)?
                };
                let relative = entry.enclosed_name().context("Invalid archive path")?;
                ensure!(!entry.is_symlink(), "Archive links are not supported.");
                self.unpack_entry(output, &relative, entry.is_dir(), entry.size(), &mut entry)?;
            }
        } else if matches!(
            suffix,
            ".tar"
                | ".tar.gz"
                | ".tgz"
                | ".tar.bz2"
                | ".tbz"
                | ".tbz2"
                | ".tar.xz"
                | ".txz"
                | ".tar.zst"
                | ".tzst"
        ) {
            let reader: Box<dyn Read> = match suffix {
                ".tar" => Box::new(input),
                ".tar.gz" | ".tgz" => Box::new(flate2::read::MultiGzDecoder::new(input)),
                ".tar.bz2" | ".tbz" | ".tbz2" => Box::new(bzip2::read::MultiBzDecoder::new(input)),
                ".tar.xz" | ".txz" => Box::new(lzma_rust2::XzReader::new(input, true)),
                ".tar.zst" | ".tzst" => Box::new(zstd::Decoder::new(input)?),
                _ => bail!("Unsupported archive."),
            };
            for item in tar::Archive::new(reader).entries()? {
                let mut entry = item?;
                let relative = entry.path()?.into_owned();
                let kind = entry.header().entry_type();
                ensure!(
                    kind.is_dir() || kind.is_file(),
                    "Archive contains a link or special file."
                );
                self.unpack_entry(output, &relative, kind.is_dir(), entry.size(), &mut entry)?;
            }
        } else {
            libarchive::extract(self, &input, suffix, output)?;
        }
        self.check()?;
        if !target.has_uri_scheme("file") {
            self.publish_remote(output, &target)?;
            self.record_created(&target);
            return Ok(());
        }
        let destination = target.path().context("No local output path")?;
        let digest = self.snapshot(&File::for_path(output))?;
        self.check()?;
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, output, CWD, &destination, RenameFlags::NOREPLACE)?;
        let _ = staging.keep();
        self.record_tree(&target, digest);
        Ok(())
    }

    pub(super) fn unpack_entry(
        &self,
        output: &Path,
        relative: &Path,
        is_dir: bool,
        size: u64,
        reader: impl Read,
    ) -> Result<()> {
        if let Some(file) = self.create_entry(output, relative, is_dir, size)? {
            self.stream(reader, file)?;
        }
        Ok(())
    }

    // RAR pushes data to a writer, while other decoders give us a reader.
    // Both paths share the same validation, staging, and no-overwrite rules.
    fn create_entry(
        &self,
        output: &Path,
        relative: &Path,
        is_dir: bool,
        size: u64,
    ) -> Result<Option<fs::File>> {
        ensure!(
            relative
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
            "Invalid archive path."
        );
        let path = output.join(relative);
        self.progress(&File::for_path(&path))?;
        self.tracker.set_size(size);
        if is_dir {
            fs::create_dir_all(path)?;
            Ok(None)
        } else {
            fs::create_dir_all(path.parent().context("Invalid archive path")?)?;
            Ok(Some(fs::File::create_new(path)?))
        }
    }
}
