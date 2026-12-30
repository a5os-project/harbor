//! Virtualized GIO directory and search results. All widget work runs on the GTK context.
mod content;
mod cut;
pub(crate) use content::{matches as text_matches, office_document, office_preview};
pub(crate) use cut::mark_cut;
mod drop;
mod empty;
#[cfg(test)]
mod motion;
mod thumbnails;
use adw::prelude::AnimationExt;
pub use drop::{DropAction, dispatch_drop, drop_actions, resolve_drop};
use gtk::{gdk, gio, glib, pango, prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::{HashSet, VecDeque},
    rc::Rc,
    time::{Duration, Instant},
};

const ATTRS: &str = "standard::name,standard::display-name,standard::is-hidden,standard::is-backup,standard::type,standard::is-symlink,standard::size,standard::content-type,standard::icon,standard::target-uri,trash::orig-path,trash::deletion-date,recent::modified,time::modified,time::created,time::access,metadata::custom-icon,unix::mode,owner::user,owner::group,thumbnail::path,thumbnail::is-valid";
const PRIORITY: glib::Priority = glib::Priority::DEFAULT;
// Fill a viewport promptly. Coalesce later reads so GTK needn't re-sort and
// rebind the visible rows after every chunk.
const FIRST_BATCH: i32 = 64;
const UPDATE_INTERVAL: Duration = Duration::from_millis(140);

pub enum Event {
    Listed(gio::File),
    NeedsMount(gio::File),
    Moved(gio::File, gio::File),
    Open(gio::File),
    OpenSelection,
    Hover(gio::File),
    Sort(String),
    Tab(gio::File),
    Context(gtk::Widget, f64, f64),
    Changed(usize),
    Drop(Vec<gio::File>, gio::File, DropAction),
}

fn matches_name(info: &gio::FileInfo, terms: &[&str]) -> bool {
    if terms.is_empty() {
        return true;
    }
    let name = info.display_name().to_lowercase();
    terms.iter().all(|term| name.contains(term))
}

fn matches_kind(kind: &str, mime: &str, folder: bool) -> bool {
    if kind == "folder" || folder {
        return kind == "any" || (kind == "folder" && folder);
    }
    match kind {
        "image" => mime.starts_with("image/"),
        "video" => mime.starts_with("video/"),
        "audio" => mime.starts_with("audio/"),
        "document" => {
            mime.starts_with("text/")
                || mime.starts_with("application/vnd.oasis.opendocument.")
                || mime.starts_with("application/vnd.openxmlformats-officedocument.")
                || mime.starts_with("application/vnd.ms-")
                || matches!(
                    mime,
                    "application/pdf"
                        | "application/rtf"
                        | "application/msword"
                        | "application/epub+zip"
                )
        }
        "archive" => {
            mime.ends_with("-compressed-tar")
                || matches!(
                    mime,
                    "application/zip"
                        | "application/gzip"
                        | "application/x-gzip"
                        | "application/x-tar"
                        | "application/x-compressed-tar"
                        | "application/x-rar"
                        | "application/vnd.rar"
                        | "application/x-7z-compressed"
                        | "application/x-bzip"
                        | "application/x-xz"
                        | "application/zstd"
                        | "application/x-archive"
                )
        }
        mime_type if mime_type.contains('/') => gio::content_type_equals(mime, mime_type),
        _ => true,
    }
}

// '*' can consume any number of characters. '?' consumes one Unicode scalar.
fn wildcard(pattern: &[char], text: &str) -> bool {
    let chars: Vec<_> = text.chars().collect();
    let (mut i, mut j) = (0, 0);
    let mut star = None;
    while j < chars.len() {
        match pattern.get(i) {
            Some('*') => {
                i += 1;
                star = Some((i, j));
            }
            Some(ch) if *ch == '?' || *ch == chars[j] => {
                i += 1;
                j += 1;
            }
            _ => match star {
                Some((resume, from)) => {
                    i = resume;
                    j = from + 1;
                    star = Some((i, j));
                }
                None => return false,
            },
        }
    }
    pattern[i..].iter().all(|c| *c == '*')
}

pub const COLUMNS: &[(&str, &str, i32)] = &[
    // The name column expands into the remaining width and all are resizable.
    ("name", "Name", 158),
    ("size", "Size", 96),
    ("type", "Type", 142),
    ("modified", "Modified", 130),
    ("created", "Created", 185),
    ("accessed", "Accessed", 185),
    ("owner", "Owner", 120),
    ("group", "Group", 120),
    ("permissions", "Permissions", 140),
    ("location", "Location", 240),
    ("mime", "MIME Type", 190),
    ("recency", "Recency", 185),
    ("deleted", "Deleted", 185),
];

#[derive(Clone, PartialEq)]
struct Options {
    columns: Vec<String>,
    captions: Vec<String>,
    detailed_dates: bool,
    thumbnails: bool,
    max_mib: u32,
    counts: bool,
    tree: bool,
    recursion: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            captions: vec![],
            detailed_dates: true,
            columns: vec!["size".into(), "type".into(), "modified".into()],
            thumbnails: true,
            max_mib: 16,
            counts: false,
            tree: false,
            recursion: "local".into(),
        }
    }
}

impl Options {
    fn recurse(&self, local: bool) -> bool {
        self.recursion == "all" || (self.recursion == "local" && local)
    }

    fn preview(&self, bytes: u64) -> bool {
        self.thumbnails && (self.max_mib == 0 || bytes <= u64::from(self.max_mib) * 1_048_576)
    }
}

// Search compares lowercase strings, but Pango expects byte offsets into
// the original filename. A lowercase mapping can change the UTF-8 length.
fn match_attributes(name: &str, query: &str) -> pango::AttrList {
    let lower = name.to_lowercase();
    let mut offsets = Vec::with_capacity(lower.len() + 1);
    for (index, ch) in name.char_indices() {
        for folded in ch.to_lowercase() {
            offsets.extend(std::iter::repeat_n(index as u32, folded.len_utf8()));
        }
    }
    offsets.push(name.len() as u32);
    let attrs = pango::AttrList::new();
    for term in query.split_whitespace() {
        for (start, _) in lower.match_indices(term) {
            let mut weight = pango::AttrInt::new_weight(pango::Weight::Bold);
            weight.set_start_index(offsets[start]);
            let mut end = start + term.len();
            while end < lower.len() && offsets[end] == offsets[end - 1] {
                end += 1;
            }
            weight.set_end_index(offsets[end]);
            attrs.change(weight);
        }
    }
    attrs
}

fn format_date(timestamp: i64, detailed: bool) -> String {
    if timestamp == 0 {
        return "—".into();
    }
    let Ok(date) = glib::DateTime::from_unix_local(timestamp) else {
        return "—".into();
    };
    let mut format = "%e %b %Y  %H:%M";
    if !detailed && let Ok(today) = glib::DateTime::now_local() {
        let same = |other: &glib::DateTime| {
            date.year() == other.year() && date.day_of_year() == other.day_of_year()
        };
        if same(&today) {
            return "Today".into();
        }
        if today.add_days(-1).is_ok_and(|d| same(&d)) {
            return "Yesterday".into();
        }
        format = if date.year() == today.year() {
            "%e %b"
        } else {
            "%e %b %Y"
        };
    }
    date.format(format)
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|_| "—".into())
}

fn permissions(mode: u32) -> String {
    let mut result = String::new();
    for shift in [6, 3, 0] {
        let bits = mode >> shift;
        result.push(if bits & 4 != 0 { 'r' } else { '-' });
        result.push(if bits & 2 != 0 { 'w' } else { '-' });
        result.push(
            match (
                bits & 1 != 0,
                mode & (1 << (9 + shift / 3)) != 0,
                shift == 0,
            ) {
                (true, true, true) => 't',
                (false, true, true) => 'T',
                (true, true, false) => 's',
                (false, true, false) => 'S',
                (true, false, _) => 'x',
                (false, false, _) => '-',
            },
        );
    }
    result
}

// Only count visible local directory cells. Stop reading when GTK recycles the cell.
fn folder_count(file: gio::File, label: &gtk::Label, hidden: bool) {
    let weak = label.downgrade();
    glib::spawn_future_local(async move {
        if weak.upgrade().is_none() {
            return;
        }
        let Ok(iter) = file
            .enumerate_children_future(
                "standard::name,standard::is-hidden,standard::is-backup",
                gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                glib::Priority::LOW,
            )
            .await
        else {
            return;
        };
        let mut count = 0usize;
        while weak.upgrade().is_some() {
            let Ok(entries) = iter.next_files_future(256, glib::Priority::LOW).await else {
                return;
            };
            if entries.is_empty() {
                if let Some(label) = weak.upgrade() {
                    let text = if count == 1 {
                        "1 item".into()
                    } else {
                        format!("{count} items")
                    };
                    label.set_text(&text);
                    label.set_tooltip_text(Some(&text));
                }
                return;
            }
            count += entries
                .iter()
                .filter(|info| {
                    hidden
                        || !(info.boolean("standard::is-hidden")
                            || info.boolean("standard::is-backup"))
                })
                .count();
        }
    });
}

struct Entry {
    extensions: std::cell::OnceCell<Rc<crate::extensions::Info>>,
    file: gio::File,
    name: String,
    key: glib::FilenameCollationKey,
    folder: bool,
    kind: std::cell::OnceCell<glib::GString>,
    info: gio::FileInfo,
    modified: i64,
    size: Option<u64>,
    location: Option<String>,
}

