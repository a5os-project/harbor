//! Operations on GIO locations. Only GTK work runs on the main context.
use adw::prelude::{AdwDialogExt, AlertDialogExt, AlertDialogExtManual};
use anyhow::{Context, Result, anyhow, bail, ensure};
use gtk::{
    gdk,
    gio::{self, Cancellable, File, FileCopyFlags as CopyFlags, FileQueryInfoFlags as QueryFlags},
    glib,
    prelude::*,
};
use std::{
    cell::{Cell, RefCell},
    fs,
    io::{Read, Write},
    path::{Component, Path},
    rc::Rc,
    sync::mpsc,
    time::Duration,
};

mod archive;
mod conflict;
use conflict::Decision;
mod history;
mod jobs;
mod libarchive;
pub(crate) use libarchive::browse;
mod progress;
mod transfers;

pub fn can_extract(name: &str) -> bool {
    archive::suffix(name).is_some()
}

// Keep packages, disk images, Java programs and comics associated with their
// viewers. All supported formats remain available through Extract to Folder.
pub fn opens_as_archive(name: &str) -> bool {
    matches!(
        archive::suffix(name),
        Some(
            ".zip"
                | ".zipx"
                | ".gtar"
                | ".tb2"
                | ".taz"
                | ".tlz"
                | ".7z"
                | ".7z.001"
                | ".zip.001"
                | ".z01"
                | ".rar"
                | ".tar"
                | ".tgz"
                | ".tar.gz"
                | ".tar.bz2"
                | ".tbz"
                | ".tbz2"
                | ".tar.xz"
                | ".txz"
                | ".tar.zst"
                | ".tzst"
                | ".tar.lz"
                | ".tar.lz4"
                | ".tar.lzma"
                | ".tar.z"
        )
    )
}
use history::Snapshot;
use zeroize::Zeroizing;
const GNOME: &str = "x-special/gnome-copied-files";
const URIS: &str = "text/uri-list";
const NOFOLLOW: QueryFlags = QueryFlags::NOFOLLOW_SYMLINKS;
type Moves = Vec<Step>;
type Targets = std::collections::HashMap<glib::GString, File>;

/// History records the actual item, not just its name. Never act on a
/// replacement that happens to occupy an old path.
#[derive(Clone, Debug, PartialEq)]
struct Stamp {
    id: glib::GString,
    etag: glib::GString,
    kind: gio::FileType,
}

const IDENTITY: &str = "standard::type,id::file,etag::value";
const TRASH_INFO: &str =
    "standard::name,standard::type,id::file,etag::value,trash::orig-path,trash::deletion-date";

impl Stamp {
    fn from_info(info: &gio::FileInfo) -> Option<Self> {
        Some(Self {
            id: info.attribute_string("id::file")?,
            etag: info.attribute_string("etag::value")?,
            kind: info.file_type(),
        })
    }
    fn read(file: &File) -> Option<Self> {
        let info = file
            .query_info(IDENTITY, NOFOLLOW, Cancellable::NONE)
            .ok()?;
        Self::from_info(&info)
    }
    fn verify(&self, file: &File) -> Result<()> {
        ensure!(
            Self::read(file).as_ref() == Some(self),
            "“{}” changed or no longer exists. No action was taken on that item.",
            name(file)?
        );
        Ok(())
    }
}

#[derive(Clone)]
enum Step {
    // Merging changes the folder mtime as children move in and out. Check
    // identity and emptiness instead of comparing the old modification date.
    MergedFolder {
        file: File,
        id: glib::GString,
    },
    Move {
        from: File,
        to: File,
        stamp: Stamp,
    },
    Trash {
        tree: Option<Snapshot>,
        file: File,
        stamp: Stamp,
    },
    Restore {
        merged: bool,
        tree: Option<Snapshot>,
        entry: File,
        original: File,
        stamp: Stamp,
        date: glib::GString,
    },
}

fn matches_trash(info: &gio::FileInfo, original: &File, stamp: &Stamp) -> Option<glib::GString> {
    let path = original.path()?;
    if Stamp::from_info(info).as_ref() == Some(stamp)
        && crate::file_info::path(info, "trash::orig-path")?.as_os_str() == path.as_os_str()
    {
        info.attribute_string("trash::deletion-date")
    } else {
        None
    }
}

