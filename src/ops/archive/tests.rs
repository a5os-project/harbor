use super::super::tests::job;
use super::*;
use rars::{ArchiveVersion, Builder};
use std::os::unix::fs::symlink;
use tempfile::tempdir;

const TEST_PASSWORD: &str = "fixture-only";

fn unlock(path: &Path, password: Option<&'static str>) -> Result<()> {
    let mut reader = job();
    let (send, receive) = mpsc::channel();
    reader.notices = send;
    let name = path.file_name().unwrap().to_owned();
    let prompt = std::thread::spawn(move || {
        let Notice::Password(filename, reply) =
            receive.recv_timeout(Duration::from_secs(8)).unwrap()
        else {
            panic!("Expected an archive password prompt");
        };
        assert_eq!(name, filename.as_str());
        reply
            .send(password.map(|s| Zeroizing::new(s.to_owned())))
            .unwrap();
    });
    let result = reader.extract(
        &File::for_path(path),
        &File::for_path(path.parent().unwrap()),
    );
    prompt.join().unwrap();
    assert_eq!(reader.cancel.is_cancelled(), password.is_none());
    assert_eq!(reader.moves.len(), usize::from(result.is_ok()));
    result
}

#[test]
fn encrypted_seven_zip_hides_names_and_round_trips() -> Result<()> {
    use std::process::{Command, Stdio};
    let temp = tempdir()?;
    let root = temp.path();
    let source = root.join("folder");
    fs::create_dir_all(source.join("empty"))?;
    fs::write(source.join("Ø.txt"), b"Harbor")?;
    fs::write(source.join("blank"), [])?;
    let path = root.join("locked.7z");
    let mut writer = job();
    writer.password = Some(Zeroizing::new(TEST_PASSWORD.to_owned()));
    writer.compress(&[File::for_path(source)], &File::for_path(&path), ".7z")?;
    assert!(matches!(
        sevenz_rust2::ArchiveReader::new(fs::File::open(&path)?, sevenz_rust2::Password::empty()),
        Err(sevenz_rust2::Error::PasswordRequired)
    ));
    if Path::new("/usr/bin/7z").is_file() {
        let mut check = Command::new("/usr/bin/7z")
            .current_dir(root)
            .args(["t", "locked.7z"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        writeln!(check.stdin.take().unwrap(), "{TEST_PASSWORD}")?;
        assert!(check.wait()?.success());
    }
    for password in [None, Some("incorrect")] {
        assert!(unlock(&path, password).is_err());
        assert_eq!(fs::read_dir(root)?.count(), 2);
    }
    unlock(&path, Some(TEST_PASSWORD))?;
    assert_eq!(fs::read(root.join("locked/folder/Ø.txt"))?, b"Harbor");
    assert!(root.join("locked/folder/empty").is_dir());
    assert_eq!(fs::metadata(root.join("locked/folder/blank"))?.len(), 0);
    Ok(())
}

#[test]
fn seven_zip_prompts_for_encrypted_members_with_plain_headers() -> Result<()> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, encoder_options::AesEncoderOptions};
    let root = tempdir()?;
    let path = root.path().join("visible.7z");
    let mut writer = ArchiveWriter::new(fs::File::create(&path)?)?;
    writer.set_content_methods(vec![AesEncoderOptions::new(TEST_PASSWORD.into()).into()]);
    writer.set_encrypt_header(false);
    writer.push_archive_entry(
        ArchiveEntry::new_file("payload"),
        Some(b"fixture".as_slice()),
    )?;
    writer.finish()?;
    unlock(&path, Some(TEST_PASSWORD))?;
    assert_eq!(fs::read(root.path().join("visible/payload"))?, b"fixture");
    Ok(())
}

#[test]
fn seven_zip_rejects_parent_paths_and_links() -> Result<()> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let root = tempdir()?;
    for (name, attr) in [
        ("../escape", 0),
        ("link", 0o120777 << 16),
        ("junction", 0x400),
    ] {
        let path = root.path().join("invalid.7z");
        let mut writer = ArchiveWriter::new(fs::File::create(&path)?)?;
        let mut entry = ArchiveEntry::new_file(name);
        entry.has_windows_attributes = true;
        entry.windows_attributes = attr;
        writer.push_archive_entry(entry, Some(b"fixture".as_slice()))?;
        writer.finish()?;
        assert!(
            job()
                .extract(&File::for_path(path), &File::for_path(root.path()))
                .is_err()
        );
        assert_eq!(fs::read_dir(root.path())?.count(), 1);
    }
    Ok(())
}

