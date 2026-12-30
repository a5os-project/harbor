//! Enumerate matching directory pairs on a worker. Missing directories stay
//! whole so the existing transfer engine owns recursion, staging and undo.
use anyhow::{Context, Result, ensure};
use gtk::{gio, prelude::*};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

const NOFOLLOW: gio::FileQueryInfoFlags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
const ATTRS: &str = "standard::name,standard::type,standard::size,standard::is-symlink,time::modified,time::modified-usec";
const LIMIT: usize = 50_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Difference {
    Missing,
    Extra,
    Newer,
    Older,
    Different,
    Type,
    Unknown,
    Unsupported,
}

impl Difference {
    pub fn label(self) -> &'static str {
        match self {
            Self::Missing => "Missing at destination",
            Self::Extra => "Destination only",
            Self::Newer => "Source newer",
            Self::Older => "Destination newer",
            Self::Different => "Different contents",
            Self::Type => "Different types",
            Self::Unknown => "Details unavailable",
            Self::Unsupported => "Link or special file",
        }
    }
}

#[derive(Debug)]
pub(super) struct Row {
    pub relative: PathBuf,
    pub difference: Difference,
    pub folder: bool,
    pub sizes: [Option<u64>; 2],
}

#[derive(Default, Debug)]
pub(super) struct Report {
    pub matches: usize,
    pub rows: Vec<Row>,
}

struct Entry {
    kind: gio::FileType,
    bytes: Option<u64>,
    modified: Option<(u64, Option<u32>)>,
}
impl Entry {
    fn new(info: &gio::FileInfo) -> Self {
        Self {
            kind: if info.boolean("standard::is-symlink") {
                gio::FileType::SymbolicLink
            } else {
                info.file_type()
            },
            bytes: crate::file_info::size(info),
            modified: info.has_attribute("time::modified").then(|| {
                (
                    info.attribute_uint64("time::modified"),
                    info.has_attribute("time::modified-usec")
                        .then(|| info.attribute_uint32("time::modified-usec")),
                )
            }),
        }
    }
}

fn digest(file: &gio::File, cancel: &gio::Cancellable) -> Result<blake3::Hash> {
    let stream = file.read(Some(cancel))?;
    let mut buffer = vec![0u8; 128 * 1024];
    let mut hash = blake3::Hasher::new();
    loop {
        let n = stream.read(&mut buffer, Some(cancel))?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hash.finalize())
}

fn compare_files(
    a: &Entry,
    b: &Entry,
    files: &[gio::File; 2],
    verify: bool,
    cancel: &gio::Cancellable,
) -> Result<Option<Difference>> {
    let different_size = matches!((a.bytes,b.bytes),(Some(i), Some(j)) if i!=j);
    if verify && !different_size && digest(&files[0], cancel)? == digest(&files[1], cancel)? {
        return Ok(None);
    }
    if let (Some(mut left), Some(mut right)) = (a.modified, b.modified) {
        // Whole-second backends and FAT can round times in opposite
        // directions. Content checks always take precedence over this hint.
        let coarse = left.1.is_none() || right.1.is_none();
        if coarse {
            left.1 = None;
            right.1 = None;
        }
        if !verify
            && a.bytes.is_some()
            && a.bytes == b.bytes
            && left.0.abs_diff(right.0) <= 2
            && (coarse
                || files.iter().any(|f| !f.is_native())
                || left.1 == Some(0)
                || right.1 == Some(0))
        {
            return Ok(None);
        }
        if left > right {
            return Ok(Some(Difference::Newer));
        }
        if left < right {
            return Ok(Some(Difference::Older));
        }
        if !verify && a.bytes.is_some() && a.bytes == b.bytes {
            return Ok(None);
        }
    }
    Ok(Some(if different_size || verify {
        Difference::Different
    } else {
        Difference::Unknown
    }))
}

fn folder_pair(roots: &[gio::File; 2], relative: &Path) -> [gio::File; 2] {
    roots.each_ref().map(|root| {
        if relative.as_os_str().is_empty() {
            root.clone()
        } else {
            root.resolve_relative_path(relative)
        }
    })
}

fn directories(roots: &[gio::File; 2], cancel: &gio::Cancellable) -> Result<()> {
    for root in roots {
        let info = root.query_info(
            "standard::type,standard::is-symlink",
            NOFOLLOW,
            Some(cancel),
        )?;
        ensure!(
            info.file_type() == gio::FileType::Directory && !info.boolean("standard::is-symlink"),
            "Open the original folders to compare them."
        );
    }
    Ok(())
}

