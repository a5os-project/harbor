//! One journal per GTK session. Workers prepare and reserve their own paths
//! without doing filesystem I/O on GTK or while holding the registry lock.
use super::*;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(super) struct Session {
    pub(super) transfers: transfers::Desk,
    pub undo: RefCell<Vec<Moves>>,
    pub redo: RefCell<Vec<Moves>>,
    active: Cell<usize>,
    exclusive: Cell<bool>,
    next: Cell<u64>,
    registry: Registry,
    progress: RefCell<HashMap<u64, u8>>,
}

impl Session {
    pub fn shared() -> Rc<Self> {
        thread_local! {
            static SESSION: Rc<Session> = Rc::default();
        }
        SESSION.with(Rc::clone)
    }

    pub fn start(&self, action: &str, files: &[File], dir: &File) -> Result<Activity<'_>> {
        // History steps can span many unrelated locations. A restore's
        // destination and the entries created by trashing are also dynamic.
        let exclusive = matches!(action, "undo" | "redo" | "restore" | "empty-trash")
            || dir.has_uri_scheme("trash")
            || files.iter().any(|file| file.has_uri_scheme("trash"));
        ensure!(
            !self.exclusive.get() && (!exclusive || self.active.get() == 0),
            "Wait for the current file operations to finish before doing this."
        );
        self.active.set(self.active.get() + 1);
        self.exclusive.set(exclusive);
        let id = self.next.get();
        self.next.set(id.wrapping_add(1));
        Ok(Activity {
            session: self,
            lease: Arc::new(Lease {
                id,
                registry: self.registry.clone(),
            }),
        })
    }
}

// Hold across await and through journal publication. Releasing a worker's
// paths before publishing its inverse would allow dependent edits to finish
// and enter the undo stack in the wrong order.
pub(super) struct Activity<'a> {
    session: &'a Session,
    pub lease: Arc<Lease>,
}

impl Activity<'_> {
    // All browser windows share one launcher. Only publish changed
    // percentages, and never send filenames or locations to the session bus.
    pub fn progress(&self, fraction: Option<f64>) {
        let mut jobs = self.session.progress.borrow_mut();
        let id = self.lease.id;
        let changed = match fraction {
            Some(f) => {
                let percent = (f.clamp(0., 1.) * 100.).round() as u8;
                jobs.insert(id, percent) != Some(percent)
            }
            None => jobs.remove(&id).is_some(),
        };
        if !changed {
            return;
        }
        let Some(app) = gio::Application::default().filter(|app| app.is_registered()) else {
            return;
        };
        let Some(bus) = app.dbus_connection() else {
            return;
        };
        let total: f64 = jobs.values().map(|n| f64::from(*n)).sum();
        let progress = total / (100. * jobs.len().max(1) as f64);
        let properties = HashMap::from([
            ("progress-visible", (!jobs.is_empty()).to_variant()),
            ("progress", progress.to_variant()),
        ]);
        let _ = bus.emit_signal(
            None,
            "/io/github/andershfranzen/Harbor",
            "com.canonical.Unity.LauncherEntry",
            "Update",
            Some(
                &(
                    "application://io.github.andershfranzen.Harbor.desktop",
                    properties,
                )
                    .to_variant(),
            ),
        );
    }
}

impl Drop for Activity<'_> {
    fn drop(&mut self) {
        self.progress(None);
        self.session.active.set(self.session.active.get() - 1);
        self.session.exclusive.set(false);
    }
}

type Registry = Arc<Mutex<HashMap<u64, Claims>>>;

pub(super) struct Lease {
    id: u64,
    registry: Registry,
}

#[derive(Default)]
struct Paths {
    roots: HashSet<glib::GString>,
    parents: HashSet<glib::GString>,
}

impl Paths {
    fn add(&mut self, file: &File) {
        self.insert(file);
        // Follow intermediate links, but never dereference the item itself.
        if file.has_uri_scheme("file")
            && let Some(path) = file.path()
            && let (Some(parent), Some(base)) = (path.parent(), path.file_name())
            && let Ok(real) = parent.canonicalize()
            && real != parent
        {
            self.insert(&File::for_path(real.join(base)));
        }
    }

    fn insert(&mut self, file: &File) {
        self.roots.insert(file.uri());
        let mut next = file.parent();
        while let Some(parent) = next {
            if !self.parents.insert(parent.uri()) {
                break;
            }
            next = parent.parent();
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        !self.roots.is_disjoint(&other.roots)
            || !self.roots.is_disjoint(&other.parents)
            || !other.roots.is_disjoint(&self.parents)
    }
}

#[derive(Default)]
struct Claims {
    reads: Paths,
    writes: Paths,
}

impl Claims {
    fn conflicts(&self, other: &Self) -> bool {
        self.writes.overlaps(&other.writes)
            || self.writes.overlaps(&other.reads)
            || self.reads.overlaps(&other.writes)
    }
}

impl Lease {
    pub(super) fn reserve_member(&self, source: &File, dest: &File) -> Result<()> {
        let mut claims = Claims::default();
        claims.reads.add(source);
        claims.writes.add(dest);
        self.reserve(claims)
    }