#[test]
fn encrypted_rar_supports_both_header_modes() -> Result<()> {
    for version in [ArchiveVersion::Rar40, ArchiveVersion::Rar50] {
        for hide_names in [false, true] {
            let root = tempdir()?;
            let path = root.path().join("locked.rar");
            let mut builder = Builder::new(version)
                .store(true)
                .password(Some(TEST_PASSWORD.as_bytes().to_owned()))
                .header_encryption(hide_names);
            builder.add_directory(b"empty".to_vec(), None, None)?;
            builder.add_bytes(b"folder/file".to_vec(), b"payload".to_vec(), None, None)?;
            fs::write(&path, builder.to_bytes()?)?;
            assert!(unlock(&path, Some("incorrect")).is_err());
            assert!(unlock(&path, None).is_err());
            assert_eq!(fs::read_dir(root.path())?.count(), 1);
            unlock(&path, Some(TEST_PASSWORD))?;
            assert_eq!(
                fs::read(root.path().join("locked/folder/file"))?,
                b"payload"
            );
            assert!(root.path().join("locked/empty").is_dir());
        }
    }
    Ok(())
}

#[test]
fn rar_rejects_links() -> Result<()> {
    for version in [ArchiveVersion::Rar40, ArchiveVersion::Rar50] {
        let root = tempdir()?;
        let path = root.path().join("unsafe.rar");
        let mut builder = Builder::new(version);
        builder.add_unix_symlink(b"link".to_vec(), b"../target".to_vec(), false, None, None)?;
        fs::write(&path, builder.to_bytes()?)?;
        assert!(
            job()
                .extract(&File::for_path(path), &File::for_path(root.path()))
                .is_err()
        );
        assert_eq!(fs::read_dir(root.path())?.count(), 1);
    }
    Ok(())
}

#[test]
fn rar_checks_numbered_and_legacy_volumes() -> Result<()> {
    for version in [ArchiveVersion::Rar40, ArchiveVersion::Rar50] {
        let root = tempdir()?;
        let name = root.path().join("bundle.rar");
        let mut builder = Builder::new(version).store(true).volume_size(Some(1024));
        builder.add_bytes(b"data".to_vec(), vec![55; 3300], None, None)?;
        let volumes = builder.build_volumes(None)?;
        assert!(volumes.len() > 2);
        let naming = rars::volume_name::VolumeNaming::of(version);
        let part = |i| rars::volume_name::for_writing(&name, naming, i, volumes.len()).unwrap();
        let extract = || job().extract(&File::for_path(part(0)), &File::for_path(root.path()));
        fs::write(part(0), &volumes[0])?;
        assert!(extract().is_err());
        assert!(!root.path().join("bundle").exists());
        for (i, data) in volumes.iter().enumerate().skip(1) {
            fs::write(part(i), data)?;
        }
        extract()?;
        assert_eq!(fs::read(root.path().join("bundle/data"))?, vec![55; 3300]);
    }
    Ok(())
}

#[test]
fn split_byte_streams_require_complete_regular_parts() -> Result<()> {
    for ext in [".7z", ".zip"] {
        let root = tempdir()?;
        let source = root.path().join("data");
        fs::write(&source, b"A fixture")?;
        let complete = root.path().join(format!("bundle{ext}"));
        job().compress(&[File::for_path(source)], &File::for_path(&complete), ext)?;
        let bytes = fs::read(&complete)?;
        let first = complete.with_added_extension("001");
        let second = complete.with_added_extension("002");
        let (left, right) = bytes.split_at(bytes.len() / 2);
        fs::write(&first, left)?;
        let extract = || job().extract(&File::for_path(&first), &File::for_path(root.path()));
        assert!(extract().is_err());
        symlink(&complete, &second)?;
        assert!(extract().is_err());
        fs::remove_file(&second)?;
        assert!(!root.path().join("bundle").exists());
        fs::write(&second, right)?;
        extract()?;
        assert_eq!(fs::read(root.path().join("bundle/data"))?, b"A fixture");
    }
    Ok(())
}

#[test]
fn desktop_aliases_keep_the_stem_and_refuse_symlink_inputs() -> Result<()> {
    for (suffix, format) in [(".gtar", ".tar"), (".tb2", ".tar.bz2"), (".zipx", ".zip")] {
        let temp = tempdir()?;
        let root = temp.path();
        let source = root.join("notes.txt");
        fs::write(&source, "Contents")?;
        let path = root.join(format!("project{suffix}"));
        let archive = File::for_path(&path);
        let folder = File::for_path(root);
        assert!(opens_as_archive(&name(&archive)?));
        job().compress(&[File::for_path(&source)], &archive, format)?;
        job().extract(&archive, &folder)?;
        assert_eq!(fs::read(root.join("project/notes.txt"))?, b"Contents");

        // A path may be replaced after the opening dialog is displayed.
        let link = root.join(format!("alias{suffix}"));
        symlink(&path, &link)?;
        assert!(job().extract(&File::for_path(&link), &folder).is_err());
        assert!(!root.join("alias").exists());
    }
    Ok(())
}
