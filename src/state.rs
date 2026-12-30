use gtk::{gio, glib, prelude::*};
use serde::{Deserialize, Serialize};
use std::{
    cell::{LazyCell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    rc::Rc,
};

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct FolderView {
    pub list: bool,
    pub zoom: i32,
    pub columns: Vec<String>,
    pub order: (String, bool),
}

// Secondary command-line invocations forward to the primary without loading
// its preferences, favorites or per-folder settings again.
pub type Config = Rc<LazyCell<RefCell<Settings>>>;

#[cfg(test)]
pub fn test_config() -> Config {
    Rc::new(LazyCell::new(RefCell::default))
}

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct SavedTab {
    pub uri: String,
    pub pinned: bool,
    pub query: String,
    pub contents: bool,
    pub kind: String,
    pub date: u32,
    pub age: u32,
    pub day: Option<(i32, i32, i32)>,
}

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct Workspace {
    pub panes: Vec<(Vec<SavedTab>, usize)>,
    pub right_active: bool,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub single: bool,
    pub hover: bool,
    pub thumbnails: bool,
    pub max_mib: u32,
    pub counts: bool,
    pub tree: bool,
    pub recursion: String,
    pub columns: Vec<String>,
    pub captions: Vec<String>,
    pub detailed_dates: bool,
    pub location_entry: bool,
    pub extra_buttons: bool,
    pub show_link: bool,
    pub extract_on_open: bool,
    pub folder_views: BTreeMap<String, FolderView>,
    pub default_contents: bool,
    pub date_field: u32,
    pub maximize: bool,
    pub permanent: bool,
    pub hidden: bool,
    pub list: bool,
    pub zoom: i32,
    pub sort: String,
    pub trash_order: (String, bool),
    pub recent_order: (String, bool),
    pub descending: bool,
    pub folders_first: bool,
    pub sidebar: bool,
    pub preview_pane: bool,
    pub width: i32,
    pub height: i32,
    pub stars: BTreeSet<String>,
    pub recover_copies: bool,
    pub workspaces: BTreeMap<String, Workspace>,
    pub searches: BTreeMap<String, SavedTab>,
    pub tags: BTreeMap<String, BTreeSet<String>>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            single: false,
            hover: true,
            thumbnails: true,
            max_mib: 16,
            counts: false,
            tree: false,
            recursion: "local".into(),
            columns: vec!["size".into(), "type".into(), "modified".into()],
            captions: vec!["none".into(), "size".into(), "modified".into()],
            detailed_dates: false,
            location_entry: false,
            extra_buttons: true,
            show_link: true,
            extract_on_open: true,
            folder_views: BTreeMap::new(),
            default_contents: false,
            date_field: 0,
            maximize: false,
            permanent: false,
            hidden: false,
            list: true,
            zoom: 80,
            sort: "name".into(),
            trash_order: ("deleted".into(), true),
            recent_order: ("recency".into(), true),
            descending: false,
            folders_first: true,
            sidebar: true,
            preview_pane: false,
            width: 1100,
            height: 720,
            stars: BTreeSet::new(),
            recover_copies: false,
            workspaces: BTreeMap::new(),
            searches: BTreeMap::new(),
            tags: BTreeMap::new(),
        }
    }
}
impl Settings {
    pub fn folder_view(&self, dir: &gio::File) -> FolderView {
        self.folder_views
            .get(dir.uri().as_str())
            .cloned()
            .unwrap_or_else(|| {
                let (key, descending) = self.order(dir);
                FolderView {
                    list: self.list,
                    zoom: self.zoom,
                    columns: self.columns.clone(),
                    order: (key.to_owned(), descending),
                }
            })
    }

    pub fn toggle_folder_view(&mut self, dir: &gio::File) {
        let uri = dir.uri();
        if dir.has_uri_scheme("file") && self.folder_views.remove(uri.as_str()).is_none() {
            self.folder_views.insert(uri.into(), self.folder_view(dir));
        }
    }

    pub fn change_view(&mut self, dir: &gio::File, edit: impl FnOnce(&mut FolderView)) {
        if let Some(view) = self.folder_views.get_mut(dir.uri().as_str()) {
            edit(view);
        } else {
            let mut view = self.folder_view(dir);
            edit(&mut view);
            self.list = view.list;
            self.zoom = view.zoom;
            self.columns = view.columns;
        }
    }

    pub fn move_views(&mut self, old: &gio::File, new: &gio::File) -> bool {
        if !old.has_uri_scheme("file") {
            return false;
        }
        let mut moves = Vec::new();
        self.folder_views.retain(|uri, view| {
            if let Some(dest) = relocated(&gio::File::for_uri(uri), old, new) {
                moves.push((dest.uri().to_string(), view.clone()));
                false
            } else {
                true
            }
        });
        let changed = !moves.is_empty();
        if new.has_uri_scheme("file") {
            self.folder_views.extend(moves);
        }
        changed
    }

