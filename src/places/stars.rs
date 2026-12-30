//! Harbor stars belong to Settings. Keep local identities separately so
//! moving an item with another program doesn't strand its star at the old URI.
mod follow;
use super::{Event, Places, State, alert};
use gtk::{gio, glib, prelude::*};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fs,
    os::unix::fs::{DirEntryExt, MetadataExt},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::{Duration, UNIX_EPOCH},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Identity {
    device: u64,
    inode: u64,
    born: Option<Duration>,
}

fn identity(path: &Path) -> Option<Identity> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some(Identity {
        device: meta.dev(),
        inode: meta.ino(),
        born: meta
            .created()
            .ok()
            .and_then(|d| d.duration_since(UNIX_EPOCH).ok()),
    })
}

fn in_trash(path: &Path) -> bool {
    path.starts_with(glib::user_data_dir().join("Trash"))
        || path
            .iter()
            .any(|name| name == ".Trash" || name.as_encoded_bytes().starts_with(b".Trash-"))
}

type Records = BTreeMap<String, Identity>;
type Moves = Vec<(String, String)>;

// On restart, resolve missing names by identity, not just basename. Search
// the previous directory first, then visible folders in the same home tree.
// Do this only for missing entries, on a worker, with a shared traversal budget.
fn recover(missing: Vec<(PathBuf, Identity)>, home: &Path) -> Moves {
    let mut pending = VecDeque::new();
    let mut targets: HashMap<u64, Vec<_>> = HashMap::new();
    let mut devices = HashSet::new();
    for (old, id) in missing {
        // With no birth time the inode might already belong to an unrelated file.
        if id.born.is_none() {
            continue;
        }
        devices.insert(id.device);
        if let Some(parent) = old.parent() {
            pending.push_back((parent.to_path_buf(), false));
            if let Some(grand) = parent.parent().filter(|p| {
                p.starts_with(home) || (!old.starts_with(home) && p.components().count() > 2)
            }) {
                pending.push_back((grand.to_path_buf(), true));
            }
        }
        if old.starts_with(home) {
            pending.push_back((home.to_path_buf(), true));
        }
        targets.entry(id.inode).or_default().push((old, id));
    }
    let mut moves = Vec::new();
    let mut seen = HashSet::new();
    let mut left = 150_000;
    while let Some((folder, recursive)) = pending.pop_front() {
        if targets.is_empty() || left == 0 {
            break;
        }
        if in_trash(&folder) || !seen.insert((folder.clone(), recursive)) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&folder) else {
            continue;
        };
        if !meta.is_dir() || !devices.contains(&meta.dev()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for item in entries.flatten().take(left) {
            left -= 1;
            if let Some(candidates) = targets.get(&item.ino()) {
                let found = item.path();
                if let Ok(meta) = fs::symlink_metadata(&found)
                    && (meta.is_dir() || meta.nlink() == 1)
                    && !in_trash(&found)
                    && let Some(id) = identity(&found)
                    && let Some((old, _)) = candidates.iter().find(|(_, wanted)| *wanted == id)
                {
                    if old != &found {
                        moves.push((
                            gio::File::for_path(old).uri().to_string(),
                            gio::File::for_path(&found).uri().to_string(),
                        ));
                    }
                    targets.remove(&item.ino());
                    if targets.is_empty() {
                        return moves;
                    }
                }
            }
            if recursive
                && !item.file_name().as_encoded_bytes().starts_with(b".")
                && item.file_type().is_ok_and(|t| t.is_dir())
            {
                pending.push_back((item.path(), true));
            }
        }
    }
    moves
}

fn reconcile(uris: BTreeSet<String>, previous: Records, home: PathBuf) -> (Records, Moves) {
    let mut next = Records::new();
    let mut missing = Vec::new();
    for uri in uris {
        if !uri.starts_with("file:///") {
            continue;
        }
        let Some(path) = gio::File::for_uri(&uri).path() else {
            continue;
        };
        if let Some(id) = identity(&path) {
            // Editors commonly replace a file atomically at the same path.
            next.insert(uri, id);
        } else if let Some(id) = previous.get(&uri) {
            next.insert(uri, *id);
            missing.push((path, *id));
        }
    }
    (next, recover(missing, &home))
}