pub(super) fn compare(
    roots: &[gio::File; 2],
    verify: bool,
    cancel: &gio::Cancellable,
) -> Result<Report> {
    let [a, b] = roots;
    ensure!(
        !a.equal(b) && !a.has_prefix(b) && !b.has_prefix(a),
        "Choose two separate folders."
    );
    directories(roots, cancel)?;
    if let (Some(a), Some(b)) = (a.path(), b.path()) {
        let (a, b) = (a.canonicalize()?, b.canonicalize()?);
        ensure!(
            !a.starts_with(&b) && !b.starts_with(&a),
            "Choose two separate folders."
        );
    }
    let mut report = Report::default();
    let mut queue = VecDeque::from([PathBuf::new()]);
    let mut total = 0;
    'folders: while let Some(parent) = queue.pop_front() {
        let folders = folder_pair(roots, &parent);
        let mut pairs: BTreeMap<PathBuf, [Option<Entry>; 2]> = BTreeMap::new();
        for (i, folder) in folders.iter().enumerate() {
            let entries = folder.enumerate_children(ATTRS, NOFOLLOW, Some(cancel));
            loop {
                let info = match &entries {
                    Ok(iter) => iter.next_file(Some(cancel)),
                    Err(err) => Err(err.clone()),
                };
                let info = match info {
                    Ok(Some(info)) => info,
                    Ok(None) => break,
                    Err(err) => {
                        cancel.set_error_if_cancelled()?;
                        if parent.as_os_str().is_empty() {
                            return Err(err).with_context(|| {
                                format!("Could not list {}", folder.parse_name())
                            });
                        }
                        // Discard both partial listings, or their unmatched
                        // entries would look like safe copy candidates.
                        report.rows.push(Row {
                            relative: parent,
                            difference: Difference::Unknown,
                            folder: true,
                            sizes: [None, None],
                        });
                        continue 'folders;
                    }
                };
                total += 1;
                ensure!(
                    total <= LIMIT,
                    "More than {LIMIT} entries. Compare smaller folders."
                );
                let name = info.name();
                ensure!(
                    name.file_name().is_some_and(|n| n == name.as_os_str()),
                    "Invalid item name."
                );
                pairs.entry(name).or_default()[i] = Some(Entry::new(&info));
            }
        }
        for (name, pair) in pairs {
            cancel.set_error_if_cancelled()?;
            let relative = parent.join(&name);
            ensure!(
                relative.as_os_str().len() <= 4096,
                "A relative path is too long to compare."
            );
            let kinds = pair.each_ref().map(|x| x.as_ref().map(|v| v.kind));
            use Difference::*;
            use gio::FileType::{Directory, Regular};
            let difference = match kinds {
                [Some(Directory), Some(Directory)] => {
                    ensure!(
                        relative.components().count() <= 96,
                        "Folders are too deeply nested."
                    );
                    queue.push_back(relative);
                    continue;
                }
                [Some(Regular), Some(Regular)] => {
                    let files = folders.each_ref().map(|f| f.child(&name));
                    let Some(diff) = compare_files(
                        pair[0].as_ref().unwrap(),
                        pair[1].as_ref().unwrap(),
                        &files,
                        verify,
                        cancel,
                    )
                    .unwrap_or(Some(Unknown)) else {
                        report.matches += 1;
                        continue;
                    };
                    cancel.set_error_if_cancelled()?;
                    diff
                }
                [Some(Regular | Directory), None] => Missing,
                [None, Some(Regular | Directory)] => Extra,
                [Some(a), Some(b)] if a != b => Type,
                _ => Unsupported,
            };
            report.rows.push(Row {
                relative,
                difference,
                folder: kinds.contains(&Some(Directory)),
                sizes: pair.map(|x| x.and_then(|v| v.bytes)),
            });
        }
    }
    report.rows.sort_by(|a, b| {
        (a.difference != Difference::Missing, &a.relative)
            .cmp(&(b.difference != Difference::Missing, &b.relative))
    });
    Ok(report)
}

