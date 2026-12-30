//! GTK and GNOME use one UTF-8 bookmark per line, URI followed by an optional
//! label. Keep unrelated lines, even ones we don't understand, on user edits.
use gtk::{gio, glib, prelude::*};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

pub(super) type Entry = (String, String);

pub(super) fn path() -> PathBuf {
    glib::user_config_dir().join("gtk-3.0/bookmarks")
}
fn config() -> PathBuf {
    glib::user_config_dir().join("harbor")
}

fn parse(line: &str) -> Option<Entry> {
    let (uri, label) = line.split_once(' ').unwrap_or((line, ""));
    (uri.contains("://") && glib::uri_parse_scheme(uri).is_some())
        .then(|| (uri.to_string(), label.to_string()))
}

fn edits_path() -> PathBuf {
    config().join("bookmark-relocations.json")
}

fn relocations() -> BTreeMap<String, String> {
    fs::read(edits_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub(super) struct Snapshot {
    path: PathBuf,
    raw: String,
    etag: Option<glib::GString>,
    entries: Vec<Entry>,
}

impl Snapshot {
    pub fn load() -> anyhow::Result<Self> {
        let mut data = Self::read(&path())?;
        // Never replace GTK's file on startup. Include Harbor-only entries
        // until the user next explicitly edits their bookmark list.
        let legacy = config().join("bookmarks");
        if !config().join("gtk-bookmarks-linked").exists() && legacy.exists() {
            let mut seen: HashSet<_> = data.entries.iter().map(|(uri, _)| uri.clone()).collect();
            data.entries.extend(
                fs::read_to_string(legacy)?
                    .lines()
                    .filter_map(parse)
                    .filter(|(uri, _)| seen.insert(uri.clone())),
            );
        }
        let moves = relocations();
        for (uri, _) in &mut data.entries {
            if let Some(new) = moves.get(uri) {
                *uri = new.clone();
            }
        }
        Ok(data)
    }

    fn read(path: &Path) -> anyhow::Result<Self> {
        let file = gio::File::for_path(path);
        let (raw, etag) = match file.load_contents(gio::Cancellable::NONE) {
            Ok((bytes, etag)) => (String::from_utf8(bytes.to_vec())?, etag),
            Err(e) if e.matches(gio::IOErrorEnum::NotFound) => (String::new(), None),
            Err(e) => return Err(e.into()),
        };
        anyhow::ensure!(!raw.contains('\0'), "Invalid bookmark file.");
        let entries = raw.lines().filter_map(parse).collect();
        Ok(Self {
            path: path.to_path_buf(),
            raw,
            etag,
            entries,
        })
    }

    fn write(&self, entries: &[Entry]) -> anyhow::Result<()> {
        let mut lines = entries.iter().map(|(uri, name)| {
            if name.is_empty() {
                uri.clone()
            } else {
                format!("{uri} {name}")
            }
        });
        let mut output = String::new();
        for old in self.raw.lines() {
            let line = if parse(old).is_none() {
                old.to_string()
            } else if let Some(line) = lines.next() {
                line
            } else {
                continue;
            };
            output.push_str(&line);
            output.push('\n');
        }
        for line in lines {
            output.push_str(&line);
            output.push('\n');
        }
        if output == self.raw {
            return Ok(());
        }
        let parent = self.path.parent().unwrap();
        fs::create_dir_all(parent)?;
        if self.etag.is_none() {
            // Don't replace a file another application just created.
            let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
            std::io::Write::write_all(&mut tmp, output.as_bytes())?;
            tmp.persist_noclobber(&self.path)?;
        } else {
            // GIO compares the etag before replacing. Preserve the external
            // editor's copy and report a conflict if it changed in the meantime.
            let now = fs::read_to_string(&self.path)?;
            anyhow::ensure!(
                now == self.raw,
                "Bookmarks changed in another application. Please retry."
            );
            gio::File::for_path(&self.path).replace_contents(
                output.as_bytes(),
                self.etag.as_deref(),
                false,
                gio::FileCreateFlags::PRIVATE,
                gio::Cancellable::NONE,
            )?;
        }
        Ok(())
    }
}

pub(crate) fn list() -> Vec<Entry> {
    Snapshot::load().map(|s| s.entries).unwrap_or_default()
}

pub(super) fn edit(action: impl FnOnce(&mut Vec<Entry>)) -> anyhow::Result<()> {
    let source = Snapshot::load()?;
    let mut entries = source.entries.clone();
    action(&mut entries);
    if entries == source.entries {
        return Ok(());
    }
    anyhow::ensure!(
        !entries.iter().any(
            |(uri, name)| uri.contains(['\n', '\r', '\0']) || name.contains(['\n', '\r', '\0'])
        ),
        "Invalid bookmark name."
    );
    fs::create_dir_all(config())?;
    source.write(&entries)?;
    glib::file_set_contents(config().join("gtk-bookmarks-linked"), b"1")?;
    glib::file_set_contents(edits_path(), b"{}")?;
    Ok(())
}

// Background move notifications only update our private aliases. GTK's
// shared file is written solely by the edit path above.
pub(super) fn relocate(old: &gio::File, new: &gio::File) -> anyhow::Result<()> {
    let mut changes = relocations();
    let mut changed = false;
    for (uri, _) in Snapshot::load()?.entries {
        if let Some(target) = crate::state::relocated(&gio::File::for_uri(&uri), old, new) {
            let mut prior = false;
            for value in changes.values_mut() {
                if *value == uri {
                    *value = target.uri().to_string();
                    prior = true;
                }
            }
            if !prior {
                changes.insert(uri, target.uri().to_string());
            }
            changed = true;
        }
    }
    if changed {
        fs::create_dir_all(config())?;
        glib::file_set_contents(edits_path(), &serde_json::to_vec(&changes)?)?;
    }
    Ok(())
}

pub(super) fn reorder(entries: &mut Vec<Entry>, from: &str, to: &str, below: bool) {
    if from == to {
        return;
    }
    let Some(i) = entries.iter().position(|(uri, _)| uri == from) else {
        return;
    };
    let Some(j) = entries.iter().position(|(uri, _)| uri == to) else {
        return;
    };
    let moved = entries.remove(i);
    entries.insert(j + usize::from(below) - usize::from(i < j), moved);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reorder_and_preserve_unrecognized_lines() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("bookmarks");
        fs::write(
            &path,
            "# extra\nfile:///aa A name\nsftp://host/path\nfile:///bb\n",
        )?;
        let data = Snapshot::read(&path)?;
        let mut copy = data.entries.clone();
        reorder(&mut copy, "file:///aa", "file:///bb", true);
        data.write(&copy)?;
        assert_eq!(
            fs::read_to_string(&path)?,
            "# extra\nsftp://host/path\nfile:///bb\nfile:///aa A name\n"
        );
        reorder(&mut copy, "file:///aa", "sftp://host/path", false);
        assert_eq!(copy, data.entries);
        Ok(())
    }
    #[test]
    fn stale_and_invalid_files_are_never_overwritten() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("bookmarks");
        let empty = Snapshot::read(&path)?;
        let entries = vec![("file:///a".to_string(), "".to_string())];
        fs::write(&path, "file:///b\n")?;
        assert!(empty.write(&entries).is_err());
        let stale = Snapshot::read(&path)?;
        fs::write(&path, "file:///new\n")?;
        assert!(stale.write(&entries).is_err());
        assert_eq!(fs::read_to_string(&path)?, "file:///new\n");
        fs::write(&path, [0xff])?;
        assert!(Snapshot::read(&path).is_err());
        Ok(())
    }
}
