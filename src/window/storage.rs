//! Local, read-only storage analysis. Only the explicit duplicate check ever
//! opens file contents. Keep a descriptor for the selected folder across scans.
use super::*;
use rustix::fs::{self, Dir, FileType, Mode, OFlags, ResolveFlags, Stat};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    ffi::OsStr,
    io::Read,
    os::{fd::OwnedFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
};

const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 64;
const MAX_NAMES: usize = 32 * 1024 * 1024;
const MAX_HASH_BYTES: u64 = 32 * 1024 * 1024 * 1024;
const SHOW: usize = 8;
const RESOLVE: ResolveFlags = ResolveFlags::NO_SYMLINKS
    .union(ResolveFlags::NO_XDEV)
    .union(ResolveFlags::BENEATH);

struct Item {
    path: PathBuf,
    size: u64,
    inode: u64,
    changed: (i64, u64),
    linked: bool,
}

impl Item {
    fn unchanged(&self, info: &Stat) -> bool {
        FileType::from_raw_mode(info.st_mode) == FileType::RegularFile
            && info.st_nlink == 1
            && self.inode == info.st_ino
            && self.changed == (info.st_ctime, info.st_ctime_nsec)
            && info.st_size as u64 == self.size
    }

    fn digest(&self, root: &OwnedFd, cancel: &gio::Cancellable) -> Option<blake3::Hash> {
        let flags =
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY;
        let mut file =
            std::fs::File::from(fs::openat2(root, &self.path, flags, Mode::empty(), RESOLVE).ok()?);
        if !self.unchanged(&fs::fstat(&file).ok()?) {
            return None;
        }
        let mut hash = blake3::Hasher::new();
        let mut buf = [0; 64 * 1024];
        let mut remaining = self.size;
        while remaining != 0 {
            if cancel.is_cancelled() {
                return None;
            }
            let n = remaining.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..n]).ok()?;
            hash.update(&buf[..n]);
            remaining -= n as u64;
        }
        self.unchanged(&fs::fstat(file).ok()?)
            .then(|| hash.finalize())
    }
}

#[derive(Default)]
struct Usage {
    files: Vec<Item>,
    folders: Vec<(u64, PathBuf)>,
    empty: Vec<PathBuf>,
    types: HashMap<&'static str, u64>,
    linked: HashSet<u64>,
    bytes: u64,
    entries: usize,
    names: usize,
    skipped: usize,
    truncated: bool,
}

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn category(path: &Path) -> &'static str {
    let (kind, _) = gio::content_type_guess(Some(path), None);
    match kind.split('/').next() {
        Some("image") => "Images",
        Some("audio") => "Audio",
        Some("video") => "Video",
        Some("text") => "Text & code",
        _ if kind == "application/pdf"
            || kind.contains("officedocument")
            || kind.contains("opendocument") =>
        {
            "Documents"
        }
        _ if kind.contains("zip")
            || kind.contains("compressed")
            || kind.ends_with("-tar")
            || kind.contains("archive") =>
        {
            "Archives"
        }
        _ => "Other",
    }
}

impl Usage {
    fn read(path: &Path, cancel: &gio::Cancellable) -> anyhow::Result<(Self, OwnedFd)> {
        let root = fs::openat2(
            fs::CWD,
            path.canonicalize()?,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )?;
        let mut usage = Self::default();
        usage.bytes = usage.visit(Dir::read_from(&root)?, Path::new(""), 0, cancel);
        usage.files.sort_unstable_by_key(|item| Reverse(item.size));
        usage.folders.sort_unstable_by_key(|item| Reverse(item.0));
        usage.empty.sort_unstable();
        Ok((usage, root))
    }