// Recheck the selected plan, including parent directories. The normal copy
// operation still handles racing arrivals and never silently replaces them.
pub(super) fn prepare(
    roots: [gio::File; 2],
    choices: Vec<(PathBuf, bool)>,
    cancel: &gio::Cancellable,
) -> Result<Vec<(gio::File, Vec<gio::File>)>> {
    use gio::FileType::{Directory, Regular};
    directories(&roots, cancel)?;
    let mut groups = BTreeMap::new();
    for (relative, folder) in choices {
        cancel.set_error_if_cancelled()?;
        let parent = relative.parent().context("No containing folder")?;
        if !groups.contains_key(parent) {
            for ancestor in parent.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
                directories(&folder_pair(&roots, ancestor), cancel)?;
            }
        }
        let [file, dest] = folder_pair(&roots, &relative);
        let current = file.query_info(
            "standard::type,standard::is-symlink",
            NOFOLLOW,
            Some(cancel),
        )?;
        ensure!(
            current.file_type() == if folder { Directory } else { Regular }
                && !current.boolean("standard::is-symlink"),
            "An item changed. Compare the folders again."
        );
        match dest.query_info("standard::type", NOFOLLOW, Some(cancel)) {
            Err(e) if e.matches(gio::IOErrorEnum::NotFound) => (),
            Err(e) => return Err(e.into()),
            Ok(_) => anyhow::bail!("The destination changed. Compare the folders again."),
        }
        let dir = dest.parent().context("Destination has no parent.")?;
        groups
            .entry(parent.to_owned())
            .or_insert_with(|| (dir, Vec::new()))
            .1
            .push(file);
    }
    Ok(groups.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::symlink,
        time::{Duration, SystemTime},
    };

    #[test]
    fn checksum_distinguishes_files_with_equal_size_and_timestamp() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let a = dir.path().join("source");
        let b = dir.path().join("target");
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_750_000_000);
        for folder in [&a, &b] {
            fs::create_dir(folder)?;
            fs::write(folder.join("identical"), "sample")?;
            fs::write(
                folder.join("name"),
                if folder == &a { "source" } else { "target" },
            )?;
            fs::File::open(folder.join("name"))?.set_modified(modified)?;
            fs::File::open(folder.join("identical"))?.set_modified(modified)?;
        }
        let roots = [gio::File::for_path(&a), gio::File::for_path(&b)];
        let cancel = gio::Cancellable::new();
        assert_eq!(compare(&roots, false, &cancel)?.matches, 2);
        let verified = compare(&roots, true, &cancel)?;
        assert_eq!(verified.matches, 1);
        assert_eq!(verified.rows[0].difference, Difference::Different);
        fs::File::open(a.join("name"))?.set_modified(modified + Duration::from_secs(2))?;
        assert_eq!(compare(&roots, false, &cancel)?.matches, 2);
        assert_eq!(compare(&roots, true, &cancel)?.matches, 1);
        fs::File::open(a.join("name"))?.set_modified(modified + Duration::from_secs(3))?;
        assert_eq!(
            compare(&roots, false, &cancel)?.rows[0].difference,
            Difference::Newer
        );
        assert_eq!(
            compare(&[roots[1].clone(), roots[0].clone()], false, &cancel)?.rows[0].difference,
            Difference::Older
        );
        cancel.cancel();
        assert!(compare(&roots, true, &cancel).is_err());
        Ok(())
    }

    #[test]
    fn only_missing_items_are_eligible_and_a_stale_plan_is_rejected() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let a = dir.path().join("source");
        let b = dir.path().join("target");
        fs::create_dir_all(a.join("shared"))?;
        fs::create_dir_all(b.join("shared"))?;
        fs::create_dir_all(a.join("new folder"))?;
        fs::write(a.join("new folder/.hidden"), "child")?;
        fs::write(a.join("shared/missing"), "one")?;
        fs::write(b.join("extra"), "keep")?;
        symlink(&b, a.join("link"))?;
        let roots = [gio::File::for_path(&a), gio::File::for_path(&b)];
        let cancel = gio::Cancellable::new();
        let report = compare(&roots, true, &cancel)?;
        assert_eq!(report.rows.len(), 4);
        assert!(
            report
                .rows
                .iter()
                .any(|r| r.difference == Difference::Unsupported)
        );
        let choices = report
            .rows
            .into_iter()
            .filter(|row| row.difference == Difference::Missing)
            .map(|r| (r.relative, r.folder))
            .collect::<Vec<_>>();
        let groups = prepare(roots.clone(), choices.clone(), &cancel)?;
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[1].0.path().unwrap(), b.join("shared"));
        assert_eq!(groups[1].1[0].path().unwrap(), a.join("shared/missing"));
        fs::write(b.join("shared/missing"), "someone else")?;
        assert!(prepare(roots.clone(), choices.clone(), &cancel).is_err());
        fs::rename(b.join("shared"), b.join("moved"))?;
        symlink(&a, b.join("shared"))?;
        assert!(prepare(roots.clone(), choices, &cancel).is_err());
        assert_eq!(fs::read(b.join("moved/missing"))?, b"someone else");
        assert!(
            compare(
                &[roots[0].clone(), roots[0].child("shared")],
                false,
                &cancel
            )
            .is_err()
        );
        assert!(compare(&[roots[0].clone(), roots[0].clone()], false, &cancel).is_err());
        Ok(())
    }
}
