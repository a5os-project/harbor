//! Session-wide transfer scheduling and activity. Jobs wait for admission on
//! the GTK context so a full queue never consumes the shared GIO worker pool.
use super::*;
pub(super) mod recovery;
use adw::prelude::*;
use std::{collections::VecDeque, rc::Weak};

const HISTORY: usize = 32;
const LIMITS: &[u64] = &[0, 1, 5, 10, 25, 50, 100];

#[derive(Default)]
pub(super) struct Desk {
    active: RefCell<Vec<Rc<Ticket>>>,
    recent: RefCell<VecDeque<Recent>>,
    panel: RefCell<Weak<Panel>>,
    concurrency: Cell<u32>,
    bandwidth: Cell<u32>,
    verify: Cell<bool>,
}

#[derive(Clone)]
struct CopyRequest {
    files: Vec<File>,
    dir: File,
}

impl CopyRequest {
    fn remaining(&self, done: usize) -> Option<Self> {
        (done < self.files.len()).then(|| Self {
            files: self.files[done..].to_vec(),
            dir: self.dir.clone(),
        })
    }

    fn summary(&self) -> String {
        format!("{} → {}", selection(&self.files), location(&self.dir))
    }
}

fn location(dir: &File) -> String {
    if dir.equal(&crate::state::home()) {
        "Home".into()
    } else {
        name(dir).unwrap_or_else(|_| "Folder".into())
    }
}

fn selection(files: &[File]) -> String {
    match files {
        [] => String::new(),
        [one] => location(one),
        _ => format!("{} items", files.len()),
    }
}

pub(super) struct Ticket {
    action: String,
    title: String,
    tracker: progress::Tracker,
    cancel: Cancellable,
    request: Option<CopyRequest>,
    row: RefCell<Option<progress::Row>>,
}

struct Recent {
    title: String,
    status: String,
    icon: &'static str,
    retry: Option<CopyRequest>,
}

impl Ticket {
    pub(super) fn update(&self) {
        if let Some(row) = &*self.row.borrow() {
            row.update(&self.tracker);
        }
    }
}

impl Desk {
    fn slots(&self) -> usize {
        // Unrestricted is the default, matching ordinary parallel file jobs.
        match self.concurrency.get() {
            0 => usize::MAX,
            n => n as usize,
        }
    }

    pub(super) fn begin(
        &self,
        action: &str,
        files: &[File],
        dir: &File,
        tracker: &progress::Tracker,
        cancel: &Cancellable,
    ) -> Rc<Ticket> {
        let request = matches!(action, "transfer" | "compare").then(|| CopyRequest {
            files: files.to_vec(),
            dir: dir.clone(),
        });
        if request.is_some() {
            let busy = self
                .active
                .borrow()
                .iter()
                .filter(|t| t.request.is_some())
                .count();
            let local =
                dir.has_uri_scheme("file") && files.iter().all(|f| f.has_uri_scheme("file"));
            tracker.configure(
                busy >= self.slots(),
                LIMITS
                    .get(self.bandwidth.get() as usize)
                    .copied()
                    .unwrap_or_default()
                    * 1_048_576,
                self.verify.get() && local,
            );
        }
        if !dir.has_uri_scheme("file")
            || (matches!(action, "move" | "duplicate")
                && files.iter().any(|f| !f.has_uri_scheme("file")))
        {
            tracker.disable_pause();
        }
        if let Some(copy) = &request {
            tracker.prepare(copy.summary());
        }
        let title = match &request {
            Some(copy) => format!("Copy {}", copy.summary()),
            None => {
                let item = selection(files);
                let label = match action {
                    "move" => "Move",
                    "duplicate" => "Duplicate",
                    "rename" => "Rename",
                    "restore" => "Restore",
                    "delete" => "Delete",
                    "trash" => "Move to Trash",
                    "empty-trash" => "Empty Trash",
                    "compress" => "Compress",
                    "extract" => "Extract",
                    "undo" => "Undo",
                    "redo" => "Redo",
                    "link" => "Create Link",
                    "new-file" => "New File",
                    "new-folder" => "New Folder",
                    _ => "File operation",
                };
                if item.is_empty() {
                    label.into()
                } else {
                    format!("{label} · {item}")
                }
            }
        };
        let ticket = Rc::new(Ticket {
            action: action.to_owned(),
            title,
            tracker: tracker.clone(),
            cancel: cancel.clone(),
            request,
            row: RefCell::default(),
        });
        self.active.borrow_mut().push(ticket.clone());
        self.refresh();
        ticket
    }