    fn visit(&mut self, mut dir: Dir, path: &Path, depth: usize, cancel: &gio::Cancellable) -> u64 {
        let mut bytes = 0u64;
        let mut empty = true;
        while let Some(entry) = dir.read() {
            if self.truncated || cancel.is_cancelled() {
                return bytes;
            }
            let Ok(entry) = entry else {
                self.skipped += 1;
                return bytes;
            };
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            empty = false;
            let child = path.join(OsStr::from_bytes(name.to_bytes()));
            self.names += child.as_os_str().len();
            if self.entries == MAX_ENTRIES || self.names > MAX_NAMES {
                self.truncated = true;
                return bytes;
            }
            self.entries += 1;
            // O_PATH avoids reading files, including devices and FIFOs. A
            // descriptor-relative lookup also rejects bind mounts and links.
            let Ok(handle) = dir.fd().and_then(|fd| {
                fs::openat2(
                    fd,
                    name,
                    OFlags::PATH | OFlags::CLOEXEC,
                    Mode::empty(),
                    RESOLVE,
                )
            }) else {
                self.skipped += 1;
                continue;
            };
            let Ok(info) = fs::fstat(&handle) else {
                self.skipped += 1;
                continue;
            };
            match FileType::from_raw_mode(info.st_mode) {
                FileType::Directory if depth < MAX_DEPTH => {
                    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
                    let Ok(subdir) =
                        fs::openat(&handle, ".", flags, Mode::empty()).and_then(Dir::new)
                    else {
                        self.skipped += 1;
                        continue;
                    };
                    let size = self.visit(subdir, &child, depth + 1, cancel);
                    bytes = bytes.saturating_add(size);
                    self.folders.push((size, child));
                }
                FileType::RegularFile => {
                    let linked = info.st_nlink > 1;
                    if linked && !self.linked.insert(info.st_ino) {
                        continue;
                    }
                    let size = info.st_size.max(0) as u64;
                    bytes = bytes.saturating_add(size);
                    let total = self.types.entry(category(&child)).or_default();
                    *total = total.saturating_add(size);
                    self.files.push(Item {
                        path: child,
                        size,
                        inode: info.st_ino,
                        changed: (info.st_ctime, info.st_ctime_nsec),
                        linked,
                    });
                }
                _ => self.skipped += 1,
            }
        }
        if empty && depth > 0 {
            self.empty.push(path.to_owned());
        }
        bytes
    }
}

#[derive(Default)]
struct Duplicates {
    groups: Vec<(u64, Vec<PathBuf>)>,
    skipped: usize,
    over_budget: usize,
}

// Files arrive in descending size order. Neither hard links nor empty files
// qualify. Re-check the identity and change time on both sides of each read.
fn duplicates(root: OwnedFd, mut files: Vec<Item>, cancel: &gio::Cancellable) -> Duplicates {
    files.retain(|file| !file.linked && file.size > 0);
    let mut report = Duplicates::default();
    let mut budget = MAX_HASH_BYTES;
    for candidates in files.chunk_by(|a, b| a.size == b.size) {
        if candidates.len() < 2 {
            continue;
        }
        let size = candidates[0].size;
        // Don't read a large file unless there's room to compare it.
        if size > budget / 2 {
            report.over_budget += candidates.len();
            continue;
        }
        let mut matches: HashMap<_, Vec<_>> = HashMap::new();
        for item in candidates {
            if cancel.is_cancelled() {
                return report;
            }
            if size > budget {
                report.over_budget += 1;
                continue;
            }
            budget -= size;
            if let Some(hash) = item.digest(&root, cancel) {
                matches.entry(hash).or_default().push(item.path.clone());
            } else {
                report.skipped += 1;
            }
        }
        for paths in matches.into_values().filter(|paths| paths.len() > 1) {
            report.groups.push((size, paths));
        }
    }
    report
}

