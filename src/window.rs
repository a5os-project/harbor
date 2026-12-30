use crate::{
    details,
    ops::Ops,
    places::{self, Places},
    state::*,
    view::{self, View},
};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    cell::{Cell, LazyCell, OnceCell, RefCell},
    rc::Rc,
};

mod archive;
mod archive_browser;
mod library;
mod panes;
mod project;
mod search;
mod sharing;
mod storage;
mod tools;
use search::Filters;
struct Tab {
    page: adw::TabPage,
    scroll_watch: RefCell<Option<glib::SignalHandlerId>>,
    view: View,
    history: RefCell<History<gio::File>>,
    query: RefCell<String>,
    filters: Cell<(u32, u32)>,
    date: Cell<u32>,
    day: RefCell<Option<glib::DateTime>>,
    contents: Cell<bool>,
    count: Cell<usize>,
    serial: Cell<u64>,
    needs_mount: Cell<bool>,
}
impl Tab {
    fn dir(&self) -> gio::File {
        self.history.borrow().current.clone()
    }
    fn searching(&self) -> bool {
        !self.query.borrow().is_empty() || self.filters.get() != (0, 0)
    }
}

pub(crate) fn breadcrumb_scroll(crumbs: &gtk::Box) -> gtk::ScrolledWindow {
    let viewport = gtk::Viewport::builder()
        .child(crumbs)
        .hscroll_policy(gtk::ScrollablePolicy::Natural)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .child(&viewport)
        .hexpand(true)
        .hscrollbar_policy(gtk::PolicyType::External)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .build();
    // The viewport finishes configuring its adjustment during allocation.
    // Reveal the current folder once that layout has settled.
    scroll.hadjustment().connect_changed(glib::clone!(
        #[weak]
        viewport,
        move |_| {
            let viewport = viewport.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(viewport) = viewport.upgrade()
                    && let Some(current) = viewport.child().and_then(|c| c.last_child())
                {
                    viewport.scroll_to(&current, None);
                }
            });
        }
    ));
    scroll
}

pub(crate) fn breadcrumbs(
    crumbs: &gtk::Box,
    dir: &gio::File,
    wire: impl Fn(&gtk::Button, gio::File),
) {
    while let Some(c) = crumbs.first_child() {
        crumbs.remove(&c);
    }
    let mut path = vec![dir.clone()];
    while path.len() < 128 {
        let f = path.last().unwrap();
        if f.equal(&home()) || f.has_uri_scheme("harbor-tag") {
            break;
        }
        if let Some(p) = f.parent() {
            path.push(p)
        } else {
            break;
        }
    }
    for (i, f) in path.into_iter().rev().enumerate() {
        if i > 0 {
            let arrow = gtk::Image::from_icon_name("go-next-symbolic");
            arrow.add_css_class("separator");
            arrow.set_pixel_size(12);
            crumbs.append(&arrow);
        }
        let btn = gtk::Button::new();
        btn.add_css_class("flat");
        if f.equal(dir) {
            btn.add_css_class("current");
            btn.set_tooltip_text(Some(&format!("{}\nEdit Location (Ctrl+L)", f.parse_name())));
        } else {
            btn.set_tooltip_text(Some(&f.parse_name()));
        }
        let label = gtk::Label::builder()
            .width_chars((name(&f).chars().count() as i32).min(24))
            .label(name(&f))
            .max_width_chars(28)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .build();
        btn.set_child(Some(&label));
        wire(&btn, f);
        crumbs.append(&btn);
    }
}

pub struct Browser {
    window: adw::ApplicationWindow,
    settings: Config,
    split: adw::OverlaySplitView,
    inspector: details::Inspector,
    places: Places,
    panes: panes::Panes,
    pages: RefCell<Vec<Rc<Tab>>>,
    closed: RefCell<Vec<gio::File>>,
    ops: OnceCell<Ops>,
    toast: adw::ToastOverlay,
    bar: gtk::Stack,
    crumbs: gtk::Box,
    compact_location: gtk::Label,
    up: gtk::Button,
    entry: gtk::Entry,
    search: gtk::SearchEntry,
    focus_result: Cell<bool>,
    filterbar: gtk::Box,
    filters: LazyCell<Filters>,
    text_search: gtk::CheckButton,
    scope: gtk::Label,
    reveal: gtk::Button,
    trash_bar: gtk::Box,
    status: gtk::Label,
    back: gtk::Button,
    forward: gtk::Button,
    options: gtk::MenuButton,
    main_menu: gtk::MenuButton,
}
fn button(icon: &str, tip: &str, action: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tip)
        .action_name(format!("win.{action}"))
        .build()
}
fn section(menu: &gio::Menu, entries: &[(&str, &str)]) {
    let part = gio::Menu::new();
    for &(title, act) in entries {
        part.append(Some(title), Some(&format!("win.{act}")));
    }
    menu.append_section(None, &part);
}
const ACTIONS: &[(&str, &[&str])] = &[
    ("new-tab", &["<Ctrl>t"]),
    ("new-window", &["<Ctrl>n"]),
    ("close", &["<Ctrl>w"]),
    ("reopen", &["<Ctrl><Shift>t"]),
    ("back", &["<Alt>Left"]),
    ("forward", &["<Alt>Right"]),
    ("up", &["<Alt>Up"]),
    ("home", &["<Alt>Home"]),
    ("reload", &["F5", "<Ctrl>r"]),
    ("location", &["<Ctrl>l"]),
    ("search", &["<Ctrl>f"]),
    ("search-home", &["<Ctrl><Shift>f"]),
    ("end-search", &[]),
    ("sidebar", &["F9"]),
    ("split", &["F3"]),
    ("switch-pane", &["F6"]),
    ("compare", &["<Ctrl><Shift>F3"]),
    ("copy-across", &[]),
    ("move-across", &[]),
    ("layout", &[]),
    ("grid", &["<Ctrl>1"]),
    ("list", &["<Ctrl>2"]),
    ("hidden", &["<Ctrl>h"]),
    ("zoom-in", &["<Ctrl>plus", "<Ctrl>equal", "<Ctrl>KP_Add"]),
    ("zoom-out", &["<Ctrl>minus", "<Ctrl>KP_Subtract"]),
    ("reset", &["<Ctrl>0"]),
    ("sort-name", &[]),
    ("sort-size", &[]),
    ("sort-modified", &[]),
    ("sort-type", &[]),
    ("sort-created", &[]),
    ("sort-accessed", &[]),
    ("sort-owner", &[]),
    ("sort-group", &[]),
    ("sort-permissions", &[]),
    ("sort-location", &[]),
    ("sort-mime", &[]),
    ("sort-recency", &[]),
    ("sort-deleted", &[]),
    ("extract-to", &[]),
    ("descending", &[]),
    ("folders", &[]),
    ("folder-view", &[]),
    ("bookmark", &["<Ctrl>d"]),
    ("star", &[]),
    ("terminal", &["<Ctrl><Shift>o"]),
    ("copy-path", &["<Ctrl><Shift>c"]),
    ("properties", &["<Alt>Return"]),
    ("close-properties", &[]),
    ("preview", &["space"]),
    ("preview-pane", &["F8"]),
    ("preview-next", &[]),
    ("preview-previous", &[]),
    ("open-with", &[]),
    ("link-target", &[]),
    ("open", &["<Alt>Down"]),
    ("open-tab", &["<Ctrl>Return"]),
    ("open-window", &["<Shift>Return"]),
    ("containing", &["<Ctrl><Shift>r"]),
    ("select-all", &["<Ctrl>a"]),
    ("invert", &["<Ctrl>i"]),
    ("pattern", &["<Ctrl>s"]),
    ("single", &[]),
    ("cut", &["<Ctrl>x"]),
    ("copy", &["<Ctrl>c"]),
    ("paste", &["<Ctrl>v"]),
    ("duplicate", &[]),
    ("link", &["<Ctrl><Shift>m"]),
    ("trash", &["Delete"]),
    ("forget", &[]),
    ("paste-into", &[]),
    ("restore", &[]),
    ("delete", &["<Shift>Delete"]),
    ("empty-trash", &[]),
    ("rename", &["F2"]),
    ("new-folder", &["<Ctrl><Shift>n"]),
    ("new-file", &[]),
    ("compress", &[]),
    ("compress-to", &[]),
    ("extract", &[]),
    ("undo", &["<Ctrl>z"]),
    ("redo", &["<Ctrl><Shift>z"]),
    ("help", &["<Ctrl>question", "F1"]),
    ("about", &[]),
    ("close-other", &[]),
    ("detach", &[]),
    ("pin", &[]),
    ("duplicate-tab", &[]),
    ("preferences", &["<Ctrl>comma"]),
    ("new-selection", &["<Ctrl>g"]),
    ("copy-to", &[]),
    ("move-to", &[]),
    ("email", &[]),
    ("wallpaper", &[]),
    ("transfers", &["<Ctrl><Shift>y"]),
    ("browse-archive", &[]),
    ("workspaces", &["<Ctrl><Alt>w"]),
    ("save-workspace", &["<Ctrl><Shift>s"]),
    ("save-search", &[]),
    ("tags", &[]),
    ("project", &["<Ctrl><Shift>p"]),
    ("versions", &[]),
    ("send-device", &[]),
    ("cloud", &[]),
    ("storage", &[]),
    ("menu", &["F10"]),
];
thread_local! {
    static WINDOWS: RefCell<Vec<std::rc::Weak<Browser>>> = const { RefCell::new(Vec::new()) };
    static MOVING_TABS: RefCell<Vec<Rc<Tab>>> = const { RefCell::new(Vec::new()) };
}

impl Browser {
    pub fn install_accelerators(app: &adw::Application) {
        for &(name, keys) in ACTIONS {
            if !keys.is_empty() {
                app.set_accels_for_action(&format!("win.{name}"), keys);
            }
        }
    }

    pub fn extensions_ready() {
        for b in Self::windows() {
            let settings = b.settings.borrow().clone();
            for tab in b.pages.borrow().iter() {
                Self::layout_tab(tab, &settings);
            }
        }
    }
    fn windows() -> Vec<Rc<Self>> {
        WINDOWS.with_borrow_mut(|windows| {
            windows.retain(|w| w.strong_count() > 0);
            windows
                .iter()
                .filter_map(std::rc::Weak::upgrade)
                .filter(|b| b.window.is_visible())
                .collect()
        })
    }
    pub fn locations() -> Vec<String> {
        let mut dirs = std::collections::BTreeSet::new();
        for b in Self::windows() {
            for tab in b.pages.borrow().iter() {
                dirs.insert(tab.dir().uri().to_string());
            }
        }
        dirs.into_iter().collect()
    }
    fn locations_changed(&self) {
        if let Some(app) = self.window.application() {
            glib::idle_add_local_once(move || crate::desktop::locations_changed(&app));
        }
    }
    fn existing(dir: &gio::File) -> Option<(Rc<Self>, Rc<Tab>)> {
        for b in Self::windows() {
            let found = b
                .pages
                .borrow()
                .iter()
                .find(|t| t.dir().equal(dir) && !t.searching())
                .cloned();
            if let Some(t) = found {
                return Some((b, t));
            }
        }
        None
    }
    pub fn present(app: &adw::Application, settings: Config, files: &[gio::File]) {
        Self::open_locations(app, settings, files, false);
    }