thread_local! {
    static SHARED:RefCell<Weak<Tracker>>=RefCell::default();
}

#[derive(Default)]
pub(super) struct Tracker {
    members: RefCell<Option<BTreeSet<String>>>,
    follow: follow::Follow,
    records: RefCell<Records>,
    monitors: RefCell<Vec<gio::FileMonitor>>,
    windows: RefCell<Vec<Weak<State>>>,
    generation: Cell<u64>,
    scheduled: Cell<bool>,
}

impl Tracker {
    fn path() -> PathBuf {
        glib::user_config_dir().join("harbor/star-identities.json")
    }

    pub(super) fn shared() -> Rc<Self> {
        SHARED.with(|slot| {
            if let Some(tracker) = slot.borrow().upgrade() {
                return tracker;
            }
            let tracker = Rc::new(Self::default());
            if let Ok(bytes) = fs::read(Self::path())
                && let Ok(records) = serde_json::from_slice(&bytes)
            {
                tracker.records.replace(records);
            }
            tracker.resume_following();
            slot.replace(Rc::downgrade(&tracker));
            tracker
        })
    }

    pub(super) fn register(&self, state: &Rc<State>) {
        let mut windows = self.windows.borrow_mut();
        windows.retain(|w| w.strong_count() != 0);
        windows.push(Rc::downgrade(state));
    }

    pub(super) fn sync(self: &Rc<Self>, stars: &BTreeSet<String>) {
        let stars = self.follow.combined(stars);
        if self.members.borrow().as_ref() == Some(&stars) {
            return;
        }
        self.members.replace(Some(stars.clone()));
        self.watch(&stars);
        self.refresh();
    }

    fn emit(&self, old: &gio::File, new: &gio::File) {
        let windows = self.windows.borrow().clone();
        for window in windows.into_iter().filter_map(|s| s.upgrade()) {
            Places(window).emit(Event::StarMoved(old.clone(), new.clone()));
        }
    }

    fn refresh(self: &Rc<Self>) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let stars = self.members.borrow().clone().unwrap_or_default();
        let previous = self.records.borrow().clone();
        if stars.is_empty() && previous.is_empty() {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok((records, moves)) =
                gio::spawn_blocking(move || reconcile(stars, previous, glib::home_dir())).await
            else {
                return;
            };
            let Some(tracker) = weak.upgrade() else {
                return;
            };
            if tracker.generation.get() != generation {
                return;
            }
            if records != *tracker.records.borrow() {
                let path = Self::path();
                if let Ok(data) = serde_json::to_vec(&records)
                    && fs::create_dir_all(path.parent().unwrap()).is_ok()
                {
                    let _ = glib::file_set_contents(path, &data);
                }
                tracker.records.replace(records);
            }
            for (old, new) in moves {
                tracker.emit(&gio::File::for_uri(&old), &gio::File::for_uri(&new));
            }
        });
    }

    fn watch(self: &Rc<Self>, stars: &BTreeSet<String>) {
        let mut monitors = self.monitors.borrow_mut();
        monitors.clear();
        let mut dirs = HashSet::new();
        for uri in stars.iter().filter(|s| s.starts_with("file:///")) {
            let Some(path) = gio::File::for_uri(uri).path() else {
                continue;
            };
            for ancestor in path.ancestors().skip(1) {
                if !dirs.insert(ancestor.to_path_buf()) {
                    break;
                }
                let parent = gio::File::for_path(ancestor);
                let Ok(monitor) = parent
                    .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
                else {
                    continue;
                };
                let weak = Rc::downgrade(self);
                monitor.connect_changed(move |_, from, to, change| {
                    let Some(tracker) = weak.upgrade() else {
                        return;
                    };
                    if !matches!(
                        change,
                        gio::FileMonitorEvent::Moved
                            | gio::FileMonitorEvent::Renamed
                            | gio::FileMonitorEvent::MovedOut
                            | gio::FileMonitorEvent::Deleted
                            | gio::FileMonitorEvent::Created
                            | gio::FileMonitorEvent::MovedIn
                    ) {
                        return;
                    }
                    let relevant = tracker.members.borrow().as_ref().is_some_and(|members| {
                        members.iter().any(|uri| {
                            let star = gio::File::for_uri(uri);
                            star.equal(from)
                                || star.has_prefix(from)
                                || to.is_some_and(|t| star.equal(t))
                        })
                    });
                    if !relevant {
                        return;
                    }
                    if let Some(new) = to.filter(|f| f.path().is_some_and(|p| !in_trash(&p)))
                        && matches!(
                            change,
                            gio::FileMonitorEvent::Moved
                                | gio::FileMonitorEvent::Renamed
                                | gio::FileMonitorEvent::MovedOut
                        )
                        && tracker.members.borrow().as_ref().is_some_and(|stars| {
                            stars.iter().any(|uri| {
                                let star = gio::File::for_uri(uri);
                                star.equal(from) || star.has_prefix(from)
                            })
                        })
                    {
                        tracker.emit(from, new);
                    }
                    if !tracker.scheduled.replace(true) {
                        let weak = Rc::downgrade(&tracker);
                        glib::timeout_add_local_once(Duration::from_millis(300), move || {
                            if let Some(t) = weak.upgrade() {
                                t.scheduled.set(false);
                                t.refresh();
                            }
                        });
                    }
                });
                monitors.push(monitor);
            }
        }
    }
}