fn reveal(
    list: &gtk::ListBox,
    dialog: &adw::Dialog,
    browser: &Rc<Browser>,
    dir: &gio::File,
    path: &Path,
    folder: bool,
    size: Option<u64>,
) {
    let file = dir.child(path);
    let title = path.file_name().unwrap_or_default().to_string_lossy();
    let parent = path.parent().unwrap_or(Path::new(""));
    let detail = if parent.as_os_str().is_empty() {
        "In this folder".into()
    } else {
        parent.to_string_lossy()
    };
    let icon = if folder {
        "folder-symbolic"
    } else {
        "text-x-generic-symbolic"
    };
    let row = tools::row(list, icon, &title, &detail);
    if let Some(size) = size {
        row.add_suffix(&gtk::Label::new(Some(&glib::format_size(size))));
    }
    row.set_tooltip_text(Some(&file.parse_name()));
    tools::activate(&row, dialog, browser, move |b| b.reveal_item(&file));
}

fn duplicate_results(
    body: &gtk::Box,
    dialog: &adw::Dialog,
    browser: &Rc<Browser>,
    dir: &gio::File,
    report: Duplicates,
) {
    if report.groups.is_empty() {
        tools::note(body, "No duplicates found among the files checked.");
    } else {
        let sets = count(report.groups.len(), "matching set");
        let extra: u64 = report
            .groups
            .iter()
            .map(|(size, paths)| size * (paths.len() - 1) as u64)
            .sum();
        tools::note(
            body,
            &format!(
                "{sets}  ·  {} in additional copies",
                glib::format_size(extra)
            ),
        );
        if report.groups.len() > SHOW || report.groups.iter().any(|(_, paths)| paths.len() > SHOW) {
            tools::note(
                body,
                &format!("Showing up to {SHOW} sets and {SHOW} files per set."),
            );
        }
        for (size, paths) in report.groups.iter().take(SHOW) {
            let group = tools::group(
                body,
                &format!(
                    "{} copies  ·  {} each",
                    paths.len(),
                    glib::format_size(*size)
                ),
            );
            for path in paths.iter().take(SHOW) {
                reveal(&group, dialog, browser, dir, path, false, None);
            }
        }
    }
    if report.skipped > 0 {
        tools::note(
            body,
            &format!(
                "{} changed or could not be read.",
                count(report.skipped, "file")
            ),
        );
    }
    if report.over_budget > 0 {
        tools::note(
            body,
            &format!(
                "{} exceeded the 32 GiB read limit. Try a smaller folder.",
                count(report.over_budget, "candidate")
            ),
        );
    }
}

