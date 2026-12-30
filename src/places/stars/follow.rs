//! Opt-in, one-way updates. Keep the source list separate so unfollowing or
//! removing a GNOME star can never remove a star added directly in Harbor.
use super::{Event, Places, Tracker, alert};
use gtk::{gio, glib, prelude::*};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    // The local path can change before GNOME catches up with a rename.
    uri: String,
    hidden: bool,
}

type Cache = BTreeMap<String, Entry>;

fn merge(old: &Cache, incoming: BTreeSet<String>) -> Cache {
    let moved: BTreeSet<_> = old.values().filter(|e| e.hidden).map(|e| &e.uri).collect();
    incoming
        .into_iter()
        .map(|uri| {
            let entry = old.get(&uri).cloned().unwrap_or_else(|| Entry {
                hidden: moved.contains(&uri),
                uri: uri.clone(),
            });
            (uri, entry)
        })
        .collect()
}

fn cache_path() -> PathBuf {
    glib::user_config_dir().join("harbor/gnome-stars.json")
}

fn save(path: &Path, cache: &Cache) -> anyhow::Result<()> {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, cache)?;
    tmp.persist(path)?;
    Ok(())
}

#[derive(Default)]
pub(super) struct Follow {
    cache: RefCell<Option<Cache>>,
    generation: Cell<u64>,
}

impl Follow {
    pub(super) fn combined(&self, native: &BTreeSet<String>) -> BTreeSet<String> {
        let mut stars = native.clone();
        if let Some(cache) = self.cache.borrow().as_ref() {
            stars.extend(
                cache
                    .values()
                    .filter(|entry| !entry.hidden)
                    .map(|e| e.uri.clone()),
            );
        }
        stars
    }
}

impl Tracker {
    pub(super) fn resume_following(self: &Rc<Self>) {
        if let Ok(bytes) = fs::read(cache_path())
            && let Ok(cache) = serde_json::from_slice(&bytes)
        {
            self.follow.cache.replace(Some(cache));
            self.poll(None);
        }
    }

    fn changed(self: &Rc<Self>) {
        // A rename or local toggle can arrive while Settings is borrowed.
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(tracker) = weak.upgrade() {
                let windows = tracker.windows.borrow().clone();
                for window in windows.into_iter().filter_map(|s| s.upgrade()) {
                    Places(window).emit(Event::StarsChanged);
                }
            }
        });
    }

    fn replace_cache(self: &Rc<Self>, cache: Cache) -> anyhow::Result<()> {
        if self.follow.cache.borrow().as_ref() != Some(&cache) {
            save(&cache_path(), &cache)?;
            self.follow.cache.replace(Some(cache));
            self.changed();
        }
        Ok(())
    }

    fn poll(self: &Rc<Self>, mut previous: Option<Stamp>) {
        let weak = Rc::downgrade(self);
        let generation = self.follow.generation.get();
        glib::spawn_future_local(async move {
            loop {
                // Check both the database and WAL. Checkpoints may replace or
                // remove either file, so a monitor on meta.db alone misses edits.
                if !weak
                    .upgrade()
                    .is_some_and(|t| t.follow.generation.get() == generation)
                {
                    return;
                }
                let result = gio::spawn_blocking(move || snapshot(previous)).await;
                let delay = {
                    let Some(tracker) = weak.upgrade() else {
                        return;
                    };
                    if tracker.follow.generation.get() != generation {
                        return;
                    }
                    match result {
                        Ok(Ok(Some((stamp, incoming)))) => {
                            let next =
                                merge(tracker.follow.cache.borrow().as_ref().unwrap(), incoming);
                            if tracker.replace_cache(next).is_ok() {
                                previous = Some(stamp);
                                2
                            } else {
                                15
                            }
                        }
                        Ok(Ok(None)) => 2,
                        // A missing database, busy writer or unsupported schema
                        // must never clear the last good list.
                        _ => 15,
                    }
                };
                glib::timeout_future(Duration::from_secs(delay)).await;
            }
        });
    }
}

impl Places {
    pub fn starred(&self, native: &BTreeSet<String>) -> BTreeSet<String> {
        self.0.stars.follow.combined(native)
    }

    pub fn set_starred(&self, native: &mut BTreeSet<String>, files: &[gio::File], enabled: bool) {
        let uris: BTreeSet<_> = files.iter().map(|file| file.uri().to_string()).collect();
        if enabled {
            native.extend(uris);
        } else {
            self.edit_followed(|e| {
                if uris.contains(&e.uri) {
                    e.hidden = true;
                }
            });
            native.retain(|uri| !uris.contains(uri));
        }
    }