    fn reserve(&self, claims: Claims) -> Result<()> {
        let mut jobs = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(
            !jobs
                .iter()
                .any(|(&id, other)| id != self.id && claims.conflicts(other)),
            "Another file operation is using one of these items. Wait for it to finish and try again."
        );
        let Some(existing) = jobs.get_mut(&self.id) else {
            jobs.insert(self.id, claims);
            return Ok(());
        };
        existing.reads.roots.extend(claims.reads.roots);
        existing.reads.parents.extend(claims.reads.parents);
        existing.writes.roots.extend(claims.writes.roots);
        existing.writes.parents.extend(claims.writes.parents);
        Ok(())
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

impl Job {
    pub(super) fn reserve_paths(
        &self,
        action: &str,
        files: &[File],
        dir: &File,
        input: &str,
    ) -> Result<()> {
        let Some(lease) = &self.lease else {
            return Ok(());
        };
        let mut claims = Claims::default();
        match action {
            "new-folder" | "new-file" => claims.writes.add(&dir.child(input)),
            "undo" | "redo" | "restore" | "empty-trash" | "extract" => return Ok(()),
            _ => {
                for (i, file) in files.iter().enumerate() {
                    self.check()?;
                    if matches!(action, "move" | "rename" | "trash" | "delete") {
                        claims.writes.add(file);
                    } else {
                        claims.reads.add(file);
                    }
                    match action {
                        "move" | "transfer" | "compare" => {
                            let target = self
                                .destination(action, file, dir)?
                                .child(file.basename().context("No file name")?);
                            if !target.equal(file) {
                                claims.writes.add(&target);
                            }
                        }
                        "rename" => {
                            let name = self.batch.get(i).map_or(input, String::as_str);
                            let parent = file.parent().context("Cannot rename a volume root")?;
                            claims.writes.add(&parent.child(name));
                        }
                        // Generated filenames are reserved once chosen in Job::target.
                        _ => {}
                    }
                }
            }
        }
        lease.reserve(claims)
    }

    // Also called for each additional input discovered by a multipart reader.
    pub(super) fn reserve_input(&self, file: &File) -> Result<()> {
        if let Some(lease) = &self.lease {
            let mut claims = Claims::default();
            claims.reads.add(file);
            lease.reserve(claims)?;
        }
        Ok(())
    }

    pub(super) fn reserve_target(&self, target: &File) -> Result<()> {
        if let Some(lease) = &self.lease {
            let mut claims = Claims::default();
            claims.writes.add(target);
            lease.reserve(claims)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tests::job;

    fn worker(activity: &Activity<'_>) -> Job {
        Job {
            lease: Some(activity.lease.clone()),
            ..job()
        }
    }

    #[test]
    fn concurrent_reads_and_siblings_are_safe_until_a_writer_overlaps() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = File::for_path(temp.path());
        let target = root.child("target");
        let file = root.child("source");
        fs::create_dir(target.path().unwrap())?;
        std::os::unix::fs::symlink("target", temp.path().join("alias"))?;
        let session = Session::default();
        let first = session.start("transfer", &[], &target)?;
        worker(&first).reserve_paths("transfer", std::slice::from_ref(&file), &target, "")?;
        let next = session.start("transfer", &[], &target)?;
        let other = worker(&next);
        other.reserve_paths(
            "transfer",
            std::slice::from_ref(&file),
            &root.child("elsewhere"),
            "",
        )?;
        other.reserve_paths("move", &[root.child("source2")], &target, "")?;
        for path in [
            file.child("nested"),
            target.clone(),
            target.child("source"),
            target.child("source/nested"),
            root.child("alias/source"),
        ] {
            assert!(other.reserve_target(&path).is_err(), "{}", path.uri());
        }
        assert!(
            other
                .reserve_paths("transfer", &[target.child("source/nested")], &root, "")
                .is_err()
        );
        drop(first);
        other.reserve_target(&target)?;
        Ok(())
    }

    #[test]
    fn generated_names_and_batch_rename_targets_are_reserved() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = File::for_path(temp.path());
        let file = dir.child("hello.txt");
        fs::write(file.path().unwrap(), "test")?;
        let session = Session::default();
        let first = session.start("rename", &[], &dir)?;
        let mut rename = worker(&first);
        rename.batch = vec!["other.txt".into(), "hello (copy).txt".into()];
        rename.reserve_paths("rename", &[dir.child("a"), dir.child("b")], &dir, "")?;
        let second = session.start("duplicate", &[], &dir)?;
        let mut copy = worker(&second);
        assert!(copy.target(file.clone(), true).is_err());
        assert!(
            copy.reserve_paths("new-file", &[], &dir, "other.txt")
                .is_err()
        );
        drop(rename);
        // Keep the reservation until the UI has published the inverse.
        assert!(copy.target(file.clone(), true).is_err());
        drop(first);
        let target = copy.target(file, true)?.unwrap();
        assert_eq!(name(&target)?, "hello (copy).txt");
        let third = session.start("delete", &[], &dir)?;
        assert!(worker(&third).reserve_target(&target).is_err());
        let next_volume = dir.child("sample.7z.002");
        copy.reserve_input(&next_volume)?;
        assert!(worker(&third).reserve_target(&next_volume).is_err());
        Ok(())
    }

    #[test]
    fn history_and_trash_changes_are_exclusive_and_release_on_drop() -> Result<()> {
        let session = Session::default();
        let dir = File::for_path("/tmp");
        for action in ["undo", "redo", "restore", "empty-trash"] {
            let first = session.start("move", &[], &dir)?;
            let second = session.start("transfer", &[], &dir)?;
            drop(first);
            assert!(session.start(action, &[], &dir).is_err());
            assert!(
                session
                    .start(
                        "delete",
                        &[gio::Vfs::local().file_for_uri("trash:///x")],
                        &dir
                    )
                    .is_err()
            );
            drop(second);
            let exclusive = session.start(action, &[], &dir)?;
            assert!(session.start("transfer", &[], &dir).is_err());
            drop(exclusive);
        }
        Ok(())
    }
}
