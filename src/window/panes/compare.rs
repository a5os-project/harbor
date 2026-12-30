//! A read-only comparison until the user explicitly copies the missing items.
//! Existing items, including newer versions, are never selected for overwrite.
use super::{
    scan::{self, Difference},
    *,
};

struct Comparison {
    browser: std::rc::Weak<Browser>,
    window: glib::WeakRef<gtk::Window>,
    roots: RefCell<[gio::File; 2]>,
    paths: [gtk::Label; 2],
    verify: gtk::CheckButton,
    heading: gtk::Label,
    results: gtk::ScrolledWindow,
    copy: gtk::Button,
    cancel: RefCell<gio::Cancellable>,
    choices: RefCell<Vec<(scan::Row, Cell<bool>)>>,
    selected: Cell<usize>,
}

impl Drop for Comparison {
    fn drop(&mut self) {
        self.cancel.get_mut().cancel();
    }
}

impl Browser {
    pub(in crate::window) fn compare_panes(self: &Rc<Self>) {
        let (Some(a), Some(b)) = (self.active(), self.other_tab()) else {
            self.notify("Use F3 to open two folders first");
            return;
        };
        if a.searching() || b.searching() || virtual_dir(&a.dir()) || virtual_dir(&b.dir()) {
            self.notify("Open a regular folder in each pane to compare");
            return;
        }
        if a.dir().equal(&b.dir()) {
            self.notify("Open a different folder in the other pane");
            return;
        }
        Comparison::show(self, [a.dir(), b.dir()]);
    }
}

fn label() -> gtk::Label {
    gtk::Label::builder()
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .hexpand(true)
        .xalign(0.)
        .build()
}