impl Entry {
    fn new(source: gio::File, info: gio::FileInfo, show_location: bool) -> Self {
        let file = if source.has_uri_scheme("recent") || source.has_uri_scheme("starred") {
            info.attribute_string("standard::target-uri")
                .map(|uri| gio::File::for_uri(&uri))
                .unwrap_or(source)
        } else {
            source
        };
        let name = info.display_name().to_string();
        let modified = info.attribute_uint64("time::modified") as i64;
        let location = if file.has_uri_scheme("trash") {
            crate::file_info::path(&info, "trash::orig-path")
                .and_then(|path| path.parent().map(|p| p.to_string_lossy().into_owned()))
        } else if show_location {
            file.parent().map(|p| p.parse_name().to_string())
        } else {
            None
        };
        Self {
            extensions: Default::default(),
            key: glib::FilenameCollationKey::from(name.to_lowercase()),
            folder: info.file_type() == gio::FileType::Directory,
            file,
            name,
            kind: Default::default(),
            size: crate::file_info::size(&info),
            info,
            modified,
            location,
        }
    }

    fn kind(&self) -> &str {
        self.kind.get_or_init(|| {
            self.info
                .content_type()
                .map(|mime| gio::content_type_get_description(&mime))
                .unwrap_or_default()
        })
    }

    fn timestamp(&self, key: &str) -> i64 {
        match key {
            "created" => self.info.attribute_uint64("time::created") as i64,
            // GVfs uses signed seconds here, unlike the time::* attributes.
            "recency" => match self.info.attribute_type("recent::modified") {
                gio::FileAttributeType::Int64 => self.info.attribute_int64("recent::modified"),
                _ => 0,
            },
            "deleted" => self
                .info
                .has_attribute("trash::deletion-date")
                .then(|| self.info.deletion_date())
                .flatten()
                .map(|d| d.to_unix())
                .unwrap_or_default(),
            "accessed" => self.info.attribute_uint64("time::access") as i64,
            _ => self.modified,
        }
    }

    fn extensions(&self) -> &Rc<crate::extensions::Info> {
        self.extensions.get_or_init(Default::default)
    }

    fn property(&self, key: &str) -> String {
        match key {
            "owner" => self
                .info
                .attribute_string("owner::user")
                .map(|s| s.to_string()),
            "group" => self
                .info
                .attribute_string("owner::group")
                .map(|s| s.to_string()),
            "mime" => self.info.content_type().map(|s| s.to_string()),
            "location" => self
                .location
                .clone()
                .or_else(|| self.file.parent().map(|f| f.parse_name().to_string())),
            "permissions" if self.info.has_attribute("unix::mode") => {
                Some(permissions(self.info.attribute_uint32("unix::mode")))
            }
            _ if key.starts_with("extension:") => self.extensions().attribute(&self.file, key),
            _ => None,
        }
        .unwrap_or_else(|| "—".into())
    }

    fn image(&self, size: i32, options: &Options) -> gtk::Image {
        let icon = gtk::Image::new();
        icon.set_pixel_size(size);
        icon.set_size_request(size, size);
        if let Some(gicon) = crate::places::file_icon(&self.file, &self.info) {
            icon.set_from_gicon(&gicon);
        } else {
            icon.set_icon_name(Some(if self.folder {
                "folder"
            } else {
                "text-x-generic"
            }));
        }
        let custom = self
            .info
            .attribute_string("metadata::custom-icon")
            .filter(|uri| uri.starts_with("file:///"))
            .map(|uri| gio::File::for_uri(&uri));
        if let Some(file) = custom {
            thumbnails::load(&icon, file, size, thumbnails::Frame::Icon);
            return icon;
        }
        if !options.preview(self.size.unwrap_or_default()) {
            return icon;
        }
        let cached = crate::file_info::path(&self.info, "thumbnail::path")
            .filter(|_| self.info.boolean("thumbnail::is-valid"))
            .map(gio::File::for_path);
        let source = cached.or_else(|| {
            let mime = self.info.content_type()?;
            (self.file.is_native()
                && self.info.file_type() == gio::FileType::Regular
                && matches!(
                    mime.as_str(),
                    "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                ))
            .then(|| self.file.clone())
        });
        if let Some(file) = source {
            let mime = self.info.content_type().unwrap_or_default();
            thumbnails::load(&icon, file, size, thumbnails::Frame::for_mime(&mime));
        } else if self.file.is_native()
            && self.info.file_type() == gio::FileType::Regular
            && !self.info.boolean("standard::is-symlink")
            && self.modified > 0
            && let Some(mime) = self.info.content_type()
            && (mime.starts_with("video/")
                || mime.starts_with("audio/")
                || mime.starts_with("image/")
                || mime.starts_with("font/")
                || mime.starts_with("application/"))
        {
            thumbnails::enqueue(&icon, &self.file, size, &mime, self.modified);
        }
        icon
    }

    fn detail_text(&self, key: &str, detailed: bool) -> String {
        match key {
            "modified" | "created" | "accessed" | "recency" | "deleted" => {
                format_date(self.timestamp(key), detailed)
            }
            "size" => match self.size {
                Some(bytes) if !self.folder => glib::format_size(bytes).to_string(),
                _ => "—".into(),
            },
            "type" => self.kind().to_owned(),
            _ => self.property(key),
        }
    }

    fn detail(&self, key: &str, options: &Options, hidden: bool, label: &gtk::Label) {
        let text = self.detail_text(key, options.detailed_dates);
        label.set_text(&text);
        if key.starts_with("extension:") {
            self.extensions().label(&self.file, key, label);
        } else if key == "size" && options.counts && self.folder && self.file.is_native() {
            folder_count(self.file.clone(), label, hidden);
        } else {
            label.set_tooltip_text(Some(&text));
        }
    }

    fn tile(
        &self,
        list: bool,
        zoom: i32,
        options: &Options,
        hidden: bool,
        query: &str,
    ) -> gtk::Box {
        let size = if list {
            (zoom * 2 / 5).clamp(20, 64)
        } else {
            // Leave an inset inside the zoom slot for the filename and focus ring.
            zoom * 9 / 10
        };
        let row = gtk::Box::new(
            if list {
                gtk::Orientation::Horizontal
            } else {
                gtk::Orientation::Vertical
            },
            if list { 12 } else { 9 },
        );
        row.set_margin_top(if list { 0 } else { 4 });
        row.set_margin_bottom(if list { 0 } else { 4 });
        row.set_margin_start(if list { 8 } else { 4 });
        row.set_margin_end(if list { 8 } else { 4 });
        row.set_tooltip_text(Some(&self.file.parse_name()));
        let image = self.image(size, options);
        let link = self.info.boolean("standard::is-symlink");
        let extensions = crate::extensions::Info::enabled();
        if link || extensions {
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&image));
            if link {
                let badge = gtk::Image::from_icon_name("emblem-symbolic-link");
                badge.set_halign(gtk::Align::Start);
                badge.set_valign(gtk::Align::End);
                overlay.add_overlay(&badge);
            }
            if extensions {
                self.extensions().emblems(&self.file, &overlay, size);
            }
            row.append(&overlay);
        } else {
            row.append(&image);
        }
        let name = gtk::Label::new(Some(&self.name));
        name.set_ellipsize(pango::EllipsizeMode::Middle);
        if !query.is_empty() {
            name.set_attributes(Some(&match_attributes(&self.name, query)));
        }
        if list {
            let labels = gtk::Box::new(gtk::Orientation::Vertical, 1);
            labels.set_hexpand(true);
            labels.set_valign(gtk::Align::Center);
            name.set_xalign(0.);
            labels.append(&name);
            if let Some(location) = &self.location {
                let caption = std::path::Path::new(location)
                    .strip_prefix(glib::home_dir())
                    .map(|path| {
                        std::path::Path::new("Home")
                            .join(path)
                            .display()
                            .to_string()
                    })
                    .unwrap_or_else(|_| location.clone());
                let sub = gtk::Label::new(Some(&caption));
                sub.set_ellipsize(pango::EllipsizeMode::Start);
                sub.set_xalign(0.);
                sub.add_css_class("dim-label");
                sub.add_css_class("caption");
                labels.append(&sub);
            }
            row.append(&labels);
        } else {
            let w = (zoom + 24).max(90);
            row.set_size_request(w, -1);
            name.set_ellipsize(pango::EllipsizeMode::End);
            name.set_wrap(true);
            name.set_wrap_mode(pango::WrapMode::WordChar);
            name.set_lines(2);
            name.set_max_width_chars((w / 9).max(10));
            name.set_justify(gtk::Justification::Center);
            let labels = gtk::Box::new(gtk::Orientation::Vertical, 2);
            labels.append(&name);
            for (key, threshold) in options.captions.iter().zip([64, 96, 128]) {
                if zoom < threshold
                    || key == "none"
                    || key == "name"
                    || !COLUMNS.iter().any(|(id, _, _)| key == id)
                {
                    continue;
                }
                let text = self.detail_text(key, options.detailed_dates);
                let caption = gtk::Label::new(Some(&text));
                caption.set_ellipsize(pango::EllipsizeMode::End);
                caption.set_max_width_chars(w / 8);
                caption.add_css_class("caption");
                caption.add_css_class("dim-label");
                if key == "size" && options.counts && self.folder && self.file.is_native() {
                    folder_count(self.file.clone(), &caption, hidden);
                }
                labels.append(&caption);
            }
            row.append(&labels);
        }
        row
    }
}