    fn promote(&self, ticket: &Rc<Ticket>) {
        let mut jobs = self.active.borrow_mut();
        if let (Some(next), Some(index)) = (
            jobs.iter().position(|t| t.tracker.queued()),
            jobs.iter().position(|t| Rc::ptr_eq(t, ticket)),
        ) && index > next
            && ticket.tracker.queued()
        {
            jobs[next..=index].rotate_right(1);
        }
        drop(jobs);
        self.refresh();
    }

    fn schedule(&self) {
        let jobs = self.active.borrow();
        let busy = jobs
            .iter()
            .filter(|t| t.request.is_some() && !t.tracker.queued())
            .count();
        for entry in jobs
            .iter()
            .filter(|t| t.tracker.queued() && !t.cancel.is_cancelled())
            .take(self.slots().saturating_sub(busy))
        {
            entry.tracker.start();
        }
        drop(jobs);
        self.refresh();
    }

    pub(super) fn finish(&self, ticket: &Rc<Ticket>, failed: bool, skipped: bool) {
        self.active.borrow_mut().retain(|t| !Rc::ptr_eq(t, ticket));
        let cancelled = ticket.cancel.is_cancelled() && failed;
        let (status, icon) = if cancelled {
            ("Cancelled", "process-stop-symbolic")
        } else if failed {
            ("Failed", "dialog-error-symbolic")
        } else if skipped {
            ("Finished with skipped items", "dialog-information-symbolic")
        } else if ticket.tracker.verifying_copies() {
            ("Completed and verified", "object-select-symbolic")
        } else {
            ("Completed", "object-select-symbolic")
        };
        let retry = ticket
            .request
            .as_ref()
            .filter(|_| failed && ticket.action == "transfer")
            .and_then(|copy| copy.remaining(ticket.tracker.completed_before_error()));
        let time = glib::DateTime::now_local()
            .and_then(|t| t.format("%H:%M"))
            .unwrap_or_default();
        let mut recent = self.recent.borrow_mut();
        recent.push_front(Recent {
            title: ticket.title.clone(),
            status: if ticket.tracker.has_recovery_error() {
                format!("{status} · Recovery unavailable · {time}")
            } else {
                format!("{status}   ·   {time}")
            },
            icon,
            retry,
        });
        recent.truncate(HISTORY);
        drop(recent);
        self.schedule();
    }

    fn refresh(&self) {
        if let Some(panel) = self.panel.borrow().upgrade() {
            panel.refresh();
        }
    }
}

struct Panel {
    window: glib::WeakRef<gtk::Window>,
    ops: Ops,
    active: gtk::Box,
    recovery: gtk::ListBox,
    recent: gtk::Box,
    empty: adw::StatusPage,
    clear: gtk::Button,
}

fn heading(title: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(title)
        .xalign(0.)
        .hexpand(true)
        .css_classes(["heading"])
        .build()
}

fn group() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, 8)
}

fn option(title: &str, subtitle: &str, widget: &impl IsA<gtk::Widget>) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .build();
    widget.set_valign(gtk::Align::Center);
    widget
        .as_ref()
        .update_property(&[gtk::accessible::Property::Label(title)]);
    row.add_suffix(widget);
    row.set_activatable_widget(Some(widget));
    row
}