impl Comparison {
    fn show(browser: &Rc<Browser>, roots: [gio::File; 2]) {
        let window = gtk::Window::builder()
            .title("Compare Folders")
            .transient_for(browser.parent())
            .modal(true)
            .destroy_with_parent(true)
            .default_width(670)
            .default_height(530)
            .build();
        let top = gtk::HeaderBar::builder().show_title_buttons(false).build();
        let close = gtk::Button::with_label("Cancel");
        let copy = gtk::Button::builder()
            .label("Copy Missing")
            .css_classes(["suggested-action"])
            .build();
        top.pack_start(&close);
        top.pack_end(&copy);
        window.set_titlebar(Some(&top));
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(16)
            .margin_bottom(16)
            .margin_start(18)
            .margin_end(18)
            .build();
        window.set_child(Some(&body));
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let grid = gtk::Grid::builder()
            .column_spacing(14)
            .row_spacing(6)
            .hexpand(true)
            .build();
        let paths = [label(), label()];
        for (i, title) in ["From", "To"].iter().enumerate() {
            grid.attach(
                &gtk::Label::builder()
                    .label(*title)
                    .xalign(1.)
                    .css_classes(["dim-label"])
                    .build(),
                0,
                i as i32,
                1,
                1,
            );
            grid.attach(&paths[i], 1, i as i32, 1, 1);
        }
        line.append(&grid);
        let swap = gtk::Button::builder()
            .icon_name("object-flip-vertical-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Reverse copy direction")
            .build();
        line.append(&swap);
        body.append(&line);
        let options = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let verify = gtk::CheckButton::builder()
            .label("Verify file contents")
            .hexpand(true)
            .tooltip_text(
                "Compare checksums by reading files from both folders, including remote files.",
            )
            .build();
        options.append(&verify);
        let refresh = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Compare again")
            .css_classes(["flat"])
            .build();
        options.append(&refresh);
        body.append(&options);
        let heading = label();
        heading.add_css_class("heading");
        body.append(&heading);
        let results = gtk::ScrolledWindow::builder()
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .css_classes(["frame"])
            .build();
        body.append(&results);
        let note = "Only missing items can be copied. Folders include hidden files. Existing items stay in place.";
        body.append(
            &gtk::Label::builder()
                .label(note)
                .xalign(0.)
                .wrap(true)
                .css_classes(["dim-label", "caption"])
                .build(),
        );
        let this = Rc::new(Self {
            window: window.downgrade(),
            browser: Rc::downgrade(browser),
            paths,
            roots: RefCell::new(roots),
            heading,
            results,
            copy,
            verify,
            cancel: RefCell::new(gio::Cancellable::new()),
            choices: RefCell::default(),
            selected: Cell::default(),
        });
        close.connect_clicked(glib::clone!(
            #[weak]
            window,
            move |_| window.close()
        ));
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            window,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    window.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        window.add_controller(keys);
        window.connect_close_request(glib::clone!(
            #[strong]
            this,
            move |_| {
                this.cancel.borrow().cancel();
                glib::Propagation::Proceed
            }
        ));
        this.verify.connect_toggled(glib::clone!(
            #[weak]
            this,
            move |_| this.refresh()
        ));
        refresh.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| this.refresh()
        ));
        swap.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| {
                this.roots.borrow_mut().swap(0, 1);
                this.refresh();
            }
        ));
        this.copy.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| this.apply()
        ));
        window.present();
        this.refresh();
    }

    fn refresh(self: &Rc<Self>) {
        let cancel = gio::Cancellable::new();
        self.cancel.replace(cancel.clone()).cancel();
        let roots = self.roots.borrow().clone();
        for (path, dir) in self.paths.iter().zip(&roots) {
            path.set_text(&dir.parse_name());
            path.set_tooltip_text(Some(&dir.parse_name()));
        }
        self.results.set_sensitive(true);
        self.results.set_child(Some(
            &gtk::Spinner::builder()
                .spinning(true)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .height_request(28)
                .width_request(28)
                .build(),
        ));
        self.choices.borrow_mut().clear();
        self.update(0);
        let verify = self.verify.is_active();
        self.heading.set_text(if verify {
            "Comparing file contents…"
        } else {
            "Comparing sizes and modification times…"
        });
        let stop = cancel.clone();
        let worker = gio::spawn_blocking(move || scan::compare(&roots, verify, &stop));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = worker
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Comparison stopped.")));
            if !cancel.is_cancelled()
                && let Some(this) = weak.upgrade()
            {
                match result {
                    Ok(report) => this.render(report),
                    Err(e) => this.error(format!("{e:#}")),
                }
            }
        });
    }

    fn error(&self, msg: String) {
        self.update(0);
        self.heading.set_text("Could not compare folders");
        self.results.set_child(Some(
            &gtk::Label::builder()
                .label(msg)
                .wrap(true)
                .margin_start(20)
                .margin_end(20)
                .build(),
        ));
    }

    fn update(&self, count: usize) {
        self.selected.set(count);
        self.copy.set_label(&if count == 0 {
            "Copy Missing".to_owned()
        } else {
            format!("Copy {count} Item{}", if count == 1 { "" } else { "s" })
        });
        self.copy.set_sensitive(count > 0);
    }

    fn render(self: &Rc<Self>, report: scan::Report) {
        let total = report.rows.len();
        let count = report
            .rows
            .iter()
            .filter(|row| row.difference == Difference::Missing)
            .count();
        let method = if self.verify.is_active() {
            "by contents"
        } else {
            "by size and time"
        };
        self.heading.set_text(&format!(
            "{count} missing  ·  {} other difference{}  ·  {} matched {method}",
            total - count,
            if total - count == 1 { "" } else { "s" },
            report.matches
        ));
        let titles: Vec<_> = report
            .rows
            .iter()
            .map(|row| row.relative.to_string_lossy())
            .collect();
        let model = gtk::StringList::new(&titles.iter().map(|t| t.as_ref()).collect::<Vec<_>>());
        self.choices.replace(
            report
                .rows
                .into_iter()
                .map(|row| {
                    let selected = row.difference == Difference::Missing;
                    (row, Cell::new(selected))
                })
                .collect(),
        );
        self.update(count);
        if total == 0 {
            self.results
                .set_child(Some(&gtk::Label::new(Some("No differences found"))));
            return;
        }
        let factory = gtk::SignalListItemFactory::new();
        let weak = Rc::downgrade(self);
        factory.connect_bind(move |_, object| {
            let Some(this) = weak.upgrade() else { return };
            let item = object.downcast_ref::<gtk::ListItem>().unwrap();
            let index = item.position() as usize;
            let choices = this.choices.borrow();
            let Some((row, active)) = choices.get(index) else {
                return;
            };
            let line = gtk::Box::builder()
                .spacing(10)
                .margin_start(8)
                .margin_end(10)
                .margin_top(6)
                .margin_bottom(6)
                .build();
            let check = gtk::CheckButton::builder()
                .sensitive(row.difference == Difference::Missing)
                .active(active.get())
                .build();
            let name = row.relative.to_string_lossy();
            check.update_property(&[gtk::accessible::Property::Label(&name)]);
            check.connect_toggled(glib::clone!(
                #[weak]
                this,
                move |check| {
                    let set = check.is_active();
                    let choices = this.choices.borrow();
                    if let Some((_, active)) = choices.get(index)
                        && active.replace(set) != set
                    {
                        this.update(if set {
                            this.selected.get() + 1
                        } else {
                            this.selected.get() - 1
                        });
                    }
                }
            ));
            line.append(&check);
            line.append(&gtk::Image::from_icon_name(if row.folder {
                "folder-symbolic"
            } else {
                "text-x-generic-symbolic"
            }));
            let title = label();
            title.set_text(&name);
            title.set_tooltip_text(Some(&name));
            line.append(&title);
            if !row.folder {
                let [a, b] = row.sizes.map(|bytes| {
                    bytes
                        .map(|n| glib::format_size(n).to_string())
                        .unwrap_or_else(|| "—".into())
                });
                line.append(
                    &gtk::Label::builder()
                        .label(format!("{a}  →  {b}"))
                        .css_classes(["dim-label", "caption"])
                        .build(),
                );
            }
            let state = gtk::Label::builder()
                .label(row.difference.label())
                .xalign(1.)
                .width_chars(22)
                .build();
            if row.difference == Difference::Missing {
                state.add_css_class("accent");
            }
            line.append(&state);
            item.set_child(Some(&line));
        });
        let list = gtk::ListView::new(Some(gtk::NoSelection::new(Some(model))), Some(factory));
        list.set_show_separators(true);
        self.results.set_child(Some(&list));
    }

    fn apply(self: &Rc<Self>) {
        let choices = self
            .choices
            .borrow()
            .iter()
            .filter(|(row, active)| row.difference == Difference::Missing && active.get())
            .map(|(row, _)| (row.relative.clone(), row.folder))
            .collect::<Vec<_>>();
        if choices.is_empty() {
            return;
        }
        self.copy.set_sensitive(false);
        self.heading.set_text("Checking the selected items…");
        self.results.set_sensitive(false);
        let roots = self.roots.borrow().clone();
        let cancel = self.cancel.borrow().clone();
        let stop = cancel.clone();
        let destination = roots[1].clone();
        let worker = gio::spawn_blocking(move || scan::prepare(roots, choices, &stop));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = worker
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("Copy preparation stopped.")));
            let Some(this) = weak.upgrade().filter(|_| !cancel.is_cancelled()) else {
                return;
            };
            let Some(b) = this.browser.upgrade() else {
                return;
            };
            this.results.set_sensitive(true);
            let batches = match result {
                Ok(batches) => batches,
                Err(e) => return this.error(format!("{e:#}")),
            };
            if let Some(window) = this.window.upgrade() {
                window.close();
            }
            if let Err(e) = b
                .ops
                .get()
                .unwrap()
                .transfer_batch(b.parent(), batches, destination)
                .await
            {
                if b.window.is_visible() {
                    gtk::AlertDialog::builder()
                        .message("Could not finish copying")
                        .detail(format!("{e:#}"))
                        .build()
                        .show(Some(b.parent()));
                } else if let Some(app) = gio::Application::default() {
                    let notice = gio::Notification::new("Could not finish copying");
                    notice.set_body(Some(&format!("{e:#}")));
                    app.send_notification(None, &notice);
                }
            }
        });
    }
}