fn display(
    panel: &tools::Panel,
    browser: &Rc<Browser>,
    dir: gio::File,
    usage: Usage,
    root: OwnedFd,
    cancel: gio::Cancellable,
) {
    let summary = gtk::Label::builder()
        .xalign(0.)
        .wrap(true)
        .css_classes(["title-2"])
        .label(format!(
            "{}  ·  {}  ·  {}",
            glib::format_size(usage.bytes),
            count(usage.files.len(), "file"),
            count(usage.folders.len(), "folder")
        ))
        .build();
    panel.body.append(&summary);
    tools::note(
        &panel.body,
        "Includes hidden items. Sizes are logical file sizes, counting hard links once. Select an item to reveal it in a new tab.",
    );
    if usage.truncated {
        tools::note(
            &panel.body,
            "Partial results. The scan reached its entry or memory limit. Try a smaller folder.",
        )
        .add_css_class("warning");
    }
    if usage.skipped > 0 {
        tools::note(
            &panel.body,
            &format!(
                "Skipped {}. The scan excludes links, mounts, special files and inaccessible or deeply nested folders.",
                count(usage.skipped, "item")
            ),
        );
    }
    let results = gtk::Box::new(gtk::Orientation::Vertical, 10);
    panel.body.append(&results);
    if usage.bytes > 0 {
        let list = panel.group("Usage by Type");
        let mut types: Vec<_> = usage.types.into_iter().collect();
        types.sort_by_key(|(_, size)| Reverse(*size));
        for (name, size) in types {
            let row = tools::row(&list, "", name, "");
            let fraction = size as f64 / usage.bytes as f64;
            let bar = gtk::ProgressBar::builder()
                .width_request(130)
                .fraction(fraction)
                .valign(gtk::Align::Center)
                .build();
            row.add_suffix(&bar);
            row.add_suffix(
                &gtk::Label::builder()
                    .label(glib::format_size(size))
                    .xalign(1.)
                    .width_chars(10)
                    .build(),
            );
        }
    }
    if usage.folders.iter().any(|(size, _)| *size > 0) {
        let list = panel.group("Largest Folders");
        for (size, path) in usage
            .folders
            .iter()
            .take(SHOW)
            .take_while(|(size, _)| *size > 0)
        {
            reveal(&list, &panel.dialog, browser, &dir, path, true, Some(*size));
        }
    }
    if !usage.files.is_empty() {
        let list = panel.group("Largest Files");
        for item in usage.files.iter().take(SHOW) {
            reveal(
                &list,
                &panel.dialog,
                browser,
                &dir,
                &item.path,
                false,
                Some(item.size),
            );
        }
    }
    if !usage.empty.is_empty() {
        let title = if usage.empty.len() > SHOW {
            format!("Empty Folders ({SHOW} of {})", usage.empty.len())
        } else {
            format!("Empty Folders ({})", usage.empty.len())
        };
        let list = panel.group(&title);
        for path in usage.empty.iter().take(SHOW) {
            reveal(&list, &panel.dialog, browser, &dir, path, true, None);
        }
    }
    let button = gtk::Button::builder()
        .label("Find Duplicates")
        .halign(gtk::Align::Start)
        .build();
    let mut candidates = 0;
    let mut bytes = 0u64;
    for group in usage.files.chunk_by(|a, b| a.size == b.size) {
        let n = group.iter().filter(|item| !item.linked).count();
        if group[0].size > 0 && n > 1 {
            candidates += n;
            bytes = bytes.saturating_add(group[0].size.saturating_mul(n as u64));
        }
    }
    if candidates == 0 {
        tools::note(&results, "No same-size candidates for duplicate checking.");
        return;
    }
    let choice = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    choice.append(&button);
    tools::note(
        &choice,
        &format!(
            "Compare up to {} across {candidates} files",
            glib::format_size(bytes.min(MAX_HASH_BYTES))
        ),
    );
    results.append(&choice);
    let choice = choice.downgrade();
    let work = RefCell::new(Some((root, usage.files)));
    let weak = Rc::downgrade(browser);
    let dialog = panel.dialog.downgrade();
    let results = results.downgrade();
    button.connect_clicked(move |_| {
        let Some((root, files)) = work.take() else {
            return;
        };
        let Some(results) = results.upgrade() else {
            return;
        };
        if let Some(choice) = choice.upgrade() {
            results.remove(&choice);
        }
        let busy = tools::loading(&results, "Comparing files… Close to cancel.");
        let (weak, dialog, dir, cancel) =
            (weak.clone(), dialog.clone(), dir.clone(), cancel.clone());
        glib::spawn_future_local(async move {
            let worker = cancel.clone();
            let report = gio::spawn_blocking(move || duplicates(root, files, &worker)).await;
            if cancel.is_cancelled() {
                return;
            }
            results.remove(&busy);
            if let (Some(browser), Some(dialog)) = (weak.upgrade(), dialog.upgrade()) {
                match report {
                    Ok(report) => duplicate_results(&results, &dialog, &browser, &dir, report),
                    Err(_) => {
                        tools::note(&results, "Could not finish comparing files.");
                    }
                }
            }
        });
    });
}