    pub fn order(&self, dir: &gio::File) -> (&str, bool) {
        if let Some(view) = self.folder_views.get(dir.uri().as_str()) {
            (&view.order.0, view.order.1)
        } else if dir.has_uri_scheme("trash") {
            (&self.trash_order.0, self.trash_order.1)
        } else if dir.has_uri_scheme("recent") {
            (&self.recent_order.0, self.recent_order.1)
        } else {
            (&self.sort, self.descending)
        }
    }
    pub fn sort_by(&mut self, dir: &gio::File, action: &str) {
        let (key, reverse) = self.order(dir);
        let order = if action == "descending" {
            (key.to_owned(), !reverse)
        } else {
            (action.trim_start_matches("sort-").to_owned(), false)
        };
        if let Some(view) = self.folder_views.get_mut(dir.uri().as_str()) {
            view.order = order;
        } else if dir.has_uri_scheme("trash") {
            self.trash_order = order
        } else if dir.has_uri_scheme("recent") {
            self.recent_order = order
        } else {
            (self.sort, self.descending) = order
        }
    }
    fn path() -> PathBuf {
        glib::user_config_dir().join("harbor/settings.json")
    }
    pub fn load() -> Self {
        let mut s: Self = fs::read(Self::path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        s.date_field = s.date_field.min(2);
        s.zoom = s.zoom.clamp(48, 160);
        for view in s.folder_views.values_mut() {
            view.zoom = view.zoom.clamp(48, 160);
        }
        s
    }
    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path();
        fs::create_dir_all(path.parent().unwrap())?;
        // Saved search terms and locations are private to this account.
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        serde_json::to_writer_pretty(&mut tmp, self)?;
        tmp.persist(path)?;
        Ok(())
    }
}

pub struct History<T> {
    pub current: T,
    pub back: Vec<T>,
    pub forward: Vec<T>,
}
impl<T: PartialEq> History<T> {
    pub fn new(current: T) -> Self {
        Self {
            current,
            back: vec![],
            forward: vec![],
        }
    }
    pub fn go(&mut self, next: T) {
        if next != self.current {
            self.back.push(std::mem::replace(&mut self.current, next));
            self.forward.clear();
        }
    }
    pub fn step(&mut self, forward: bool) -> bool {
        let (from, to) = if forward {
            (&mut self.forward, &mut self.back)
        } else {
            (&mut self.back, &mut self.forward)
        };
        let Some(next) = from.pop() else { return false };
        to.push(std::mem::replace(&mut self.current, next));
        true
    }
}
pub fn home() -> gio::File {
    gio::File::for_path(glib::home_dir())
}
// Asking for a GVfs path can synchronously contact the mount daemon.
pub fn local_path(file: &gio::File) -> Option<std::path::PathBuf> {
    file.has_uri_scheme("file").then(|| file.path()).flatten()
}