pub(super) fn import(places: &Places) {
    let Some(win) = places.0.window.upgrade() else {
        return;
    };
    let weak = Rc::downgrade(&places.0);
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(follow::read_stars).await;
        let uris = match result {
            Ok(Ok(uris)) if !uris.is_empty() => uris,
            Ok(Ok(_)) => {
                alert(&win, "No supported GNOME favorites were found.");
                return;
            }
            Ok(Err(e)) => {
                alert(&win, e.to_string());
                return;
            }
            Err(_) => {
                alert(&win, "Unable to read favorites.");
                return;
            }
        };
        let confirm = gtk::AlertDialog::builder()
            .message("Import GNOME favorites?")
            .detail(format!(
                "Add {} locations to Favorites. The original list will stay unchanged.",
                uris.len()
            ))
            .buttons(["Cancel", "Import"])
            .cancel_button(0)
            .default_button(1)
            .build();
        if confirm.choose_future(Some(&win)).await == Ok(1)
            && let Some(state) = weak.upgrade()
        {
            Places(state).emit(Event::Drop(
                uris.iter().map(|u| gio::File::for_uri(u)).collect(),
                gio::File::for_uri("starred:///"),
                crate::view::DropAction::Copy,
            ));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_recovery_tracks_renamed_parent_and_utf8_file() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir_all(root.join("a/b"))?;
        let old = root.join("a/b/café.txt");
        fs::write(&old, "sample")?;
        let uri = gio::File::for_path(&old).uri().to_string();
        let members = BTreeSet::from([uri.clone()]);
        let (initial, _) = reconcile(members.clone(), Records::new(), root.to_owned());
        let stored = serde_json::to_vec(&initial)?;
        fs::rename(root.join("a"), root.join("renamed"))?;
        let (_, moves) = reconcile(members, serde_json::from_slice(&stored)?, root.to_owned());
        assert_eq!(
            moves,
            vec![(
                uri,
                gio::File::for_path(root.join("renamed/b/café.txt"))
                    .uri()
                    .to_string()
            )]
        );
        Ok(())
    }
    #[test]
    fn another_identity_and_ambiguous_hard_links_do_not_match() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let file = root.join("file");
        fs::write(&file, "fixture")?;
        let id = identity(&file).unwrap();
        fs::rename(&file, root.join("other"))?;
        fs::hard_link(root.join("other"), root.join("linked"))?;
        assert!(recover(vec![(file, id)], root).is_empty());
        Ok(())
    }
}