fn entry(obj: &glib::Object) -> std::cell::Ref<'_, Entry> {
    obj.downcast_ref::<glib::BoxedAnyObject>()
        .expect("file model item")
        .borrow()
}

fn sorter(key: &str, descending: bool, folders_first: bool) -> gtk::CustomSorter {
    let extension = key.starts_with("extension:");
    let key = key.to_owned();
    let sorter = gtk::CustomSorter::new(move |a, b| {
        let a = entry(a);
        let b = entry(b);
        if folders_first && a.folder != b.folder {
            return if a.folder {
                gtk::Ordering::Smaller
            } else {
                gtk::Ordering::Larger
            };
        }
        let cmp = match key.as_str() {
            "created" | "accessed" | "modified" | "recency" | "deleted" => {
                a.timestamp(&key).cmp(&b.timestamp(&key))
            }
            "permissions" => a
                .info
                .attribute_uint32("unix::mode")
                .cmp(&b.info.attribute_uint32("unix::mode")),
            "owner" | "group" | "location" | "mime" => a.property(&key).cmp(&b.property(&key)),
            "size" => a.size.cmp(&b.size),
            "type" => a.kind().cmp(b.kind()),
            _ if extension => a.property(&key).cmp(&b.property(&key)),
            _ => std::cmp::Ordering::Equal,
        }
        .then_with(|| a.key.cmp(&b.key));
        match if descending { cmp.reverse() } else { cmp } {
            std::cmp::Ordering::Equal => gtk::Ordering::Equal,
            std::cmp::Ordering::Less => gtk::Ordering::Smaller,
            std::cmp::Ordering::Greater => gtk::Ordering::Larger,
        }
    });
    if extension {
        crate::extensions::watch(&sorter);
    }
    sorter
}

type Callback = Box<dyn Fn(Event)>;

struct Inner {
    root: gtk::Overlay,
    entrance: adw::TimedAnimation,
    awaiting_contents: Cell<bool>,
    scroll: gtk::ScrolledWindow,
    query: RefCell<String>,
    status: adw::StatusPage,
    spinner: gtk::Spinner,
    source: gio::ListStore,
    sorted: gtk::SortListModel,
    order: RefCell<Option<(String, bool, bool)>>,
    filtered: gtk::FilterListModel,
    single_click: Cell<bool>,
    syncing_sort: Cell<bool>,
    selection: gtk::SelectionModel,
    callback: RefCell<Option<Callback>>,
    folder: RefCell<Option<gio::File>>,
    monitor: RefCell<Option<gio::FileMonitor>>,
    refresh: RefCell<Option<glib::SourceId>>,
    refresh_after_load: Cell<bool>,
    task: RefCell<Option<glib::JoinHandle<()>>>,
    pending: RefCell<Option<Vec<gio::File>>>,
    layout: Cell<(bool, i32)>,
    options: RefCell<Options>,
    hidden: Cell<bool>,
    hover: Cell<bool>,
    drag: gtk::DragSource,
    drop_target: gtk::DropTarget,
}

impl Inner {
    fn tree(&self) -> Option<gtk::TreeListModel> {
        self.selection
            .downcast_ref::<gtk::MultiSelection>()?
            .model()
            .and_downcast()
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        if let Some(timer) = self.refresh.take() {
            timer.remove();
        }
        if let Some(monitor) = self.monitor.take() {
            monitor.cancel();
        }
    }
}

#[derive(Clone)]
pub struct View(Rc<Inner>);

impl View {
    pub fn new() -> Self {
        Self::build(true, true)
    }

    pub fn chooser(multiple: bool) -> Self {
        Self::build(multiple, false)
    }

    fn build(multiple: bool, browser: bool) -> Self {
        let source = gio::ListStore::new::<glib::BoxedAnyObject>();
        let filtered = gtk::FilterListModel::new(Some(source.clone()), None::<gtk::Filter>);
        let sorted = gtk::SortListModel::new(Some(filtered.clone()), None::<gtk::Sorter>);
        let selection = if multiple {
            gtk::MultiSelection::new(Some(sorted.clone())).upcast::<gtk::SelectionModel>()
        } else {
            gtk::SingleSelection::builder()
                .autoselect(false)
                .can_unselect(true)
                .model(&sorted)
                .build()
                .upcast()
        };
        let root = gtk::Overlay::builder().hexpand(true).vexpand(true).build();
        // Animate a single composited surface. Keep the actual list in
        // place for hit testing, drag targets, scrolling and keyboard focus.
        let opacity = adw::PropertyAnimationTarget::new(&root, "opacity");
        let entrance = adw::TimedAnimation::new(&root, 0.66, 1., 145, opacity);
        entrance.set_easing(adw::Easing::EaseOutCubic);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        root.set_child(Some(&scroll));
        let status = adw::StatusPage::new();
        status.add_css_class("harbor-empty");
        status.set_can_target(false);
        status.set_visible(false);
        root.add_overlay(&status);
        let spinner = gtk::Spinner::builder()
            .width_request(26)
            .height_request(26)
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .margin_end(18)
            .margin_top(18)
            .build();
        spinner.set_can_target(false);
        root.add_overlay(&spinner);
        let this = Self(Rc::new(Inner {
            root,
            entrance,
            awaiting_contents: Cell::default(),
            scroll,
            query: RefCell::default(),
            status,
            spinner,
            source,
            sorted,
            order: RefCell::default(),
            filtered,
            single_click: Cell::default(),
            syncing_sort: Cell::default(),
            selection,
            callback: RefCell::default(),
            monitor: RefCell::default(),
            refresh: RefCell::default(),
            refresh_after_load: Cell::default(),
            task: RefCell::default(),
            pending: RefCell::default(),
            folder: RefCell::default(),
            layout: Cell::new((false, 0)),
            options: RefCell::default(),
            hidden: Cell::default(),
            hover: Cell::default(),
            drag: gtk::DragSource::new(),
            drop_target: gtk::DropTarget::new(gdk::FileList::static_type(), drop_actions()),
        }));
        let weak = Rc::downgrade(&this.0);
        this.0.selection.connect_selection_changed(move |_, _, _| {
            if let Some(inner) = weak.upgrade() {
                Self(inner).changed();
            }
        });
        let weak = Rc::downgrade(&this.0);
        this.0
            .scroll
            .hadjustment()
            .connect_page_size_notify(move |_| {
                // Column visibility changes queue a resize. Defer that work until
                // GTK has finished allocating the scrolled window.
                let weak = weak.clone();
                glib::idle_add_local_once(move || {
                    if let Some(inner) = weak.upgrade() {
                        Self(inner).adapt_columns();
                    }
                });
            });
        if browser {
            // Browser::reload applies the tab's actual layout before loading.
            // Don't construct a temporary grid and its factories here.
            this.install_input();
        } else {
            // The chooser only selects files. Never start a transfer or accept drops.
            this.configure(
                &["size".into(), "type".into(), "modified".into()],
                false,
                0,
                false,
                false,
                "never",
            );
            this.set_detailed_dates(false);
            this.set_layout(true, 48, "name", false, true);
        }
        this
    }

    pub(crate) fn vertical_scroll(&self) -> gtk::Adjustment {
        self.0.scroll.vadjustment()
    }

    pub fn widget(&self) -> gtk::Widget {
        self.0.root.clone().upcast()
    }
    pub fn connect(&self, callback: impl Fn(Event) + 'static) {
        self.0.callback.replace(Some(Box::new(callback)));
    }
    fn emit(&self, event: Event) {
        if let Some(callback) = self.0.callback.borrow().as_ref() {
            callback(event);
        }
    }
    fn reveal_contents(&self) {
        let view = &self.0;
        if view.root.is_mapped()
            && view.root.settings().is_gtk_enable_animations()
            && view.entrance.state() != adw::AnimationState::Playing
            && view.drag.drag().is_none()
            && view.drop_target.current_drop().is_none()
        {
            view.entrance.play();
        }
    }

    fn changed(&self) {
        let count = self.0.selection.n_items() as usize;
        // A slow directory may arrive in batches. Fade the first visible
        // result or the empty/error page exactly once per navigation.
        if (count > 0 || self.0.status.is_visible()) && self.0.awaiting_contents.take() {
            self.reveal_contents();
        }
        self.emit(Event::Changed(count));
    }
    fn file_at(&self, pos: u32) -> Option<gio::File> {
        self.0
            .selection
            .item(pos)
            .map(|obj| entry(&obj).file.clone())
    }
    fn position(&self, file: &gio::File) -> Option<u32> {
        // Preview usually follows the current selection. The model may have
        // changed since the preview opened, so verify the file before using it.
        let bits = self.0.selection.selection();
        if !bits.is_empty() {
            let pos = bits.minimum();
            if self.file_at(pos).is_some_and(|f| f.equal(file)) {
                return Some(pos);
            }
        }
        (0..self.0.selection.n_items())
            .find(|&pos| self.file_at(pos).is_some_and(|f| f.equal(file)))
    }