fn preferences(
    desk: &Desk,
    session: &Rc<jobs::Session>,
    settings: &crate::state::Config,
) -> gtk::MenuButton {
    let pop = gtk::Popover::new();
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_size_request(368, -1);
    let queue = gtk::DropDown::from_strings(&["Unlimited", "1", "2", "3", "4"]);
    queue.set_selected(desk.concurrency.get());
    queue.connect_selected_notify(glib::clone!(
        #[weak]
        session,
        move |dropdown| {
            let desk = &session.transfers;
            desk.concurrency.set(dropdown.selected());
            desk.schedule();
        }
    ));
    list.append(&option(
        "Parallel copies",
        "Paused copies keep their slot until resumed or cancelled.",
        &queue,
    ));
    let rates: Vec<_> = LIMITS
        .iter()
        .map(|limit| {
            if *limit == 0 {
                "Unlimited".into()
            } else {
                format!("{limit} MiB/s")
            }
        })
        .collect();
    let rate = gtk::DropDown::from_strings(&rates.iter().map(String::as_str).collect::<Vec<_>>());
    rate.set_selected(desk.bandwidth.get());
    rate.connect_selected_notify(glib::clone!(
        #[weak]
        session,
        move |dropdown| {
            session.transfers.bandwidth.set(dropdown.selected());
        }
    ));
    list.append(&option(
        "Speed per copy",
        "Approximate for local copies and downloads.",
        &rate,
    ));
    let verify = gtk::Switch::builder().active(desk.verify.get()).build();
    verify.connect_active_notify(glib::clone!(
        #[weak]
        session,
        move |toggle| {
            session.transfers.verify.set(toggle.is_active());
        }
    ));
    list.append(&option(
        "Verify local copies",
        "Compare contents before publishing each copy.",
        &verify,
    ));
    let recovery = gtk::Switch::builder()
        .active(settings.borrow().recover_copies)
        .build();
    let settings = settings.clone();
    recovery.connect_active_notify(move |toggle| {
        let saved = {
            let mut config = settings.borrow_mut();
            config.recover_copies = toggle.is_active();
            config.save()
        };
        if let Err(e) = saved
            && let Some(parent) = toggle.root().and_downcast::<gtk::Window>()
        {
            gtk::AlertDialog::builder()
                .message("Could not save copy settings")
                .detail(e.to_string())
                .build()
                .show(Some(&parent));
        }
    });
    list.append(&option(
        "Recover local copies",
        "Remember this preference. Save private paths during local copies for review after a crash.",
        &recovery,
    ));
    let body = group();
    body.set_margin_top(8);
    body.set_margin_bottom(8);
    body.set_margin_start(8);
    body.set_margin_end(8);
    body.append(&heading("Copy settings"));
    body.append(&list);
    pop.set_child(Some(&body));
    gtk::MenuButton::builder()
        .icon_name("emblem-system-symbolic")
        .tooltip_text("Copy settings")
        .popover(&pop)
        .build()
}

async fn confirm(ops: &Ops, parent: &gtk::Window, copy: CopyRequest) -> bool {
    // A retry is always explicit. In particular never silently replay a
    // partially merged directory or an earlier overwrite decision.
    let display = |f: &File| {
        if f.has_uri_scheme("file")
            && let Some(path) = f.path()
        {
            path.display().to_string()
        } else {
            location(f)
        }
    };
    let preview = copy
        .files
        .iter()
        .take(6)
        .map(display)
        .collect::<Vec<_>>()
        .join("\n");
    let extra = copy.files.len().saturating_sub(6);
    let more = if extra == 0 {
        String::new()
    } else {
        format!("\n…and {extra} more")
    };
    let description = format!(
        "To {}\n\n{preview}{more}\n\nEach item will be copied from the beginning. Existing files will trigger the usual conflict choices.",
        display(&copy.dir)
    );
    if ask(parent, "Retry Copy?", &description, &["Cancel", "Retry"]).await == 1
        && parent.is_visible()
        && ops
            .0
            .parent
            .upgrade()
            .is_some_and(|owner| owner.is_visible())
    {
        let Some(owner) = ops.0.parent.upgrade() else {
            return false;
        };
        match ops
            .execute_request(&owner, "transfer", copy.files, copy.dir, Targets::new())
            .await
        {
            Ok(complete) => return complete,
            Err(error) => gtk::AlertDialog::builder()
                .message("Could not retry the copy")
                .detail(format!("{error:#}"))
                .build()
                .show(Some(parent)),
        }
    }
    false
}

impl Panel {
    fn is_current(self: &Rc<Self>) -> bool {
        self.ops.0.session.transfers.panel.borrow().as_ptr() == Rc::as_ptr(self)
    }