    // Only external requests can mix files and folders. Never stat a path
    // through GVfs FUSE, or block the window on a slow local filesystem.
    fn open_locations(
        app: &adw::Application,
        settings: Config,
        files: &[gio::File],
        new_window: bool,
    ) {
        let app = app.clone();
        let hold = app.hold();
        let files = files.to_vec();
        glib::spawn_future_local(async move {
            let _hold = hold;
            let mut locations = Vec::new();
            for file in files {
                let item = file.has_uri_scheme("file")
                    && !file.equal(&home())
                    && file
                        .query_info_future(
                            "standard::type",
                            gio::FileQueryInfoFlags::NONE,
                            glib::Priority::DEFAULT,
                        )
                        .await
                        .is_ok_and(|i| i.file_type() == gio::FileType::Regular);
                let folder = if item {
                    file.parent().unwrap_or_else(|| file.clone())
                } else {
                    file.clone()
                };
                locations.push((folder, item.then_some(file)));
            }
            if !new_window
                && let [(dir, item)] = locations.as_slice()
                && let Some((b, t)) = Self::existing(dir)
            {
                b.select_tab(&t);
                if let Some(item) = item {
                    t.view.select(std::slice::from_ref(item));
                }
                b.window.present();
                return;
            }
            let dirs = locations
                .iter()
                .map(|(dir, _)| dir.clone())
                .collect::<Vec<_>>();
            let b = Self::show(&app, settings, &dirs);
            for (tab, (_, item)) in b.pages.borrow().iter().zip(locations) {
                if let Some(item) = item {
                    tab.view.select(&[item]);
                }
            }
        });
    }