    pub fn adjacent(&self, file: &gio::File, forward: bool) -> Option<u32> {
        let pos = self.position(file)?;
        if forward {
            (pos + 1 < self.0.selection.n_items()).then_some(pos + 1)
        } else {
            pos.checked_sub(1)
        }
    }

    pub fn select_adjacent(&self, file: &gio::File, forward: bool) -> Option<gio::File> {
        self.select_position(self.adjacent(file, forward)?)
    }

    fn select_position(&self, pos: u32) -> Option<gio::File> {
        let next = self.file_at(pos)?;
        if self.is_loading() {
            self.0.pending.replace(Some(vec![next.clone()]));
        }
        self.0.selection.select_item(pos, true);
        self.scroll_to(pos, gtk::ListScrollFlags::FOCUS);
        Some(next)
    }

    pub fn info(&self, file: &gio::File) -> Option<gio::FileInfo> {
        let row = self.0.selection.item(self.position(file)?)?;
        Some(entry(&row).info.clone())
    }
    // Only the root store, never expanded children or files hidden by the user.
    pub fn listing(&self, limit: u32) -> (Vec<(String, bool)>, bool) {
        let source = &self.0.source;
        let count = source.n_items();
        let rows = (0..count.min(limit))
            .filter_map(|i| {
                let item = source.item(i)?;
                let row = entry(&item);
                if row.info.boolean("standard::is-hidden")
                    || row.info.boolean("standard::is-backup")
                {
                    return None;
                }
                Some((row.name.chars().take(256).collect(), row.folder))
            })
            .collect();
        (rows, count > limit)
    }

    pub fn is_loading(&self) -> bool {
        self.0.spinner.is_spinning()
    }
    pub fn focus_folder(&self) {
        // The previous row disappears before the new folder has any rows.
        // Keep keyboard focus on the stable viewport while it loads.
        self.0.scroll.grab_focus();
    }
    pub fn focus_first(&self) -> Option<gio::File> {
        self.focus_item(0)
    }
    fn focus_item(&self, position: u32) -> Option<gio::File> {
        let file = self.select_position(position)?;
        if let Some(widget) = self.0.scroll.child() {
            widget.grab_focus();
        }
        Some(file)
    }
    pub fn is_folder(&self, file: &gio::File) -> bool {
        self.position(file)
            .and_then(|pos| self.0.selection.item(pos))
            .is_some_and(|obj| entry(&obj).folder)
    }

    pub fn set_captions(&self, captions: &[String]) {
        let mut options = self.0.options.borrow_mut();
        let captions = captions.iter().take(3).cloned().collect::<Vec<_>>();
        if options.captions != captions {
            options.captions = captions;
            self.0.layout.set((false, 0));
        }
    }

    pub fn set_detailed_dates(&self, enabled: bool) {
        let mut options = self.0.options.borrow_mut();
        if options.detailed_dates != enabled {
            options.detailed_dates = enabled;
            self.0.layout.set((false, 0));
        }
    }

    fn key_anchor(&self) -> (f64, f64) {
        let root = &self.0.root;
        let width = f64::from(root.width());
        let height = f64::from(root.height());
        let mut pending = vec![self.0.scroll.clone().upcast::<gtk::Widget>()];
        while let Some(widget) = pending.pop() {
            if let Some(pos) = widget
                .widget_name()
                .strip_prefix("harbor-cell-")
                .and_then(|s| s.parse::<u32>().ok())
            {
                if self.0.selection.is_selected(pos)
                    && let Some(bounds) = widget.compute_bounds(root)
                {
                    let x = f64::from(bounds.x() + bounds.width() / 2.);
                    let y = f64::from(bounds.y() + bounds.height() / 2.);
                    if (0.0..width).contains(&x) && (0.0..height).contains(&y) {
                        return (x, y);
                    }
                }
                continue;
            }
            let mut child = widget.last_child();
            while let Some(node) = child {
                child = node.prev_sibling();
                pending.push(node);
            }
        }
        (width / 2., height / 3.)
    }

    fn tree_key(&self, expand: bool) -> bool {
        let Some(tree) = self.0.tree() else {
            return false;
        };
        let bits = self.0.selection.selection();
        if bits.size() != 1 {
            return false;
        }
        let Some(row) = tree.row(bits.nth(0)) else {
            return false;
        };
        let next = if expand {
            if !row.is_expandable() {
                return false;
            }
            if !row.is_expanded() {
                row.set_expanded(true);
                return true;
            }
            row.child_row(0)
        } else {
            if row.is_expanded() {
                row.set_expanded(false);
                return true;
            }
            row.parent()
        };
        if let Some(next) = next {
            let pos = next.position();
            self.0.selection.select_item(pos, true);
            if let Some(list) = self.0.scroll.child().and_downcast::<gtk::ColumnView>() {
                list.scroll_to(pos, None, gtk::ListScrollFlags::FOCUS, None);
            }
        }
        true
    }

    pub fn single_item(&self) -> Option<(gio::File, gio::FileInfo, u32, u32)> {
        let bits = self.0.selection.selection();
        if bits.size() != 1 {
            return None;
        }
        let pos = bits.nth(0);
        let object = self.0.selection.item(pos)?;
        let row = entry(&object);
        Some((
            row.file.clone(),
            row.info.clone(),
            pos,
            self.0.selection.n_items(),
        ))
    }