    pub(in crate::places) fn relocate_stars(&self, old: &gio::File, new: &gio::File) {
        self.edit_followed(|entry| {
            if let Some(target) = crate::state::relocated(&gio::File::for_uri(&entry.uri), old, new)
            {
                entry.uri = target.uri().to_string();
            }
        });
    }

    fn edit_followed(&self, change: impl FnMut(&mut Entry)) {
        let tracker = &self.0.stars;
        let Some(mut cache) = tracker.follow.cache.borrow().clone() else {
            return;
        };
        cache.values_mut().for_each(change);
        if let Err(e) = tracker.replace_cache(cache)
            && let Some(win) = self.0.window.upgrade()
        {
            alert(&win, e.to_string());
        }
    }

    pub(in crate::places) fn following_stars(&self) -> bool {
        self.0.stars.follow.cache.borrow().is_some()
    }

    pub(in crate::places) fn toggle_follow(&self) {
        let Some(win) = self.0.window.upgrade() else {
            return;
        };
        let tracker = self.0.stars.clone();
        let generation = tracker.follow.generation.get();
        let stop = self.following_stars();
        let confirm = if stop {
            gtk::AlertDialog::builder()
                .message("Stop following GNOME favorites?")
                .detail("Remove the local copy of GNOME favorites and reset hidden items. Favorites added or imported here will stay.")
                .buttons(["Cancel", "Stop Following"])
        } else {
            gtk::AlertDialog::builder()
                .message("Follow GNOME favorites?")
                .detail("Keep Favorites up to date with GNOME Files. Removing a favorite here hides it locally and leaves the original list unchanged.")
                .buttons(["Cancel", "Follow"])
        }.cancel_button(0).default_button(1).build();
        glib::spawn_future_local(async move {
            if confirm.choose_future(Some(&win)).await != Ok(1)
                || generation != tracker.follow.generation.get()
            {
                return;
            }
            if stop {
                if let Err(e) = fs::remove_file(cache_path())
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    alert(&win, e.to_string());
                    return;
                }
                tracker.follow.generation.set(generation + 1);
                tracker.follow.cache.take();
                tracker.changed();
                return;
            }
            let result = gio::spawn_blocking(|| snapshot(None)).await;
            if generation != tracker.follow.generation.get() {
                return;
            }
            match result {
                Ok(Ok(Some((stamp, incoming)))) => {
                    if let Err(e) = tracker.replace_cache(merge(&Cache::new(), incoming)) {
                        alert(&win, e.to_string());
                        return;
                    }
                    tracker.follow.generation.set(generation + 1);
                    tracker.poll(Some(stamp));
                }
                Ok(Err(e)) => alert(&win, e.to_string()),
                _ => alert(&win, "Unable to read favorites."),
            }
        });
    }
}

const STAR: &str = "https://gitlab.gnome.org/GNOME/nautilus#starred";
const TAG: &str = "http://tracker.api.gnome.org/ontology/v3/nao#hasTag";

type FileStamp = (u64, u64, SystemTime);
type Stamp = (FileStamp, Option<FileStamp>);

fn stamp(source: &Path) -> anyhow::Result<Stamp> {
    let info = |name| -> std::io::Result<FileStamp> {
        let meta = fs::symlink_metadata(source.join(name))?;
        if !meta.is_file() {
            return Err(std::io::Error::other("Expected a regular database file."));
        }
        Ok((meta.ino(), meta.len(), meta.modified()?))
    };
    let db = info("meta.db")
        .map_err(|e| anyhow::anyhow!("Could not find a GNOME Files star database: {e}"))?;
    let wal = match info("meta.db-wal") {
        Ok(info) => Some(info),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    Ok((db, wal))
}

pub(super) fn read_stars() -> anyhow::Result<BTreeSet<String>> {
    Ok(snapshot(None)?.unwrap().1)
}

// TinySPARQL can create locks and sidecar files even for read queries.
// Only ever open a disposable copy, including uncheckpointed changes.
fn snapshot(previous: Option<Stamp>) -> anyhow::Result<Option<(Stamp, BTreeSet<String>)>> {
    let source = glib::user_data_dir().join("nautilus/tags");
    let before = stamp(&source)?;
    if Some(before) == previous {
        return Ok(None);
    }
    let copy = tempfile::tempdir()?;
    for name in ["meta.db", "meta.db-wal"] {
        if name == "meta.db" || before.1.is_some() {
            fs::copy(source.join(name), copy.path().join(name))?;
        }
    }
    anyhow::ensure!(
        before == stamp(&source)?,
        "GNOME favorites changed during import. Please try again."
    );
    // The property row lets us tell a valid, empty list from an unknown database.
    let query = format!(
        r#"SELECT DISTINCT ?uri ?value WHERE {{
        {{ ?uri a rdf:Property . FILTER (?uri IN (<{STAR}>, <{TAG}>)) }}
        UNION
        {{ ?uri ?predicate ?value . FILTER (?predicate IN (<{STAR}>, <{TAG}>)) }}
    }}"#
    );
    let output = std::process::Command::new("tinysparql")
        .args(["query", "--database"])
        .arg(copy.path())
        .args(["--query", &query])
        .env("LC_ALL", "C.UTF-8")
        .output()
        .map_err(|e| anyhow::anyhow!("Could not run tinysparql: {e}"))?;
    anyhow::ensure!(
        output.status.success(),
        "Could not read the GNOME favorites database."
    );
    Ok(Some((before, parse(std::str::from_utf8(&output.stdout)?)?)))
}