// GVfs may need a moment to refresh. Never identify an item by basename alone.
fn find_in_trash(original: &File, stamp: &Stamp, tree: Option<Snapshot>) -> Option<Step> {
    let root = File::for_uri("trash:///");
    let candidate = root.child(original.basename()?);
    for pause in [0, 80, 250, 750] {
        std::thread::sleep(Duration::from_millis(pause));
        if let Ok(info) = candidate.query_info(TRASH_INFO, NOFOLLOW, Cancellable::NONE)
            && let Some(date) = matches_trash(&info, original, stamp)
        {
            return Some(Step::Restore {
                merged: false,
                tree,
                entry: candidate,
                original: original.clone(),
                stamp: stamp.clone(),
                date,
            });
        }
        let entries = root
            .enumerate_children(TRASH_INFO, NOFOLLOW, Cancellable::NONE)
            .ok()?;
        while let Some(info) = entries.next_file(Cancellable::NONE).ok()? {
            if let Some(date) = matches_trash(&info, original, stamp) {
                return Some(Step::Restore {
                    merged: false,
                    tree,
                    entry: entries.child(&info),
                    original: original.clone(),
                    stamp: stamp.clone(),
                    date,
                });
            }
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Conflict {
    KeepBoth,
    Merge,
    Replace,
}

#[derive(Clone)]
pub struct Ops(Rc<State>);
#[derive(Default)]
pub struct Changes {
    pub created: Vec<File>,
    pub removed: Vec<File>,
    pub renamed: Vec<(File, File)>,
}

type Done = Box<dyn Fn(Changes)>;
struct State {
    parent: glib::WeakRef<gtk::Window>,
    done: Done,
    settings: crate::state::Config,
    session: Rc<jobs::Session>,
    shelf: progress::Shelf,
}

enum Notice {
    Password(String, mpsc::Sender<Option<Zeroizing<String>>>),
    Conflict(conflict::Details, Conflict, mpsc::Sender<(Decision, bool)>),
}

struct Job {
    lease: Option<std::sync::Arc<jobs::Lease>>,
    cancel: Cancellable,
    notices: mpsc::Sender<Notice>,
    tracker: progress::Tracker,
    changes: Changes,
    journal: Option<tempfile::NamedTempFile>,
    targets: Targets,
    moves: Moves,
    skipped: bool,
    choices: Vec<(Conflict, Decision)>,
    batch: Vec<String>,
    password: Option<Zeroizing<String>>,
    incomplete_history: bool,
}

impl Ops {
    pub fn new(
        parent: &gtk::Window,
        settings: crate::state::Config,
        done: impl Fn(Changes) + 'static,
    ) -> Self {
        Self(Rc::new(State {
            parent: parent.downgrade(),
            done: Box::new(done),
            settings,
            session: jobs::Session::shared(),
            shelf: progress::Shelf::new(),
        }))
    }

    pub fn progress_button(&self) -> gtk::MenuButton {
        self.0.shelf.button.clone()
    }

    pub fn transfer(&self, files: Vec<File>, dest: File, moving: bool) {
        self.run(if moving { "move" } else { "transfer" }, files, dest);
    }

    pub fn run(&self, action: &str, files: Vec<File>, dir: File) {
        let Some(parent) = self.0.parent.upgrade() else {
            return;
        };
        let this = self.clone();
        let action = action.to_owned();
        let application = parent.application();
        glib::spawn_future_local(async move {
            if let Err(error) = this.execute(&parent, &action, files, dir).await {
                if !parent.is_visible() {
                    if let Some(app) = application {
                        let notice =
                            gio::Notification::new("Could not complete the file operation");
                        notice.set_body(Some(&format!("{error:#}")));
                        app.send_notification(None, &notice);
                    }
                    return;
                }
                gtk::AlertDialog::builder()
                    .message("Could not complete the operation")
                    .detail(format!("{error:#}"))
                    .build()
                    .show(Some(&parent));
            }
        });
    }

    async fn execute(
        &self,
        parent: &gtk::Window,
        action: &str,
        files: Vec<File>,
        dir: File,
    ) -> Result<()> {
        self.execute_request(parent, action, files, dir, Targets::new())
            .await
            .map(|_| ())
    }

    /// One queue slot and history entry for the entire reviewed comparison.
    pub(crate) async fn transfer_batch(
        &self,
        parent: &gtk::Window,
        groups: Vec<(File, Vec<File>)>,
        root: File,
    ) -> Result<bool> {
        let ops = self.clone();
        let parent = parent.clone();
        glib::spawn_future_local(async move {
            let mut targets = Targets::new();
            let mut files = vec![];
            for (dest, sources) in groups {
                ensure!(
                    dest.equal(&root) || dest.has_prefix(&root),
                    "Unexpected comparison destination."
                );
                for source in sources {
                    targets.insert(source.uri(), dest.clone());
                    files.push(source);
                }
            }
            ops.execute_request(&parent, "compare", files, root, targets)
                .await
        })
        .await
        .map_err(|error| anyhow!("The copy stopped unexpectedly: {error}"))?
    }

    async fn execute_request(
        &self,
        parent: &gtk::Window,
        action: &str,
        mut files: Vec<File>,
        dir: File,
        targets: Targets,
    ) -> Result<bool> {
        files = selection_roots(files);
        let clipboard = parent.clipboard();
        if matches!(action, "cut" | "copy") {
            if files.is_empty() {
                return Ok(false);
            }
            let uris: Vec<_> = files.iter().map(|f| f.uri().to_string()).collect();
            let bytes = |mime, data: String| {
                gdk::ContentProvider::for_bytes(mime, &glib::Bytes::from_owned(data.into_bytes()))
            };
            let list = gdk::FileList::from_array(&files);
            let provider = gdk::ContentProvider::new_union(&[
                bytes(GNOME, format!("{action}\n{}", uris.join("\n"))),
                bytes(URIS, uris.join("\r\n") + "\r\n"),
                gdk::ContentProvider::for_value(&list.to_value()),
                gdk::ContentProvider::for_value(
                    &files
                        .iter()
                        .map(|f| f.parse_name().to_string())
                        .collect::<Vec<_>>()
                        .join("\n")
                        .to_value(),
                ),
            ]);
            clipboard.set_content(Some(&provider))?;
            if action == "cut" {
                crate::view::mark_cut(&clipboard, &provider, &files);
            }
            return Ok(false);
        }
        let mut clip = None;
        let mut action = action;
        if action == "paste" {
            let provider = clipboard.content();
            let (moving, sources) = read_clipboard(&clipboard).await?;
            if moving {
                clip = provider;
            }
            files = selection_roots(sources);
            action = if moving { "move" } else { "transfer" };
        }
        let mut input = String::new();
        let mut batch = vec![];
        let mut password = None;
        if matches!(action, "compress" | "extract") {
            archive::check_destination(&dir)?;
        }
        match action {
            "rename" if files.len() > 1 => {
                let Some(names) = crate::rename::prompt(parent, &files).await else {
                    return Ok(false);
                };
                ensure!(names.len() == files.len(), "The rename list changed.");
                for item in &names {
                    validate(item)?;
                }
                batch = names;
            }
            "compress" if !files.is_empty() => {
                let base = if files.len() == 1 {
                    name(&files[0])?
                } else {
                    "Archive".into()
                };
                let Some((filename, secret)) = archive::compress_prompt(parent, &base).await else {
                    return Ok(false);
                };
                validate(&filename)?;
                input = filename;
                password = secret;
            }
            "new-folder" | "new-file" | "rename" => {
                if action == "rename" && files.is_empty() {
                    return Ok(false);
                }
                let (title, initial) = match action {
                    "new-folder" => ("New Folder", "New Folder".into()),
                    "new-file" => ("New File", "Untitled.txt".into()),
                    _ => ("Rename", name(&files[0])?),
                };
                let Some(value) = prompt(parent, title, &initial).await else {
                    return Ok(false);
                };
                validate(&value)?;
                input = value;
            }
            "delete" | "empty-trash" => {
                let message = if action == "empty-trash" {
                    "Permanently delete all items in Trash?".to_owned()
                } else if files.is_empty() {
                    return Ok(false);
                } else if files.len() == 1 {
                    format!("Permanently delete “{}”?", name(&files[0])?)
                } else {
                    format!("Permanently delete {} items?", files.len())
                };
                if ask(
                    parent,
                    &message,
                    "You cannot undo this action.",
                    &["Cancel", "Delete"],
                )
                .await
                    != 1
                {
                    return Ok(false);
                }
            }
            "undo" | "redo" => {}
            _ if files.is_empty() => return Ok(false),
            _ => {}
        }
        let session = &self.0.session;
        let history = if matches!(action, "undo" | "redo") {
            let stack = if action == "undo" {
                &session.undo
            } else {
                &session.redo
            };
            stack
                .borrow()
                .last()
                .cloned()
                .context("There is no reversible operation.")?
        } else {
            vec![]
        };
        let _hold = parent.application().map(|app| app.hold());
        let tracker = progress::Tracker::default();
        let (sender, receiver) = mpsc::channel();
        let cancel = Cancellable::new();
        let ticket = session
            .transfers
            .begin(action, &files, &dir, &tracker, &cancel);
        let mut display = progress::Display::new(&self.0.shelf, action, &cancel, &tracker);
        while tracker.queued() && !cancel.is_cancelled() {
            ticket.update();
            display.update(parent, &tracker, None);
            glib::timeout_future(Duration::from_millis(80)).await;
        }
        if cancel.is_cancelled() {
            session.transfers.finish(&ticket, true, false);
            return Ok(false);
        }
        let activity = match session.start(action, &files, &dir) {
            Ok(active) => active,
            Err(e) => {
                session.transfers.finish(&ticket, true, false);
                return Err(e);
            }
        };
        let mut job = Job {
            targets,
            lease: Some(activity.lease.clone()),
            notices: sender,
            tracker: tracker.clone(),
            cancel: cancel.clone(),
            changes: Changes::default(),
            journal: None,
            moves: vec![],
            skipped: false,
            choices: Vec::new(),
            batch,
            password,
            incomplete_history: false,
        };
        let operation = action.to_string();
        let recover = action == "transfer"
            && self.0.settings.borrow().recover_copies
            && dir.has_uri_scheme("file")
            && files.iter().all(|f| f.has_uri_scheme("file"));
        let worker = gio::spawn_blocking(move || {
            if recover {
                job.journal = transfers::recovery::record(&files, &dir, &job.cancel);
                if job.journal.is_none() {
                    job.tracker.recovery_unavailable();
                }
            }
            let result = job.perform(&operation, files, dir, input, history);
            (
                result,
                job.changes,
                job.moves,
                job.skipped,
                job.incomplete_history,
            )
        });
        loop {
            match receiver.try_recv() {
                Ok(Notice::Password(filename, reply)) => {
                    let response =
                        archive::password_prompt(display.parent(parent), &filename).await;
                    let _ = reply.send(response);
                }
                Ok(Notice::Conflict(details, mode, reply)) => {
                    let response = conflict::choose(display.parent(parent), details, mode).await;
                    let _ = reply.send(response);
                }
                Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            ticket.update();
            display.update(parent, &tracker, Some(&activity));
            glib::timeout_future(Duration::from_millis(80)).await;
        }
        drop(display);
        let Ok((result, changes, mut moves, skipped, incomplete_history)) = worker.await else {
            session.transfers.finish(&ticket, true, false);
            bail!("The file worker stopped unexpectedly.");
        };
        session.transfers.finish(&ticket, result.is_err(), skipped);
        if result.is_ok()
            && !skipped
            && let Some(provider) = clip
            && clipboard.content().as_ref() == Some(&provider)
        {
            let _ = clipboard.set_content(None::<&gdk::ContentProvider>);
        }
        // Never offer a partial inverse when the backend cannot identify all changed items.
        if incomplete_history {
            session.undo.borrow_mut().clear();
            session.redo.borrow_mut().clear();
            moves.clear();
        }
        if !matches!(action, "undo" | "redo") && result.is_ok() && !skipped {
            session.redo.borrow_mut().clear();
            if moves.is_empty() {
                session.undo.borrow_mut().clear();
            }
        }
        if !moves.is_empty() {
            moves.reverse();
            if action == "undo" || action == "redo" {
                let (from, to) = if action == "undo" {
                    (&session.undo, &session.redo)
                } else {
                    (&session.redo, &session.undo)
                };
                let mut from = from.borrow_mut();
                if let Some(entry) = from.last_mut() {
                    entry.drain(..moves.len());
                    if entry.is_empty() {
                        from.pop();
                    }
                }
                to.borrow_mut().push(moves);
            } else {
                session.undo.borrow_mut().push(moves);
                session.redo.borrow_mut().clear();
            }
        }
        (self.0.done)(changes);
        if cancel.is_cancelled() {
            return Ok(false);
        }
        result.map(|_| !skipped)
    }
}

async fn ask(parent: &gtk::Window, message: &str, detail: &str, buttons: &[&str]) -> i32 {
    gtk::AlertDialog::builder()
        .message(message)
        .detail(detail)
        .buttons(buttons)
        .cancel_button(0)
        .default_button(0)
        .build()
        .choose_future(Some(parent))
        .await
        .unwrap_or(0)
}

async fn prompt(parent: &gtk::Window, title: &str, initial: &str) -> Option<String> {
    let dialog = adw::AlertDialog::builder().heading(title).build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response(
        "apply",
        if title.starts_with("Rename") {
            "Rename"
        } else {
            "Create"
        },
    );
    dialog.set_default_response(Some("apply"));
    dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
    dialog.set_close_response("cancel");
    let entry = gtk::Entry::builder()
        .text(initial)
        .activates_default(true)
        .width_chars(32)
        .build();
    let weak = dialog.downgrade();
    entry.connect_changed(move |e| {
        if let Some(dialog) = weak.upgrade() {
            dialog.set_response_enabled("apply", validate(&e.text()).is_ok());
        }
    });
    let end = Path::new(initial)
        .file_stem()?
        .to_string_lossy()
        .chars()
        .count() as i32;
    entry.connect_map(move |e| {
        e.grab_focus();
        e.select_region(0, end);
    });
    dialog.set_extra_child(Some(&entry));
    dialog.set_focus(Some(&entry));
    let response = dialog.choose_future(Some(parent)).await;
    (response == "apply").then(|| entry.text().to_string())
}

async fn read_clipboard(cb: &gdk::Clipboard) -> Result<(bool, Vec<File>)> {
    let (stream, mime) = cb
        .read_future(&[GNOME, URIS], glib::Priority::DEFAULT)
        .await
        .context("Copy or cut files before pasting.")?;
    let mut buf = vec![];
    loop {
        let chunk = stream
            .read_bytes_future(65536, glib::Priority::DEFAULT)
            .await?;
        if chunk.is_empty() {
            break;
        }
        buf.extend_from_slice(&chunk);
        ensure!(
            buf.len() <= 16 * 1024 * 1024,
            "Clipboard file list is too large."
        );
    }
    let mut lines = std::str::from_utf8(&buf)?.trim_end_matches('\0').lines();
    let moving = mime == GNOME && lines.next() == Some("cut");
    let files = lines
        .filter(|s| !s.starts_with('#') && s.contains("://") && !s.contains('\0'))
        .map(File::for_uri)
        .collect::<Vec<_>>();
    ensure!(!files.is_empty(), "No files on the clipboard.");
    Ok((moving, files))
}

// Resolve ancestry against the entire selection, preserving the original
// display order for batch previews regardless of which row was clicked first.
fn selection_roots(files: Vec<File>) -> Vec<File> {
    use std::collections::HashSet;
    let selected: HashSet<_> = files.iter().map(|f| f.uri()).collect();
    let mut seen = HashSet::new();
    files
        .into_iter()
        .filter(|file| {
            if !seen.insert(file.uri()) {
                return false;
            }
            let mut parent = file.parent();
            while let Some(p) = parent {
                if selected.contains(&p.uri()) {
                    return false;
                }
                parent = p.parent();
            }
            true
        })
        .collect()
}

fn name(file: &File) -> Result<String> {
    Ok(file
        .basename()
        .context("No file name")?
        .to_string_lossy()
        .into_owned())
}

fn validate(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value != "." && value != ".." && !value.contains(['/', '\0']),
        "Enter a single file name without slashes."
    );
    Ok(())
}

impl Job {
    fn check(&self) -> Result<()> {
        self.tracker.wait(&self.cancel);
        ensure!(!self.cancel.is_cancelled(), "Cancelled");
        Ok(())
    }

    fn progress(&self, file: &File) -> Result<()> {
        self.check()?;
        self.tracker.begin(file, 0, false);
        Ok(())
    }

    fn children(&self, file: &File) -> Result<Vec<File>> {
        let list = file.enumerate_children("standard::name", NOFOLLOW, Some(&self.cancel))?;
        let mut files = vec![];
        while let Some(info) = list.next_file(Some(&self.cancel))? {
            files.push(list.child(&info));
        }
        Ok(files)
    }

    fn history_step(&mut self, step: Step) -> Result<()> {
        match step {
            Step::Move { from, to, stamp } => {
                stamp.verify(&from)?;
                self.relocate(&from, &to)?;
            }
            Step::Trash { file, stamp, tree } => {
                stamp.verify(&file)?;
                self.verify_tree(&file, tree)?;
                self.trash_guarded(&file, tree)?;
            }
            Step::MergedFolder { file, id } => {
                self.verify_merged_folder(&file, &id)?;
                self.retire_merged_folder(&file)?;
            }
            Step::Restore {
                merged,
                tree,
                entry,
                original,
                stamp,
                date,
            } => {
                let info = entry.query_info(TRASH_INFO, NOFOLLOW, Some(&self.cancel))?;
                ensure!(
                    matches_trash(&info, &original, &stamp).as_ref() == Some(&date),
                    "The original item is no longer in Trash."
                );
                self.verify_tree(&entry, tree)?;
                self.move_file(&entry, &original)?;
                if merged {
                    self.moves.push(Step::MergedFolder {
                        file: original.clone(),
                        id: stamp.id,
                    });
                    self.changes.created.push(original);
                } else {
                    self.record_created(&original);
                }
            }
        }
        Ok(())
    }

    fn trash(&mut self, file: &File) -> Result<()> {
        self.trash_guarded(file, None)
    }
    fn trash_guarded(&mut self, file: &File, tree: Option<Snapshot>) -> Result<()> {
        let stamp = if file.has_uri_scheme("file") {
            Stamp::read(file)
        } else {
            None
        };
        // Keep GVfs watching so rapid reuse of a trashed name is observed.
        let monitor = File::for_uri("trash:///")
            .monitor_directory(gio::FileMonitorFlags::NONE, Cancellable::NONE)
            .ok();
        file.trash(Some(&self.cancel))?;
        self.changes.removed.push(file.clone());
        if let Some(stamp) = stamp
            && let Some(step) = find_in_trash(file, &stamp, tree)
        {
            self.moves.push(step);
        } else {
            self.incomplete_history = true;
        }
        if let Some(monitor) = monitor {
            monitor.cancel();
        }
        Ok(())
    }

    fn record_created(&mut self, file: &File) {
        if file.has_uri_scheme("file")
            && file.query_file_type(NOFOLLOW, Some(&self.cancel)) == gio::FileType::Directory
        {
            if let Ok(digest) = self.snapshot(file) {
                self.record_tree(file, digest);
            } else {
                self.incomplete_history = true;
                self.changes.created.push(file.clone());
            }
            return;
        }
        if file.has_uri_scheme("file")
            && let Some(stamp) = Stamp::read(file)
            && matches!(
                stamp.kind,
                gio::FileType::Regular | gio::FileType::SymbolicLink
            )
        {
            self.moves.push(Step::Trash {
                tree: None,
                file: file.clone(),
                stamp,
            });
        } else {
            self.incomplete_history = true;
        }
        self.changes.created.push(file.clone());
    }

    fn transfer_item(&mut self, src: &File, mut dest: File, moving: bool) -> Result<()> {
        self.progress(src)?;
        let same = dest.equal(src);
        if same && moving {
            return Ok(());
        }
        if same {
            dest = self.target(dest, true)?.context("No available name")?;
        } else if let Some(info) = self.info_if_exists(&dest)? {
            let from = Stamp::read(src);
            let existing = Stamp::from_info(&info);
            let mut choice = Conflict::KeepBoth;
            if let (Some(a), Some(b)) = (&from, &existing)
                && a.id != b.id
                && a.kind == b.kind
            {
                if a.kind == gio::FileType::Regular
                    && src.has_uri_scheme("file")
                    && dest.has_uri_scheme("file")
                    && info.boolean("access::can-trash")
                {
                    choice = Conflict::Replace;
                } else if a.kind == gio::FileType::Directory
                    && !dest.has_prefix(src)
                    && !src.has_prefix(&dest)
                {
                    choice = Conflict::Merge;
                }
            }
            match self.conflict(Some(src), &dest, choice)? {
                Decision::Cancel | Decision::Skip => return Ok(()),
                Decision::Rename(new_name) => {
                    dest = dest
                        .parent()
                        .context("No parent directory")?
                        .child(new_name);
                    self.reserve_target(&dest)?;
                }
                Decision::Keep => dest = self.target(dest, true)?.context("No available name")?,
                Decision::Proceed => {
                    let before = existing.context("File changed during transfer")?;
                    let from = from.context("Source changed during transfer")?;
                    from.verify(src)?;
                    before.verify(&dest)?;
                    if choice == Conflict::Merge {
                        return self.merge(src, &dest, moving);
                    }
                    return self.replace(src, &dest, moving, &from, &before);
                }
            }
        }
        if moving && self.different_devices(src, &dest) {
            return self.move_across_devices(src, &dest);
        }
        if moving {
            self.relocate(src, &dest)?;
        } else {
            self.copy_tree(src, &dest)?;
            self.record_created(&dest);
        }
        Ok(())
    }

    fn merge(&mut self, source: &File, dest: &File, moving: bool) -> Result<()> {
        if let (Some(s), Some(d)) = (source.path(), dest.path()) {
            let (s, d) = (s.canonicalize()?, d.canonicalize()?);
            ensure!(
                !d.starts_with(&s) && !s.starts_with(&d),
                "Cannot merge nested folders."
            );
        }
        for child in self.children(source)? {
            let name = child.basename().context("No file name")?;
            self.transfer_item(&child, dest.child(name), moving)?;
        }
        if moving && self.children(source)?.is_empty() {
            self.retire_merged_folder(source)?;
        }
        self.changes.created.push(dest.clone());
        Ok(())
    }

    fn info_if_exists(&self, file: &File) -> Result<Option<gio::FileInfo>> {
        match file.query_info(
            "standard::type,id::file,etag::value,access::can-trash",
            NOFOLLOW,
            Some(&self.cancel),
        ) {
            Ok(info) => Ok(Some(info)),
            Err(e) if e.matches(gio::IOErrorEnum::NotFound) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn target(&mut self, file: File, automatic: bool) -> Result<Option<File>> {
        let target = self.choose_target(file, automatic)?;
        if let Some(file) = &target {
            self.reserve_target(file)?;
        }
        Ok(target)
    }

    fn choose_target(&mut self, file: File, automatic: bool) -> Result<Option<File>> {
        if self.info_if_exists(&file)?.is_none() {
            return Ok(Some(file));
        }
        let filename = name(&file)?;
        let parent = file.parent().context("No parent directory")?;
        if !automatic {
            match self.conflict(None, &file, Conflict::KeepBoth)? {
                Decision::Rename(new_name) => return Ok(Some(parent.child(new_name))),
                Decision::Keep => {}
                _ => return Ok(None),
            }
        }
        let path = Path::new(&filename);
        let ext = archive::suffix(&filename)
            .map(|s| filename[filename.len() - s.len()..].to_string())
            .or_else(|| {
                path.extension()
                    .map(|e| format!(".{}", e.to_string_lossy()))
            })
            .unwrap_or_default();
        let stem = &filename[..filename.len() - ext.len()];
        for n in 1..=10000 {
            let tag = if n == 1 {
                "copy".into()
            } else {
                format!("copy {n}")
            };
            let candidate = parent.child(format!("{stem} ({tag}){ext}"));
            if self.info_if_exists(&candidate)?.is_none() {
                return Ok(Some(candidate));
            }
        }
        bail!("No available file name")
    }

    fn destination(&self, action: &str, file: &File, dir: &File) -> Result<File> {
        match action {
            "duplicate" => file.parent().context("Cannot duplicate a volume root"),
            "compare" => self
                .targets
                .get(&file.uri())
                .cloned()
                .context("Missing comparison destination"),
            _ => Ok(dir.clone()),
        }
    }

    fn perform(
        &mut self,
        action: &str,
        mut files: Vec<File>,
        dir: File,
        input: String,
        history: Moves,
    ) -> Result<()> {
        self.reserve_paths(action, &files, &dir, &input)?;
        if action == "empty-trash" {
            files = self.children(&File::for_uri("trash:///"))?;
        }
        if action == "extract" {
            for file in &files {
                self.check()?;
                self.reserve_input(file)?;
                let filename = name(file)?;
                ensure!(
                    can_extract(&filename),
                    "“{filename}” is not a supported archive."
                );
            }
        }
        match action {
            "new-folder" | "new-file" => {
                let target = dir.child(input);
                if action == "new-folder" {
                    target.make_directory(Some(&self.cancel))?;
                } else {
                    target
                        .create(gio::FileCreateFlags::NONE, Some(&self.cancel))?
                        .close(Some(&self.cancel))?;
                }
                self.record_created(&target);
                return Ok(());
            }
            "compress" => {
                if let Some(target) = self.target(dir.child(&input), false)? {
                    self.compress(
                        &files,
                        &target,
                        archive::suffix(&input).context("Unknown archive format")?,
                    )?;
                    self.record_created(&target);
                }
                return Ok(());
            }
            "undo" | "redo" => {
                if history.len() > 1 {
                    self.check_history(&history)?;
                }
                for step in history {
                    self.history_step(step)?;
                }
                return Ok(());
            }
            _ => {}
        }
        if action == "rename" && files.len() > 1 {
            ensure!(
                files.len() == self.batch.len(),
                "Rename targets no longer match the selection."
            );
            let mut seen = std::collections::HashSet::new();
            for (file, new_name) in files.iter().zip(&self.batch) {
                validate(new_name)?;
                let target = file
                    .parent()
                    .context("Cannot rename a volume root")?
                    .child(new_name);
                ensure!(
                    seen.insert(target.uri()),
                    "Multiple files would be named “{new_name}”."
                );
                ensure!(
                    target.equal(file) || self.info_if_exists(&target)?.is_none(),
                    "“{new_name}” already exists."
                );
            }
        }
        for (i, file) in files.iter().enumerate() {
            self.tracker.item(i + 1, files.len());
            self.progress(file)?;
            let base = file.basename().context("Cannot operate on a volume root")?;
            ensure!(file.parent().is_some(), "Cannot operate on a volume root");
            match action {
                "trash" => self.trash(file)?,
                "empty-trash" | "delete" => {
                    self.delete(file)?;
                    self.changes.removed.push(file.clone());
                }
                "restore" => {
                    ensure!(
                        file.has_uri_scheme("trash"),
                        "Select an item in Trash to restore."
                    );
                    let info = file.query_info("trash::orig-path", NOFOLLOW, Some(&self.cancel))?;
                    let path = crate::file_info::path(&info, "trash::orig-path")
                        .context("Original location unavailable")?;
                    ensure!(path.is_absolute(), "Original location unavailable");
                    if let Some(target) = self.target(File::for_path(path), false)? {
                        self.move_file(file, &target)?;
                        self.record_created(&target);
                    }
                }
                "rename" => {
                    let new_name = if files.len() > 1 {
                        self.batch
                            .get(i)
                            .context("Missing target file name")?
                            .clone()
                    } else {
                        input.clone()
                    };
                    validate(&new_name)?;
                    let target = file.parent().unwrap().child(new_name);
                    if !target.equal(file) {
                        self.relocate(file, &target)?;
                    }
                }
                "link" => {
                    let path = file.path().context("Links require local files")?;
                    if let Some(dest) =
                        self.target(dir.child(format!("Link to {}", name(file)?)), true)?
                    {
                        dest.make_symbolic_link(path, Some(&self.cancel))?;
                        self.record_created(&dest);
                    }
                }
                "extract" => self.extract(file, &dir)?,
                "duplicate" | "transfer" | "move" | "compare" => {
                    let parent = self.destination(action, file, &dir)?;
                    self.transfer_item(file, parent.child(base), action == "move")?;
                }
                _ => bail!("Unknown operation {action}"),
            }
        }
        Ok(())
    }

    fn relocate(&mut self, src: &File, dest: &File) -> Result<()> {
        self.move_file(src, dest)?;
        self.remember_move(src, dest);
        Ok(())
    }

    fn remember_move(&mut self, src: &File, dest: &File) {
        // Many remote backends lack the stable identity needed for Undo.
        // Refresh both locations even when no history step can be recorded.
        self.changes.renamed.push((src.clone(), dest.clone()));
        if let Some(stamp) = Stamp::read(dest) {
            self.moves.push(Step::Move {
                from: dest.clone(),
                to: src.clone(),
                stamp,
            });
        } else {
            self.incomplete_history = true;
        }
        self.changes.created.push(dest.clone());
    }

    fn move_file(&self, src: &File, dest: &File) -> Result<()> {
        self.progress(src)?;
        ensure!(
            !dest.has_prefix(src),
            "A folder cannot be moved into itself."
        );
        match src.move_(
            dest,
            CopyFlags::NOFOLLOW_SYMLINKS,
            Some(&self.cancel),
            Some(&mut |bytes, total| {
                self.tracker.report(bytes, total);
                self.tracker.wait(&self.cancel);
            }),
        ) {
            Ok(()) => Ok(()),
            Err(e) if e.matches(gio::IOErrorEnum::WouldRecurse) => {
                self.copy_tree(src, dest)?;
                // Never delete source entries created after the copy began.
                // Keep both trees when the backend cannot perform a safe move.
                bail!(
                    "This location cannot move folders directly. A copy was created. Check it before removing the original."
                );
            }
            Err(e) => Err(e.into()),
        }
    }

    fn stage(&self, parent: &Path) -> Result<tempfile::TempDir> {
        if let Some(journal) = &self.journal {
            // One private, unpredictable name per job. Each item finishes
            // and drops its stage before the next item starts.
            let name = transfers::recovery::stage_name(journal.path())?;
            return Ok(tempfile::Builder::new()
                .prefix(&name)
                .rand_bytes(0)
                .tempdir_in(parent)?);
        }
        Ok(tempfile::Builder::new()
            .prefix(".harbor-")
            .tempdir_in(parent)?)
    }

    fn copy_tree(&self, src: &File, dest: &File) -> Result<()> {
        self.check()?;
        // Never publish a partial local copy if a long-running transfer
        // is cancelled. Staging and publication use the same filesystem.
        if dest.has_uri_scheme("file")
            && let Some(path) = dest.path()
        {
            let parent = path.parent().context("No destination directory")?;
            let stage = self.stage(parent)?;
            let incoming = stage.path().join("incoming");
            self.copy_tree_into(src, &File::for_path(&incoming))?;
            self.check()?;
            use rustix::fs::{CWD, RenameFlags, renameat_with};
            renameat_with(CWD, &incoming, CWD, &path, RenameFlags::NOREPLACE)?;
            return Ok(());
        }
        self.copy_tree_into(src, dest)
    }

    fn copy_tree_into(&self, src: &File, dest: &File) -> Result<()> {
        if self.tracker.verifying_copies() {
            // The destination is still staged privately, including Replace.
            let before = self.snapshot(src)?;
            self.copy_contents(src, dest)?;
            let after = self.snapshot(dest)?;
            ensure!(
                before.payload == after.payload,
                "The copy could not be verified."
            );
            self.verify_tree(src, Some(before))?;
            return Ok(());
        }
        self.copy_contents(src, dest)
    }

    fn copy_contents(&self, src: &File, dest: &File) -> Result<()> {
        self.progress(src)?;
        ensure!(
            !dest.equal(src) && !dest.has_prefix(src),
            "A folder cannot be copied into itself."
        );
        let info = src.query_info(
            "standard::type,standard::size",
            NOFOLLOW,
            Some(&self.cancel),
        )?;
        let kind = info.file_type();
        if kind == gio::FileType::Directory {
            if let (Some(s), Some(d)) = (src.path(), dest.parent().and_then(|p| p.path())) {
                ensure!(
                    !d.canonicalize()?.starts_with(s.canonicalize()?),
                    "A folder cannot be copied into itself."
                );
            }
            dest.make_directory(Some(&self.cancel))?;
            for child in self.children(src)? {
                self.copy_contents(
                    &child,
                    &dest.child(child.basename().context("No file name")?),
                )?;
            }
        } else if kind == gio::FileType::Regular
            && !src.has_uri_scheme("file")
            && dest.has_uri_scheme("file")
        {
            // Drive the download from this worker so Pause and the rate
            // limit gate actual reads. A GVfs daemon may ignore a blocked
            // progress callback on g_file_copy.
            let input = src.read(Some(&self.cancel))?;
            let mut output =
                fs::File::create_new(dest.path().context("Expected a local destination")?)?;
            let size = crate::file_info::size(&info).unwrap_or_default();
            let mut buffer = vec![0u8; 128 * 1024];
            let mut bytes = 0;
            loop {
                self.check()?;
                let count = input.read(&mut buffer, Some(&self.cancel))?;
                if count == 0 {
                    break;
                }
                output.write_all(&buffer[..count])?;
                bytes += count as i64;
                self.tracker.report(bytes, size as i64);
            }
            ensure!(
                size == 0 || bytes as u64 == size,
                "The download was incomplete."
            );
            output.flush()?;
            // Preserve ordinary timestamps where the backend supports them.
            let _ = src.copy_attributes(
                dest,
                CopyFlags::NOFOLLOW_SYMLINKS | CopyFlags::TARGET_DEFAULT_PERMS,
                Some(&self.cancel),
            );
        } else {
            ensure!(
                kind != gio::FileType::Special,
                "Cannot copy a device or named pipe."
            );
            src.copy(
                dest,
                CopyFlags::NOFOLLOW_SYMLINKS,
                Some(&self.cancel),
                Some(&mut |bytes, total| {
                    self.tracker.report(bytes, total);
                    self.tracker.wait(&self.cancel);
                }),
            )?;
        }
        Ok(())
    }

    fn delete(&self, file: &File) -> Result<()> {
        self.progress(file)?;
        if !file.has_uri_scheme("trash")
            && file
                .query_info("standard::type", NOFOLLOW, Some(&self.cancel))?
                .file_type()
                == gio::FileType::Directory
        {
            for child in self.children(file)? {
                self.delete(&child)?;
            }
        }
        file.delete(Some(&self.cancel))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;
    pub(super) fn job() -> Job {
        Job {
            targets: Targets::new(),
            lease: None,
            cancel: Cancellable::new(),
            notices: mpsc::channel().0,
            tracker: progress::Tracker::default(),
            changes: Changes::default(),
            journal: None,
            moves: vec![],
            skipped: false,
            choices: Vec::new(),
            batch: vec![],
            password: None,
            incomplete_history: false,
        }
    }
    #[test]
    fn tree_selection_processes_each_root_once() {
        let root = File::for_path("/tmp/alpha");
        let other = File::for_path("/tmp/alpha-other");
        let result = selection_roots(vec![
            root.child("nested/file"),
            other.clone(),
            root.clone(),
            other.clone(),
            root.child("nested"),
        ]);
        assert_eq!(result.len(), 2);
        assert!(result[0].equal(&other));
        assert!(result[1].equal(&root));
    }

    #[test]
    fn names_stay_inside_destination() {
        for invalid in [
            "",
            "/",
            "../target",
            "..",
            ".",
            "/abs",
            "nested/child",
            "nul\0name",
        ] {
            assert!(validate(invalid).is_err());
        }
    }

    #[test]
    fn preserves_links_and_never_descends_into_self() -> Result<()> {
        let temp = tempdir()?;
        let src = temp.path().join("src");
        let dst = temp.path().join("dst");
        fs::create_dir(&src)?;
        fs::write(src.join("doc"), "hello")?;
        symlink("doc", src.join("shortcut"))?;
        symlink(&src, temp.path().join("alias"))?;
        let job = job();
        let file = File::for_path(&src);
        job.copy_tree(&file, &File::for_path(&dst))?;
        assert!(dst.join("shortcut").is_symlink());
        assert_eq!(fs::read_to_string(dst.join("doc"))?, "hello");
        for bad in [
            src.join("inside"),
            temp.path().join("alias/inside"),
            dst.clone(),
        ] {
            assert!(job.copy_tree(&file, &File::for_path(bad)).is_err());
        }
        job.delete(&File::for_path(temp.path().join("alias")))?;
        assert!(src.join("doc").exists());
        Ok(())
    }

    #[test]
    fn moves_reverse_without_overwrite() -> Result<()> {
        let temp = tempdir()?;
        let a = temp.path().join("one");
        let b = temp.path().join("two");
        fs::write(&a, "original")?;
        let mut first = job();
        first.relocate(&File::for_path(&a), &File::for_path(&b))?;
        fs::write(&a, "new")?;
        let mut undo = job();
        let dir = File::for_path(temp.path());
        assert!(
            undo.perform(
                "undo",
                vec![],
                dir.clone(),
                String::new(),
                first.moves.clone()
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&a)?, "new");
        fs::remove_file(&a)?;
        undo.perform("undo", vec![], dir.clone(), String::new(), first.moves)?;
        assert_eq!(fs::read_to_string(&a)?, "original");
        job().perform("redo", vec![], dir, String::new(), undo.moves)?;
        assert_eq!(fs::read_to_string(&b)?, "original");
        Ok(())
    }

    #[test]
    fn zip_round_trip_and_reject_traversal() -> Result<()> {
        let temp = tempdir()?;
        let source = temp.path().join("a");
        fs::create_dir(&source)?;
        fs::write(source.join("hello.txt"), "test")?;
        let archive = File::for_path(temp.path().join("result.zip"));
        let mut job = job();
        job.compress(&[File::for_path(&source)], &archive, ".zip")?;
        job.extract(&archive, &File::for_path(temp.path()))?;
        assert_eq!(
            fs::read_to_string(temp.path().join("result/a/hello.txt"))?,
            "test"
        );
        assert!(
            job.unpack_entry(&source, Path::new("../bad"), false, 0, std::io::empty())
                .is_err()
        );
        assert!(!temp.path().join("bad").exists());
        Ok(())
    }

    #[test]
    fn incomplete_local_copy_is_not_published() -> Result<()> {
        let temp = tempdir()?;
        let source = temp.path().join("src");
        fs::create_dir(&source)?;
        fs::write(source.join("regular"), "original")?;
        let _socket = std::os::unix::net::UnixListener::bind(source.join("unsupported"))?;
        let destination = temp.path().join("destination");
        assert!(
            job()
                .copy_tree(&File::for_path(&source), &File::for_path(&destination))
                .is_err()
        );
        assert!(!destination.exists());
        assert_eq!(fs::read_dir(temp.path())?.count(), 1);
        assert_eq!(fs::read_to_string(source.join("regular"))?, "original");
        Ok(())
    }

    #[test]
    fn cancelled_copy_does_not_start() -> Result<()> {
        let temp = tempdir()?;
        let original = temp.path().join("a.txt");
        fs::write(&original, "source")?;
        let mut job = job();
        let duplicate = job.target(File::for_path(&original), true)?.unwrap();
        assert_eq!(duplicate.path().unwrap(), temp.path().join("a (copy).txt"));
        job.cancel.cancel();
        assert!(
            job.copy_tree(&File::for_path(&original), &duplicate)
                .is_err()
        );
        assert!(!duplicate.path().unwrap().exists());
        Ok(())
    }
    fn answer(job: &mut Job, choices: Vec<(Conflict, Decision)>) -> std::thread::JoinHandle<()> {
        let (sender, receiver) = mpsc::channel();
        job.notices = sender;
        std::thread::spawn(move || {
            for (choice, value) in choices {
                while let Ok(notice) = receiver.recv_timeout(Duration::from_secs(3)) {
                    if let Notice::Conflict(_, mode, send) = notice {
                        assert_eq!(mode, choice);
                        send.send((value, false)).unwrap();
                        break;
                    }
                }
            }
        })
    }

    #[test]
    fn merged_folders_resolve_each_file_without_overwrite() -> Result<()> {
        let temp = tempdir()?;
        let source = temp.path().join("from");
        let target = temp.path().join("to");
        fs::create_dir(&source)?;
        fs::create_dir(&target)?;
        fs::write(source.join("new"), "incoming")?;
        fs::write(source.join("same"), "incoming")?;
        fs::write(target.join("same"), "existing")?;
        let mut job = job();
        let mode = if job
            .info_if_exists(&File::for_path(target.join("same")))?
            .unwrap()
            .boolean("access::can-trash")
        {
            Conflict::Replace
        } else {
            Conflict::KeepBoth
        };
        let responder = answer(
            &mut job,
            vec![(Conflict::Merge, Decision::Proceed), (mode, Decision::Keep)],
        );
        job.transfer_item(&File::for_path(source), File::for_path(&target), false)?;
        responder.join().unwrap();
        assert_eq!(fs::read_to_string(target.join("new"))?, "incoming");
        assert_eq!(fs::read_to_string(target.join("same"))?, "existing");
        assert_eq!(fs::read_to_string(target.join("same (copy)"))?, "incoming");
        Ok(())
    }

    #[test]
    fn changed_item_cannot_be_undone() -> Result<()> {
        let temp = tempdir()?;
        let src = temp.path().join("a");
        let dst = temp.path().join("b");
        fs::write(&src, "original")?;
        let mut first = job();
        first.relocate(&File::for_path(&src), &File::for_path(&dst))?;
        fs::rename(&dst, temp.path().join("old"))?;
        fs::write(&dst, "replacement")?;
        assert!(job().history_step(first.moves.pop().unwrap()).is_err());
        assert_eq!(fs::read_to_string(&dst)?, "replacement");
        assert!(!src.exists());
        Ok(())
    }

    // Exercise the real backend in a private home and on its own D-Bus session.
    #[test]
    #[ignore = "requires dbus-run-session and GVfs Trash"]
    fn isolated_trash_round_trip() -> Result<()> {
        let temp = tempdir()?;
        // GVfs starts watching here before the first item goes to Trash.
        let data = temp.path().join(".local/share");
        fs::create_dir_all(&data)?;
        let status = std::process::Command::new("dbus-run-session")
            .arg("--")
            .arg(std::env::current_exe()?)
            .args(["--ignored", "--exact", "ops::tests::trash_backend_child"])
            .env("HOME", temp.path())
            .env("XDG_RUNTIME_DIR", temp.path())
            .env("XDG_DATA_HOME", data)
            .env("HARBOR_TEST_TRASH_HOME", temp.path())
            .status()?;
        ensure!(status.success(), "Isolated test failed");
        Ok(())
    }

    #[test]
    #[ignore = "launched only by isolated_trash_round_trip"]
    fn trash_backend_child() -> Result<()> {
        let Some(home) = std::env::var_os("HARBOR_TEST_TRASH_HOME") else {
            return Ok(());
        };
        let temp = tempfile::tempdir_in(home)?;

        // Trash metadata contains native filenames, including non-UTF-8 bytes.
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let raw = temp.path().join(OsStr::from_bytes(b"raw-\xff"));
        fs::write(&raw, "preserved")?;
        let mut trash = job();
        trash.trash(&File::for_path(&raw))?;
        let step = trash.moves.pop().context("missing raw filename history")?;
        job().history_step(step)?;
        assert_eq!(fs::read_to_string(&raw)?, "preserved");
        trash.trash(&File::for_path(&raw))?;
        let Some(Step::Restore { entry, .. }) = trash.moves.pop() else {
            bail!("missing raw filename restore entry")
        };
        job().perform(
            "restore",
            vec![entry],
            File::for_uri("trash:///"),
            String::new(),
            vec![],
        )?;
        assert_eq!(fs::read_to_string(&raw)?, "preserved");

        let src = temp.path().join("source");
        let dst = temp.path().join("destination");
        fs::write(&src, "new")?;
        fs::write(&dst, "original")?;
        let mut first = job();
        let responder = answer(&mut first, vec![(Conflict::Replace, Decision::Proceed)]);
        first.transfer_item(&File::for_path(&src), File::for_path(&dst), false)?;
        responder.join().unwrap();
        assert_eq!(fs::read_to_string(&dst)?, "new");
        assert_eq!(first.moves.len(), 2);
        let mut undo = job();
        for step in first.moves.into_iter().rev() {
            undo.history_step(step)?;
        }
        assert_eq!(fs::read_to_string(&dst)?, "original");
        assert_eq!(undo.moves.len(), 2);
        let mut redo = job();
        for step in undo.moves.into_iter().rev() {
            redo.history_step(step)?;
        }
        assert_eq!(fs::read_to_string(&dst)?, "new");
        assert_eq!(fs::read_to_string(&src)?, "new");
        let merge_source = temp.path().join("merge-source");
        let merge_target = temp.path().join("merge-target");
        fs::create_dir(&merge_source)?;
        fs::create_dir(&merge_target)?;
        fs::write(merge_source.join("moving"), "moving")?;
        fs::write(merge_target.join("keep"), "keep")?;
        let mut merged = job();
        merged.merge(
            &File::for_path(&merge_source),
            &File::for_path(&merge_target),
            true,
        )?;
        assert!(!merge_source.exists());
        let mut revert = job();
        let location = File::for_path(temp.path());
        merged.moves.reverse();
        revert.perform(
            "undo",
            vec![],
            location.clone(),
            String::new(),
            merged.moves,
        )?;
        assert!(merge_source.join("moving").is_file());
        revert.moves.reverse();
        fs::write(merge_source.join("extra"), "extra")?;
        assert!(job().check_history(&revert.moves).is_err());
        assert!(merge_source.join("moving").is_file());
        fs::remove_file(merge_source.join("extra"))?;
        job().perform("redo", vec![], location, String::new(), revert.moves)?;
        assert!(!merge_source.exists());
        assert!(merge_target.join("keep").is_file());
        assert!(merge_target.join("moving").is_file());
        let mut latest = job();
        latest.trash(&File::for_path(&dst))?;
        fs::write(&dst, "different")?;
        let step = latest.moves.pop().context("missing trash history")?;
        assert!(job().history_step(step.clone()).is_err());
        assert_eq!(fs::read_to_string(&dst)?, "different");
        fs::remove_file(&dst)?;
        job().history_step(step)?;
        assert_eq!(fs::read_to_string(&dst)?, "new");

        let source = temp.path().join("source-tree");
        let copy = temp.path().join("copy-tree");
        fs::create_dir_all(source.join("nested"))?;
        fs::write(source.join("nested/child"), "payload")?;
        let mut j = job();
        j.transfer_item(&File::for_path(&source), File::for_path(&copy), false)?;
        let mut undo = job();
        undo.history_step(j.moves.pop().context("folder inverse")?)?;
        assert!(!copy.exists());
        let mut redo = job();
        redo.history_step(undo.moves.pop().context("restore inverse")?)?;
        assert_eq!(fs::read_to_string(copy.join("nested/child"))?, "payload");
        assert_eq!(fs::read_to_string(source.join("nested/child"))?, "payload");
        Ok(())
    }
    #[test]
    fn copied_folder_guard_detects_nested_changes() -> Result<()> {
        let temp = tempdir()?;
        let source = temp.path().join("source");
        let copy = temp.path().join("copy");
        fs::create_dir_all(source.join("sub"))?;
        fs::write(source.join("sub/file"), "old")?;
        symlink("sub/file", source.join("shortcut"))?;
        let mut copy_job = job();
        copy_job.transfer_item(&File::for_path(&source), File::for_path(&copy), false)?;
        let step = copy_job.moves.pop().context("missing folder inverse")?;
        let before = fs::metadata(copy.join("sub/file"))?.modified()?;
        fs::write(copy.join("sub/file"), "new")?;
        fs::File::open(copy.join("sub/file"))?.set_modified(before)?;
        assert!(job().history_step(step).is_err());
        assert_eq!(fs::read_to_string(copy.join("sub/file"))?, "new");
        assert_eq!(fs::read_to_string(source.join("sub/file"))?, "old");
        Ok(())
    }

    #[test]
    fn all_tar_formats_round_trip_and_guard_extracted_tree() -> Result<()> {
        let temp = tempdir()?;
        let source = temp.path().join("source");
        fs::create_dir_all(source.join("sub"))?;
        fs::write(source.join("sub/file"), "payload")?;
        for (i, suffix) in [".tar", ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"]
            .into_iter()
            .enumerate()
        {
            let archive = File::for_path(temp.path().join(format!("archive{i}{suffix}")));
            let mut j = job();
            j.compress(&[File::for_path(&source)], &archive, suffix)?;
            let into = temp.path().join(format!("into{i}"));
            fs::create_dir(&into)?;
            j.extract(&archive, &File::for_path(&into))?;
            let sub = into.join(format!("archive{i}/source/sub"));
            assert_eq!(fs::read_to_string(sub.join("file"))?, "payload");
            fs::write(sub.join("added"), "later")?;
            assert!(job().history_step(j.moves.pop().unwrap()).is_err());
            assert!(sub.join("added").exists());
        }
        Ok(())
    }

    #[test]
    fn archive_output_requires_a_regular_location() {
        // These are URI checks. Avoid starting live GVfs mounts from parallel tests.
        let vfs = gio::Vfs::local();
        for scheme in ["recent", "trash", "starred", "network"] {
            assert!(
                archive::check_destination(&vfs.file_for_uri(&format!("{scheme}:///"))).is_err()
            );
        }
        let remote = File::for_uri("dav://invalid.example/folder/");
        assert!(archive::check_destination(&remote).is_ok());
        let target = remote.child("bundle.zip");
        assert!(
            job()
                .compress(&[remote], &target, ".zip")
                .unwrap_err()
                .to_string()
                .contains("itself")
        );
    }

    #[test]
    #[ignore = "requires dbus-run-session and GVfs localtest"]
    fn gvfs_archive_round_trip() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempdir()?;
        if std::env::var_os("HARBOR_ARCHIVE_TEST_CHILD").is_none() {
            // Create the directory before GVfs starts watching for Trash.
            let data = temp.path().join("data");
            fs::create_dir(&data)?;
            let status = std::process::Command::new("dbus-run-session")
                .args([
                    "--",
                    "sh",
                    "-ec",
                    r#"gio mount localtest:///
                       trap 'gio mount -u localtest:///' EXIT
                       "$1" --ignored --exact ops::tests::gvfs_archive_round_trip"#,
                    "test",
                ])
                .arg(std::env::current_exe()?)
                .env("HOME", temp.path())
                .env("TMPDIR", temp.path())
                .env("XDG_RUNTIME_DIR", temp.path())
                .env("XDG_DATA_HOME", data)
                .env("XDG_CONFIG_HOME", temp.path().join("config"))
                .env("XDG_CACHE_HOME", temp.path().join("cache"))
                .env("HARBOR_ARCHIVE_TEST_CHILD", "1")
                .status()?;
            ensure!(status.success(), "Isolated archive test failed");
            return Ok(());
        }
        let root = temp.path();
        let remote = File::for_uri(&format!("localtest://{}", root.display()));
        assert!(!remote.has_uri_scheme("file"));
        fs::create_dir_all(root.join("folder/sub"))?;
        fs::write(root.join("folder/sub/file"), b"remote data")?;
        fs::write(root.join("local"), b"local data")?;
        let output = File::for_path(root);
        let mut writer = job();
        writer.password = Some(Zeroizing::new("test-only".to_owned()));
        writer.perform(
            "compress",
            vec![remote.child("folder"), output.child("local")],
            output.clone(),
            "bundle.zip".into(),
            vec![],
        )?;
        assert_eq!(writer.moves.len(), 1);
        let mut reader = job();
        let (send, recv) = mpsc::channel();
        reader.notices = send;
        let response = std::thread::spawn(move || {
            if let Ok(Notice::Password(name, reply)) = recv.recv_timeout(Duration::from_secs(5)) {
                assert_eq!(name, "bundle.zip");
                reply
                    .send(Some(Zeroizing::new("test-only".to_owned())))
                    .unwrap();
            } else {
                panic!("Missing remote ZIP password prompt");
            }
        });
        reader.extract(&remote.child("bundle.zip"), &output)?;
        response.join().unwrap();
        assert_eq!(reader.moves.len(), 1);
        assert!(matches!(reader.moves[0], Step::Trash { tree: Some(_), .. }));
        assert_eq!(
            fs::read(root.join("bundle/folder/sub/file"))?,
            b"remote data"
        );
        assert_eq!(fs::read(root.join("bundle/local"))?, b"local data");
        assert_eq!(
            fs::metadata(root.join("bundle"))?.permissions().mode() & 0o077,
            0
        );
        let mut undo = job();
        undo.history_step(reader.moves.pop().unwrap())?;
        assert!(!root.join("bundle").exists());
        assert!(root.join("bundle.zip").exists());
        job().history_step(undo.moves.pop().unwrap())?;
        assert_eq!(
            fs::read(root.join("bundle/folder/sub/file"))?,
            b"remote data"
        );

        let archive = remote.child("remote.tar.gz");
        job().compress(&[output.child("local")], &archive, ".tar.gz")?;
        assert!(root.join("remote.tar.gz").exists());
        job().extract(&archive, &remote)?;
        assert_eq!(fs::read(root.join("remote/local"))?, b"local data");

        fs::write(root.join("bad.zip"), b"invalid")?;
        let before = fs::read_dir(root)?.count();
        assert!(job().extract(&remote.child("bad.zip"), &output).is_err());
        assert_eq!(fs::read_dir(root)?.count(), before);
        symlink("sub/file", root.join("folder/link"))?;
        assert!(
            job()
                .compress(&[remote.child("folder")], &output.child("bad2.zip"), ".zip")
                .is_err()
        );
        assert_eq!(fs::read_dir(root)?.count(), before);
        Ok(())
    }

    #[test]
    fn extraction_leaves_a_late_destination_untouched() -> Result<()> {
        let temp = tempdir()?;
        let source = temp.path().join("file");
        fs::write(&source, b"example")?;
        let archive = File::for_path(temp.path().join("locked.zip"));
        let mut writer = job();
        writer.password = Some(Zeroizing::new("test-only".to_owned()));
        writer.compress(&[File::for_path(source)], &archive, ".zip")?;
        let mut reader = job();
        let (send, recv) = mpsc::channel();
        reader.notices = send;
        let destination = temp.path().join("locked");
        let response = std::thread::spawn(move || {
            let Notice::Password(_, reply) = recv.recv_timeout(Duration::from_secs(5)).unwrap()
            else {
                panic!("Missing password prompt");
            };
            // Simulate another operation creating an empty folder while we wait.
            fs::create_dir(destination).unwrap();
            reply
                .send(Some(Zeroizing::new("test-only".to_owned())))
                .unwrap();
        });
        let result = reader.extract(&archive, &File::for_path(temp.path()));
        response.join().unwrap();
        assert!(result.is_err());
        assert!(reader.moves.is_empty());
        assert_eq!(fs::read_dir(temp.path().join("locked"))?.count(), 0);
        assert_eq!(fs::read_dir(temp.path())?.count(), 3);
        Ok(())
    }

    #[test]
    fn aes_zip_uses_password_prompt_and_private_staging() -> Result<()> {
        let temp = tempdir()?;
        let source = temp.path().join("source");
        fs::write(&source, "data")?;
        let archive = File::for_path(temp.path().join("locked.zip"));
        let mut j = job();
        j.password = Some(Zeroizing::new("test-only".to_string()));
        j.compress(&[File::for_path(source)], &archive, ".zip")?;
        for provided in ["wrong", "test-only"] {
            let mut read = job();
            let (send, recv) = mpsc::channel();
            read.notices = send;
            let response = std::thread::spawn(move || {
                while let Ok(notice) = recv.recv_timeout(Duration::from_secs(3)) {
                    if let Notice::Password(_, reply) = notice {
                        reply
                            .send(Some(Zeroizing::new(provided.to_string())))
                            .unwrap();
                        return;
                    }
                }
                panic!("No password prompt");
            });
            let result = read.extract(&archive, &File::for_path(temp.path()));
            response.join().unwrap();
            if provided == "wrong" {
                assert!(result.is_err());
                assert!(!temp.path().join("locked").exists());
                assert_eq!(fs::read_dir(temp.path())?.count(), 2);
            } else {
                result?;
                assert_eq!(
                    fs::read_to_string(temp.path().join("locked/source"))?,
                    "data"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn batch_names_preserve_full_target_and_skip_unchanged() -> Result<()> {
        let temp = tempdir()?;
        let root = File::for_path(temp.path());
        for p in ["a.txt", "b"] {
            fs::write(temp.path().join(p), p)?;
        }
        let mut j = job();
        j.batch = vec!["a.txt".into(), "moved.ext".into()];
        j.perform(
            "rename",
            vec![root.child("a.txt"), root.child("b")],
            root,
            String::new(),
            vec![],
        )?;
        assert_eq!(j.moves.len(), 1);
        assert_eq!(fs::read_to_string(temp.path().join("moved.ext"))?, "b");
        Ok(())
    }
    #[test]
    fn cross_device_copy_without_trash_keeps_the_original() -> Result<()> {
        let temp = tempdir()?;
        let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
            return Ok(());
        };
        let source = temp.path().join("source");
        fs::create_dir(&source)?;
        fs::write(source.join("item"), "payload")?;
        let from = File::for_path(&source);
        let to = File::for_path(other.path().join("destination"));
        let mut j = job();
        // This fixture only exercises the fallback. No user Trash interactions.
        if !j.different_devices(&from, &to)
            || j.info_if_exists(&from)?
                .unwrap()
                .boolean("access::can-trash")
        {
            return Ok(());
        }
        let error = j.transfer_item(&from, to.clone(), true).unwrap_err();
        assert!(error.to_string().contains("support Trash"));
        assert_eq!(fs::read_to_string(source.join("item"))?, "payload");
        assert_eq!(
            fs::read_to_string(to.path().unwrap().join("item"))?,
            "payload"
        );
        Ok(())
    }
    #[test]
    fn seven_zip_roundtrip_and_external_reader() -> Result<()> {
        let temp = tempdir()?;
        let root = temp.path();
        let source = root.join("folder");
        fs::create_dir_all(source.join("empty"))?;
        fs::write(source.join("sample.txt"), b"example")?;
        fs::write(source.join("Ø.txt"), b"example")?;
        fs::write(source.join("zero"), b"")?;
        let archive = File::for_path(root.join("bundle.7z"));
        let mut j = job();
        j.compress(&[File::for_path(&source)], &archive, ".7z")?;
        if Path::new("/usr/bin/7z").is_file() {
            let check = std::process::Command::new("/usr/bin/7z")
                .current_dir(root)
                .args(["t", "bundle.7z"])
                .output()?;
            assert!(
                check.status.success(),
                "{}",
                String::from_utf8_lossy(&check.stderr)
            );
        }
        j.extract(&archive, &File::for_path(root))?;
        assert_eq!(fs::read(root.join("bundle/folder/sample.txt"))?, b"example");
        assert!(root.join("bundle/folder/empty").is_dir());
        assert_eq!(fs::read(root.join("bundle/folder/Ø.txt"))?, b"example");
        assert_eq!(fs::metadata(root.join("bundle/folder/zero"))?.len(), 0);
        assert!(j.moves.len() == 1);
        Ok(())
    }

    #[test]
    fn compressed_stream_extracts_to_regular_file() -> Result<()> {
        let temp = tempdir()?;
        let source = temp.path().join("sample.txt.gz");
        let mut stream = flate2::write::GzEncoder::new(
            fs::File::create_new(&source)?,
            flate2::Compression::fast(),
        );
        stream.write_all(b"example")?;
        stream.finish()?;
        let mut j = job();
        j.extract(&File::for_path(source), &File::for_path(temp.path()))?;
        assert_eq!(fs::read(temp.path().join("sample.txt"))?, b"example");
        assert_eq!(j.moves.len(), 1);
        assert!(can_extract("SAMPLE.TAR.XZ"));
        assert!(opens_as_archive("Sample.TAR.XZ"));
        assert!(opens_as_archive("notes.zip"));
        for name in ["app.jar", "book.cbz", "movie.iso", "app.deb", "report.pdf"] {
            assert!(!opens_as_archive(name));
        }
        assert!(!can_extract("example.txt"));
        Ok(())
    }

    #[test]
    fn invalid_archive_does_not_publish_output() -> Result<()> {
        let temp = tempdir()?;
        for suffix in ["7z", "rar", "gz"] {
            let input = temp.path().join(format!("damaged.{suffix}"));
            fs::write(&input, b"broken")?;
            assert!(
                job()
                    .extract(&File::for_path(input), &File::for_path(temp.path()))
                    .is_err()
            );
            assert!(!temp.path().join("damaged").exists());
        }
        assert_eq!(fs::read_dir(temp.path())?.count(), 3);
        Ok(())
    }
    #[test]
    fn stored_rar_extracts_to_staged_directory() -> Result<()> {
        // Original RAR4 fixture containing one uncompressed hello.txt.
        let bytes = [
            82, 97, 114, 33, 26, 7, 0, 207, 144, 115, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0, 80, 251, 116,
            0, 128, 41, 0, 15, 0, 0, 0, 15, 0, 0, 0, 3, 39, 167, 145, 126, 0, 0, 24, 87, 20, 48, 9,
            0, 164, 129, 0, 0, 104, 101, 108, 108, 111, 46, 116, 120, 116, 72, 97, 114, 98, 111,
            114, 32, 102, 105, 120, 116, 117, 114, 101, 10, 4, 176, 123, 0, 0, 7, 0,
        ];
        let temp = tempdir()?;
        let source = temp.path().join("fixture.rar");
        fs::write(&source, bytes)?;
        job().extract(&File::for_path(source), &File::for_path(temp.path()))?;
        assert_eq!(
            fs::read_to_string(temp.path().join("fixture/hello.txt"))?,
            "Harbor fixture\n"
        );
        Ok(())
    }
    #[test]
    fn conflict_can_rename_or_repeat_a_scoped_choice() -> Result<()> {
        let temp = tempdir()?;
        let root = temp.path();
        let original = root.join("document");
        let incoming = root.join("copy");
        fs::write(&original, "original")?;
        fs::write(&incoming, "incoming")?;
        let from = File::for_path(&incoming);
        let to = File::for_path(&original);
        let mut j = job();
        let (send, recv) = mpsc::channel();
        j.notices = send;
        let worker = std::thread::spawn(move || {
            for (decision, repeat) in [
                (Decision::Rename("alternate.txt".into()), false),
                (Decision::Keep, true),
            ] {
                loop {
                    if let Notice::Conflict(_, _, send) =
                        recv.recv_timeout(Duration::from_secs(3)).unwrap()
                    {
                        send.send((decision, repeat)).unwrap();
                        break;
                    }
                }
            }
        });
        for _ in 0..3 {
            j.transfer_item(&from, to.clone(), false)?;
        }
        worker.join().unwrap();
        assert_eq!(fs::read_to_string(original)?, "original");
        for filename in ["alternate.txt", "document (copy)", "document (copy 2)"] {
            assert_eq!(fs::read_to_string(root.join(filename))?, "incoming");
        }
        assert_eq!(j.choices.len(), 1);
        Ok(())
    }

    #[test]
    fn multi_item_undo_checks_occupied_targets_first() -> Result<()> {
        let temp = tempdir()?;
        let root = temp.path();
        let loc = File::for_path(root);
        let mut j = job();
        for filename in ["one", "two"] {
            fs::write(root.join(filename), filename)?;
            j.relocate(&loc.child(filename), &loc.child(format!("{filename}.new")))?;
        }
        j.moves.reverse();
        fs::write(root.join("one"), "unrelated")?;
        assert!(
            job()
                .perform("undo", vec![], loc, String::new(), j.moves)
                .is_err()
        );
        assert_eq!(fs::read_to_string(root.join("one"))?, "unrelated");
        assert_eq!(fs::read_to_string(root.join("two.new"))?, "two");
        assert!(!root.join("two").exists());
        Ok(())
    }
}