    pub fn show(app: &adw::Application, settings: Config, files: &[gio::File]) -> Rc<Self> {
        crate::renderer::configure();
        app.set_inactivity_timeout(0);
        let (width, height, show_sidebar, maximize) = {
            let s = settings.borrow();
            (s.width, s.height, s.sidebar, s.maximize)
        };
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Files")
            .default_width(width)
            .default_height(height)
            .width_request(520)
            .height_request(380)
            .build();
        let places = Places::new(window.upcast_ref());
        let sidebar = adw::ToolbarView::new();
        let sh = adw::HeaderBar::new();
        sh.set_show_end_title_buttons(false);
        sh.set_title_widget(Some(
            &gtk::Label::builder()
                .label("Files")
                .css_classes(["harbor-sidebar-title"])
                .build(),
        ));
        sidebar.add_top_bar(&sh);
        sidebar.set_content(Some(&places.widget()));
        let body = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        header.set_show_start_title_buttons(false);
        header.pack_start(&button(
            "sidebar-show-symbolic",
            "Toggle Sidebar (F9)",
            "sidebar",
        ));
        let back = button("go-previous-symbolic", "Back (Alt+Left)", "back");
        let forward = button("go-next-symbolic", "Forward (Alt+Right)", "forward");
        let history = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        back.add_css_class("flat");
        forward.add_css_class("flat");
        history.append(&back);
        history.append(&forward);
        let up = button("go-up-symbolic", "Parent Folder (Alt+Up)", "up");
        up.add_css_class("flat");
        history.append(&up);
        header.pack_start(&history);
        let bar = gtk::Stack::builder()
            .hexpand(true)
            .hhomogeneous(false)
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(130)
            .build();
        let crumbs = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let path = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        path.add_css_class("harbor-path");
        path.set_halign(gtk::Align::Center);
        let scroll = breadcrumb_scroll(&crumbs);
        scroll.set_min_content_width(90);
        scroll.set_max_content_width(640);
        scroll.set_propagate_natural_width(true);
        path.append(&scroll);
        let compact_location = gtk::Label::builder()
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .build();
        let compact_edit = gtk::Button::builder()
            .child(&compact_location)
            .tooltip_text("Edit Location (Ctrl+L)")
            .action_name("win.location")
            .hexpand(true)
            .visible(false)
            .css_classes(["flat", "current"])
            .build();
        path.append(&compact_edit);
        let entry = gtk::Entry::builder()
            .placeholder_text("Path or server address")
            .build();
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Search this folder")
            .search_delay(260)
            .build();
        bar.add_named(&path, Some("path"));
        bar.add_named(&entry, Some("entry"));
        bar.add_named(&search, Some("search"));
        header.set_title_widget(Some(&bar));
        let main_menu = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Main Menu (F10)")
            .build();
        let options = gtk::MenuButton::builder()
            .tooltip_text("View Options (Layout, Sort and Zoom)")
            .build();
        header.pack_end(&main_menu);
        header.pack_end(&options);
        body.add_top_bar(&header);
        let filterbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        filterbar.add_css_class("toolbar");
        let text_search = gtk::CheckButton::with_label("File contents");
        text_search.set_tooltip_text(Some(
            "Search indexed documents, local text, PDFs and Office documents",
        ));
        filterbar.append(&text_search);
        let scope = gtk::Label::builder()
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .hexpand(true)
            .css_classes(["dim-label"])
            .build();
        filterbar.append(&scope);
        let reveal_content = adw::ButtonContent::builder()
            .icon_name("folder-open-symbolic")
            .label("Show in Folder")
            .build();
        let reveal = gtk::Button::builder()
            .child(&reveal_content)
            .tooltip_text("Show in Folder (Ctrl+Shift+R)")
            .action_name("win.containing")
            .build();
        filterbar.append(&reveal);
        filterbar.append(&button(
            "document-save-symbolic",
            "Save Search",
            "save-search",
        ));
        let done = button("window-close-symbolic", "Close Search (Esc)", "end-search");
        filterbar.append(&done);
        filterbar.set_visible(false);
        bar.connect_visible_child_name_notify(glib::clone!(
            #[weak]
            filterbar,
            move |bar| filterbar.set_visible(bar.visible_child_name().as_deref() == Some("search"))
        ));
        body.add_top_bar(&filterbar);
        let trash_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        trash_bar.add_css_class("toolbar");
        trash_bar.append(
            &gtk::Label::builder()
                .label("Trash")
                .hexpand(true)
                .xalign(0.)
                .css_classes(["heading"])
                .build(),
        );
        for (text, action) in [
            ("Restore selected", "win.restore"),
            ("Empty Trash…", "win.empty-trash"),
        ] {
            let button = gtk::Button::builder()
                .label(text)
                .action_name(action)
                .build();
            trash_bar.append(&button);
        }
        trash_bar.set_visible(false);
        body.add_top_bar(&trash_bar);
        body.add_top_bar(&places.network_bar());
        let panes = panes::Panes::new();
        let inspector = details::Inspector::new(&panes.root);
        let compact = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            630.,
            adw::LengthUnit::Sp,
        ));
        compact.add_setter(&inspector.split, "collapsed", Some(&true.to_value()));
        compact.add_setter(&forward, "visible", Some(&false.to_value()));
        compact.add_setter(&reveal_content, "label", Some(&"".to_value()));
        compact.add_setter(&scroll, "visible", Some(&false.to_value()));
        compact.add_setter(&compact_edit, "visible", Some(&true.to_value()));
        let toast = adw::ToastOverlay::new();
        toast.set_child(Some(&inspector.split));
        body.set_content(Some(&toast));
        let status = gtk::Label::builder()
            .visible(false)
            .css_classes(["harbor-status", "dim-label"])
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        body.add_bottom_bar(&status);
        let split = adw::OverlaySplitView::builder()
            .sidebar(&sidebar)
            .content(&body)
            .show_sidebar(show_sidebar)
            .min_sidebar_width(216.)
            .max_sidebar_width(232.)
            .sidebar_width_fraction(0.20)
            .build();
        let bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            800.,
            adw::LengthUnit::Sp,
        ));
        bp.add_setter(&split, "collapsed", Some(&true.to_value()));
        compact.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(bp);
        window.add_breakpoint(compact);
        window.set_content(Some(&split));
        let b = Rc::new(Self {
            window,
            settings,
            split,
            inspector,
            places,
            panes,
            pages: RefCell::default(),
            closed: RefCell::default(),
            ops: OnceCell::new(),
            toast,
            bar,
            crumbs,
            up,
            compact_location,
            entry,
            search,
            focus_result: Cell::default(),
            filterbar,
            filters: LazyCell::new(Filters::new),
            text_search,
            scope,
            reveal,
            status,
            trash_bar,
            back,
            forward,
            options,
            main_menu,
        });
        WINDOWS.with_borrow_mut(|windows| windows.push(Rc::downgrade(&b)));
        b.wire();
        header.pack_end(&b.ops.get().unwrap().progress_button());
        b.wire_navigation();
        for file in files {
            b.add_tab(file.clone());
        }
        if maximize {
            b.window.maximize();
        }
        b.window.present();
        b
    }
    pub fn reveal(app: &adw::Application, settings: Config, files: &[gio::File]) {
        let mut groups: Vec<(gio::File, Vec<gio::File>)> = vec![];
        for file in files {
            let parent = file.parent().unwrap_or_else(|| file.clone());
            if let Some((_, group)) = groups.iter_mut().find(|(p, _)| p.equal(&parent)) {
                group.push(file.clone())
            } else {
                groups.push((parent, vec![file.clone()]));
            }
        }
        groups.retain(|(dir, items)| {
            if let Some((b, t)) = Self::existing(dir) {
                b.select_tab(&t);
                t.view.select(items);
                b.window.present();
                return false;
            }
            true
        });
        if groups.is_empty() {
            return;
        }
        let dirs: Vec<_> = groups.iter().map(|(dir, _)| dir.clone()).collect();
        let b = Self::show(app, settings, &dirs);
        for (t, (_, files)) in b.pages.borrow().iter().zip(groups) {
            t.view.select(&files);
        }
    }
    pub fn show_properties(app: &adw::Application, settings: Config, files: Vec<gio::File>) {
        let Some(first) = files.first() else { return };
        let dir = first.parent().unwrap_or_else(home);
        let b = if let Some((b, t)) = Self::existing(&dir) {
            b.select_tab(&t);
            b
        } else {
            Self::show(app, settings, &[dir])
        };
        b.window.present();
        if let Some(t) = b.active() {
            t.view.select(&files);
        }
        b.properties(files);
    }

    fn properties(&self, files: Vec<gio::File>) {
        if let Some(t) = self.active() {
            self.inspector
                .show_properties(self.parent(), &t.view, t.dir(), files);
        }
    }

    fn close_properties(&self) -> bool {
        if !self.inspector.close_properties() {
            return false;
        }
        if let Some(t) = self.active() {
            self.inspector
                .update(&t.view, &t.dir(), self.settings.borrow().preview_pane);
        }
        true
    }
    pub fn search_home(app: &adw::Application, settings: Config, query: &str) {
        let b = Self::show(app, settings, &[home()]);
        b.action("search");
        b.text_search.set_active(true);
        b.search.set_text(query);
    }
    fn active(&self) -> Option<Rc<Tab>> {
        let page = self.tabs().selected_page()?;
        self.pages.borrow().iter().find(|t| t.page == page).cloned()
    }
    fn parent(&self) -> &gtk::Window {
        self.window.upcast_ref()
    }
    fn notify(&self, msg: &str) {
        self.toast.add_toast(adw::Toast::new(msg));
    }
    fn save(&self) {
        self.places.track_stars(&self.settings.borrow().stars);
        if let Err(e) = self.settings.borrow().save() {
            self.notify(&format!("Could not save preferences: {e}"));
        }
    }
    fn wire(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let settings = self.settings.clone();
        let ops = Ops::new(self.parent(), self.settings.clone(), move |changes| {
            let origin = weak.upgrade();
            let windows = Self::windows();
            let tags_changed = library::remove_tags(&mut settings.borrow_mut(), &changes.removed);
            if tags_changed
                && let Err(e) = settings.borrow().save()
                && let Some(b) = windows.first()
            {
                b.notify(&format!("Could not save tags: {e}"));
            }
            // Refresh independently of the lifetime of the window that started
            // the job. A remote share may have no directory monitor at all.
            let mut parents = std::collections::HashSet::new();
            for f in changes
                .created
                .iter()
                .chain(&changes.removed)
                .chain(changes.renamed.iter().map(|(old, _)| old))
            {
                if let Some(parent) = f.parent() {
                    parents.insert(parent.uri());
                }
            }
            for b in windows {
                for (old, new) in &changes.renamed {
                    b.relocate(old, new);
                }
                let active = origin
                    .as_ref()
                    .filter(|o| Rc::ptr_eq(o, &b))
                    .and_then(|b| b.active());
                for t in b.pages.borrow().iter() {
                    let dir = t.dir();
                    let selected = active.as_ref().is_some_and(|tab| Rc::ptr_eq(tab, t));
                    if parents.contains(&dir.uri())
                        || (selected && (virtual_dir(&dir) || t.searching()))
                        || (tags_changed && dir.has_uri_scheme("harbor-tag"))
                        || (dir.has_uri_scheme("trash") && !changes.removed.is_empty())
                    {
                        let items = if selected {
                            changes
                                .created
                                .iter()
                                .filter(|f| f.parent().is_some_and(|p| p.equal(&dir)))
                                .cloned()
                                .collect::<Vec<_>>()
                        } else {
                            vec![]
                        };
                        // Reconcile ordinary folders like a monitor event. Calling
                        // select() here would transfer keyboard focus to an
                        // inactive pane when its old selection is restored.
                        if items.is_empty() && !virtual_dir(&dir) && !t.searching() {
                            t.view.queue_refresh();
                        } else {
                            b.reload(t);
                            if !items.is_empty() {
                                t.view.select(&items);
                            }
                        }
                    }
                }
            }
        });
        self.ops.set(ops).ok().unwrap();
        let holder = RefCell::new(Some(self.clone()));
        self.window.connect_close_request(move |w| {
            if let Some(b) = holder.take() {
                let (width, height) = w.default_size();
                if width > 0 && height > 0 {
                    let mut s = b.settings.borrow_mut();
                    s.maximize = w.is_maximized();
                    s.width = width;
                    s.height = height;
                }
                b.save();
                b.locations_changed();
            }
            glib::Propagation::Proceed
        });
        let template = gio::SimpleAction::new("template", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        template.connect_activate(move |_, v| {
            if let Some(b) = weak.upgrade()
                && let Some(t) = b.active()
                && let Some(uri) = v.and_then(|x| x.str())
                && !virtual_dir(&t.dir())
            {
                b.ops
                    .get()
                    .unwrap()
                    .transfer(vec![gio::File::for_uri(uri)], t.dir(), false);
            }
        });
        self.window.add_action(&template);
        let script = gio::SimpleAction::new("script", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        script.connect_activate(move |_, v| {
            if let Some(b) = weak.upgrade()
                && let Some(t) = b.active()
                && let Some(uri) = v.and_then(|x| x.str())
            {
                crate::extras::run_script(b.parent(), uri, t.dir(), t.view.selected());
            }
        });
        self.window.add_action(&script);
        let launch = gio::SimpleAction::new("recommended", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        launch.connect_activate(move |_, v| {
            let Some(b) = weak.upgrade() else { return };
            let Some(t) = b.active() else { return };
            let files = t.view.selected();
            let Some(id) = v.and_then(|v| v.str()) else {
                return;
            };
            if files.len() != 1 {
                return;
            }
            if let Some(kind) = t.view.info(&files[0]).and_then(|info| info.content_type())
                && let Some(app) = gio::AppInfo::recommended_for_type(&kind)
                    .into_iter()
                    .find(|app| app.id().as_deref() == Some(id))
            {
                let context = gtk::prelude::WidgetExt::display(&b.window).app_launch_context();
                match app.launch(&files, Some(&context)) {
                    Ok(()) => {
                        gtk::RecentManager::default().add_item(&files[0].uri());
                    }
                    Err(e) => b.notify(e.message()),
                }
            }
        });
        self.window.add_action(&launch);
        let copy_color = gio::SimpleAction::new("copy-color", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        copy_color.connect_activate(move |_, value| {
            if let Some(b) = weak.upgrade()
                && let Some(hex) = value.and_then(|v| v.str())
                && hex.len() == 7
                && hex.starts_with('#')
                && hex[1..].bytes().all(|c| c.is_ascii_hexdigit())
            {
                b.window.clipboard().set_text(hex);
                b.notify(&format!("Copied {hex}"));
                if let Some(tab) = b.active() {
                    // Let the popover finish restoring focus to its button first.
                    glib::idle_add_local_once(move || tab.view.focus_selection());
                }
            }
        });
        self.window.add_action(&copy_color);
        let mut file_actions = Vec::new();
        for &(name, _) in ACTIONS {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(b) = weak.upgrade() {
                    b.action(name)
                }
            });
            self.window.add_action(&action);
            if matches!(
                name,
                "trash"
                    | "delete"
                    | "cut"
                    | "paste"
                    | "undo"
                    | "redo"
                    | "rename"
                    | "copy"
                    | "select-all"
                    | "preview"
            ) {
                file_actions.push(action);
            }
        }
        // An accelerator consumes the key even when its action returns early.
        // Leave text editing to GTK while the location or search field has focus.
        let weak = Rc::downgrade(self);
        self.window.connect_focus_widget_notify(move |window| {
            let Some(b) = weak.upgrade() else { return };
            let editing = gtk::prelude::GtkWindowExt::focus(window)
                .is_some_and(|w| w.is_ancestor(&b.entry) || w.is_ancestor(&b.search));
            for action in &file_actions {
                action.set_enabled(!editing);
            }
        });
        let weak = Rc::downgrade(self);
        self.places.connect(move |event| {
            if let Some(b) = weak.upgrade() {
                match event {
                    places::Event::StarMoved(old, new) => b.relocate(&old, &new),
                    places::Event::StarsChanged => b.refresh_stars(),
                    places::Event::Connecting => {
                        if let Some(t) = b.active() {
                            t.serial.set(t.serial.get() + 1);
                        }
                    }
                    places::Event::Mounted(dir) => {
                        if let Some(t) = b.active().filter(|t| t.dir().equal(&dir)) {
                            b.reload(&t);
                        }
                    }
                    places::Event::Open(dir) => b.go(dir),
                    places::Event::Tab(dir) => b.add_tab(dir),
                    places::Event::Window(dir) => b.spawn(dir),
                    places::Event::Drop(files, dest, moving) => b.drop_files(files, dest, moving),
                    places::Event::EmptyTrash => b.ops.get().unwrap().run(
                        "empty-trash",
                        vec![],
                        gio::File::for_uri("trash:///"),
                    ),
                }
            }
        });
        self.places.track_stars(&self.settings.borrow().stars);
        let menu = gio::Menu::new();
        section(
            &menu,
            &[
                ("Duplicate Tab", "duplicate-tab"),
                ("Move to New Window", "detach"),
                ("Pin or Unpin", "pin"),
            ],
        );
        section(
            &menu,
            &[("Close Other Tabs", "close-other"), ("Close Tab", "close")],
        );
        self.wire_panes(&menu);
        let weak = Rc::downgrade(self);
        self.entry.connect_activate(move |e| {
            if let Some(b) = weak.upgrade()
                && let Some(t) = b.active()
            {
                let text = e.text();
                if !text.is_empty() {
                    b.open(resolve(&t.dir(), &text));
                }
            }
        });
        let weak = Rc::downgrade(self);
        let weak2 = weak.clone();
        self.text_search.connect_toggled(move |check| {
            if let Some(b) = weak2.upgrade()
                && b.showing("search")
                && let Some(t) = b.active()
            {
                t.contents.set(check.is_active());
                if !t.query.borrow().is_empty() {
                    b.reload(&t);
                }
            }
        });
        self.search.connect_changed(glib::clone!(
            #[weak(rename_to = browser)]
            self,
            move |_| browser.focus_result.set(false)
        ));
        self.search.connect_search_changed(move |e| {
            if let Some(b) = weak.upgrade()
                && b.showing("search")
                && let Some(t) = b.active()
            {
                let q = e.text().to_string();
                if *t.query.borrow() != q {
                    t.query.replace(q);
                    b.reload(&t);
                }
            }
        });
        let weak = Rc::downgrade(self);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(move |_, key, _, state| {
            if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::Down)
                && !state.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK)
                && let Some(b) = weak.upgrade()
                && let Some(t) = b.active()
            {
                let text = b.search.text().to_string();
                if text != *t.query.borrow() {
                    t.query.replace(text);
                    b.reload(&t);
                } else if let Some(f) = t.view.focus_first() {
                    if key != gdk::Key::Down {
                        b.open(f);
                    }
                    return glib::Propagation::Stop;
                }
                // Down can arrive during debounce or while the first batch is
                // loading. Never defer opening a file on the user's behalf.
                b.focus_result
                    .set(key == gdk::Key::Down && t.view.is_loading());
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.search.add_controller(keys);
        let weak = Rc::downgrade(self);
        self.search.connect_stop_search(move |_| {
            if let Some(b) = weak.upgrade() {
                b.escape()
            }
        });
        // Replacing a folder's rows can leave the window without a focused
        // child. Handle unclaimed keys here, even while the next folder loads.
        let typing = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        typing.connect_key_pressed(move |_, key, _, state| {
            let Some(b) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if state.intersects(
                gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::ALT_MASK
                    | gdk::ModifierType::SUPER_MASK,
            ) || b.window.visible_dialog().is_some()
                || gtk::prelude::GtkWindowExt::focus(&b.window).is_some_and(|w| {
                    w.is::<gtk::Editable>()
                        || w.is::<gtk::TextView>()
                        || w.ancestor(gtk::Popover::static_type()).is_some()
                })
            {
                return glib::Propagation::Proceed;
            }
            // A global BackSpace accelerator would run before GTK text editing.
            if key == gdk::Key::BackSpace && !state.contains(gdk::ModifierType::SHIFT_MASK) {
                if b.showing("search") {
                    b.search.grab_focus();
                    b.search.set_position(-1);
                    if let Some(text) = b.search.delegate().and_downcast::<gtk::Text>() {
                        text.emit_backspace();
                    }
                } else {
                    b.action("back");
                }
                return glib::Propagation::Stop;
            }
            if let Some(ch) = key.to_unicode()
                && !ch.is_control()
                && !ch.is_whitespace()
            {
                if ch == '/' || ch == '~' {
                    b.action("location");
                    b.entry.set_text(&ch.to_string());
                    b.entry.set_position(-1);
                } else {
                    b.action("search");
                    b.search.set_text(&ch.to_string());
                    b.search.set_position(-1);
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.window.add_controller(typing);
        let cancel = gtk::EventControllerKey::new();
        cancel.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        cancel.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape
                && let Some(b) = weak.upgrade()
                && (b.pages.borrow().iter().any(|t| t.view.cancel_drag())
                    || (b.window.visible_dialog().is_none() && b.close_properties()))
            {
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.window.add_controller(cancel);
        let zoom = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
        );
        zoom.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        zoom.connect_scroll(move |ctrl, _, dy| {
            if ctrl
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK)
                && let Some(b) = weak.upgrade()
            {
                b.action(if dy > 0. { "zoom-out" } else { "zoom-in" });
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.panes.root.add_controller(zoom);
        let escape = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        escape.set_propagation_phase(gtk::PropagationPhase::Capture);
        escape.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Tab
                && let Some(b) = weak.upgrade()
                && let Some(t) = b.active()
            {
                let text = b.entry.text().to_string();
                let dir = t.dir();
                let hidden = b.settings.borrow().hidden;
                let original = text.clone();
                let entry = b.entry.downgrade();
                glib::spawn_future_local(async move {
                    let result = gio::spawn_blocking(move || complete(&dir, &text, hidden)).await;
                    if let Ok(Some(value)) = result
                        && let Some(e) = entry.upgrade()
                        && e.text().as_str() == original
                    {
                        e.set_text(&value);
                        e.set_position(-1);
                    }
                });
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape
                && let Some(b) = weak.upgrade()
            {
                b.escape();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.entry.add_controller(escape);
        let weak = Rc::downgrade(self);
        let mouse = gtk::GestureClick::new();
        mouse.set_button(0);
        mouse.connect_pressed(move |g, _, _, _| {
            if let Some(b) = weak.upgrade() {
                if !b.settings.borrow().extra_buttons {
                    return;
                }
                match g.current_button() {
                    8 => b.action("back"),
                    9 => b.action("forward"),
                    _ => (),
                }
            }
        });
        self.window.add_controller(mouse);
        self.main_menu.set_create_popup_func(glib::clone!(
            #[weak(rename_to = browser)]
            self,
            move |_| browser.build_main_menu()
        ));
        self.options.set_create_popup_func(glib::clone!(
            #[weak(rename_to = browser)]
            self,
            move |_| browser.build_view_menu()
        ));
    }
    fn relocate(self: &Rc<Self>, old: &gio::File, new: &gio::File) {
        if old.equal(new) {
            return;
        }
        self.places.relocate(old, new);
        let mut config = self.settings.borrow_mut();
        let stars = config
            .stars
            .iter()
            .map(|u| {
                relocated(&gio::File::for_uri(u), old, new)
                    .map_or_else(|| u.clone(), |f| f.uri().to_string())
            })
            .collect();
        let saved_moved = library::relocate_saved(&mut config, old, new);
        let changed = config.move_views(old, new) || config.stars != stars || saved_moved;
        config.stars = stars;
        drop(config);
        if changed {
            self.save();
        }
        let mut resync = false;
        for t in self.pages.borrow().iter() {
            let mut h = t.history.borrow_mut();
            let History { back, forward, .. } = &mut *h;
            for item in back.iter_mut().chain(forward) {
                if let Some(f) = relocated(item, old, new) {
                    *item = f;
                }
            }
            let moved = relocated(&h.current, old, new);
            let refresh = moved.is_some()
                || (changed
                    && (h.current.has_uri_scheme("starred")
                        || h.current.has_uri_scheme("harbor-tag")));
            if let Some(f) = moved {
                h.current = f;
                resync |= t.page.is_selected();
            }
            drop(h);
            if refresh {
                self.reload(t);
            }
        }
        if resync {
            self.sync();
        }
    }
    fn refresh_stars(&self) {
        self.places.track_stars(&self.settings.borrow().stars);
        for tab in self.pages.borrow().iter() {
            if tab.dir().has_uri_scheme("starred") {
                self.reload(tab);
            }
        }
    }
    fn drop_files(&self, files: Vec<gio::File>, dest: gio::File, action: view::DropAction) {
        if dest.has_uri_scheme("trash") {
            self.ops.get().unwrap().run("trash", files, dest);
        } else if dest.has_uri_scheme("starred") {
            self.places
                .set_starred(&mut self.settings.borrow_mut().stars, &files, true);
            self.save();
            for window in Self::windows() {
                window.refresh_stars();
            }
            self.notify("Added to Favorites");
        } else if !virtual_dir(&dest) {
            match action {
                view::DropAction::Link => self.ops.get().unwrap().run("link", files, dest),
                _ => {
                    self.ops
                        .get()
                        .unwrap()
                        .transfer(files, dest, action == view::DropAction::Move)
                }
            }
        }
    }
    fn spawn(&self, dir: gio::File) {
        if let Some(app) = self.window.application().and_downcast::<adw::Application>() {
            Self::show(&app, self.settings.clone(), &[dir]);
        }
    }
    fn add_tab(self: &Rc<Self>, dir: gio::File) {
        let view = View::new();
        let widget = view.widget();
        let page = self.tabs().append(&widget);
        let t = Rc::new(Tab {
            page,
            scroll_watch: RefCell::default(),
            view,
            history: RefCell::new(History::new(dir.clone())),
            query: RefCell::default(),
            filters: Cell::new((0, 0)),
            date: Cell::new(self.settings.borrow().date_field),
            day: RefCell::default(),
            contents: Cell::new(self.settings.borrow().default_contents),
            count: Cell::new(0),
            serial: Cell::new(0),
            needs_mount: Cell::default(),
        });
        self.wire_tab(&t);
        self.pages.borrow_mut().push(t.clone());
        self.tabs().set_selected_page(&t.page);
        self.sync();
        self.reload(&t);
    }
    fn wire_tab(self: &Rc<Self>, t: &Rc<Tab>) {
        self.link_scroll(t);
        let weak = Rc::downgrade(self);
        let tab = Rc::downgrade(t);
        t.view.connect(move |event| {
            let (Some(b), Some(t)) = (weak.upgrade(), tab.upgrade()) else {
                return;
            };
            match event {
                view::Event::Changed(n) => {
                    t.count.set(n);
                    if Some(&t.page) == b.tabs().selected_page().as_ref() {
                        b.status(&t);
                        if (n > 0 || !t.view.is_loading())
                            && b.focus_result.take()
                            && b.showing("search")
                            && b.search.focus_child().is_some()
                        {
                            t.view.focus_first();
                        }
                    }
                }
                view::Event::NeedsMount(dir) => {
                    // Restored background tabs must not open login prompts.
                    if t.dir().equal(&dir) {
                        if b.tabs().selected_page().as_ref() == Some(&t.page) {
                            b.places.remount(dir);
                        } else {
                            t.needs_mount.set(true);
                        }
                    }
                }
                view::Event::Listed(dir) => b.places.record_listing(&dir, &t.view),
                view::Event::Moved(old, new) => b.relocate(&old, &new),
                view::Event::Open(f) => b.open(f),
                view::Event::OpenSelection => b.action("open"),
                view::Event::Hover(f) => {
                    if t.page.is_selected() {
                        b.navigate(&t, f);
                    }
                }
                view::Event::Sort(key) => {
                    let same = b.settings.borrow().order(&t.dir()).0 == key;
                    if same {
                        b.action("descending")
                    } else if key.starts_with("extension:") {
                        b.change(|s| s.sort_by(&t.dir(), &format!("sort-{key}")));
                    } else {
                        b.action(&format!("sort-{key}"))
                    }
                }
                view::Event::Tab(f) => {
                    if !t.view.is_folder(&f) {
                        b.launch(f)
                    } else {
                        b.add_tab(f)
                    }
                }
                view::Event::Context(widget, x, y) => b.context(&widget, x, y),
                view::Event::Drop(files, dest, moving) => b.drop_files(files, dest, moving),
            }
        });
    }
    fn go(self: &Rc<Self>, dir: gio::File) {
        if let Some(t) = self.active() {
            self.navigate(&t, dir);
        }
    }

    fn navigate(self: &Rc<Self>, t: &Tab, dir: gio::File) {
        let old = t.dir();
        let returning = old.parent().is_some_and(|p| p.equal(&dir));
        if !old.equal(&dir) {
            t.history.borrow_mut().go(dir);
        }
        t.filters.set((0, 0));
        t.view.clear_filter();
        t.query.borrow_mut().clear();
        t.serial.set(t.serial.get() + 1);
        if self.split.is_collapsed() {
            self.split.set_show_sidebar(false);
        }
        let active = self.tabs().selected_page().as_ref() == Some(&t.page);
        if active {
            self.sync();
        } else {
            self.sync_panes();
        }
        self.reload(t);
        if returning {
            t.view.select(&[old]);
        }
        if active {
            t.view.focus_folder();
        }
    }
    fn open(self: &Rc<Self>, file: gio::File) {
        self.places.cancel_connection();
        let Some(t) = self.active() else { return };
        if file.has_uri_scheme("starred") || file.has_uri_scheme("harbor-tag") {
            self.go(file);
            return;
        }
        let serial = t.serial.get() + 1;
        t.serial.set(serial);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Some(b) = weak.upgrade() else { return };
            let query = || {
                file.query_info_future(
                    "standard::type,standard::is-symlink",
                    gio::FileQueryInfoFlags::NONE,
                    glib::Priority::DEFAULT,
                )
            };
            let mut r = query().await;
            if t.serial.get() != serial || !b.active().is_some_and(|tab| Rc::ptr_eq(&tab, &t)) {
                return;
            }
            if matches!(&r,Err(e) if crate::places::needs_mount(e)) {
                let op = gtk::MountOperation::new(Some(b.parent()));
                match file
                    .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&op))
                    .await
                {
                    Ok(()) => r = query().await,
                    Err(e) => {
                        b.notify(e.message());
                        return;
                    }
                }
            }
            if t.serial.get() != serial || b.tabs().selected_page().as_ref() != Some(&t.page) {
                return;
            }
            match r {
                Ok(info)
                    if matches!(
                        info.file_type(),
                        gio::FileType::Directory | gio::FileType::Mountable
                    ) =>
                {
                    b.go(file)
                }
                Ok(info)
                    if info.file_type() == gio::FileType::Regular
                        && !info.boolean("standard::is-symlink")
                        && !virtual_dir(&file)
                        && b.settings.borrow().extract_on_open
                        && crate::ops::opens_as_archive(&name(&file)) =>
                {
                    if let Some(dir) = file.parent() {
                        b.ops.get().unwrap().run("extract", vec![file], dir);
                    }
                }
                Ok(_) => {
                    b.escape();
                    b.launch(file);
                }
                Err(e) => b.notify(e.message()),
            }
        });
    }
    fn launch(self: &Rc<Self>, file: gio::File) {
        let weak = Rc::downgrade(self);
        let ctx = gtk::prelude::WidgetExt::display(&self.window).app_launch_context();
        glib::spawn_future_local(async move {
            match gio::AppInfo::launch_default_for_uri_future(&file.uri(), Some(&ctx)).await {
                Ok(()) => {
                    gtk::RecentManager::default().add_item(&file.uri());
                }
                Err(e) => {
                    if let Some(b) = weak.upgrade() {
                        if e.matches(gio::IOErrorEnum::NotSupported) {
                            details::open_with(b.parent(), vec![file]);
                        } else {
                            b.notify(e.message());
                        }
                    }
                }
            }
        });
    }
    fn layout_tab(t: &Tab, s: &Settings) {
        let view = s.folder_view(&t.dir());
        let mut columns = view.columns;
        for c in crate::extensions::columns() {
            if c.enabled(&columns) && !columns.contains(&c.id()) {
                columns.push(c.id());
            }
        }
        let special = if t.dir().has_uri_scheme("trash") {
            Some("deleted")
        } else if t.dir().has_uri_scheme("recent") {
            Some("recency")
        } else {
            None
        };
        if let Some(key) = special
            && !columns.iter().any(|c| c == key)
        {
            columns.insert(0, key.into());
        }
        t.view.configure(
            &columns,
            s.thumbnails,
            s.max_mib,
            s.counts,
            s.tree,
            &s.recursion,
        );
        t.view.set_captions(&s.captions);
        t.view.set_detailed_dates(s.detailed_dates);
        t.view.set_single_click(s.single);
        t.view.set_hover(s.hover);
        t.view.set_layout(
            view.list,
            view.zoom,
            &view.order.0,
            view.order.1,
            s.folders_first,
        );
    }
    fn reload(&self, t: &Tab) {
        t.needs_mount.set(false);
        let dir = t.dir();
        let s = self.settings.borrow().clone();
        Self::layout_tab(t, &s);
        let q = t.query.borrow().clone();
        if dir.has_uri_scheme("harbor-tag") {
            let files = s
                .tags
                .get(&name(&dir))
                .into_iter()
                .flatten()
                .map(|u| gio::File::for_uri(u))
                .collect();
            t.view.load_files(&dir, files, &q, t.contents.get());
        } else if dir.has_uri_scheme("starred") {
            t.view.load_files(
                &dir,
                self.places
                    .starred(&s.stars)
                    .iter()
                    .map(|u| gio::File::for_uri(u))
                    .collect(),
                &q,
                t.contents.get(),
            );
        } else {
            t.view.load(
                &dir,
                &q,
                s.hidden,
                t.contents.get(),
                t.filters.get() != (0, 0),
            );
        }
        t.page.set_title(&if q.is_empty() {
            name(&dir)
        } else {
            format!("Search: {q}")
        });
        t.page
            .set_tooltip(&glib::markup_escape_text(&dir.parse_name()));
    }
    fn showing(&self, which: &str) -> bool {
        self.bar.visible_child_name().as_deref() == Some(which)
    }
    fn show_location(&self, dir: &gio::File) {
        if self.settings.borrow().location_entry {
            self.entry.set_text(&dir.parse_name());
            self.entry.set_position(-1);
            self.bar.set_visible_child_name("entry");
        } else {
            self.bar.set_visible_child_name("path");
        }
    }
    fn escape(&self) {
        if let Some(t) = self.active() {
            self.show_location(&t.dir());
            if t.searching() {
                t.filters.set((0, 0));
                t.view.clear_filter();
                t.query.borrow_mut().clear();
                self.reload(&t);
            }
            t.view.focus_folder();
        }
    }
    fn show_search(self: &Rc<Self>, t: &Tab) {
        self.places.cancel_connection();
        // The filters enumerate all registered MIME types and build a calendar.
        // Leave them out of folder windows until the first search in each one.
        if self.filters.button.parent().is_none() {
            self.filterbar.prepend(&self.filters.button);
            self.filters.connect(self);
        }
        // Restore while the search bar is hidden. Replacing the entry text can
        // synchronously emit search-changed with an empty intermediate value.
        self.text_search.set_active(t.contents.get());
        self.filters.sync(t);
        let query = t.query.borrow().clone();
        if self.search.text().as_str() != query {
            self.search.set_text(&query);
        }
        self.bar.set_visible_child_name("search");
    }
    fn sync(self: &Rc<Self>) {
        self.focus_result.set(false);
        self.sync_panes();
        let Some(t) = self.active() else { return };
        let dir = t.dir();
        self.window
            .set_title(Some(&format!("{} — Files", name(&dir))));
        self.update_layout_icon();
        self.places.set_location(&dir);
        self.up
            .set_sensitive(!dir.has_uri_scheme("harbor-tag") && dir.parent().is_some());
        self.compact_location.set_label(&name(&dir));
        self.scope.set_tooltip_text(Some(&dir.parse_name()));
        self.locations_changed();
        self.trash_bar.set_visible(dir.has_uri_scheme("trash"));
        self.back.set_sensitive(!t.history.borrow().back.is_empty());
        self.forward
            .set_sensitive(!t.history.borrow().forward.is_empty());
        self.show_location(&dir);
        if t.searching() {
            self.show_search(&t);
        }
        breadcrumbs(&self.crumbs, &dir, |btn, f| {
            self.wire_path(btn, &f);
            if f.equal(&dir) {
                btn.set_action_name(Some("win.location"));
                return;
            }
            let weak = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(b) = weak.upgrade() {
                    b.go(f.clone());
                }
            });
        });
        self.status(&t);
        if t.needs_mount.take() {
            self.places.remount(dir);
        }
    }
    fn status(&self, t: &Tab) {
        self.inspector
            .update(&t.view, &t.dir(), self.settings.borrow().preview_pane);
        let selected = t.view.selection_count();
        let n = t.count.get();
        let searching = t.searching();
        let folder = self.compact_location.label();
        self.scope.set_label(&if searching {
            format!("{n} result{} in {folder}", if n == 1 { "" } else { "s" })
        } else {
            format!("In {folder}")
        });
        self.reveal.set_sensitive(
            searching
                && selected == 1
                && t.view
                    .selected_rows()
                    .next()
                    .is_some_and(|(file, _)| file.parent().is_some()),
        );
        self.status.set_visible(selected > 1);
        if selected > 1 {
            let mut text = format!("{selected} of {n} selected");
            if let Some(bytes) = t.view.selected_size() {
                text.push_str(&format!("   ·   {}", glib::format_size(bytes)));
            }
            self.status.set_text(&text);
        }
    }
    fn update_layout_icon(&self) {
        let Some(t) = self.active() else { return };
        let view = self.settings.borrow().folder_view(&t.dir());
        self.options.set_icon_name(if view.list {
            "view-list-symbolic"
        } else {
            "view-grid-symbolic"
        });
    }
    fn build_main_menu(&self) {
        let s = self.settings.borrow();
        let menu = gio::Menu::new();
        section(
            &menu,
            &[
                ("New Tab", "new-tab"),
                ("New Window", "new-window"),
                ("Reopen Closed Tab", "reopen"),
                ("Search This Folder", "search"),
                ("Search Home", "search-home"),
                ("Split View", "split"),
            ],
        );
        let tools = gio::Menu::new();
        section(
            &tools,
            &[
                ("Workspaces…", "workspaces"),
                ("Save Workspace…", "save-workspace"),
            ],
        );
        if self.showing("search") {
            section(&tools, &[("Save Search…", "save-search")]);
        }
        section(
            &tools,
            &[
                ("Project…", "project"),
                ("Storage Analysis…", "storage"),
                ("Cloud Folders…", "cloud"),
                ("Open in Terminal", "terminal"),
            ],
        );
        menu.append_submenu(Some("Tools"), &tools);
        section(
            &menu,
            &[
                ("New Folder…", "new-folder"),
                ("New File…", "new-file"),
                ("Add Bookmark", "bookmark"),
                ("Transfers…", "transfers"),
            ],
        );
        let edit = gio::Menu::new();
        section(&edit, &[("Undo", "undo"), ("Redo", "redo")]);
        section(
            &edit,
            &[
                ("Select All", "select-all"),
                ("Invert Selection", "invert"),
                ("Select by Pattern…", "pattern"),
            ],
        );
        menu.append_submenu(Some("Edit"), &edit);
        section(
            &menu,
            &[
                (
                    if s.hidden {
                        "Hide Hidden Files"
                    } else {
                        "Show Hidden Files"
                    },
                    "hidden",
                ),
                (
                    if s.preview_pane {
                        "Hide Preview Pane"
                    } else {
                        "Show Preview Pane"
                    },
                    "preview-pane",
                ),
                ("Refresh", "reload"),
                ("Preferences", "preferences"),
                ("Keyboard Shortcuts", "help"),
                ("About Files", "about"),
            ],
        );
        self.main_menu.set_menu_model(Some(&menu));
    }
    fn build_view_menu(&self) {
        let Some(t) = self.active() else { return };
        let s = self.settings.borrow();
        let dir = t.dir();
        let view = s.folder_view(&dir);
        let menu = gio::Menu::new();
        let layout = gio::MenuItem::new(None, None);
        layout.set_attribute_value("custom", Some(&"layout".to_variant()));
        menu.append_item(&layout);
        section(
            &menu,
            &[
                ("Zoom In", "zoom-in"),
                (&format!("Reset Zoom ({} px)", view.zoom), "reset"),
                ("Zoom Out", "zoom-out"),
            ],
        );
        let (order, descending) = s.order(&dir);
        let sorts = gio::Menu::new();
        for (id, label) in [
            ("name", "Name"),
            ("size", "Size"),
            ("modified", "Modified"),
            ("type", "Type"),
            ("created", "Created"),
            ("accessed", "Accessed"),
            ("deleted", "Deleted"),
            ("recency", "Last Used"),
        ] {
            if (id == "deleted" && !dir.has_uri_scheme("trash"))
                || (id == "recency" && !dir.has_uri_scheme("recent"))
            {
                continue;
            }
            sorts.append(
                Some(&format!(
                    "{}{}",
                    if order == id { "✓  " } else { "" },
                    label
                )),
                Some(&format!("win.sort-{id}")),
            );
        }
        menu.append_section(Some("Sort By"), &sorts);
        section(
            &menu,
            &[
                (
                    if descending {
                        "✓  Descending"
                    } else {
                        "Descending"
                    },
                    "descending",
                ),
                (
                    if s.folders_first {
                        "✓  Folders First"
                    } else {
                        "Folders First"
                    },
                    "folders",
                ),
            ],
        );
        if dir.has_uri_scheme("file") {
            let label = if s.folder_views.contains_key(dir.uri().as_str()) {
                "Use Shared View Settings"
            } else {
                "Remember View for This Folder"
            };
            section(&menu, &[(label, "folder-view")]);
        }
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        let layouts = gtk::Box::builder()
            .homogeneous(true)
            .css_classes(["linked"])
            .margin_top(4)
            .margin_bottom(4)
            .margin_start(6)
            .margin_end(6)
            .build();
        let choice = |label: &str, icon: &str, action: &str, key: &str| {
            let content = adw::ButtonContent::builder()
                .icon_name(icon)
                .label(label)
                .build();
            let button = gtk::ToggleButton::builder()
                .child(&content)
                .action_name(action)
                .tooltip_text(format!("{label} View ({key})"))
                .build();
            let weak = popover.downgrade();
            button.connect_clicked(move |_| {
                if let Some(menu) = weak.upgrade() {
                    menu.popdown();
                }
            });
            layouts.append(&button);
            button
        };
        let list = choice("List", "view-list-symbolic", "win.list", "Ctrl+2");
        let grid = choice("Grid", "view-grid-symbolic", "win.grid", "Ctrl+1");
        grid.set_group(Some(&list));
        let active = if view.list { &list } else { &grid };
        active.set_active(true);
        active.add_css_class("suggested-action");
        popover.add_child(&layouts, "layout");
        self.options.set_popover(Some(&popover));
    }
    fn context(&self, widget: &gtk::Widget, x: f64, y: f64) {
        let Some(t) = self.active() else { return };
        let (sel, folders): (Vec<_>, Vec<_>) = t.view.selected_rows().unzip();
        let menu = gio::Menu::new();
        if sel.is_empty() {
            if t.dir().has_uri_scheme("trash") {
                section(&menu, &[("Empty Trash…", "empty-trash")]);
            } else if !virtual_dir(&t.dir()) {
                let templates = gio::Menu::new();
                for (title, file) in crate::extras::templates() {
                    let item = gio::MenuItem::new(Some(&title), None);
                    item.set_action_and_target_value(
                        Some("win.template"),
                        Some(&file.uri().as_str().to_variant()),
                    );
                    templates.append_item(&item);
                }
                if templates.n_items() > 0 {
                    menu.append_submenu(Some("New Document"), &templates);
                }
                section(
                    &menu,
                    &[
                        ("New Folder…", "new-folder"),
                        ("New File…", "new-file"),
                        ("Paste", "paste"),
                        ("Open in Terminal", "terminal"),
                    ],
                );
            }
            section(
                &menu,
                &[
                    ("Select All", "select-all"),
                    ("Refresh", "reload"),
                    ("Properties", "properties"),
                ],
            );
        } else if sel.iter().any(|f| f.has_uri_scheme("trash")) {
            section(
                &menu,
                &[
                    ("Restore", "restore"),
                    ("Delete Permanently…", "delete"),
                    ("Properties", "properties"),
                ],
            );
        } else {
            section(
                &menu,
                &[
                    ("Open", "open"),
                    ("Open With…", "open-with"),
                    ("Preview", "preview"),
                ],
            );
            if sel.len() == 1
                && let Some(info) = t.view.info(&sel[0])
            {
                if info.file_type() == gio::FileType::Regular
                    && !info.is_symlink()
                    && sel[0].has_uri_scheme("file")
                    && crate::ops::browse::supported(&name(&sel[0]))
                {
                    section(&menu, &[("Browse Archive…", "browse-archive")]);
                }
                if info.boolean("standard::is-symlink") && sel[0].is_native() {
                    section(&menu, &[("Show Link Target", "link-target")]);
                }
                if info.file_type() == gio::FileType::Regular
                    && let Some(kind) = info.content_type()
                {
                    let choices = gio::Menu::new();
                    for app in gio::AppInfo::recommended_for_type(&kind)
                        .into_iter()
                        .filter(|a| a.should_show())
                        .take(6)
                    {
                        let Some(id) = app.id() else { continue };
                        let item = gio::MenuItem::new(Some(&app.display_name()), None);
                        if let Some(icon) = app.icon() {
                            item.set_icon(&icon);
                        }
                        item.set_action_and_target_value(
                            Some("win.recommended"),
                            Some(&id.to_variant()),
                        );
                        choices.append_item(&item);
                    }
                    if choices.n_items() > 0 {
                        menu.append_submenu(Some("Recommended Applications"), &choices);
                    }
                }
                if folders[0] {
                    section(
                        &menu,
                        &[
                            ("Paste Into Folder", "paste-into"),
                            ("Open in New Tab", "open-tab"),
                            ("Open in New Window", "open-window"),
                            ("Add Bookmark", "bookmark"),
                            ("Open in Terminal", "terminal"),
                        ],
                    );
                }
                if t.searching() || virtual_dir(&t.dir()) {
                    section(&menu, &[("Show in Folder", "containing")]);
                }
            }
            section(
                &menu,
                &[
                    ("Cut", "cut"),
                    ("Copy", "copy"),
                    ("Copy Location", "copy-path"),
                    ("Rename…", "rename"),
                ],
            );
            if sel.len() > 1 && !virtual_dir(&t.dir()) {
                section(&menu, &[("New Folder with Selection…", "new-selection")]);
            }
            let more = gio::Menu::new();
            section(
                &more,
                &[
                    ("Copy to…", "copy-to"),
                    ("Move to…", "move-to"),
                    ("Email…", "email"),
                ],
            );
            if sel.len() == 1
                && ["jpg", "jpeg", "png", "webp", "bmp", "tiff"]
                    .iter()
                    .any(|e| name(&sel[0]).to_lowercase().ends_with(&format!(".{e}")))
            {
                section(&more, &[("Set as Wallpaper…", "wallpaper")]);
            }
            if sel.iter().all(|f| f.has_uri_scheme("file")) {
                section(&more, &[("Tags…", "tags")]);
                if !folders.contains(&true) {
                    section(&more, &[("Send to Device…", "send-device")]);
                }
                if folders.len() == 1 {
                    if folders[0] {
                        section(
                            &more,
                            &[("Project…", "project"), ("Storage Analysis…", "storage")],
                        );
                    } else {
                        section(&more, &[("Previous Versions…", "versions")]);
                    }
                }
            }
            let stars = self.places.starred(&self.settings.borrow().stars);
            let starred = sel.iter().all(|f| stars.contains(f.uri().as_str()));
            if !virtual_dir(&t.dir()) {
                section(
                    &more,
                    &[("Duplicate", "duplicate"), ("Compress…", "compress")],
                );
                if !t.dir().has_uri_scheme("file") {
                    section(&more, &[("Compress to…", "compress-to")]);
                }
                if self.settings.borrow().show_link && sel.iter().all(|f| f.is_native()) {
                    section(&more, &[("Create Link", "link")]);
                }
            }
            if !folders.contains(&true) && sel.iter().all(|f| crate::ops::can_extract(&name(f))) {
                if !virtual_dir(&t.dir()) {
                    section(
                        &menu,
                        &[("Extract Here", "extract"), ("Extract to…", "extract-to")],
                    );
                } else {
                    section(&menu, &[("Extract to…", "extract-to")]);
                }
            }
            if self.settings.borrow().permanent {
                section(&more, &[("Delete Permanently…", "delete")]);
            }
            menu.append_submenu(Some("More Actions"), &more);
            if t.dir().has_uri_scheme("recent") {
                section(&menu, &[("Remove from Recent", "forget")]);
            }
            section(
                &menu,
                &[
                    (
                        if starred {
                            "Remove from Favorites"
                        } else {
                            "Add to Favorites"
                        },
                        "star",
                    ),
                    ("Move to Trash", "trash"),
                    ("Properties", "properties"),
                ],
            );
        }
        let scripts = gio::Menu::new();
        for (name, file) in crate::extras::scripts() {
            let item = gio::MenuItem::new(Some(&name), None);
            item.set_action_and_target_value(
                Some("win.script"),
                Some(&file.uri().as_str().to_variant()),
            );
            scripts.append_item(&item);
        }
        if scripts.n_items() > 0 {
            menu.append_submenu(Some("Scripts"), &scripts);
        }
        let pop = Self::popup(widget, &menu, x, y);
        crate::extensions::menu(&pop, &menu, self.parent(), &sel, &t.dir());
    }
    fn history_menu(self: &Rc<Self>, button: &gtk::Button, forward: bool) {
        let click = gtk::GestureClick::new();
        click.set_button(3);
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |g, _, x, y| {
            let (Some(b), Some(btn)) = (weak.upgrade(), g.widget()) else {
                return;
            };
            let Some(t) = b.active() else { return };
            let h = t.history.borrow();
            let entries = if forward { &h.forward } else { &h.back };
            let menu = gio::Menu::new();
            for (step, dir) in entries.iter().rev().take(40).enumerate() {
                let item = gio::MenuItem::new(Some(&name(dir)), None);
                item.set_action_and_target_value(
                    Some("win.history"),
                    Some(&(forward, step as u32 + 1).to_variant()),
                );
                menu.append_item(&item);
            }
            if menu.n_items() > 0 {
                Self::popup(&btn, &menu, x, y);
            }
        });
        button.add_controller(click);
    }

    fn wire_path(self: &Rc<Self>, button: &gtk::Button, dir: &gio::File) {
        let middle = gtk::GestureClick::new();
        middle.set_button(2);
        let weak = Rc::downgrade(self);
        let f = dir.clone();
        middle.connect_released(move |_, _, _, _| {
            if let Some(b) = weak.upgrade() {
                b.add_tab(f.clone());
            }
        });
        button.add_controller(middle);
        let click = gtk::GestureClick::new();
        click.set_button(3);
        let file = dir.clone();
        click.connect_pressed(move |g, _, x, y| {
            let Some(widget) = g.widget() else { return };
            let menu = gio::Menu::new();
            for (label, cmd) in [
                ("Open in New Tab", "tab"),
                ("Open in New Window", "window"),
                ("Copy Location", "copy"),
                ("Add Bookmark", "bookmark"),
                ("Paste Into Folder", "paste"),
                ("Properties", "properties"),
            ] {
                if virtual_dir(&file) && matches!(cmd, "paste" | "bookmark" | "properties") {
                    continue;
                }
                let item = gio::MenuItem::new(Some(label), None);
                item.set_action_and_target_value(
                    Some("win.path-action"),
                    Some(&(cmd, file.uri().as_str()).to_variant()),
                );
                menu.append_item(&item);
            }
            Self::popup(&widget, &menu, x, y);
        });
        button.add_controller(click);
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), view::drop_actions());
        let target = dir.clone();
        let weak = Rc::downgrade(self);
        drop.connect_drop(move |d, value, _, _| {
            let Ok(list) = value.get::<gdk::FileList>() else {
                return false;
            };
            let weak = weak.clone();
            view::dispatch_drop(
                d,
                list.files(),
                target.clone(),
                move |files, dest, action| {
                    if let Some(b) = weak.upgrade() {
                        b.drop_files(files, dest, action);
                    }
                },
            )
        });
        button.add_controller(drop);
    }
    fn popup(widget: &gtk::Widget, menu: &gio::Menu, x: f64, y: f64) -> gtk::PopoverMenu {
        let pop = gtk::PopoverMenu::from_model(Some(menu));
        pop.set_has_arrow(false);
        pop.set_parent(widget);
        pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        // GTK still needs the window's action group after emitting closed.
        pop.connect_closed(|p| {
            let pop = p.clone();
            glib::idle_add_local_once(move || pop.unparent());
        });
        pop.popup();
        pop
    }
    fn step(self: &Rc<Self>, forward: bool, steps: u32) {
        let Some(t) = self.active() else { return };
        let old = t.dir();
        let mut h = t.history.borrow_mut();
        let previous = if forward { &h.forward } else { &h.back };
        if steps == 0 || steps as usize > previous.len() {
            return;
        }
        for _ in 0..steps {
            h.step(forward);
        }
        drop(h);
        t.serial.set(t.serial.get() + 1);
        t.filters.set((0, 0));
        t.view.clear_filter();
        t.query.borrow_mut().clear();
        self.sync();
        self.reload(&t);
        if old.parent().is_some_and(|p| p.equal(&t.dir())) {
            t.view.select(&[old]);
        }
    }
    fn wire_navigation(self: &Rc<Self>) {
        self.history_menu(&self.back, false);
        self.history_menu(&self.forward, true);
        let history = gio::SimpleAction::new(
            "history",
            Some(<(bool, u32)>::static_variant_type().as_ref()),
        );
        let weak = Rc::downgrade(self);
        history.connect_activate(move |_, v| {
            if let Some(b) = weak.upgrade()
                && let Some((forward, steps)) = v.and_then(|v| v.get::<(bool, u32)>())
            {
                b.step(forward, steps)
            }
        });
        self.window.add_action(&history);
        let path = gio::SimpleAction::new(
            "path-action",
            Some(<(String, String)>::static_variant_type().as_ref()),
        );
        let weak = Rc::downgrade(self);
        path.connect_activate(move |_, v| {
            let Some(b) = weak.upgrade() else { return };
            let Some((cmd, uri)) = v.and_then(|v| v.get::<(String, String)>()) else {
                return;
            };
            let dir = gio::File::for_uri(&uri);
            match cmd.as_str() {
                "tab" => b.add_tab(dir),
                "window" => b.spawn(dir),
                "bookmark" => b.places.bookmark(&dir),
                "paste" => b.ops.get().unwrap().run("paste", vec![], dir),
                "properties" => b.properties(vec![dir]),
                "copy" => b.window.clipboard().set_text(&dir.parse_name()),
                _ => {}
            }
        });
        self.window.add_action(&path);
    }
    fn wire_strip(self: &Rc<Self>, strip: &adw::TabBar) {
        strip.setup_extra_drop_target(view::drop_actions(), &[gdk::FileList::static_type()]);
        let weak = Rc::downgrade(self);
        strip.connect_extra_drag_drop(move |bar, page, value| {
            let Some(b) = weak.upgrade() else {
                return false;
            };
            let Ok(list) = value.get::<gdk::FileList>() else {
                return false;
            };
            let Some(dir) = b
                .pages
                .borrow()
                .iter()
                .find(|t| t.page == *page)
                .map(|t| t.dir())
            else {
                return false;
            };
            let files = list.files();
            if files.is_empty() || files.iter().any(|f| f.equal(&dir)) {
                return false;
            }
            let keys = gtk::prelude::WidgetExt::display(bar)
                .default_seat()
                .and_then(|s| s.keyboard())
                .map_or(gdk::ModifierType::empty(), |k| k.modifier_state());
            let weak = Rc::downgrade(&b);
            view::resolve_drop(
                Some(b.parent()),
                files,
                dir,
                view::drop_actions(),
                keys,
                move |files, dest, action| {
                    if let Some(b) = weak.upgrade() {
                        b.drop_files(files, dest, action);
                    }
                },
            )
        });
    }
    fn action(self: &Rc<Self>, act: &str) {
        let Some(t) = self.active() else { return };
        let (files, folders): (Vec<_>, Vec<_>) = t.view.selected_rows().unzip();
        let dir = t.dir();
        let first = files.first().cloned();
        let folder = || {
            first
                .clone()
                .filter(|_| folders[0])
                .unwrap_or_else(|| dir.clone())
        };
        match act {
            "split" => self.toggle_split(),
            "switch-pane" => self.switch_pane(),
            "copy-across" | "move-across" => self.transfer_across(files, act == "move-across"),
            "compare" => self.compare_panes(),
            "new-tab" | "duplicate-tab" => self.add_tab(dir),
            "new-window" => self.spawn(dir),
            "close" => self.tabs().close_page(&t.page),
            "close-other" => self.tabs().close_other_pages(&t.page),
            "detach" => {
                if let Some(app) = self.window.application().and_downcast::<adw::Application>() {
                    let other = Self::show(&app, self.settings.clone(), &[]);
                    self.tabs().transfer_page(&t.page, other.tabs(), 0);
                }
            }
            "pin" => self.tabs().set_page_pinned(&t.page, !t.page.is_pinned()),
            "reopen" => {
                let last = self.closed.borrow_mut().pop();
                if let Some(f) = last {
                    self.add_tab(f)
                } else {
                    self.notify("No closed tabs")
                }
            }
            "back" | "forward" => self.step(act == "forward", 1),
            "home" => self.go(home()),
            "up" => {
                if !dir.has_uri_scheme("harbor-tag")
                    && let Some(f) = dir.parent()
                {
                    self.go(f)
                }
            }
            "reload" => self.reload(&t),
            "location" => {
                self.places.cancel_connection();
                self.bar.set_visible_child_name("entry");
                self.entry.set_text(&dir.parse_name());
                self.entry.grab_focus();
                self.entry.select_region(0, -1);
            }
            "end-search" => self.escape(),
            "pattern" => {
                let dialog = adw::AlertDialog::builder()
                    .heading("Select by Pattern")
                    .body("Use * for any text and ? for one character.")
                    .build();
                let entry = gtk::Entry::builder()
                    .placeholder_text("*.png")
                    .activates_default(true)
                    .build();
                dialog.set_extra_child(Some(&entry));
                dialog.set_focus(Some(&entry));
                dialog.add_response("cancel", "Cancel");
                dialog.add_response("select", "Select");
                dialog.set_default_response(Some("select"));
                dialog.set_response_appearance("select", adw::ResponseAppearance::Suggested);
                dialog.connect_response(Some("select"), move |_, _| {
                    t.view.select_pattern(&entry.text())
                });
                dialog.present(Some(self.parent()));
            }
            "search-home" => {
                let query = self.search.text();
                let reuse = self.showing("search");
                self.add_tab(home());
                self.action("search");
                if reuse {
                    self.search.set_text(&query);
                    self.search.select_region(0, -1);
                }
            }
            "search" => {
                if self.showing("search") {
                    if self.search.focus_child().is_some() {
                        self.escape();
                    } else {
                        self.search.grab_focus();
                        self.search.select_region(0, -1);
                    }
                    return;
                }
                self.show_search(&t);
                self.search.grab_focus();
                self.search.select_region(0, -1);
            }
            "sidebar" => {
                self.split.set_show_sidebar(!self.split.shows_sidebar());
                if !self.split.is_collapsed() {
                    self.settings.borrow_mut().sidebar = self.split.shows_sidebar();
                    self.save();
                }
            }
            "single" | "layout" | "grid" | "list" | "hidden" | "zoom-in" | "zoom-out" | "reset"
            | "descending" | "folders" | "sort-name" | "sort-size" | "sort-modified"
            | "sort-type" | "sort-created" | "sort-accessed" | "sort-owner" | "sort-group"
            | "sort-permissions" | "sort-location" | "sort-mime" | "sort-recency"
            | "sort-deleted" | "folder-view" => {
                {
                    let mut s = self.settings.borrow_mut();
                    match act {
                        "single" => s.single = !s.single,
                        "layout" => s.change_view(&dir, |v| v.list = !v.list),
                        "list" => s.change_view(&dir, |v| v.list = true),
                        "grid" => s.change_view(&dir, |v| v.list = false),
                        "folder-view" => s.toggle_folder_view(&dir),
                        "hidden" => s.hidden = !s.hidden,
                        "zoom-in" => s.change_view(&dir, |v| v.zoom = (v.zoom + 16).min(160)),
                        "zoom-out" => s.change_view(&dir, |v| v.zoom = (v.zoom - 16).max(48)),
                        "reset" => s.change_view(&dir, |v| v.zoom = 80),
                        "folders" => s.folders_first = !s.folders_first,
                        a => s.sort_by(&dir, a),
                    }
                }
                let s = self.settings.borrow().clone();
                self.save();
                for window in Self::windows() {
                    window.update_layout_icon();
                    for tab in window.pages.borrow().iter() {
                        if act == "hidden" {
                            window.reload(tab)
                        } else {
                            Self::layout_tab(tab, &s);
                        }
                    }
                }
            }
            "forget" => {
                let manager = gtk::RecentManager::default();
                for f in files {
                    if let Err(e) = manager.remove_item(&f.uri()) {
                        self.notify(e.message());
                    }
                }
                self.reload(&t);
            }
            "paste-into" => {
                if let Some(dest) = first {
                    self.ops.get().unwrap().run("paste", vec![], dest);
                }
            }
            "star" => {
                if files.is_empty() {
                    return;
                }
                let mut s = self.settings.borrow_mut();
                let stars = self.places.starred(&s.stars);
                let remove = files.iter().all(|f| stars.contains(f.uri().as_str()));
                self.places.set_starred(&mut s.stars, &files, !remove);
                drop(s);
                self.save();
                self.notify(if remove {
                    "Removed from Favorites"
                } else {
                    "Added to Favorites"
                });
                for window in Self::windows() {
                    window.refresh_stars();
                }
            }
            "terminal" => {
                if let Some(path) = local_path(&folder()) {
                    let result = std::process::Command::new("x-terminal-emulator")
                        .current_dir(path)
                        .spawn();
                    match result {
                        Ok(mut child) => {
                            std::thread::spawn(move || child.wait());
                        }
                        Err(e) => self.notify(&e.to_string()),
                    }
                } else {
                    self.notify("Choose a local folder to open a terminal")
                }
            }
            "bookmark" if folder().has_uri_scheme("harbor-tag") => {
                self.notify("Tags are available in Workspaces.")
            }
            "bookmark" => self.places.bookmark(&folder()),
            "copy-path" => self.window.clipboard().set_text(&if files.is_empty() {
                dir.parse_name().to_string()
            } else {
                files
                    .iter()
                    .map(|f| f.parse_name().to_string())
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
            "properties" => self.properties(if files.is_empty() { vec![dir] } else { files }),
            "close-properties" => {
                self.close_properties();
            }
            "preview-pane" => {
                self.inspector.close_properties();
                let enabled = !self.settings.borrow().preview_pane;
                self.settings.borrow_mut().preview_pane = enabled;
                self.save();
                for window in Self::windows() {
                    if let Some(tab) = window.active() {
                        window.inspector.update(&tab.view, &tab.dir(), enabled);
                    }
                }
            }
            "preview-next" | "preview-previous" => {
                if let Some(file) = first {
                    t.view.select_adjacent(&file, act == "preview-next");
                }
            }
            "preview" => {
                if let Some(f) = first {
                    details::preview(self.parent(), f, t.view.clone())
                }
            }
            "open-with" => {
                if !files.is_empty() {
                    details::open_with(self.parent(), files)
                }
            }
            "open" if files.len() == 1 => self.open(files[0].clone()),
            "open" | "open-tab" | "open-window" => {
                for (f, folder) in files.into_iter().zip(folders) {
                    if folder {
                        if act == "open-window" {
                            self.spawn(f)
                        } else {
                            self.add_tab(f)
                        }
                    } else {
                        self.launch(f)
                    }
                }
            }
            "link-target" => {
                let Some(path) = first.as_ref().and_then(local_path) else {
                    return;
                };
                let weak = Rc::downgrade(self);
                glib::spawn_future_local(async move {
                    let resolved = gio::spawn_blocking(move || std::fs::canonicalize(path)).await;
                    let Some(b) = weak.upgrade() else { return };
                    if b.tabs().selected_page().as_ref() != Some(&t.page) {
                        return;
                    }
                    match resolved {
                        Ok(Ok(path)) => {
                            let file = gio::File::for_path(path);
                            if let Some(parent) = file.parent() {
                                b.go(parent);
                                t.view.select(&[file]);
                            } else {
                                b.go(file)
                            }
                        }
                        _ => b.notify("The link target could not be found."),
                    }
                });
            }
            "containing" => {
                if files.len() == 1
                    && let Some(f) = first
                    && let Some(p) = f.parent()
                    && (virtual_dir(&dir) || !p.equal(&dir) || t.searching())
                {
                    self.go(p);
                    t.view.select(&[f]);
                }
            }
            "select-all" => t.view.select_all(),
            "invert" => t.view.invert_selection(),
            "transfers" => self.ops.get().unwrap().show_transfers(self.parent()),
            "browse-archive" => {
                if let [file] = files.as_slice() {
                    self.browse_archive(file)
                }
            }
            "workspaces" => self.workspaces(),
            "save-workspace" => self.save_workspace(false),
            "save-search" => self.save_workspace(true),
            "tags" => self.edit_tags(files),
            "project" => self.project(folder()),
            "storage" => self.storage(folder()),
            "versions" => self.versions(&files),
            "cloud" => self.cloud(),
            "send-device" => self.share(files),
            "menu" => self.main_menu.popup(),
            "move-to" | "copy-to" if !files.is_empty() => {
                let ops = self.ops.get().unwrap().clone();
                let moving = act == "move-to";
                crate::extras::destination(self.parent(), act, move |dest| {
                    ops.transfer(files.clone(), dest, moving)
                });
            }
            "new-selection" if !files.is_empty() && !virtual_dir(&dir) => {
                let dialog = adw::AlertDialog::builder()
                    .heading("New Folder with Selection")
                    .body(format!("Move {} items into a new folder.", files.len()))
                    .build();
                let entry = gtk::Entry::builder()
                    .text("New Folder")
                    .activates_default(true)
                    .build();
                dialog.set_extra_child(Some(&entry));
                dialog.set_focus(Some(&entry));
                dialog.add_response("cancel", "Cancel");
                dialog.add_response("create", "Create");
                dialog.set_default_response(Some("create"));
                let weak = Rc::downgrade(self);
                dialog.connect_response(Some("create"), move |_, _| {
                    if let Some(b) = weak.upgrade() {
                        let name = entry.text();
                        if name.is_empty()
                            || name.contains('/')
                            || matches!(name.as_str(), "." | "..")
                        {
                            b.notify("Invalid folder name");
                            return;
                        }
                        let target = dir.child(name.as_str());
                        let files = files.clone();
                        glib::spawn_future_local(async move {
                            match target.make_directory_future(glib::Priority::DEFAULT).await {
                                Ok(()) => b.ops.get().unwrap().transfer(files, target, true),
                                Err(e) => b.notify(e.message()),
                            }
                        });
                    }
                });
                dialog.present(Some(self.parent()));
            }
            "new-selection" => self.notify("Select items in a folder first"),
            "extract-to" | "compress-to" => {
                let action = if act == "extract-to" {
                    "extract"
                } else {
                    "compress"
                };
                let ops = self.ops.get().unwrap().clone();
                crate::extras::destination(self.parent(), action, move |dir| {
                    ops.run(action, files.clone(), dir)
                });
            }
            "email" => crate::extras::email(self.parent(), files),
            "wallpaper" => {
                if let Some(file) = first {
                    crate::extras::wallpaper(self.parent(), file)
                }
            }
            "help" => self.help(),
            "preferences" => self.preferences(),
            "about" => adw::AboutDialog::builder()
                .application_name("Files")
                .application_icon("io.github.andershfranzen.Harbor")
                .version(env!("CARGO_PKG_VERSION"))
                .comments("Browse, organize and preview local and network files on A5OS.")
                .build()
                .present(Some(self.parent())),
            "new-folder" | "new-file" | "paste" | "link" | "compress" | "duplicate" | "extract"
                if virtual_dir(&dir) =>
            {
                self.notify("Choose a regular folder first")
            }
            "trash" if dir.has_uri_scheme("trash") => {
                self.ops.get().unwrap().run("delete", files, dir)
            }
            a => self.ops.get().unwrap().run(a, files, dir),
        }
    }
    fn change(&self, update: impl FnOnce(&mut Settings)) {
        update(&mut self.settings.borrow_mut());
        self.save();
        let s = self.settings.borrow().clone();
        for window in Self::windows() {
            for t in window.pages.borrow().iter() {
                if t.searching() {
                    window.reload(t)
                } else {
                    Self::layout_tab(t, &s);
                }
            }
        }
    }
    fn preferences(self: &Rc<Self>) {
        let page = adw::PreferencesPage::builder()
            .title("General")
            .icon_name("preferences-system-symbolic")
            .build();
        let group = adw::PreferencesGroup::builder().title("Browsing").build();
        let s = self.settings.borrow().clone();
        let dir = self.active().map(|t| t.dir()).unwrap_or_else(home);
        let view = s.folder_view(&dir);
        for (title, action, value) in [
            ("Open items with a single click", "single", s.single),
            ("Show hidden files", "hidden", s.hidden),
            ("List folders first", "folders", s.folders_first),
            ("Use list view", "layout", view.list),
        ] {
            let row = adw::SwitchRow::builder().title(title).active(value).build();
            let weak = Rc::downgrade(self);
            row.connect_active_notify(move |_| {
                if let Some(b) = weak.upgrade() {
                    b.action(action)
                }
            });
            group.add(&row);
        }
        for (title, value, key) in [
            ("Expand folders in list view", s.tree, "tree"),
            ("Show folder item counts", s.counts, "counts"),
            ("Open folders when dragging over them", s.hover, "hover"),
            (
                "Show permanent delete in More Actions",
                s.permanent,
                "permanent",
            ),
            ("Show thumbnails", s.thumbnails, "thumbnails"),
            (
                "Always show the location entry",
                s.location_entry,
                "location",
            ),
            (
                "Use mouse back and forward buttons",
                s.extra_buttons,
                "buttons",
            ),
            ("Show Create Link in More Actions", s.show_link, "links"),
            ("Show detailed dates", s.detailed_dates, "dates"),
            ("Extract archives when opened", s.extract_on_open, "extract"),
            (
                "Search file contents by default",
                s.default_contents,
                "contents",
            ),
        ] {
            let row = adw::SwitchRow::builder().title(title).active(value).build();
            let weak = Rc::downgrade(self);
            row.connect_active_notify(move |r| {
                if let Some(b) = weak.upgrade() {
                    b.change(|s| match key {
                        "tree" => s.tree = r.is_active(),
                        "counts" => s.counts = r.is_active(),
                        "hover" => s.hover = r.is_active(),
                        "location" => s.location_entry = r.is_active(),
                        "buttons" => s.extra_buttons = r.is_active(),
                        "links" => s.show_link = r.is_active(),
                        "dates" => s.detailed_dates = r.is_active(),
                        "extract" => s.extract_on_open = r.is_active(),
                        "contents" => s.default_contents = r.is_active(),
                        "permanent" => s.permanent = r.is_active(),
                        _ => s.thumbnails = r.is_active(),
                    });
                    if key == "location"
                        && !b.showing("search")
                        && let Some(t) = b.active()
                    {
                        b.show_location(&t.dir());
                    }
                    if key == "contents" {
                        for t in b.pages.borrow().iter() {
                            if t.query.borrow().is_empty() {
                                t.contents.set(r.is_active());
                            }
                        }
                    }
                }
            });
            group.add(&row);
        }
        let limit = adw::SpinRow::with_range(0., 4096., 1.);
        limit.set_title("Thumbnail limit (MiB)");
        limit.set_subtitle("Zero allows any size");
        limit.set_value(s.max_mib.into());
        let weak = Rc::downgrade(self);
        limit.connect_value_notify(move |row| {
            if let Some(b) = weak.upgrade() {
                b.change(|s| s.max_mib = row.value() as u32)
            }
        });
        group.add(&limit);
        let recursion = ["off", "local", "all"];
        let model = gtk::StringList::new(&["Never", "Local folders only", "All locations"]);
        let recurse = adw::ComboRow::builder()
            .title("Search subfolders")
            .model(&model)
            .selected(
                recursion
                    .iter()
                    .position(|k| *k == s.recursion)
                    .unwrap_or(1) as u32,
            )
            .build();
        let weak = Rc::downgrade(self);
        recurse.connect_selected_notify(move |row| {
            if let Some(b) = weak.upgrade() {
                b.change(|s| s.recursion = recursion[row.selected() as usize].into())
            }
        });
        group.add(&recurse);
        let date = adw::ComboRow::builder()
            .title("Default search date")
            .model(&gtk::StringList::new(&["Modified", "Created", "Accessed"]))
            .selected(s.date_field)
            .build();
        let weak = Rc::downgrade(self);
        date.connect_selected_notify(move |row| {
            if let Some(b) = weak.upgrade() {
                b.settings.borrow_mut().date_field = row.selected();
                for tab in b.pages.borrow().iter() {
                    if tab.filters.get().1 == 0 {
                        tab.date.set(row.selected())
                    }
                }
                b.save();
            }
        });
        group.add(&date);
        page.add(&group);
        let columns = adw::PreferencesPage::builder()
            .title("Columns")
            .icon_name("view-list-symbolic")
            .build();
        let visible = adw::PreferencesGroup::builder()
            .title("List view columns")
            .build();
        for &(id, label, _) in &view::COLUMNS[1..] {
            let toggle = adw::SwitchRow::builder()
                .title(label)
                .active(view.columns.iter().any(|c| c == id))
                .build();
            let weak = Rc::downgrade(self);
            let dir = dir.clone();
            toggle.connect_active_notify(move |row| {
                if let Some(b) = weak.upgrade() {
                    b.change(|s| {
                        s.change_view(&dir, |v| {
                            v.columns.retain(|c| c != id);
                            if row.is_active() {
                                v.columns.push(id.to_owned())
                            }
                        })
                    })
                }
            });
            visible.add(&toggle);
        }
        for c in crate::extensions::columns() {
            let toggle = adw::SwitchRow::builder()
                .title(&c.label)
                .subtitle(&c.description)
                .use_markup(false)
                .active(c.enabled(&view.columns))
                .build();
            let weak = Rc::downgrade(self);
            let dir = dir.clone();
            let id = c.id();
            let off = format!("!{id}");
            toggle.connect_active_notify(move |row| {
                if let Some(b) = weak.upgrade() {
                    b.change(|s| {
                        s.change_view(&dir, |v| {
                            v.columns.retain(|c| c != &id && c != &off);
                            v.columns.push(if row.is_active() {
                                id.clone()
                            } else {
                                off.clone()
                            });
                        })
                    });
                }
            });
            visible.add(&toggle);
        }
        let captions = adw::PreferencesGroup::builder()
            .title("Grid view captions")
            .description("More details appear as you zoom in.")
            .build();
        let names = gtk::StringList::new(&["None"]);
        for &(_, label, _) in &view::COLUMNS[1..] {
            names.append(label);
        }
        for (i, title) in ["First caption", "Second caption", "Third caption"]
            .into_iter()
            .enumerate()
        {
            let index = s
                .captions
                .get(i)
                .and_then(|id| view::COLUMNS.iter().position(|(key, _, _)| key == id))
                .unwrap_or(0);
            let row = adw::ComboRow::builder()
                .title(title)
                .model(&names)
                .selected(index as u32)
                .build();
            let weak = Rc::downgrade(self);
            row.connect_selected_notify(move |row| {
                if let Some(b) = weak.upgrade() {
                    let index = row.selected() as usize;
                    b.change(|s| {
                        s.captions.resize(3, "none".into());
                        s.captions[i] = if index == 0 {
                            "none".into()
                        } else {
                            view::COLUMNS[index].0.into()
                        };
                    });
                }
            });
            captions.add(&row);
        }
        columns.add(&captions);
        columns.add(&visible);
        let dialog = adw::PreferencesDialog::builder()
            .title("Preferences")
            .search_enabled(false)
            .build();
        dialog.add(&page);
        dialog.add(&columns);
        dialog.present(Some(self.parent()));
    }
    fn help(&self) {
        let page = adw::PreferencesPage::new();
        for (title, rows) in [
            (
                "Navigation",
                vec![
                    ("Location", "Ctrl L"),
                    ("Search this folder", "Start typing or Ctrl F"),
                    ("Search Home in a new tab", "Ctrl Shift F"),
                    ("Show in folder", "Ctrl Shift R"),
                    ("Back / Forward", "Alt ← / →"),
                    ("Parent folder", "Alt ↑"),
                    ("Home", "Alt Home"),
                    ("New tab / window", "Ctrl T / N"),
                    ("Close / reopen tab", "Ctrl W / Ctrl Shift T"),
                    ("Next tab", "Ctrl Page Down"),
                ],
            ),
            (
                "Files",
                vec![
                    ("New folder", "Ctrl Shift N"),
                    ("Rename", "F2"),
                    ("Select by pattern", "Ctrl S"),
                    ("Preview", "Space"),
                    ("Preview pane", "F8"),
                    ("Properties", "Alt Enter"),
                    ("Cut / Copy / Paste", "Ctrl X / C / V"),
                    ("Copy location", "Ctrl Shift C"),
                    ("Move to Trash", "Delete"),
                    ("Permanent deletion", "Shift Delete"),
                    ("Undo", "Ctrl Z"),
                    ("Bookmark", "Ctrl D"),
                ],
            ),
            (
                "View",
                vec![
                    ("Icons / List", "Ctrl 1 / 2"),
                    ("Zoom", "Ctrl + / − / 0"),
                    ("Show hidden files", "Ctrl H"),
                    ("Transfers", "Ctrl Shift Y"),
                    ("Project", "Ctrl Shift P"),
                    ("Workspaces", "Ctrl Alt W"),
                    ("Save workspace", "Ctrl Shift S"),
                    ("Split view", "F3"),
                    ("Switch pane", "F6"),
                    ("Compare folders", "Ctrl Shift F3"),
                    ("Toggle sidebar", "F9"),
                    ("Refresh", "F5"),
                ],
            ),
        ] {
            let group = adw::PreferencesGroup::builder().title(title).build();
            for (name, key) in rows {
                let row = adw::ActionRow::builder().title(name).build();
                row.add_suffix(&gtk::Label::new(Some(key)));
                group.add(&row);
            }
            page.add(&group);
        }
        let dialog = adw::PreferencesDialog::builder()
            .title("Keyboard Shortcuts")
            .search_enabled(false)
            .build();
        dialog.add(&page);
        dialog.present(Some(self.parent()));
    }
}
fn virtual_dir(f: &gio::File) -> bool {
    ["recent", "starred", "trash", "network", "harbor-tag"]
        .iter()
        .any(|s| f.has_uri_scheme(s))
}