pub fn name(file: &gio::File) -> String {
    if file.equal(&home()) {
        return "Home".into();
    }
    match file.uri().as_str() {
        "file:///" => "File System".into(),
        "starred:///" => "Favorites".into(),
        "recent:///" => "Recent".into(),
        "trash:///" => "Trash".into(),
        "network:///" => "Network".into(),
        _ => file
            .basename()
            .filter(|b| b.as_os_str() != "/")
            .map(|b| b.to_string_lossy().into_owned())
            .unwrap_or_else(|| file.parse_name().to_string()),
    }
}
pub fn resolve(dir: &gio::File, text: &str) -> gio::File {
    if text == "~" {
        home()
    } else if let Some(rel) = text.strip_prefix("~/") {
        home().resolve_relative_path(rel)
    } else if text.starts_with('/') || glib::uri_parse_scheme(text).is_some() {
        gio::File::for_commandline_arg(text)
    } else {
        dir.resolve_relative_path(text)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_branch() {
        let mut h = History::new(1);
        h.go(2);
        h.go(2);
        h.go(3);
        assert!(h.step(false));
        assert_eq!(h.current, 2);
        assert!(h.step(true));
        h.step(false);
        h.go(4);
        assert!(!h.step(true));
        assert!(h.step(false));
        assert_eq!(h.current, 2);
    }
    #[test]
    fn new_profiles_use_list_view_and_saved_grid_choices_survive() {
        let fresh: Settings = serde_json::from_str("{}").unwrap();
        assert!(fresh.list);
        let saved: Settings = serde_json::from_str(r#"{"list":false}"#).unwrap();
        assert!(!saved.list);
    }

    #[test]
    fn folder_settings_follow_renames_and_reset_to_shared_defaults() {
        let mut prefs = Settings::default();
        let folder = gio::File::for_path("/tmp/album/selected");
        let other = gio::File::for_path("/tmp/album/other");
        prefs.toggle_folder_view(&folder);
        prefs.change_view(&folder, |v| {
            v.list = false;
            v.zoom = 144;
            v.columns.clear();
        });
        prefs.sort_by(&folder, "sort-size");
        prefs.sort_by(&folder, "descending");
        assert_eq!(prefs.order(&other), ("name", false));
        assert!(prefs.folder_view(&other).list);
        assert!(!prefs.folder_view(&folder).list);
        let mut loaded: Settings =
            serde_json::from_slice(&serde_json::to_vec(&prefs).unwrap()).unwrap();
        let target = gio::File::for_path("/tmp/photos");
        assert!(loaded.move_views(&folder.parent().unwrap(), &target));
        let moved = target.child("selected");
        assert_eq!(loaded.order(&moved), ("size", true));
        assert_eq!(loaded.folder_view(&moved), prefs.folder_view(&folder));
        loaded.toggle_folder_view(&moved);
        assert_eq!(loaded.folder_view(&moved), prefs.folder_view(&other));
        loaded.toggle_folder_view(&gio::Vfs::local().file_for_uri("sftp://example.invalid/a"));
        assert!(loaded.folder_views.is_empty());
    }
    #[test]
    fn locations() {
        let dir = gio::File::for_path("/tmp/one");
        assert_eq!(
            resolve(&dir, "../two").path().unwrap(),
            PathBuf::from("/tmp/two")
        );
        assert!(resolve(&dir, "~/Downloads").equal(&home().child("Downloads")));
        assert_eq!(name(&resolve(&dir, "~")), "Home");
        assert_eq!(resolve(&dir, "trash:///").uri(), "trash:///");
    }
}

/// Resolve a location entry as far as the shared prefix of its children permits.
/// Runs on GIO's worker pool, never on the UI thread.
pub fn complete(dir: &gio::File, text: &str, hidden: bool) -> Option<String> {
    let (parent, partial) = text
        .rsplit_once('/')
        .map_or((String::new(), text), |(a, b)| (format!("{a}/"), b));
    let path = if parent.is_empty() {
        dir.path()?
    } else {
        resolve(dir, &parent).path()?
    };
    let mut matches = fs::read_dir(path).ok()?.flatten().filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        if !name.starts_with(partial)
            || (!hidden && name.starts_with('.') && !partial.starts_with('.'))
        {
            return None;
        }
        Some((name, entry))
    });
    let (mut value, first) = matches.next()?;
    let mut unique = true;
    for (other, _) in matches {
        unique = false;
        while !other.starts_with(&value) {
            value.pop()?;
        }
        if value == partial {
            return None;
        }
    }
    if unique && first.path().is_dir() {
        value.push('/');
    }
    Some(format!("{parent}{value}"))
}

#[cfg(test)]
mod completion_tests {
    use super::*;
    #[test]
    fn tab_completion() -> anyhow::Result<()> {
        let d = tempfile::tempdir()?;
        for name in ["notes", "notebooks", "nørth", ".hidden"] {
            fs::create_dir(d.path().join(name))?;
        }
        let f = gio::File::for_path(d.path());
        assert_eq!(complete(&f, "no", false).as_deref(), Some("note"));
        assert_eq!(complete(&f, "nø", false).as_deref(), Some("nørth/"));
        assert_eq!(complete(&f, ".h", false).as_deref(), Some(".hidden/"));
        Ok(())
    }
}

/// Resolve a renamed item or descendant without matching similarly named siblings.
pub fn relocated(file: &gio::File, old: &gio::File, new: &gio::File) -> Option<gio::File> {
    if file.equal(old) {
        Some(new.clone())
    } else {
        old.relative_path(file)
            .map(|p| new.resolve_relative_path(p))
    }
}

#[cfg(test)]
mod move_tests {
    use super::*;
    #[test]
    fn move_descendants() {
        let a = gio::File::for_path("/tmp/notes");
        let b = gio::File::for_path("/tmp/archive");
        assert!(
            relocated(&a.child("x.txt"), &a, &b)
                .unwrap()
                .equal(&b.child("x.txt"))
        );
        assert!(relocated(&gio::File::for_path("/tmp/notes-copy"), &a, &b).is_none());
    }
}

#[test]
fn special_views_preserve_explicit_order() {
    let mut s = Settings::default();
    let vfs = gio::Vfs::local();
    let trash = vfs.file_for_uri("trash:///");
    let recent = vfs.file_for_uri("recent:///");
    assert_eq!(s.order(&trash), ("deleted", true));
    s.sort_by(&trash, "sort-name");
    s.sort_by(&trash, "descending");
    assert_eq!(s.order(&trash), ("name", true));
    assert_eq!(s.order(&recent), ("recency", true));
    assert_eq!(s.order(&home()), ("name", false));
}
