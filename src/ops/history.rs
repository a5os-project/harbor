//! Guard directory inverses with two independent comparisons. Payload permits
//! a copy to have new inodes. Identity also catches replacement or mode changes.
use super::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Snapshot {
    pub(super) payload: blake3::Hash,
    identity: blake3::Hash,
}

fn field(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

impl Job {
    pub(super) fn snapshot(&self, file: &File) -> Result<Snapshot> {
        self.check()?;
        let flags = "standard::type,standard::size,standard::symlink-target,id::file,etag::value,unix::mode,unix::uid,unix::gid";
        let info = file.query_info(flags, NOFOLLOW, Some(&self.cancel))?;
        let before =
            Stamp::from_info(&info).context("This location cannot verify the item identity")?;
        let mut payload = blake3::Hasher::new();
        let mut identity = blake3::Hasher::new();
        field(&mut identity, before.id.as_bytes());
        field(&mut identity, before.etag.as_bytes());
        for attr in ["unix::mode", "unix::uid", "unix::gid"] {
            identity.update(&info.attribute_uint32(attr).to_le_bytes());
        }
        match before.kind {
            gio::FileType::Directory => {
                payload.update(b"D");
                let mut children = self.children(file)?;
                children.sort_by_cached_key(|c| c.basename());
                for child in children {
                    let name = child.basename().context("Missing child name")?;
                    let digest = self.snapshot(&child)?;
                    field(&mut payload, name.as_os_str().as_encoded_bytes());
                    payload.update(digest.payload.as_bytes());
                    identity.update(digest.identity.as_bytes());
                }
            }
            gio::FileType::Regular => {
                payload.update(b"F");
                self.tracker.begin(
                    file,
                    crate::file_info::size(&info).unwrap_or_default(),
                    true,
                );
                let input = file.read(Some(&self.cancel))?;
                let mut buffer = vec![0u8; 128 * 1024];
                loop {
                    self.check()?;
                    let n = input.read(&mut buffer, Some(&self.cancel))?;
                    if n == 0 {
                        break;
                    }
                    payload.update(&buffer[..n]);
                    self.tracker.advance(n);
                }
            }
            gio::FileType::SymbolicLink => {
                payload.update(b"L");
                let link = info.symlink_target().context("Missing link target")?;
                field(&mut payload, link.as_os_str().as_encoded_bytes());
            }
            _ => bail!("Cannot verify special files."),
        }
        before.verify(file)?;
        Ok(Snapshot {
            payload: payload.finalize(),
            identity: identity.finalize(),
        })
    }

    pub(super) fn verify_tree(&self, file: &File, expected: Option<Snapshot>) -> Result<()> {
        if let Some(snapshot) = expected {
            ensure!(
                self.snapshot(file)? == snapshot,
                "Contents of “{}” changed. The folder has been left in place.",
                name(file)?
            );
        }
        Ok(())
    }

    pub(super) fn different_devices(&self, src: &File, dest: &File) -> bool {
        use std::os::unix::fs::MetadataExt;
        let compare = || {
            let from = fs::symlink_metadata(src.path()?).ok()?;
            let parent = fs::metadata(dest.parent()?.path()?).ok()?;
            Some(from.is_dir() && from.dev() != parent.dev())
        };
        compare().unwrap_or(false)
    }

    /// Keep a recoverable original. A backend without Trash never silently
    /// degrades to recursive deletion.
    pub(super) fn move_across_devices(&mut self, src: &File, dest: &File) -> Result<()> {
        let before = self.snapshot(src)?;
        self.copy_tree(src, dest)?;
        let copied = self.snapshot(dest)?;
        ensure!(
            copied.payload == before.payload,
            "The copy could not be verified. Both folders were retained."
        );
        self.record_tree(dest, copied);
        self.verify_tree(src, Some(before))?;
        for file in [src, dest] {
            let info = file.query_info("access::can-trash", NOFOLLOW, Some(&self.cancel))?;
            ensure!(
                info.boolean("access::can-trash"),
                "Both locations must support Trash for a reversible move. A verified copy was created. The original is unchanged."
            );
        }
        self.trash_guarded(src, Some(before))?;
        Ok(())
    }

    pub(super) fn record_tree(&mut self, file: &File, digest: Snapshot) {
        if let Some(stamp) = Stamp::read(file) {
            self.moves.push(Step::Trash {
                file: file.clone(),
                stamp,
                tree: Some(digest),
            });
        } else {
            self.incomplete_history = true;
        }
        self.changes.created.push(file.clone());
    }
}

impl Job {
    /// Check every prerequisite before the first change. For example, an
    /// emptied Trash must not make Undo Replace remove the incoming file.
    pub(super) fn check_history(&self, steps: &[Step]) -> Result<()> {
        let mut vacated = std::collections::HashSet::new();
        for step in steps {
            self.check()?;
            let destination = match step {
                Step::Move { from, to, stamp } => {
                    stamp.verify(from)?;
                    vacated.insert(from.uri());
                    Some(to)
                }
                Step::Trash { file, stamp, tree } => {
                    stamp.verify(file)?;
                    self.verify_tree(file, *tree)?;
                    vacated.insert(file.uri());
                    None
                }
                Step::MergedFolder { file, id } => {
                    self.verify_merged_folder(file, id)?;
                    ensure!(
                        self.children(file)?
                            .iter()
                            .all(|c| vacated.contains(&c.uri())),
                        "“{}” contains new items. They have been left in place.",
                        name(file)?
                    );
                    vacated.insert(file.uri());
                    None
                }
                Step::Restore {
                    entry,
                    original,
                    stamp,
                    date,
                    tree,
                    ..
                } => {
                    let info = entry.query_info(TRASH_INFO, NOFOLLOW, Some(&self.cancel))?;
                    ensure!(
                        matches_trash(&info, original, stamp).as_ref() == Some(date),
                        "The original item is no longer in Trash."
                    );
                    self.verify_tree(entry, *tree)?;
                    Some(original)
                }
            };
            if let Some(target) = destination {
                ensure!(
                    vacated.remove(&target.uri()) || self.info_if_exists(target)?.is_none(),
                    "“{}” already exists. Move it before reversing this operation.",
                    name(target)?
                );
            }
        }
        Ok(())
    }

    pub(super) fn verify_merged_folder(&self, file: &File, id: &str) -> Result<()> {
        ensure!(
            Stamp::read(file)
                .is_some_and(|stamp| stamp.kind == gio::FileType::Directory && stamp.id == id),
            "The original folder has been replaced."
        );
        Ok(())
    }

    pub(super) fn retire_merged_folder(&mut self, file: &File) -> Result<()> {
        ensure!(
            self.children(file)?.is_empty(),
            "The source folder now contains new items."
        );
        let index = self.moves.len();
        self.trash(file)?;
        if let Some(Step::Restore { merged, .. }) = self.moves.get_mut(index) {
            *merged = true;
        }
        Ok(())
    }
}
