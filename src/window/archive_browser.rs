//! An archive stays read-only. Browsing and verification don't create any
//! files. Saving a member requires choosing a destination for that member.
use super::{tools::*, *};
use crate::ops::browse::Index;
use std::{path::PathBuf, sync::Arc};

const PAGE: usize = 40;

struct Listing {
    ops: Ops,
    index: Arc<Index>,
    folder: RefCell<PathBuf>,
    offset: Cell<usize>,
    cancel: gio::Cancellable,
    parent: glib::WeakRef<gtk::Window>,
    search: gtk::SearchEntry,
    controls: gtk::Box,
    up: gtk::Button,
    path: gtk::Label,
    next: gtk::Button,
    prev: gtk::Button,
    list: gtk::ListBox,
    status: gtk::Label,
    test: gtk::Button,
}

enum Task {
    Verify,
    Preview(PathBuf),
    Save(PathBuf, PathBuf),
}

impl Listing {
    fn show(
        panel: &Panel,
        ops: Ops,
        index: Index,
        parent: glib::WeakRef<gtk::Window>,
        cancel: gio::Cancellable,
    ) {
        let test = gtk::Button::with_label("Test");
        test.set_tooltip_text(Some("Read all files and check for errors"));
        panel.header.pack_start(&test);
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Search this archive")
            .build();
        search.connect_stop_search(glib::clone!(
            #[weak(rename_to = dialog)]
            panel.dialog,
            move |entry| {
                if entry.text().is_empty() {
                    dialog.close();
                } else {
                    entry.set_text("");
                }
            }
        ));
        panel.body.append(&search);
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        panel.body.append(&controls);
        let button = |icon: &str, label: &str| {
            let b = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(label)
                .css_classes(["flat"])
                .build();
            b.update_property(&[gtk::accessible::Property::Label(label)]);
            controls.append(&b);
            b
        };
        let up = button("go-up-symbolic", "Parent folder");
        let path = gtk::Label::builder()
            .xalign(0.)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::Start)
            .css_classes(["heading"])
            .build();
        controls.append(&path);
        let prev = button("go-previous-symbolic", "Previous page");
        let next = button("go-next-symbolic", "Next page");
        let status = note(&panel.body, "");
        let state = Rc::new(Self {
            ops,
            index: Arc::new(index),
            folder: RefCell::default(),
            offset: Cell::new(0),
            cancel,
            parent,
            search,
            controls,
            up,
            path,
            next,
            prev,
            list: panel.group(""),
            status,
            test,
        });
        state.search.connect_search_changed(glib::clone!(
            #[weak]
            state,
            move |_| state.render(0)
        ));
        state.up.connect_clicked(glib::clone!(
            #[weak]
            state,
            move |_| {
                state.folder.borrow_mut().pop();
                state.render(0);
            }
        ));
        state.prev.connect_clicked(glib::clone!(
            #[weak]
            state,
            move |_| state.render(state.offset.get().saturating_sub(PAGE))
        ));
        state.next.connect_clicked(glib::clone!(
            #[weak]
            state,
            move |_| state.render(state.offset.get() + PAGE)
        ));
        state.test.connect_clicked(glib::clone!(
            #[weak]
            state,
            move |_| state.run(Task::Verify)
        ));
        state.render(0);
        panel.dialog.connect_closed(move |_| state.cancel.cancel());
    }

    fn render(self: &Rc<Self>, offset: usize) {
        self.list.remove_all();
        let folder = self.folder.borrow();
        let query = self.search.text().trim().to_lowercase();
        let searching = !query.is_empty();
        self.path.set_text(&if searching {
            "Search results".into()
        } else {
            format!("/{}", folder.display())
        });
        self.up
            .set_sensitive(!searching && folder.parent().is_some());
        let matches = self
            .index
            .entries
            .iter()
            .filter(|(p, _)| {
                if searching {
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&query)
                } else {
                    p.parent() == Some(folder.as_path())
                }
            })
            .collect::<Vec<_>>();
        let count = matches.len();
        let offset = if offset >= count { 0 } else { offset };
        self.offset.set(offset);
        self.prev.set_visible(count > PAGE);
        self.next.set_visible(count > PAGE);
        self.prev.set_sensitive(offset > 0);
        self.next.set_sensitive(offset + PAGE < count);
        self.status.set_text(&match count {
            0 if searching => "No matches".to_owned(),
            0 => "This folder is empty".to_owned(),
            _ => format!(
                "{}–{} of {count} · Open a file to preview text",
                offset + 1,
                (offset + PAGE).min(count)
            ),
        });
        for (path, size) in matches.into_iter().skip(offset).take(PAGE) {
            let title = if searching {
                path.as_os_str()
            } else {
                path.file_name().unwrap()
            };
            if self.index.unsupported.contains(path) {
                row(
                    &self.list,
                    "emblem-symbolic-link-symbolic",
                    &title.to_string_lossy(),
                    "Link or special file · unavailable for extraction",
                );
                continue;
            }
            let (icon, detail) = match size {
                None => ("folder-symbolic", String::new()),
                Some(bytes) => (
                    "text-x-generic-symbolic",
                    glib::format_size(*bytes).to_string(),
                ),
            };
            let r = row(&self.list, icon, &title.to_string_lossy(), &detail);
            r.set_activatable(true);
            let path = path.clone();
            if size.is_some() {
                let extract = suffix(&r, "document-save-as-symbolic", "Extract this file…");
                extract.connect_clicked(glib::clone!(
                    #[weak(rename_to=state)]
                    self,
                    #[strong]
                    path,
                    move |button| state.choose(path.clone(), button.clone().upcast())
                ));
                r.connect_activated(glib::clone!(
                    #[weak(rename_to=state)]
                    self,
                    move |_| state.run(Task::Preview(path.clone()))
                ));
            } else {
                r.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                r.connect_activated(glib::clone!(
                    #[weak(rename_to=state)]
                    self,
                    move |_| {
                        state.folder.replace(path.clone());
                        state.search.set_text("");
                        state.render(0);
                    }
                ));
            }
        }
    }

    fn choose(self: &Rc<Self>, member: PathBuf, focus: gtk::Widget) {
        let Some(parent) = self.parent.upgrade() else {
            return;
        };
        crate::extras::destination(
            &parent,
            "extract",
            glib::clone!(
                #[weak(rename_to=state)]
                self,
                move |dest| {
                    if let Some(dir) = local_path(&dest) {
                        state.run_with_focus(Task::Save(member.clone(), dir), Some(focus.clone()))
                    } else {
                        state.status.set_text("Choose a local destination folder.");
                    }
                }
            ),
        );
    }

    fn busy(&self, busy: bool) {
        self.controls.set_sensitive(!busy);
        self.list.set_sensitive(!busy);
        self.search.set_sensitive(!busy);
        self.test.set_sensitive(!busy);
    }

    fn run(self: &Rc<Self>, task: Task) {
        let focus = self
            .parent
            .upgrade()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window));
        self.run_with_focus(task, focus);
    }

    fn run_with_focus(self: &Rc<Self>, task: Task, focus: Option<gtk::Widget>) {
        self.busy(true);
        self.status.set_text(match &task {
            Task::Save(..) => "Extracting file…",
            Task::Preview(_) => "Reading preview…",
            Task::Verify => "Testing archive…",
        });
        let index = self.index.clone();
        let cancel = self.cancel.clone();
        let weak = Rc::downgrade(self);
        let ops = self.ops.clone();
        glib::spawn_future_local(async move {
            let result = match task {
                Task::Save(member, dir) => ops.extract_member(index, member, dir, cancel).await
                    .map(|p| (None, format!("Saved {}", p.display()))),
                Task::Verify => gio::spawn_blocking(move || {
                    index.test(&cancel)?;
                    let n = index.unsupported.len();
                    Ok((None, if n == 0 { "All files read successfully.".to_owned() }
                        else { format!("All regular files read successfully. Skipped {n} links or special files.") }))
                }).await.unwrap_or_else(|_| Err(anyhow::anyhow!("Could not test the archive."))),
                Task::Preview(member) => gio::spawn_blocking(move || index.preview(&member, &cancel)
                    .map(|text| (Some(member), text)))
                    .await.unwrap_or_else(|_| Err(anyhow::anyhow!("Could not preview this file."))),
            };
            let Some(state) = weak.upgrade() else { return };
            state.busy(false);
            if state.cancel.is_cancelled() {
                return;
            }
            // The folder picker can leave the window without keyboard focus
            // while the list is insensitive. Restore it inside the dialog.
            if let Some(widget) = focus.filter(|w| w.is_ancestor(&state.list)) {
                widget.grab_focus();
            } else {
                state.test.grab_focus();
            }
            match result {
                Ok((Some(member), text)) => {
                    let Some(parent) = state.parent.upgrade() else {
                        return;
                    };
                    state.status.set_text("Open a file to preview text");
                    let preview =
                        Panel::new(&member.to_string_lossy(), "Text preview · up to 256 KiB");
                    let view = gtk::TextView::builder()
                        .editable(false)
                        .cursor_visible(false)
                        .monospace(true)
                        .wrap_mode(gtk::WrapMode::WordChar)
                        .build();
                    view.buffer().set_text(&text);
                    preview.body.append(&view);
                    preview.dialog.present(Some(&parent));
                }
                Ok((None, msg)) => state.status.set_text(&msg),
                Err(err) => state.status.set_text(&err.to_string()),
            }
        });
    }
}

impl Browser {
    pub(super) fn browse_archive(&self, file: &gio::File) {
        let Some(path) = local_path(file).filter(|_| crate::ops::browse::supported(&name(file)))
        else {
            self.notify("Choose a supported local archive.");
            return;
        };
        let panel = Panel::new("Browse Archive", &name(file));
        let spinner = loading(&panel.body, "Reading archive…");
        let cancel = gio::Cancellable::new();
        panel.dialog.connect_closed(glib::clone!(
            #[strong]
            cancel,
            move |_| cancel.cancel()
        ));
        panel.present(self);
        let parent = self.parent().downgrade();
        let ops = self.ops.get().unwrap().clone();
        glib::spawn_future_local(async move {
            let token = cancel.clone();
            let result = gio::spawn_blocking(move || Index::load(path, &token)).await;
            if cancel.is_cancelled() {
                return;
            }
            panel.body.remove(&spinner);
            match result {
                Ok(Ok(index)) => Listing::show(&panel, ops, index, parent, cancel),
                Ok(Err(err)) => {
                    note(&panel.body, &err.to_string());
                }
                Err(_) => {
                    note(&panel.body, "Could not read the archive.");
                }
            }
        });
    }
}