    // Take files and folder flags from the same sorted rows. Looking each
    // file up again by name makes a bulk action quadratic in the row count.
    pub fn selected_rows(&self) -> impl Iterator<Item = (gio::File, bool)> + '_ {
        let bits = self.0.selection.selection();
        (0..bits.size() as u32).filter_map(move |i| {
            let obj = self.0.selection.item(bits.nth(i))?;
            let row = entry(&obj);
            Some((row.file.clone(), row.folder))
        })
    }

    pub fn selection_count(&self) -> u64 {
        self.0.selection.selection().size()
    }

    pub fn selected(&self) -> Vec<gio::File> {
        self.selected_rows().map(|(file, _)| file).collect()
    }
    pub fn selected_size(&self) -> Option<u64> {
        let bits = self.0.selection.selection();
        (0..bits.size() as u32).try_fold(0u64, |sum, i| {
            let obj = self.0.selection.item(bits.nth(i))?;
            let entry = entry(&obj);
            if entry.folder {
                return None;
            }
            sum.checked_add(entry.size?)
        })
    }
    pub fn select_all(&self) {
        if let Some(widget) = self.0.scroll.child() {
            widget.grab_focus();
        }
        self.0.selection.select_all();
    }
    pub fn invert_selection(&self) {
        let all = gtk::Bitset::new_range(0, self.0.selection.n_items());
        let inverse = self.0.selection.selection().copy();
        inverse.difference(&all);
        self.0.selection.set_selection(&inverse, &all);
    }
    pub fn select(&self, files: &[gio::File]) {
        if self.is_loading() {
            self.0.pending.replace(Some(files.to_vec()));
        }
        self.restore(files, true);
    }
    fn restore(&self, files: &[gio::File], scroll: bool) {
        if files.is_empty() {
            self.0.selection.unselect_all();
            return;
        }
        // GTK can preserve the selected object across a sort or layout
        // change. Check it before constructing URIs for the whole model.
        if let [file] = files {
            let selected = self.0.selection.selection();
            if selected.size() == 1
                && self
                    .file_at(selected.minimum())
                    .is_some_and(|f| f.equal(file))
            {
                if scroll {
                    self.scroll_to(selected.minimum(), gtk::ListScrollFlags::FOCUS);
                }
                return;
            }
        }
        let wanted = files.iter().map(|file| file.uri()).collect::<HashSet<_>>();
        let count = self.0.selection.n_items();
        let bits = gtk::Bitset::new_empty();
        for pos in 0..count {
            if self.file_at(pos).is_some_and(|f| wanted.contains(&f.uri())) {
                bits.add(pos);
            }
        }
        self.0
            .selection
            .set_selection(&bits, &gtk::Bitset::new_range(0, count));
        if scroll && !bits.is_empty() {
            self.scroll_to(bits.minimum(), gtk::ListScrollFlags::FOCUS);
        }
    }

    pub fn focus_selection(&self) {
        let selection = self.0.selection.selection();
        if !selection.is_empty()
            && let Some(widget) = self.0.scroll.child()
        {
            widget.grab_focus();
            self.scroll_to(selection.minimum(), gtk::ListScrollFlags::FOCUS);
        }
    }

    fn scroll_to(&self, pos: u32, flags: gtk::ListScrollFlags) {
        if let Some(view) = self.0.scroll.child() {
            if let Some(grid) = view.downcast_ref::<gtk::GridView>() {
                grid.scroll_to(pos, flags, None);
            }
            if let Some(list) = view.downcast_ref::<gtk::ColumnView>() {
                list.scroll_to(pos, None, flags, None);
            }
        }
    }
    pub fn select_pattern(&self, pattern: &str) {
        let pattern: Vec<_> = pattern.chars().collect();
        let mask = gtk::Bitset::new_range(0, self.0.selection.n_items());
        let matches = gtk::Bitset::new_empty();
        for pos in 0..self.0.selection.n_items() {
            if let Some(item) = self.0.selection.item(pos)
                && wildcard(&pattern, &entry(&item).name)
            {
                matches.add(pos);
            }
        }
        self.0.selection.set_selection(&matches, &mask);
    }

    pub fn set_single_click(&self, enabled: bool) {
        self.0.single_click.set(enabled);
        if let Some(widget) = self.0.scroll.child() {
            if let Some(grid) = widget.downcast_ref::<gtk::GridView>() {
                grid.set_single_click_activate(enabled);
            }
            if let Some(list) = widget.downcast_ref::<gtk::ColumnView>() {
                list.set_single_click_activate(enabled);
            }
        }
    }

    // Apply preferences before set_layout so a change can rebuild both factories together.
    pub fn configure(
        &self,
        columns: &[String],
        thumbnails: bool,
        max_mib: u32,
        counts: bool,
        tree: bool,
        recursion: &str,
    ) {
        let options = Options {
            columns: columns.to_vec(),
            thumbnails,
            max_mib,
            counts,
            tree,
            recursion: recursion.into(),
            ..self.0.options.borrow().clone()
        };
        if *self.0.options.borrow() != options {
            self.0.options.replace(options);
            self.0.layout.set((false, 0));
        }
    }

    fn setup_tree(&self, enabled: bool) {
        let Some(selection) = self.0.selection.downcast_ref::<gtk::MultiSelection>() else {
            return;
        };
        if enabled == self.0.tree().is_some() {
            return;
        }
        if !enabled {
            selection.set_model(Some(&self.0.sorted));
            return;
        }
        let weak = Rc::downgrade(&self.0);
        let tree = gtk::TreeListModel::new(self.0.sorted.clone(), true, false, move |item| {
            let inner = weak.upgrade()?;
            let parent = entry(item);
            if !parent.folder
                || parent.info.boolean("standard::is-symlink")
                || parent.location.is_some()
            {
                return None;
            }
            let dir = parent.file.clone();
            let list = gtk::DirectoryList::new(Some(ATTRS), Some(&dir));
            list.set_monitored(true);
            let hidden = inner.hidden.get();
            let visible = gtk::CustomFilter::new(move |obj| {
                let info = obj
                    .downcast_ref::<gio::FileInfo>()
                    .expect("directory entry");
                hidden
                    || !(info.boolean("standard::is-hidden") || info.boolean("standard::is-backup"))
            });
            let listed = gtk::FilterListModel::new(Some(list), Some(visible));
            let mapped = gtk::MapListModel::new(Some(listed), move |obj| {
                let info = obj
                    .downcast_ref::<gio::FileInfo>()
                    .expect("directory entry");
                glib::BoxedAnyObject::new(Entry::new(dir.child(info.name()), info.clone(), false))
                    .upcast()
            });
            let filtered = gtk::FilterListModel::new(Some(mapped), None::<gtk::Filter>);
            inner
                .filtered
                .bind_property("filter", &filtered, "filter")
                .sync_create()
                .build();
            let sorted = gtk::SortListModel::new(Some(filtered), None::<gtk::Sorter>);
            inner
                .sorted
                .bind_property("sorter", &sorted, "sorter")
                .sync_create()
                .build();
            Some(sorted.upcast())
        });
        selection.set_model(Some(&tree));
        let weak = Rc::downgrade(&self.0);
        tree.connect_items_changed(move |_, _, _, _| {
            if let Some(inner) = weak.upgrade() {
                Self(inner).changed();
            }
        });
    }

    pub fn clear_filter(&self) {
        if self.0.filtered.filter().is_some() {
            self.apply_filter(None);
        }
    }

    pub fn set_date_filter(&self, kind: &str, range: Option<(i64, i64)>, date: &str) {
        if kind == "any" && range.is_none() {
            return self.clear_filter();
        }
        let date = date.to_owned();
        let kind = kind.to_owned();
        let filter = gtk::CustomFilter::new(move |item| {
            let item = entry(item);
            range.is_none_or(|(start, end)| (start..end).contains(&item.timestamp(&date)))
                && (kind == "any"
                    || matches_kind(
                        &kind,
                        item.info.content_type().as_deref().unwrap_or_default(),
                        item.folder,
                    ))
        });
        self.apply_filter(Some(filter));
    }

    pub fn chooser_filter(&self, folders: bool, filter: Option<gtk::FileFilter>) {
        if !folders && filter.is_none() {
            return self.clear_filter();
        }
        self.apply_filter(Some(gtk::CustomFilter::new(move |item| {
            let item = entry(item);
            item.folder || (!folders && filter.as_ref().is_none_or(|f| f.match_(&item.info)))
        })));
    }

    fn apply_filter(&self, filter: Option<gtk::CustomFilter>) {
        let selected = self.selected();
        self.0.filtered.set_filter(filter.as_ref());
        self.restore(&selected, false);
        if !self.is_loading() && self.0.source.n_items() > 0 {
            gio::Settings::unbind(&self.0.status, "paintable");
            self.0.status.set_visible(false);
            self.finish(None, true);
        } else {
            self.changed();
        }
    }

    fn factory(&self, list: bool, zoom: i32, key: &str) -> gtk::SignalListItemFactory {
        let key = key.to_owned();
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, object| {
            let item = object.downcast_ref::<gtk::ListItem>().unwrap();
            item.connect_position_notify(|item| {
                if let Some(row) = item.child() {
                    row.set_widget_name(&format!("harbor-cell-{}", item.position()));
                }
            });
        });
        let drag_view = Rc::downgrade(&self.0);
        let options = self.0.options.borrow().clone();
        // Only synchronous labels can be reused. Folder counts, extension
        // metadata and images use the old widget's lifetime to cancel work.
        let reuse =
            key != "name" && !key.starts_with("extension:") && !(key == "size" && options.counts);
        factory.connect_bind(move |_, object| {
            let item = object.downcast_ref::<gtk::ListItem>().unwrap();
            if let Some(obj) = item.item() {
                let Some(inner) = drag_view.upgrade() else {
                    return;
                };
                let row: gtk::Widget = if key == "name" {
                    let tile = entry(&obj).tile(
                        list,
                        zoom,
                        &options,
                        inner.hidden.get(),
                        &inner.query.borrow(),
                    );
                    if list && let Some(tree) = inner.tree() {
                        let expander = gtk::TreeExpander::new();
                        expander.set_list_row(tree.row(item.position()).as_ref());
                        expander.set_child(Some(&tile));
                        expander.upcast()
                    } else {
                        tile.upcast()
                    }
                } else {
                    let label = item
                        .child()
                        .and_downcast::<gtk::Label>()
                        .unwrap_or_else(|| {
                            let label = gtk::Label::new(None);
                            label.add_css_class(if key == "type" {
                                "file-type"
                            } else {
                                "file-detail"
                            });
                            label.set_ellipsize(pango::EllipsizeMode::End);
                            label.set_xalign(0.);
                            label.set_hexpand(true);
                            label
                        });
                    entry(&obj).detail(&key, &options, inner.hidden.get(), &label);
                    label.upcast()
                };
                row.add_css_class("harbor-cell");
                cut::bind(&row, &entry(&obj).file);
                row.set_widget_name(&format!("harbor-cell-{}", item.position()));
                if item.child().is_none() {
                    item.set_child(Some(&row));
                }
            }
        });
        factory.connect_unbind(move |_, object| {
            let item = object.downcast_ref::<gtk::ListItem>().unwrap();
            if let Some(row) = item.child() {
                cut::unbind(&row);
            }
            if !reuse {
                item.set_child(None::<&gtk::Widget>);
            }
        });
        factory
    }

    // Measure the actual file pane, which can shrink independently of the
    // window when either sidebar is shown. Leave custom columns untouched.
    fn adapt_columns(&self) {
        let scroll = &self.0.scroll;
        let Some(list) = scroll.child().and_downcast::<gtk::ColumnView>() else {
            return;
        };
        if self.0.options.borrow().columns != ["size", "type", "modified"] {
            return;
        }
        let width =
            adw::LengthUnit::Sp.from_px(scroll.hadjustment().page_size(), Some(&scroll.settings()));
        if width <= 0. {
            return;
        }
        for column in list.columns().iter::<gtk::ColumnViewColumn>().flatten() {
            let threshold = match column.id().as_deref() {
                Some("type") => 640.,
                Some("modified") => 515.,
                Some("size") => 370.,
                _ => continue,
            };
            column.set_visible(width > threshold);
        }
    }

    pub fn set_layout(
        &self,
        list: bool,
        zoom: i32,
        sort: &str,
        descending: bool,
        folders_first: bool,
    ) {
        let zoom = zoom.clamp(48, 160);
        // Navigation reapplies preferences before replacing the old folder.
        // Avoid sorting that folder again or walking it to restore selection.
        let reorder = self
            .0
            .order
            .borrow()
            .as_ref()
            .is_none_or(|(key, desc, folders)| {
                key != sort || *desc != descending || *folders != folders_first
            });
        if !reorder && self.0.layout.get() == (list, zoom) {
            return;
        }
        let switching_views = self.0.scroll.child().is_some_and(|old| {
            old.is::<gtk::ColumnView>() != list && self.0.selection.n_items() != 0
        });
        let selected = self.selected();
        if reorder {
            self.0
                .order
                .replace(Some((sort.to_owned(), descending, folders_first)));
            self.0
                .sorted
                .set_sorter(Some(&sorter(sort, descending, folders_first)));
        }
        if self.0.layout.replace((list, zoom)) != (list, zoom) {
            let weak = Rc::downgrade(&self.0);
            let activate = move |pos| {
                if let Some(inner) = weak.upgrade() {
                    let view = Self(inner);
                    if let Some(file) = view.file_at(pos) {
                        view.emit(Event::Open(file));
                    }
                }
            };
            let options = self.0.options.borrow().clone();
            self.setup_tree(list && options.tree);
            let widget: gtk::Widget = if list {
                let list = gtk::ColumnView::new(Some(self.0.selection.clone()));
                list.set_enable_rubberband(self.0.selection.is::<gtk::MultiSelection>());
                list.set_single_click_activate(self.0.single_click.get());
                let extra = crate::extensions::columns();
                let extended: Vec<_> = extra
                    .iter()
                    .map(|c| (c.id(), c.label.as_str(), 165))
                    .collect();
                for (id, title, width) in COLUMNS.iter().copied().chain(
                    extended
                        .iter()
                        .map(|(id, label, width)| (id.as_str(), *label, *width)),
                ) {
                    if id != "name" && !options.columns.iter().any(|key| key == id) {
                        continue;
                    }
                    let column =
                        gtk::ColumnViewColumn::new(Some(title), Some(self.factory(true, zoom, id)));
                    column.set_id(Some(id));
                    column.set_expand(id == "name");
                    column.set_resizable(true);
                    column.set_fixed_width(width);
                    column.set_sorter(Some(&sorter(id, false, false)));
                    list.append_column(&column);
                }
                // The same sort order drives both presentations, including the independent
                // folders-first option. ColumnView provides accessible, resizable header controls.
                let weak = Rc::downgrade(&self.0);
                if let Some(columns) = list.sorter().and_downcast::<gtk::ColumnViewSorter>() {
                    columns.connect_changed(move |columns, _| {
                        if let Some(inner) = weak.upgrade()
                            && !inner.syncing_sort.get()
                            && let Some(id) = columns.primary_sort_column().and_then(|col| col.id())
                        {
                            Self(inner).emit(Event::Sort(id.to_string()));
                        }
                    });
                }
                list.connect_activate(move |_, pos| activate(pos));
                list.upcast()
            } else {
                let grid = gtk::GridView::new(
                    Some(self.0.selection.clone()),
                    Some(self.factory(false, zoom, "name")),
                );
                grid.set_single_click_activate(self.0.single_click.get());
                grid.set_max_columns(32);
                grid.set_min_columns(1);
                grid.set_enable_rubberband(true);
                grid.connect_activate(move |_, pos| activate(pos));
                grid.upcast()
            };
            widget.add_css_class("harbor-files");
            let refocus = self
                .0
                .scroll
                .child()
                .is_some_and(|c| c.has_focus() || c.focus_child().is_some());
            self.0.scroll.set_hscrollbar_policy(if list {
                gtk::PolicyType::Automatic
            } else {
                gtk::PolicyType::Never
            });
            self.0.scroll.set_child(Some(&widget));
            self.adapt_columns();
            if refocus {
                widget.grab_focus();
            }
        }
        if let Some(list) = self.0.scroll.child().and_downcast::<gtk::ColumnView>() {
            let order = if descending {
                gtk::SortType::Descending
            } else {
                gtk::SortType::Ascending
            };
            self.0.syncing_sort.set(true);
            for column in list.columns().iter::<gtk::ColumnViewColumn>().flatten() {
                if column.id().as_deref() == Some(sort) {
                    list.sort_by_column(Some(&column), order);
                    break;
                }
            }
            self.0.syncing_sort.set(false);
        }
        self.restore(&selected, false);
        if switching_views {
            self.reveal_contents();
        }
    }

    fn hit(&self, x: f64, y: f64) -> Option<u32> {
        let mut picked = self.0.root.pick(x, y, gtk::PickFlags::DEFAULT)?;
        while picked != self.0.root {
            if picked.has_css_class("harbor-cell") {
                return picked
                    .widget_name()
                    .strip_prefix("harbor-cell-")?
                    .parse()
                    .ok();
            }
            picked = picked.parent()?;
        }
        None
    }

    pub fn set_hover(&self, enabled: bool) {
        self.0.hover.set(enabled);
    }
    fn hover_folder(&self, x: f64, y: f64) -> Option<gio::File> {
        let pos = self.hit(x, y)?;
        let item = self.0.selection.item(pos)?;
        let row = entry(&item);
        (row.folder && !self.0.selection.is_selected(pos)).then(|| row.file.clone())
    }
    fn install_hover(&self) {
        let motion = gtk::DropControllerMotion::new();
        let pending = Rc::new(RefCell::new(None::<(gio::File, glib::SourceId)>));
        let current = pending.clone();
        let weak = Rc::downgrade(&self.0);
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        let update = move |motion: &gtk::DropControllerMotion, x, y| {
            let Some(inner) = weak.upgrade() else { return };
            let view = Self(inner);
            if motion.drop().as_ref().is_some_and(drop::cancelled)
                || !view.0.hover.get()
                || !motion
                    .drop()
                    .is_some_and(|d| d.formats().contains_type(gdk::FileList::static_type()))
            {
                return;
            }
            let folder = view.hover_folder(x, y);
            if current
                .borrow()
                .as_ref()
                .is_some_and(|(file, _)| Some(file) == folder.as_ref())
            {
                return;
            }
            if let Some((_, timer)) = current.take() {
                timer.remove()
            }
            let Some(folder) = folder else { return };
            let weak = weak.clone();
            let pending = current.clone();
            let target = folder.clone();
            let timer = glib::timeout_add_local_once(Duration::from_millis(750), move || {
                pending.take();
                let Some(inner) = weak.upgrade() else { return };
                let view = Self(inner);
                if view.0.root.is_mapped()
                    && view.0.hover.get()
                    && view.hover_folder(x, y).as_ref() == Some(&target)
                {
                    view.emit(Event::Hover(target));
                }
            });
            current.replace(Some((folder, timer)));
        };
        motion.connect_enter(update.clone());
        motion.connect_motion(update);
        motion.connect_leave(move |_| {
            if let Some((_, timer)) = pending.take() {
                timer.remove()
            }
        });
        self.0.root.add_controller(motion);
    }
    pub fn cancel_drag(&self) -> bool {
        if let Some(active) = self.0.drag.drag() {
            drop::cancel(&active);
            drop::cancel_target(self.0.drop_target.current_drop().as_ref());
            self.0.drag.drag_cancel();
            self.0.drag.reset();
            return true;
        }
        false
    }
    fn install_input(&self) {
        self.install_hover();
        // Keep the source alive when a spring-loaded folder replaces the old rows.
        let drag = self.0.drag.clone();
        drag.connect_drag_cancel(|_, drag, _| {
            drop::cancel(drag);
            false
        });
        drag.set_actions(drop_actions());
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&self.0);
        drag.connect_prepare(move |_, x, y| {
            let view = Self(weak.upgrade()?);
            let pos = view.hit(x, y)?;
            if !view.0.selection.is_selected(pos) {
                view.0.selection.select_item(pos, true);
            }
            let files = view.selected();
            if files.is_empty() {
                return None;
            }
            Some(gdk::ContentProvider::for_value(
                &gdk::FileList::from_array(&files).to_value(),
            ))
        });
        self.0.root.add_controller(drag);

        let click = gtk::GestureClick::new();
        click.set_button(0);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&self.0);
        click.connect_pressed(move |gesture, _, x, y| {
            let Some(inner) = weak.upgrade() else { return };
            let view = Self(inner);
            let hit = view.hit(x, y);
            if hit.is_none() {
                let mut hit_widget = view.0.root.pick(x, y, gtk::PickFlags::DEFAULT);
                while let Some(widget) = hit_widget {
                    if widget == view.0.root {
                        break;
                    }
                    if matches!(
                        widget.css_name().as_str(),
                        "header" | "button" | "scrollbar"
                    ) {
                        return;
                    }
                    hit_widget = widget.parent();
                }
            }
            if gesture.current_button() == 1
                && let Some(viewport) = view.0.scroll.child()
            {
                if let Some(grid) = viewport.downcast_ref::<gtk::GridView>() {
                    grid.set_enable_rubberband(hit.is_none());
                }
                if let Some(list) = viewport.downcast_ref::<gtk::ColumnView>() {
                    list.set_enable_rubberband(hit.is_none());
                }
            }
            match gesture.current_button() {
                1 if hit.is_none() => {
                    if !gesture
                        .current_event_state()
                        .intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
                    {
                        view.0.selection.unselect_all();
                    }
                }
                2 => {
                    if let Some(file) = hit.and_then(|pos| view.file_at(pos)) {
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                        view.emit(Event::Tab(file));
                    }
                }
                3 => {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    match hit {
                        Some(pos) if !view.0.selection.is_selected(pos) => {
                            view.0.selection.select_item(pos, true);
                        }
                        None => {
                            view.0.selection.unselect_all();
                        }
                        _ => {}
                    }
                    view.emit(Event::Context(view.widget(), x, y));
                }
                _ => {}
            }
        });
        self.0.root.add_controller(click);
        let key = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(&self.0);
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        key.connect_key_pressed(move |_, key, _, mods| {
            let Some(inner) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let view = Self(inner);
            if key == gdk::Key::Menu
                || (key == gdk::Key::F10 && mods.contains(gdk::ModifierType::SHIFT_MASK))
            {
                let (x, y) = view.key_anchor();
                view.emit(Event::Context(view.widget(), x, y));
                return glib::Propagation::Stop;
            }
            if mods.intersects(
                gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::SHIFT_MASK
                    | gdk::ModifierType::ALT_MASK
                    | gdk::ModifierType::SUPER_MASK,
            ) {
                return glib::Propagation::Proceed;
            }
            // Enter the list only on keyboard navigation. Loading a folder
            // should not select a file or take focus from an active search.
            if view.0.scroll.has_focus() {
                let position = match key {
                    gdk::Key::Down | gdk::Key::Home => Some(0),
                    gdk::Key::Up | gdk::Key::End => view.0.selection.n_items().checked_sub(1),
                    _ => None,
                };
                if position.and_then(|pos| view.focus_item(pos)).is_some() {
                    return glib::Propagation::Stop;
                }
            }
            if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
                && view.0.selection.selection().size() > 0
            {
                view.emit(Event::OpenSelection);
                return glib::Propagation::Stop;
            }
            if matches!(key, gdk::Key::Left | gdk::Key::Right) {
                let rtl = view.0.root.direction() == gtk::TextDirection::Rtl;
                if view.tree_key((key == gdk::Key::Right) != rtl) {
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        self.0.root.add_controller(key);
        let drop = self.0.drop_target.clone();
        let weak = Rc::downgrade(&self.0);
        drop.connect_drop(move |target, value, x, y| {
            let Some(inner) = weak.upgrade() else {
                return false;
            };
            let Ok(list) = value.get::<gdk::FileList>() else {
                return false;
            };
            let view = Self(inner);
            let folder = view
                .hit(x, y)
                .and_then(|pos| view.0.selection.item(pos))
                .filter(|item| entry(item).folder)
                .map(|item| entry(&item).file.clone())
                .or_else(|| view.0.folder.borrow().clone());
            let Some(folder) = folder else { return false };
            dispatch_drop(target, list.files(), folder, move |files, dest, action| {
                view.emit(Event::Drop(files, dest, action))
            })
        });
        self.0.root.add_controller(drop);
    }
    fn append_entries(&self, rows: &[glib::BoxedAnyObject]) {
        // GTK anchors scrolling to an object. As earlier names arrive, the
        // first batch's top row may end up thousands of rows down the list.
        // Stay at the top unless the user has scrolled or selected a row.
        let at_top = self.0.selection.n_items() > 0
            && self.0.scroll.vadjustment().value() == 0.
            && self.selection_count() == 0;
        self.0.source.extend_from_slice(rows);
        if at_top {
            self.scroll_to(0, gtk::ListScrollFlags::empty());
        }
    }

    // Keep tree nodes alive across unrelated monitor updates. Replacing the whole
    // root store would discard every expanded node and its selected descendants.
    fn replace_entries(&self, mut incoming: Vec<glib::BoxedAnyObject>) {
        let store = &self.0.source;
        if self.0.tree().is_none() {
            store.splice(0, store.n_items(), &incoming);
            return;
        }
        let mut positions = (0..store.n_items())
            .filter_map(|pos| {
                let obj = store.item(pos)?;
                Some((entry(&obj).file.uri(), pos))
            })
            .collect::<std::collections::HashMap<_, _>>();
        incoming.retain(|obj| {
            let fresh = obj.borrow::<Entry>();
            let Some(pos) = positions.remove(&fresh.file.uri()) else {
                return true;
            };
            let Some(old) = store.item(pos) else {
                return true;
            };
            let prior = entry(&old);
            // Expanded directories already track children through GtkDirectoryList.
            // Replace changed rows in place so bindings see updated metadata.
            let same = prior.name == fresh.name
                && prior.folder == fresh.folder
                && prior.modified == fresh.modified
                && prior.size == fresh.size
                && prior.info.content_type() == fresh.info.content_type()
                // Expanding a directory or counting it changes its access time.
                && (prior.folder || prior.timestamp("accessed")==fresh.timestamp("accessed"))
                && [
                    "unix::mode",
                    "owner::user",
                    "owner::group",
                    "time::created",
                    "recent::modified",
                    "metadata::custom-icon",
                    "thumbnail::path",
                    "standard::is-symlink",
                ]
                .iter()
                .all(|key| {
                    prior.info.attribute_as_string(key) == fresh.info.attribute_as_string(key)
                });
            if !same {
                store.splice(pos, 1, std::slice::from_ref(obj));
            }
            false
        });
        let mut removed = positions.into_values().collect::<Vec<_>>();
        removed.sort_unstable();
        for pos in removed.into_iter().rev() {
            store.remove(pos);
        }
        store.extend_from_slice(&incoming);
    }

    pub(crate) fn queue_refresh(&self) {
        // A busy folder can keep changing faster than it can be read. Let
        // this scan finish, then reconcile any number of changes in one pass.
        if self.is_loading() {
            self.0.refresh_after_load.set(true);
            return;
        }
        if let Some(timer) = self.0.refresh.take() {
            timer.remove();
        }
        let weak = Rc::downgrade(&self.0);
        let timer = glib::timeout_add_local_once(Duration::from_millis(180), move || {
            let Some(inner) = weak.upgrade() else { return };
            inner.refresh.take();
            let dir = inner.folder.borrow().clone();
            if let Some(dir) = dir {
                let hidden = inner.hidden.get();
                Self(inner).read(dir, String::new(), hidden, true, false, false);
            }
        });
        self.0.refresh.replace(Some(timer));
    }

    fn start(&self, folder: Option<gio::File>, refresh: bool) {
        self.0.refresh_after_load.set(false);
        if let Some(task) = self.0.task.take() {
            task.abort();
        }
        if let Some(timer) = self.0.refresh.take() {
            timer.remove();
        }
        if let Some(monitor) = self.0.monitor.take() {
            monitor.cancel();
        }
        let previous = self.0.folder.replace(folder.clone());
        let navigating = match (&previous, &folder) {
            (Some(old), Some(new)) => !old.equal(new),
            (None, None) => false,
            _ => true,
        };
        self.0.awaiting_contents.set(false);
        gio::Settings::unbind(&self.0.status, "paintable");
        self.0.status.set_visible(false);
        self.0.spinner.start();
        if !refresh {
            self.0.pending.take();
            self.0.source.remove_all();
            self.0
                .awaiting_contents
                .set(navigating && self.0.root.is_mapped());
            self.0.scroll.vadjustment().set_value(0.);
            self.changed();
        }
    }

    fn finish(&self, error: Option<glib::Error>, search: bool) {
        self.0.spinner.stop();
        if self.0.refresh_after_load.take() {
            self.queue_refresh();
        }
        if let Some(pending) = self.0.pending.take() {
            self.restore(&pending, true);
        }
        let status = &self.0.status;
        if self.0.selection.n_items() == 0 {
            if let Some(err) = error {
                status.set_icon_name(Some("dialog-error-symbolic"));
                status.set_title("Cannot Open Folder");
                status.set_description(Some(&glib::markup_escape_text(err.message())));
            } else {
                empty::show(
                    status,
                    self.0.folder.borrow().as_ref(),
                    search || self.0.source.n_items() > 0,
                );
            }
            status.set_visible(true);
        }
        self.changed();
    }

    pub fn load_files(&self, dir: &gio::File, files: Vec<gio::File>, query: &str, contents: bool) {
        let query = query.to_lowercase();
        self.0.query.replace(query.clone());
        self.start(Some(dir.clone()), false);
        let weak = Rc::downgrade(&self.0);
        let task = glib::spawn_future_local(async move {
            let mut rows = Vec::new();
            let terms = query.split_whitespace().collect::<Vec<_>>();
            for file in files {
                if let Ok(info) = file
                    .query_info_future(ATTRS, gio::FileQueryInfoFlags::NONE, PRIORITY)
                    .await
                    && (matches_name(&info, &terms)
                        || (contents && text_matches(&file, &info, &terms).await))
                {
                    rows.push(glib::BoxedAnyObject::new(Entry::new(file, info, true)));
                }
            }
            if let Some(inner) = weak.upgrade() {
                let view = Self(inner);
                view.0.source.extend_from_slice(&rows);
                view.finish(None, !terms.is_empty());
            }
        });
        self.0.task.replace(Some(task));
    }

    pub fn load(&self, dir: &gio::File, query: &str, hidden: bool, contents: bool, filtered: bool) {
        self.read(
            dir.clone(),
            query.to_lowercase(),
            hidden,
            false,
            contents,
            filtered,
        );
    }

    fn watch(&self, dir: &gio::File) {
        if let Ok(monitor) =
            dir.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
        {
            let weak = Rc::downgrade(&self.0);
            monitor.connect_changed(move |_, old, new, event| {
                let Some(inner) = weak.upgrade() else { return };
                if event == gio::FileMonitorEvent::Renamed
                    && let Some(new) = new
                {
                    Self(inner.clone()).emit(Event::Moved(old.clone(), new.clone()));
                }
                Self(inner).queue_refresh();
            });
            self.0.monitor.replace(Some(monitor));
        }
    }

    fn read(
        &self,
        dir: gio::File,
        query: String,
        hidden: bool,
        refresh: bool,
        contents: bool,
        filtered: bool,
    ) {
        self.0.hidden.set(hidden);
        let recurse = self.0.options.borrow().recurse(dir.is_native());
        self.0.query.replace(query.clone());
        self.start(Some(dir.clone()), refresh);
        let search = filtered || !query.is_empty();
        let defer_watch = !dir.is_native();
        if !search && !defer_watch {
            self.watch(&dir);
        }
        let weak = Rc::downgrade(&self.0);
        let task = glib::spawn_future_local(async move {
            let mut batch = Vec::new();
            let mut error = None;
            let mut first = true;
            let mut count = if refresh { 256 } else { FIRST_BATCH };
            let mut last = Instant::now();
            let show_location = search || dir.has_uri_scheme("recent");
            let mut queue = VecDeque::from([dir.clone()]);
            let terms: Vec<_> = query.split_whitespace().collect();
            // The walk is authoritative for hidden files, recursion and stale index entries.
            // Indexed full-text hits and direct matches therefore yield a single row per file.
            let indexed = if !terms.is_empty() && contents && dir.is_native() {
                crate::index::search(&dir, &query, hidden)
                    .await
                    .into_iter()
                    .map(|file| file.uri())
                    .collect::<HashSet<_>>()
            } else {
                HashSet::new()
            };
            while let Some(folder) = queue.pop_front() {
                let result = folder
                    .enumerate_children_future(ATTRS, gio::FileQueryInfoFlags::NONE, PRIORITY)
                    .await;
                let iter = match result {
                    Ok(iter) => iter,
                    Err(err) if folder.equal(&dir) => {
                        error = Some(err);
                        break;
                    }
                    Err(_) => continue,
                };
                // A monitor can mount a GVfs location synchronously, including
                // discovery at network:///. Subscribe only when the cancellable
                // asynchronous enumeration has mounted the location.
                if defer_watch && !search && !crate::places::remote(&dir) {
                    let Some(inner) = weak.upgrade() else { return };
                    Self(inner).watch(&dir);
                }
                loop {
                    let chunk = match iter.next_files_future(count, PRIORITY).await {
                        Ok(items) if items.is_empty() => break,
                        Ok(items) => items,
                        Err(err) => {
                            if folder.equal(&dir) {
                                error = Some(err);
                            }
                            break;
                        }
                    };
                    let full = chunk.len() == count as usize;
                    count = 256;
                    for info in chunk {
                        if !hidden
                            && (info.boolean("standard::is-hidden")
                                || info.boolean("standard::is-backup"))
                        {
                            continue;
                        }
                        let file = iter.child(&info);
                        if search {
                            if recurse
                                && info.file_type() == gio::FileType::Directory
                                && !info.boolean("standard::is-symlink")
                            {
                                queue.push_back(file.clone());
                            }
                            if !matches_name(&info, &terms)
                                && !(contents && indexed.contains(&file.uri()))
                                && !(contents && text_matches(&file, &info, &terms).await)
                            {
                                continue;
                            }
                        }
                        batch.push(glib::BoxedAnyObject::new(Entry::new(
                            file,
                            info,
                            show_location,
                        )));
                    }
                    if !refresh
                        && !batch.is_empty()
                        && ((first && (full || search)) || last.elapsed() >= UPDATE_INTERVAL)
                    {
                        let Some(inner) = weak.upgrade() else { return };
                        let view = Self(inner);
                        view.append_entries(&batch);
                        batch.clear();
                        view.changed();
                        first = false;
                        last = Instant::now();
                    }
                }
            }
            if let Some(inner) = weak.upgrade() {
                let view = Self(inner);
                if refresh {
                    let selected = view.selected();
                    view.replace_entries(batch);
                    view.restore(&selected, false);
                } else if !batch.is_empty() {
                    view.append_entries(&batch);
                }
                let mount = error.as_ref().is_some_and(crate::places::needs_mount)
                    && crate::places::remote(&dir);
                if !search && error.is_none() && !dir.is_native() {
                    view.emit(Event::Listed(dir.clone()));
                }
                view.finish(error, search);
                if mount {
                    view.emit(Event::NeedsMount(dir));
                }
            }
        });
        self.0.task.replace(Some(task));
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Options, gio, matches_kind, permissions, wildcard};

    #[test]
    fn type_description_is_only_resolved_on_demand() {
        let info = gio::FileInfo::new();
        info.set_display_name("sample.txt");
        info.set_file_type(gio::FileType::Regular);
        info.set_content_type("text/plain");
        let row = Entry::new(gio::File::for_path("/sample.txt"), info, false);
        assert!(row.kind.get().is_none());
        assert_eq!(row.detail_text("mime", false), "text/plain");
        assert!(row.kind.get().is_none());
        assert_eq!(
            row.detail_text("type", false),
            gio::content_type_get_description("text/plain")
        );
        assert!(row.kind.get().is_some());
    }

    #[test]
    fn search_highlights_use_original_filename_offsets() {
        let name = "İzmir <A&B> Øresund Kelvin.txt";
        let spans = |query| {
            super::match_attributes(name, query)
                .attributes()
                .iter()
                .map(|attr| &name[attr.start_index() as usize..attr.end_index() as usize])
                .collect::<Vec<_>>()
        };
        assert_eq!(
            spans("kelvin i øre <a&b>"),
            ["İ", "i", "<A&B>", "Øre", "Kelvin"]
        );
        assert_eq!(spans("izmir text"), Vec::<&str>::new());
        assert_eq!(spans("re øresund"), ["Øresund"]);
    }

    #[test]
    fn recent_rows_use_signed_times_and_distinguish_unknown_from_empty() {
        use gtk::gio;

        let info = gio::FileInfo::new();
        info.set_display_name("Document");
        info.set_file_type(gio::FileType::Regular);
        info.set_content_type("text/plain");
        info.set_attribute_int64("recent::modified", 1_800_000_000);
        let row = || super::Entry::new(gio::File::for_path("/document"), info.dup(), false);
        assert_eq!(row().timestamp("recency"), 1_800_000_000);
        assert_eq!(row().detail_text("size", false), "—");

        info.set_attribute_string("recent::modified", "unknown");
        info.set_attribute_int64("standard::size", -1);
        assert_eq!(row().detail_text("recency", false), "—");
        assert_eq!(row().size, None);
        info.set_size(0);
        assert_eq!(row().size, Some(0));
        info.set_size(4096);
        assert_eq!(row().size, Some(4096));
    }

    #[test]
    fn short_dates_use_calendar_days() {
        let now = gtk::glib::DateTime::now_local().unwrap();
        let yesterday = now.add_days(-1).unwrap();
        assert_eq!(super::format_date(now.to_unix(), false), "Today");
        assert_eq!(super::format_date(yesterday.to_unix(), false), "Yesterday");
        assert!(super::format_date(now.to_unix(), true).contains(&now.year().to_string()));
        assert_eq!(super::format_date(0, false), "—");
    }

    #[test]
    fn permission_display_includes_special_bits() {
        assert_eq!(permissions(0o100640), "rw-r-----");
        assert_eq!(permissions(0o4755), "rwsr-xr-x");
        assert_eq!(permissions(0o2644), "rw-r-Sr--");
        assert_eq!(permissions(0o1777), "rwxrwxrwt");
        assert_eq!(permissions(0o1000), "--------T");
    }

    #[test]
    fn thumbnail_limit_applies_before_loading() {
        let mut options = Options::default();
        assert!(options.preview(16 * 1024 * 1024));
        assert!(!options.preview(16 * 1024 * 1024 + 1));
        options.max_mib = 0;
        assert!(options.preview(512 * 1024 * 1024));
        options.thumbnails = false;
        assert!(!options.preview(0));
    }

    #[test]
    fn recursion_policy_applies_to_remote_folders() {
        let mut options = Options::default();
        assert!(options.recurse(true));
        assert!(!options.recurse(false));
        options.recursion = "off".into();
        assert!(!options.recurse(true));
        options.recursion = "all".into();
        assert!(options.recurse(false));
    }

    #[test]
    fn patterns_match_the_whole_display_name() {
        for (pattern, name, yes) in [
            ("*.txt", "notes.txt", true),
            ("*.txt", "notes.txt.bak", false),
            ("a?b*", "aδb", true),
            ("a?b*", "ab", false),
            ("**a*bc", "abbabc", true),
            ("**a*bc", "abbab", false),
            ("", "file", false),
            ("[one]", "[one]", true),
        ] {
            assert_eq!(
                wildcard(&pattern.chars().collect::<Vec<_>>(), name),
                yes,
                "{pattern:?} / {name:?}"
            );
        }
    }

    #[test]
    fn kinds_distinguish_directories_and_mime_families() {
        assert!(matches_kind("any", "inode/directory", true));
        assert!(matches_kind("folder", "inode/directory", true));
        assert!(!matches_kind("folder", "application/pdf", false));
        assert!(matches_kind("document", "application/pdf", false));
        assert!(matches_kind(
            "archive",
            "application/x-xz-compressed-tar",
            false
        ));
        assert!(matches_kind("image", "image/png", false));
        assert!(matches_kind("application/pdf", "application/pdf", false));
        assert!(!matches_kind("application/pdf", "application/zip", false));
        assert!(!matches_kind("image", "video/mp4", false));
        assert!(matches_kind("audio", "audio/ogg", false));
        assert!(matches_kind("video", "video/mp4", false));
    }
}