    fn refresh(self: &Rc<Self>) {
        if !self.is_current() {
            return;
        }
        let desk = &self.ops.0.session.transfers;
        for group in [&self.active, &self.recent] {
            while let Some(child) = group.first_child() {
                group.remove(&child);
            }
        }
        let jobs = desk.active.borrow();
        self.active.set_visible(!jobs.is_empty());
        self.active.append(&heading("In progress"));
        let mut first_waiting = true;
        for ticket in jobs.iter() {
            let frame = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            frame.add_css_class("card");
            let row = progress::Row::new(&ticket.action, &ticket.cancel, &ticket.tracker);
            row.widget().set_hexpand(true);
            row.update(&ticket.tracker);
            frame.append(row.widget());
            ticket.row.replace(Some(row));
            if ticket.tracker.queued() {
                if !first_waiting {
                    let next = gtk::Button::builder()
                        .label("Start Next")
                        .valign(gtk::Align::Center)
                        .margin_end(12)
                        .build();
                    next.connect_clicked(glib::clone!(
                        #[weak(rename_to = panel)]
                        self,
                        #[weak]
                        ticket,
                        move |_| {
                            panel.ops.0.session.transfers.promote(&ticket);
                        }
                    ));
                    frame.append(&next);
                }
                first_waiting = false;
            }
            self.active.append(&frame);
        }
        let recent = desk.recent.borrow();
        self.clear.set_sensitive(!recent.is_empty());
        self.recent.set_visible(!recent.is_empty());
        let recoverable = self.recovery.first_child().is_some();
        self.recovery.set_visible(recoverable);
        self.empty
            .set_visible(jobs.is_empty() && recent.is_empty() && !recoverable);
        if recent.is_empty() {
            return;
        }
        self.recent.append(&heading("Recent activity"));
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        for item in recent.iter() {
            let row = adw::ActionRow::builder()
                .use_markup(false)
                .title_lines(1)
                .build();
            row.set_title(&item.title);
            row.set_subtitle(&item.status);
            row.add_prefix(&gtk::Image::from_icon_name(item.icon));
            if let Some(copy) = &item.retry {
                let copy = copy.clone();
                let button = gtk::Button::builder()
                    .label("Retry…")
                    .valign(gtk::Align::Center)
                    .build();
                button.connect_clicked(glib::clone!(
                    #[weak(rename_to = panel)]
                    self,
                    move |_| {
                        let Some(parent) = panel.window.upgrade() else {
                            return;
                        };
                        let copy = copy.clone();
                        let ops = panel.ops.clone();
                        glib::spawn_future_local(async move {
                            confirm(&ops, &parent, copy).await;
                        });
                    }
                ));
                row.add_suffix(&button);
            }
            list.append(&row);
        }
        self.recent.append(&list);
    }
}