impl Browser {
    pub(super) fn storage(self: &Rc<Self>, dir: gio::File) {
        let Some(path) = local_path(&dir) else {
            self.notify("Choose a local folder to analyze storage.");
            return;
        };
        let panel = tools::Panel::new("Storage Analysis", &dir.parse_name());
        if let Some(app) = glib::find_program_in_path("a5os-disks") {
            let disks = gtk::Button::builder()
                .label("Disks")
                .tooltip_text("Open A5OS Disks for drive health and partitions")
                .build();
            let dialog = panel.dialog.downgrade();
            disks.connect_clicked(move |_| {
                if let Err(err) =
                    gio::Subprocess::newv(&[app.as_os_str()], gio::SubprocessFlags::NONE)
                    && let Some(dialog) = dialog.upgrade()
                {
                    let alert =
                        adw::AlertDialog::new(Some("Could not open Disks"), Some(err.message()));
                    alert.add_response("close", "Close");
                    alert.present(Some(&dialog));
                }
            });
            panel.header.pack_start(&disks);
        }
        let cancel = gio::Cancellable::new();
        let stop = cancel.clone();
        panel.dialog.connect_closed(move |_| stop.cancel());
        let busy = tools::loading(&panel.body, "Measuring files… Close to cancel.");
        panel.present(self);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let worker = cancel.clone();
            let result = gio::spawn_blocking(move || Usage::read(&path, &worker)).await;
            if cancel.is_cancelled() {
                return;
            }
            let Some(browser) = weak.upgrade() else {
                return;
            };
            panel.body.remove(&busy);
            match result {
                Ok(Ok((usage, root))) => display(&panel, &browser, dir, usage, root, cancel),
                Ok(Err(err)) => {
                    tools::note(
                        &panel.body,
                        &format!("Could not analyze this folder. {err}"),
                    );
                }
                Err(_) => {
                    tools::note(&panel.body, "The storage scan could not finish.");
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn totals_and_duplicates_are_link_safe() {
        let home = tempfile::tempdir().unwrap();
        let base = home.path();
        fs::create_dir_all(base.join("Projects/Empty")).unwrap();
        fs::write(base.join("Projects/file.txt"), b"same").unwrap();
        fs::write(base.join("copy.txt"), b"same").unwrap();
        fs::write(base.join("other.txt"), b"diff").unwrap();
        fs::write(base.join("linked.txt"), b"same").unwrap();
        fs::hard_link(base.join("linked.txt"), base.join("link2.txt")).unwrap();
        symlink(base, base.join("Projects/loop")).unwrap();
        let cancel = gio::Cancellable::new();
        let (usage, root) = Usage::read(base, &cancel).unwrap();
        assert_eq!(usage.files.len(), 4);
        assert_eq!(usage.types["Text & code"], 16);
        assert_eq!(usage.bytes, 16);
        assert_eq!(usage.skipped, 1);
        let through_link = Usage::read(&base.join("Projects/loop/Projects"), &cancel)
            .unwrap()
            .0;
        assert_eq!(through_link.bytes, 4);
        assert_eq!(through_link.skipped, 1);
        assert_eq!(usage.folders[0], (4, PathBuf::from("Projects")));
        assert_eq!(usage.empty, [PathBuf::from("Projects/Empty")]);
        let result = duplicates(root, usage.files, &cancel);
        assert_eq!(result.groups.len(), 1);
        assert_eq!(result.groups[0].0, 4);
        assert_eq!(result.groups[0].1.len(), 2);
        assert!(result.groups[0].1.contains(&PathBuf::from("copy.txt")));
        assert!(
            result.groups[0]
                .1
                .contains(&PathBuf::from("Projects/file.txt"))
        );
    }

    #[test]
    fn replaced_candidates_and_cancelled_scans_are_ignored() {
        let home = tempfile::tempdir().unwrap();
        let base = home.path();
        fs::write(base.join("old"), b"same").unwrap();
        fs::write(base.join("copy"), b"same").unwrap();
        let cancel = gio::Cancellable::new();
        let (usage, root) = Usage::read(base, &cancel).unwrap();
        fs::remove_file(base.join("old")).unwrap();
        symlink("copy", base.join("old")).unwrap();
        let result = duplicates(root, usage.files, &cancel);
        assert!(result.groups.is_empty());
        assert_eq!(result.skipped, 1);
        cancel.cancel();
        assert_eq!(Usage::read(base, &cancel).unwrap().0.entries, 0);
    }
}