fn parse(output: &str) -> anyhow::Result<BTreeSet<String>> {
    let mut recognized = false;
    let mut stars = BTreeSet::new();
    for (uri, value) in output.lines().filter_map(|s| s.trim().rsplit_once(", ")) {
        if matches!(uri, STAR | TAG) {
            recognized = true;
        } else if uri.starts_with("file:///")
            && (value.ends_with("#predefined-tag-favorite") || matches!(value, "true" | "1"))
        {
            stars.insert(uri.to_string());
        }
    }
    anyhow::ensure!(recognized, "Unrecognized GNOME favorites database.");
    Ok(stars)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn supported_schemas_and_unknown_or_empty_databases() {
        let modern =
            format!("{STAR}, (null)\n  file:///a, true\n  file:///b, false\n  smb://c, true");
        assert_eq!(parse(&modern).unwrap(), set(&["file:///a"]));
        let legacy = format!(
            "{TAG}, (null)\n  file:///a,%20b, http://tracker.api.gnome.org/ontology/v3/nao#predefined-tag-favorite\n  file:///c, http://example.com/other"
        );
        assert_eq!(parse(&legacy).unwrap(), set(&["file:///a,%20b"]));
        assert!(
            parse(&format!("Results:\n  {STAR}, (null)"))
                .unwrap()
                .is_empty()
        );
        assert!(parse("Results:\n  unknown, true").is_err());
        assert!(parse("").is_err());
    }

    #[test]
    fn local_stars_survive_unfollow_and_source_deletions() {
        let native = set(&["file:///a", "file:///b"]);
        let follow = Follow::default();
        follow
            .cache
            .replace(Some(merge(&Cache::new(), set(&["file:///b", "file:///c"]))));
        assert_eq!(
            follow.combined(&native),
            set(&["file:///a", "file:///b", "file:///c"])
        );
        let next = merge(follow.cache.borrow().as_ref().unwrap(), set(&[]));
        follow.cache.replace(Some(next));
        assert_eq!(follow.combined(&native), native);
        follow.cache.take();
        assert_eq!(follow.combined(&native), native);
    }

    #[test]
    fn hidden_renames_survive_restart_and_source_rename() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("harbor/cache");
        let mut old = merge(&Cache::new(), set(&["file:///a"]));
        let entry = old.get_mut("file:///a").unwrap();
        entry.uri = "file:///moved".to_string();
        entry.hidden = true;
        save(&path, &old)?;
        let stored = serde_json::from_slice(&fs::read(path)?)?;
        let next = merge(&stored, set(&["file:///a", "file:///b"]));
        assert_eq!(next["file:///a"], old["file:///a"]);
        let caught_up = merge(&next, set(&["file:///moved"]));
        assert!(caught_up["file:///moved"].hidden);
        let removed = merge(&caught_up, set(&[]));
        let added_again = merge(&removed, set(&["file:///moved"]));
        assert!(!added_again["file:///moved"].hidden);
        Ok(())
    }

    #[test]
    fn checks_include_uncheckpointed_and_removed_wals() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path();
        fs::write(path.join("meta.db"), "base")?;
        let before = stamp(path)?;
        fs::write(path.join("meta.db-wal"), "edit")?;
        assert_ne!(stamp(path)?, before);
        fs::remove_file(path.join("meta.db-wal"))?;
        assert_eq!(stamp(path)?, before);
        Ok(())
    }
}
