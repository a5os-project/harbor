use super::{
    Completion, Results,
    options::{self, Mode, Options},
    parent,
};
use crate::{
    places,
    state::{self, History},
    view::{self, View},
    window,
};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

enum Control {
    Toggle(gtk::CheckButton),
    Menu(gtk::DropDown),
}

pub(super) struct Chooser {
    options: Options,
    window: adw::Window,
    split: adw::OverlaySplitView,
    history: RefCell<History<gio::File>>,
    view: View,
    crumbs: gtk::Box,
    back: gtk::Button,
    forward: gtk::Button,
    up: gtk::Button,
    location: gtk::Entry,
    name: gtk::Entry,
    hidden: Cell<bool>,
    sort: RefCell<(String, bool)>,
    places: gtk::ListBox,
    targets: RefCell<Vec<gio::File>>,
    filters: gtk::DropDown,
    controls: Vec<Control>,
    status: gtk::Label,
    accept: gtk::Button,
    complete: RefCell<Option<Completion>>,
    busy: Cell<bool>,
}

fn button(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .css_classes(["flat"])
        .build()
}

impl Chooser {
    pub fn new(options: Options, title: &str) -> Rc<Self> {
        crate::renderer::configure();
        let title = if !title.is_empty() {
            title
        } else {
            match options.mode {
                Mode::Open => "Open File",
                Mode::Folder => "Select Folder",
                _ => "Save",
            }
        };
        let window = adw::Window::builder()
            .title(title)
            .modal(options.modal)
            .default_width(836)
            .default_height(552)
            .width_request(360)
            .height_request(300)
            .build();
        // Keep modality local to one request, even with concurrent callers.
        gtk::WindowGroup::new().add_window(&window);
        window.add_css_class("harbor-chooser");
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();
        let cancel = gtk::Button::with_mnemonic("_Cancel");
        let accept = gtk::Button::with_mnemonic(&options.accept);
        accept.add_css_class("suggested-action");
        header.pack_start(&cancel);
        header.pack_end(&accept);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        window.set_content(Some(&toolbar));

        let places = gtk::ListBox::builder()
            .css_classes(["navigation-sidebar"])
            .build();
        let side = gtk::ScrolledWindow::builder()
            .child(&places)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let main = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let split = adw::OverlaySplitView::builder()
            .sidebar(&side)
            .content(&main)
            .min_sidebar_width(154.)
            .max_sidebar_width(202.)
            .sidebar_width_fraction(0.23)
            .build();
        toolbar.set_content(Some(&split));
        let compact = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            600.,
            adw::LengthUnit::Sp,
        ));
        compact.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(compact);

        let path = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        path.add_css_class("harbor-path");
        let sidebar = button("sidebar-show-symbolic", "Toggle Sidebar (F9)");
        let back = button("go-previous-symbolic", "Back (Alt+Left)");
        let forward = button("go-next-symbolic", "Forward (Alt+Right)");
        let up = button("go-up-symbolic", "Parent Folder (Alt+Up)");
        let crumbs = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let scroll = window::breadcrumb_scroll(&crumbs);
        let location = gtk::Entry::builder()
            .hexpand(true)
            .placeholder_text("Location")
            .visible(false)
            .build();
        location
            .bind_property("visible", &scroll, "visible")
            .invert_boolean()
            .sync_create()
            .build();
        path.append(&sidebar);
        path.append(&back);
        path.append(&forward);
        path.append(&up);
        path.append(&scroll);
        path.append(&location);
        main.append(&path);
        let name = gtk::Entry::builder()
            .text(&options.name)
            .placeholder_text("File name")
            .hexpand(true)
            .build();
        if options.mode == Mode::Save {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.set_margin_start(14);
            row.set_margin_end(14);
            row.set_margin_bottom(10);
            let label = gtk::Label::with_mnemonic("_Name");
            label.set_mnemonic_widget(Some(&name));
            row.append(&label);
            row.append(&name);
            main.append(&row);
        }
        let view = View::chooser(options.multiple);
        main.append(&view.widget());
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.add_css_class("harbor-status");
        let status = gtk::Label::builder()
            .hexpand(true)
            .xalign(0.)
            .css_classes(["dim-label"])
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .build();
        footer.append(&status);
        let labels: Vec<_> = options.filters.iter().map(|f| f.0.as_str()).collect();
        let filters = gtk::DropDown::from_strings(&labels);
        filters.set_tooltip_text(Some("File Type"));
        if !labels.is_empty() {
            filters.set_selected(options.selected as u32);
            footer.append(&filters);
        }
        let controls = choices(&options, &footer);
        main.append(&footer);
        let this = Rc::new(Self {
            window,
            split,
            history: RefCell::new(History::new(gio::File::for_path(&options.folder))),
            view,
            crumbs,
            back,
            forward,
            up,
            location,
            name,
            hidden: Cell::new(false),
            sort: RefCell::new(("name".into(), false)),
            places,
            targets: RefCell::default(),
            filters,
            controls,
            status,
            accept,
            options,
            complete: RefCell::default(),
            busy: Cell::default(),
        });
        cancel.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| this.cancel()
        ));
        sidebar.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| this.toggle_sidebar()
        ));
        this.wire();
        this
    }

    pub fn present(self: &Rc<Self>, handle: &str, complete: Completion) {
        self.complete.replace(Some(complete));
        self.populate();
        self.filter();
        self.reload();
        parent::attach(&self.window, handle);
        self.window.present();
        if self.options.mode == Mode::Save {
            self.name.grab_focus();
            self.name.select_region(0, -1);
        } else {
            self.view
                .widget()
                .child_focus(gtk::DirectionType::TabForward);
        }
    }

    fn wire(self: &Rc<Self>) {
        let this = self;
        self.back.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| this.step(false)
        ));
        self.forward.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| this.step(true)
        ));
        self.up.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| this.up()
        ));
        self.accept.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| this.submit()
        ));
        self.location.connect_activate(glib::clone!(
            #[weak]
            this,
            move |_| this.submit()
        ));
        self.location.connect_changed(glib::clone!(
            #[weak]
            this,
            move |_| this.update()
        ));
        self.name.connect_activate(glib::clone!(
            #[weak]
            this,
            move |_| this.submit()
        ));
        self.name.connect_changed(glib::clone!(
            #[weak]
            this,
            move |entry| {
                // A directory refresh must not restore a selected file's name
                // over a new name the user has started typing.
                if entry.focus_child().is_some() {
                    this.location.set_visible(false);
                    this.view.select(&[]);
                }
                this.update();
            }
        ));
        self.filters.connect_selected_notify(glib::clone!(
            #[weak]
            this,
            move |_| this.filter()
        ));
        self.window.connect_close_request(glib::clone!(
            #[weak]
            this,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                this.cancel();
                glib::Propagation::Stop
            }
        ));
        self.places.connect_row_activated(glib::clone!(
            #[weak]
            this,
            move |_, row| {
                let target = this.targets.borrow()[row.index() as usize].clone();
                this.go(target);
            }
        ));
        self.view.connect(glib::clone!(
            #[weak]
            this,
            move |event| match event {
                view::Event::Changed(_) => {
                    if this.view.widget().focus_child().is_some() {
                        this.location.set_visible(false);
                    }
                    if this.options.mode == Mode::Save
                        && let Some((file, false)) = this.view.selected_rows().next()
                        && let Some(name) = file.basename()
                        && let Some(name) = name.to_str()
                        && this.name.text().as_str() != name
                    {
                        this.name.set_text(name);
                    }
                    this.update();
                }
                view::Event::Open(file) if this.view.is_folder(&file) => this.go(file),
                view::Event::Open(file) => {
                    if this.options.multiple && this.view.selection_count() > 1 {
                        this.submit();
                    } else {
                        this.check(vec![file]);
                    }
                }
                view::Event::Sort(key) => {
                    let mut sort = this.sort.borrow_mut();
                    let descending = sort.0 == key && !sort.1;
                    this.view.set_layout(true, 48, &key, descending, true);
                    *sort = (key, descending);
                }
                _ => {}
            }
        ));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            this,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, mods| {
                if this.window.visible_dialog().is_some() {
                    return glib::Propagation::Proceed;
                }
                if this.busy.get() && key != gdk::Key::Escape {
                    return glib::Propagation::Proceed;
                }
                let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
                let alt = mods.contains(gdk::ModifierType::ALT_MASK);
                let editing =
                    this.location.focus_child().is_some() || this.name.focus_child().is_some();
                match key {
                    gdk::Key::a if ctrl && !editing && this.options.multiple => {
                        this.view.select_all()
                    }
                    gdk::Key::Home if !editing => {
                        this.view.focus_first();
                    }
                    gdk::Key::Down
                        if !editing
                            && this.view.selected_rows().next().is_none()
                            && this.view.widget().focus_child().is_some() =>
                    {
                        this.view.focus_first();
                    }
                    gdk::Key::Escape if this.location.get_visible() => {
                        this.location.set_visible(false);
                        this.view
                            .widget()
                            .child_focus(gtk::DirectionType::TabForward);
                        this.update();
                    }
                    gdk::Key::Escape => this.cancel(),
                    gdk::Key::F9 => this.toggle_sidebar(),
                    gdk::Key::l if ctrl => this.edit(),
                    gdk::Key::h if ctrl => {
                        this.hidden.set(!this.hidden.get());
                        this.reload();
                    }
                    gdk::Key::Left | gdk::Key::Right if alt => this.step(key == gdk::Key::Right),
                    gdk::Key::Up if alt => this.up(),
                    gdk::Key::Return | gdk::Key::KP_Enter if ctrl => this.submit(),
                    gdk::Key::Return | gdk::Key::KP_Enter
                        if this.view.widget().focus_child().is_some()
                            && this.view.selected_rows().any(|(_, folder)| !folder) =>
                    {
                        this.submit()
                    }
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            }
        ));
        self.window.add_controller(keys);
    }

    fn toggle_sidebar(&self) {
        self.split.set_show_sidebar(!self.split.shows_sidebar());
    }

    fn populate(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Ok((folders, bookmarks)) = gio::spawn_blocking(|| {
                let folders = places::folders()
                    .filter(|(p, _, _)| p.is_dir())
                    .collect::<Vec<_>>();
                (folders, places::bookmarks::list())
            })
            .await
            else {
                return;
            };
            let Some(this) = weak.upgrade() else { return };
            let add = |file: gio::File, label: &str, icon: &str| {
                if this.targets.borrow().iter().any(|f| f.equal(&file)) {
                    return;
                }
                let row = places::place_row(label, gtk::Image::from_icon_name(icon));
                this.places.append(&row);
                this.targets.borrow_mut().push(file);
            };
            add(state::home(), "Home", "user-home-symbolic");
            for (p, label, icon) in folders {
                add(gio::File::for_path(p), label, icon);
            }
            for (uri, title) in bookmarks {
                let file = gio::File::for_uri(&uri);
                if file.is_native() {
                    let name = if title.is_empty() {
                        state::name(&file)
                    } else {
                        title
                    };
                    let symbol = places::bookmark_symbol(&file);
                    add(file, &name, symbol);
                }
            }
            add(
                gio::File::for_path("/"),
                "Computer",
                "drive-harddisk-symbolic",
            );
            this.sync_place();
        });
    }

    fn sync_place(&self) {
        let row = self
            .targets
            .borrow()
            .iter()
            .position(|f| f.equal(&self.dir()))
            .and_then(|pos| self.places.row_at_index(pos as i32));
        self.places.select_row(row.as_ref());
    }

    fn filter(&self) {
        let filter = self
            .current_filter()
            .map(|f| gtk::FileFilter::from_gvariant(&f.to_variant()));
        self.view.chooser_filter(self.options.folders(), filter);
    }

    fn current_filter(&self) -> Option<&options::Filter> {
        self.options.filters.get(self.filters.selected() as usize)
    }

    fn dir(&self) -> gio::File {
        self.history.borrow().current.clone()
    }

    fn up(self: &Rc<Self>) {
        if let Some(dir) = self.dir().parent() {
            self.go(dir);
        }
    }

    fn step(self: &Rc<Self>, forward: bool) {
        if self.history.borrow_mut().step(forward) {
            self.reload();
        }
    }

    fn go(self: &Rc<Self>, dir: gio::File) {
        self.history.borrow_mut().go(dir);
        self.reload();
    }

    fn reload(self: &Rc<Self>) {
        let dir = self.dir();
        if self.split.is_collapsed() {
            self.split.set_show_sidebar(false);
        }
        self.sync_place();
        self.location.set_visible(false);
        self.up.set_sensitive(dir.parent().is_some());
        self.back
            .set_sensitive(!self.history.borrow().back.is_empty());
        self.forward
            .set_sensitive(!self.history.borrow().forward.is_empty());
        window::breadcrumbs(&self.crumbs, &dir, |btn, file| {
            let current = file.equal(&dir);
            let weak = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    if current {
                        this.edit();
                    } else {
                        this.go(file.clone());
                    }
                }
            });
        });
        self.view.load(&dir, "", self.hidden.get(), false, false);
        self.update();
    }

    fn edit(&self) {
        self.view.select(&[]);
        self.location.set_visible(true);
        self.location.set_text(&self.dir().parse_name());
        self.location.grab_focus();
        self.location.select_region(0, -1);
    }

    fn update(&self) {
        let count = self.view.selection_count();
        let text = match &self.options.mode {
            Mode::SaveFiles(names) => format!("Saving {} files", names.len()),
            Mode::Folder if count == 0 => format!("Select “{}”", state::name(&self.dir())),
            _ if count == 0 => String::new(),
            _ => format!("{count} selected"),
        };
        self.status.set_text(&text);
        let enabled = if self.location.get_visible() {
            !self.location.text().is_empty()
        } else {
            match self.options.mode {
                Mode::Save => options::basename(self.name.text().as_str().as_ref()),
                Mode::Open => count > 0,
                _ => true,
            }
        };
        self.accept.set_sensitive(enabled && !self.busy.get());
    }

    fn submit(self: &Rc<Self>) {
        if !self.accept.is_sensitive() {
            return;
        }
        let files = if self.location.get_visible() {
            vec![state::resolve(&self.dir(), &self.location.text())]
        } else if self.options.mode == Mode::Save {
            vec![self.dir().child(self.name.text().as_str())]
        } else {
            let files: Vec<_> = self
                .view
                .selected_rows()
                .filter_map(|(file, folder)| (folder == self.options.folders()).then_some(file))
                .collect();
            if files.is_empty() {
                if self.options.folders() {
                    vec![self.dir()]
                } else if let Some((dir, true)) = self.view.selected_rows().next() {
                    self.go(dir);
                    return;
                } else {
                    return;
                }
            } else {
                files
            }
        };
        self.check(files);
    }

    fn check(self: &Rc<Self>, files: Vec<gio::File>) {
        if self.busy.replace(true) {
            return;
        }
        self.split.set_sensitive(false);
        self.update();
        let this = self.clone();
        glib::spawn_future_local(async move {
            let result = this.validate(files).await;
            if this.complete.borrow().is_none() {
                return;
            }
            this.busy.set(false);
            this.split.set_sensitive(true);
            this.update();
            match result {
                Ok(Some(files)) => this.accept_files(files),
                Ok(None) => {}
                Err(error) => this.status.set_text(&error.to_string()),
            }
        });
    }

    async fn validate(
        self: &Rc<Self>,
        files: Vec<gio::File>,
    ) -> anyhow::Result<Option<Vec<PathBuf>>> {
        let paths = files
            .iter()
            .map(gio::File::path)
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| anyhow::anyhow!("Choose a local file or mounted folder."))?;
        let mode = &self.options.mode;
        let save = *mode == Mode::Save;
        let folders = self.options.folders();
        let names = match mode {
            Mode::SaveFiles(names) => Some(names.clone()),
            _ => None,
        };
        let (paths, navigate, replace) = gio::spawn_blocking(move || -> anyhow::Result<_> {
            let mut replace = false;
            for path in &paths {
                match path.metadata() {
                    Ok(info) if info.is_dir() && !folders && paths.len() == 1 => {
                        return Ok((paths, true, false));
                    }
                    Ok(info) if folders != info.is_dir() => anyhow::bail!("Choose a folder."),
                    Ok(_) => replace = save,
                    Err(error) if save && error.kind() == std::io::ErrorKind::NotFound => {
                        anyhow::ensure!(
                            path.parent().is_some_and(|p| p.is_dir()),
                            "Folder does not exist."
                        );
                        replace = path.symlink_metadata().is_ok();
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            let paths = match names {
                Some(names) => options::destinations(&paths[0], &names)?,
                None => paths,
            };
            Ok((paths, false, replace))
        })
        .await
        .map_err(|_| anyhow::anyhow!("Could not check the selection."))??;
        if self.complete.borrow().is_none() {
            return Ok(None);
        }
        if navigate {
            self.go(files[0].clone());
            return Ok(None);
        }
        if replace {
            let alert = adw::AlertDialog::builder()
                .heading(format!("Replace “{}”?", state::name(&files[0])))
                .body("Saving will overwrite the existing file.")
                .close_response("cancel")
                .build();
            alert.add_responses(&[("cancel", "_Cancel"), ("replace", "_Replace")]);
            alert.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
            alert.set_default_response(Some("cancel"));
            if alert.choose_future(Some(&self.window)).await != "replace" {
                return Ok(None);
            }
        }
        Ok(Some(paths))
    }

    fn accept_files(&self, files: Vec<PathBuf>) {
        let uris: Vec<_> = files
            .iter()
            .map(|p| gio::File::for_path(p).uri().to_string())
            .collect();
        let mut results = Results::from([("uris".into(), uris.to_variant())]);
        if let Some(filter) = self.current_filter() {
            results.insert("current_filter".into(), filter.to_variant());
        }
        if !self.controls.is_empty() {
            let choices = self
                .controls
                .iter()
                .zip(&self.options.choices)
                .map(|(control, (id, _, values, _))| {
                    let value = match control {
                        Control::Toggle(check) => check.is_active().to_string(),
                        Control::Menu(menu) => values[menu.selected() as usize].0.clone(),
                    };
                    (id.clone(), value)
                })
                .collect::<Vec<_>>();
            results.insert("choices".into(), choices.to_variant());
        }
        self.finish(Some(results));
    }

    pub fn cancel(&self) {
        self.finish(None);
    }

    fn finish(&self, result: Option<Results>) {
        if let Some(complete) = self.complete.take() {
            complete(result);
        }
        self.window.destroy();
    }
}

fn choices(options: &Options, footer: &gtk::Box) -> Vec<Control> {
    if options.choices.is_empty() {
        return Vec::new();
    }
    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let menu = gtk::MenuButton::builder()
        .label("Options")
        .popover(&gtk::Popover::builder().child(&body).build())
        .build();
    footer.append(&menu);
    options
        .choices
        .iter()
        .map(|(_, label, values, current)| {
            if values.is_empty() {
                let check = gtk::CheckButton::with_label(label);
                check.set_active(current == "true");
                body.append(&check);
                Control::Toggle(check)
            } else {
                let labels: Vec<_> = values.iter().map(|v| v.1.as_str()).collect();
                let dropdown = gtk::DropDown::from_strings(&labels);
                dropdown
                    .set_selected(values.iter().position(|v| &v.0 == current).unwrap_or(0) as u32);
                let label = gtk::Label::new(Some(label));
                label.set_mnemonic_widget(Some(&dropdown));
                body.append(&label);
                body.append(&dropdown);
                Control::Menu(dropdown)
            }
        })
        .collect()
}