impl Ops {
    pub fn show_transfers(&self, parent: &gtk::Window) {
        let desk = &self.0.session.transfers;
        let previous = desk.panel.borrow().upgrade();
        if let Some(panel) = previous
            && let Some(window) = panel.window.upgrade()
        {
            if window.is_visible() && window.transient_for().as_ref() == Some(parent) {
                window.present();
                return;
            }
            // Retry and recovery actions belong to the browser that opened
            // Transfers. Rebuild them when another browser takes over.
            window.destroy();
        }
        let window = gtk::Window::builder()
            .title("Transfers")
            .transient_for(parent)
            .destroy_with_parent(true)
            .default_width(530)
            .default_height(530)
            .build();
        let bar = gtk::HeaderBar::new();
        window.set_titlebar(Some(&bar));
        let clear = gtk::Button::builder()
            .label("Clear")
            .tooltip_text("Clear recent activity")
            .build();
        clear.connect_clicked(glib::clone!(
            #[weak(rename_to = session)]
            self.0.session,
            move |_| {
                let desk = &session.transfers;
                desk.recent.borrow_mut().clear();
                desk.refresh();
            }
        ));
        bar.pack_start(&clear);
        bar.pack_end(&preferences(desk, &self.0.session, &self.0.settings));
        let empty = adw::StatusPage::builder()
            .icon_name("folder-download-symbolic")
            .title("No Transfers")
            .description("Active transfers and recent file operations will appear here.")
            .vexpand(true)
            .build();
        let panel = Rc::new(Panel {
            window: window.downgrade(),
            ops: self.clone(),
            active: group(),
            recovery: gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .css_classes(["boxed-list"])
                .build(),
            recent: group(),
            empty,
            clear,
        });
        let content = gtk::Box::new(gtk::Orientation::Vertical, 20);
        content.set_margin_top(16);
        content.set_margin_bottom(16);
        content.set_margin_start(16);
        content.set_margin_end(16);
        content.append(&panel.empty);
        content.append(&panel.active);
        content.append(&panel.recovery);
        content.append(&panel.recent);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&content)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        window.set_child(Some(&scroll));
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            window,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, mods| {
                if key == gdk::Key::Escape
                    || (key == gdk::Key::w && mods.contains(gdk::ModifierType::CONTROL_MASK))
                {
                    window.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        window.add_controller(keys);
        desk.panel.replace(Rc::downgrade(&panel));
        panel.refresh();
        recovery::load(&panel);
        window.connect_destroy(move |_| {
            if !panel.is_current() {
                return;
            }
            let desk = &panel.ops.0.session.transfers;
            desk.panel.replace(Weak::new());
            for ticket in desk.active.borrow().iter() {
                ticket.row.take();
            }
        });
        window.present();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_order_and_retry_exclude_finished_sources() {
        let desk = Desk::default();
        desk.concurrency.set(1);
        let files = ["one", "two", "three"].map(File::for_path);
        let dir = File::for_path("/destination");
        let start = || {
            desk.begin(
                "transfer",
                &files,
                &dir,
                &Default::default(),
                &Cancellable::new(),
            )
        };
        let first = start();
        let second = start();
        let last = start();
        assert!(!first.tracker.queued());
        assert!(second.tracker.queued() && last.tracker.queued());
        desk.promote(&last);
        first.tracker.item(2, 3);
        desk.finish(&first, true, false);
        assert!(second.tracker.queued() && !last.tracker.queued());
        assert_eq!(
            desk.recent.borrow()[0].retry.as_ref().unwrap().files,
            files[1..]
        );
        desk.finish(&last, false, false);
        assert!(!second.tracker.queued());
        desk.finish(&second, false, true);
        assert!(desk.recent.borrow()[0].retry.is_none());

        // A failed move could already have changed the source. It must
        // never be offered as a replayable copy.
        let moving = desk.begin(
            "move",
            &files,
            &dir,
            &Default::default(),
            &Cancellable::new(),
        );
        desk.finish(&moving, true, false);
        assert!(desk.recent.borrow()[0].retry.is_none());
    }

    #[test]
    fn verify_local_copies_before_publication() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("source");
        fs::create_dir(&source)?;
        fs::write(source.join("test.txt"), b"verified")?;
        let out = temp.path().join("out");
        fs::create_dir(&out)?;
        let mut job = super::super::tests::job();
        job.tracker.configure(false, 0, true);
        job.perform(
            "transfer",
            vec![File::for_path(&source)],
            File::for_path(&out),
            String::new(),
            vec![],
        )?;
        assert_eq!(fs::read(out.join("source/test.txt"))?, b"verified");
        assert_eq!(job.moves.len(), 1);
        Ok(())
    }

    #[test]
    #[ignore = "requires tests/jobs.sh with a private WebDAV mount and GTK session"]
    fn transfers_window_queue_pause_and_cancel() -> Result<()> {
        use progress::tests::wait_until;
        let uri = std::env::var("HARBOR_JOBS_DAV")?;
        assert!(uri.starts_with("dav://127.0.0.1:"));
        adw::init()?;
        glib::MainContext::default().block_on(async {
            let temp = tempfile::tempdir()?;
            let dir = File::for_path(temp.path());
            let window = gtk::Window::builder().title("Files").build();
            let ops = Ops::new(&window, crate::state::test_config(), |_| {});
            window.present();
            let desk = &ops.0.session.transfers;
            desk.concurrency.set(1);
            ops.show_transfers(&window);
            let panel = desk.panel.borrow().upgrade().unwrap();
            let remote = File::for_uri(&uri);
            let submit = |name: &'static str| {
                let (ops, owner, file, dir) =
                    (ops.clone(), window.clone(), remote.child(name), dir.clone());
                glib::spawn_future_local(async move {
                    if name == "first.txt" {
                        ops.execute_request(&owner, "transfer", vec![file], dir, Targets::new())
                            .await
                    } else {
                        ops.transfer_batch(&owner, vec![(dir.clone(), vec![file])], dir)
                            .await
                    }
                })
            };
            let first = submit("first.txt");
            let second = submit("second.txt");
            wait_until(|| desk.active.borrow().len() == 2).await;
            let active = desk.active.borrow()[0].clone();
            assert!(desk.active.borrow()[1].tracker.queued());
            let pause_button = || {
                let row = active.row.borrow();
                let heading = row.as_ref().unwrap().widget().first_child().unwrap();
                heading
                    .last_child()
                    .unwrap()
                    .prev_sibling()
                    .unwrap()
                    .downcast::<gtk::Button>()
                    .unwrap()
            };
            wait_until(|| pause_button().is_mapped()).await;
            let pause = pause_button();
            pause.emit_clicked();
            wait_until(|| pause.tooltip_text().as_deref() == Some("Resume transfer")).await;
            if let Some(path) = std::env::var_os("HARBOR_TRANSFERS_SCREENSHOT") {
                assert!(
                    std::process::Command::new("import")
                        .args(["-window", "root"])
                        .arg(path)
                        .status()?
                        .success()
                );
            }
            // A dropped comparison must leave its queued group controllable.
            let third = submit("remote.txt");
            wait_until(|| desk.active.borrow().len() == 3).await;
            third.abort();
            desk.active.borrow()[2].cancel.cancel();
            wait_until(|| desk.active.borrow().len() == 2).await;

            let browser = gtk::Window::new();
            let next = Ops::new(&browser, crate::state::test_config(), |_| {});
            browser.present();
            let old_window = panel.window.upgrade().unwrap();
            next.show_transfers(&browser);
            assert!(!old_window.is_visible());
            window.close();
            // Late completion of work from the first Transfers window must
            // not steal progress updates from the new one.
            panel.refresh();
            drop(old_window);
            let panel = desk.panel.borrow().upgrade().unwrap();
            assert!(Rc::ptr_eq(&next.0, &panel.ops.0));
            wait_until(|| pause_button().is_mapped()).await;
            let pause = pause_button();
            assert_eq!(pause.tooltip_text().as_deref(), Some("Resume transfer"));
            pause.emit_clicked();
            wait_until(|| pause.tooltip_text().as_deref() == Some("Pause transfer")).await;
            pause.emit_clicked();
            active.cancel.cancel();
            assert!(!first.await.unwrap()?);
            assert!(second.await.unwrap()?);
            assert!(!temp.path().join("first.txt").exists());
            assert!(!temp.path().join("remote.txt").exists());
            assert!(temp.path().join("second.txt").exists());
            assert!(desk.active.borrow().is_empty());
            assert!(desk.recent.borrow()[1].retry.is_some());
            // A comparison with separate parent directories is a single
            // operation. A future retry must re-check the comparison plan.
            let mut groups = vec![];
            for n in ["one", "two", "three"] {
                let sub = dir.child(n);
                fs::create_dir(sub.path().unwrap())?;
                let file = dir.child(format!("{n}.txt"));
                fs::write(file.path().unwrap(), n)?;
                groups.push((sub, vec![file]));
            }
            let previous = next.0.session.undo.borrow().len();
            assert!(next.transfer_batch(&browser, groups, dir.clone()).await?);
            assert_eq!(next.0.session.undo.borrow().len(), previous + 1);
            assert_eq!(next.0.session.undo.borrow().last().unwrap().len(), 3);
            for n in ["one", "two", "three"] {
                assert_eq!(
                    fs::read_to_string(temp.path().join(n).join(format!("{n}.txt")))?,
                    n
                );
            }
            assert!(panel.recent.is_visible());
            panel.clear.emit_clicked();
            assert!(desk.recent.borrow().is_empty());
            panel.window.upgrade().unwrap().close();
            browser.close();
            Ok(())
        })
    }
}
