//! Workers overwrite a single snapshot. Large directory walks and per-chunk
//! callbacks cannot flood the GTK main context or block on a hidden popover.
use super::*;
use std::sync::{Arc, Mutex};

#[derive(Default, Clone)]
pub(super) struct Tracker(Arc<Mutex<Reading>>);

#[derive(Default, Clone)]
struct Reading {
    name: String,
    position: usize,
    items: usize,
    bytes: u64,
    size: u64,
    verifying: bool,
}

impl Reading {
    fn fraction(&self) -> Option<f64> {
        (self.size > 0).then(|| (self.bytes as f64 / self.size as f64).min(1.0))
    }

    fn detail(&self) -> String {
        let amount = glib::format_size(self.bytes);
        if let Some(fraction) = self.fraction() {
            format!(
                "{amount} of {}   ·   {:.0}%",
                glib::format_size(self.size),
                fraction * 100.
            )
        } else if self.bytes > 0 {
            format!("{amount} processed")
        } else {
            "Working…".into()
        }
    }
}

impl Tracker {
    fn lock(&self) -> std::sync::MutexGuard<'_, Reading> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn item(&self, position: usize, items: usize) {
        let mut current = self.lock();
        current.position = position;
        current.items = items;
    }
    pub(super) fn begin(&self, file: &File, size: u64, verifying: bool) {
        let display = file
            .basename()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| file.parse_name().to_string());
        let mut current = self.lock();
        current.name = display;
        current.verifying = verifying;
        current.size = size;
        current.bytes = 0;
    }
    pub(super) fn set_size(&self, size: u64) {
        self.lock().size = size;
    }
    pub(super) fn advance(&self, n: usize) {
        let mut current = self.lock();
        current.bytes = current.bytes.saturating_add(n as u64);
    }
    pub(super) fn report(&self, bytes: i64, total: i64) {
        let mut current = self.lock();
        current.bytes = bytes.max(0) as u64;
        if total > 0 {
            current.size = total as u64;
        }
    }
}

/// Keeps cancellation responsive while tar requests chunks from a file.
pub(super) struct Counted<'a, R> {
    pub job: &'a Job,
    pub source: R,
}
impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.job.cancel.is_cancelled() {
            return Err(std::io::Error::other("Cancelled"));
        }
        let n = self.source.read(buf)?;
        self.job.tracker.advance(n);
        Ok(n)
    }
}

fn action_name(action: &str) -> &'static str {
    match action {
        "move" => "Moving",
        "transfer" | "duplicate" => "Copying",
        "compress" => "Compressing",
        "extract" => "Extracting",
        "empty-trash" => "Emptying Trash",
        "delete" => "Deleting",
        "trash" => "Moving to Trash",
        "rename" => "Renaming",
        "restore" => "Restoring",
        "undo" => "Undoing",
        "redo" => "Redoing",
        _ => "Working",
    }
}

/// One popover per browser. Each long-running operation owns only its row.
#[derive(Clone)]
pub(super) struct Shelf {
    pub button: gtk::MenuButton,
    rows: gtk::Box,
    count: Rc<Cell<usize>>,
}

impl Shelf {
    pub(super) fn new() -> Self {
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&rows)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .max_content_height(420)
            .build();
        let popover = gtk::Popover::new();
        popover.set_child(Some(&scroll));
        let button = gtk::MenuButton::builder()
            .visible(false)
            .tooltip_text("File operations")
            .popover(&popover)
            .build();
        Self {
            button,
            rows,
            count: Rc::default(),
        }
    }

    fn set_count(&self, count: usize) {
        self.count.set(count);
        if count == 0 {
            self.button.popdown();
            self.button.set_visible(false);
            return;
        }
        let (label, tooltip) = if count == 1 {
            ("1 job".into(), "File operation".into())
        } else {
            (format!("{count} jobs"), format!("{count} file operations"))
        };
        self.button.set_label(&label);
        self.button.set_tooltip_text(Some(&tooltip));
        self.button.set_visible(true);
    }

    fn show(&self, panel: &gtk::Box, label: &str, detail: &str) {
        if panel.parent().is_none() {
            self.rows.append(panel);
            self.set_count(self.count.get() + 1);
        }
        if self.count.get() == 1 {
            if self.button.label().as_deref() != Some(label) {
                self.button.set_label(label);
            }
            self.button.set_tooltip_text(Some(detail));
        }
    }

    fn remove(&self, panel: &gtk::Box) {
        if panel.parent().as_ref() != Some(self.rows.upcast_ref()) {
            return;
        }
        self.rows.remove(panel);
        self.set_count(self.count.get() - 1);
    }
}

pub(super) struct Display {
    shelf: Shelf,
    panel: gtk::Box,
    heading: gtk::Label,
    filename: gtk::Label,
    detail: gtk::Label,
    bar: gtk::ProgressBar,
    cancel_button: gtk::Button,
    cancel: Cancellable,
    title: &'static str,
    detached: Option<gtk::Window>,
    started: std::time::Instant,
}

impl Display {
    pub(super) fn new(shelf: &Shelf, action: &str, cancel: &Cancellable) -> Self {
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
        panel.set_size_request(295, -1);
        panel.set_margin_top(14);
        panel.set_margin_bottom(14);
        panel.set_margin_start(14);
        panel.set_margin_end(14);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let heading = gtk::Label::builder()
            .css_classes(["heading"])
            .xalign(0.)
            .hexpand(true)
            .build();
        let cancel_button = gtk::Button::builder()
            .icon_name("process-stop-symbolic")
            .tooltip_text("Cancel operation")
            .css_classes(["circular"])
            .build();
        let stop = cancel.clone();
        cancel_button.connect_clicked(move |b| {
            b.set_sensitive(false);
            stop.cancel();
        });
        row.append(&heading);
        row.append(&cancel_button);
        let filename = gtk::Label::builder()
            .xalign(0.)
            .max_width_chars(38)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .build();
        let bar = gtk::ProgressBar::new();
        let detail = gtk::Label::builder()
            .css_classes(["dim-label", "caption"])
            .xalign(0.)
            .build();
        panel.append(&row);
        panel.append(&filename);
        panel.append(&bar);
        panel.append(&detail);
        Self {
            shelf: shelf.clone(),
            panel,
            heading,
            filename,
            bar,
            detail,
            cancel_button,
            cancel: cancel.clone(),
            title: action_name(action),
            detached: None,
            started: std::time::Instant::now(),
        }
    }

    // A window can disappear while GTK awaits a worker. Keep the job and its
    // controls available independently, without re-opening a file browser.
    pub(super) fn parent<'a>(&'a mut self, parent: &'a gtk::Window) -> &'a gtk::Window {
        if self.detached.is_none() && !parent.is_visible() {
            self.shelf.remove(&self.panel);
            let standalone = gtk::Window::builder()
                .title("Files — File Operation")
                .resizable(false)
                .default_width(360)
                .child(&self.panel)
                .build();
            let cancel = self.cancel.clone();
            standalone.connect_close_request(move |_| {
                cancel.cancel();
                glib::Propagation::Stop
            });
            standalone.present();
            self.detached = Some(standalone);
        }
        self.detached.as_ref().unwrap_or(parent)
    }

    pub(super) fn update(
        &mut self,
        parent: &gtk::Window,
        tracker: &Tracker,
        activity: &jobs::Activity<'_>,
    ) {
        self.parent(parent);
        if self.detached.is_none() && self.started.elapsed() < Duration::from_millis(350) {
            return;
        }
        let current = tracker.lock().clone();
        let cancelled = self.cancel.is_cancelled();
        let fraction = current
            .fraction()
            .map(|f| (current.position.saturating_sub(1) as f64 + f) / current.items.max(1) as f64);
        activity.progress(if cancelled { None } else { fraction });
        let title = if cancelled {
            "Cancelling…"
        } else if current.verifying {
            "Verifying"
        } else {
            self.title
        };
        let heading = if current.items > 1 && current.position > 0 {
            format!("{title}   ·   {} of {}", current.position, current.items)
        } else {
            title.to_owned()
        };
        self.heading.set_text(&heading);
        self.filename.set_text(if current.name.is_empty() {
            "Preparing…"
        } else {
            &current.name
        });
        self.cancel_button.set_sensitive(!cancelled);
        self.detail.set_text(&current.detail());
        let label = if let Some(fraction) = current.fraction() {
            self.bar.set_fraction(fraction);
            format!("{:.0}%", fraction * 100.)
        } else {
            self.bar.pulse();
            "…".into()
        };
        if self.detached.is_none() {
            self.shelf.show(
                &self.panel,
                &label,
                &format!("{heading} {}\n{}", current.name, current.detail()),
            );
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.shelf.remove(&self.panel);
        if let Some(window) = self.detached.take() {
            window.destroy();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bytes_are_scoped_to_the_current_file() {
        let tracker = Tracker::default();
        tracker.item(2, 7);
        tracker.begin(&File::for_path("/tmp/one"), 0, false);
        tracker.report(25, 100);
        assert_eq!(tracker.lock().fraction(), Some(0.25));
        tracker.report(102, 100);
        assert_eq!(tracker.lock().fraction(), Some(1.0));
        tracker.begin(&File::for_path("/tmp/two"), 0, false);
        tracker.advance(33);
        let reading = tracker.lock().clone();
        assert_eq!((reading.position, reading.items, reading.bytes), (2, 7, 33));
        assert_eq!(reading.fraction(), None);
        tracker.begin(&File::for_path("/tmp/two"), 12, true);
        tracker.advance(6);
        assert_eq!(tracker.lock().fraction(), Some(0.5));
    }

    async fn wait_until(test: impl Fn() -> bool) {
        let start = std::time::Instant::now();
        while !test() {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "Timed out waiting for GTK"
            );
            glib::timeout_future(Duration::from_millis(20)).await;
        }
    }

    #[test]
    #[ignore = "requires tests/jobs.sh with a private WebDAV mount and GTK session"]
    fn parallel_jobs_and_shared_history() -> Result<()> {
        let uri = std::env::var("HARBOR_JOBS_DAV")?;
        assert!(uri.starts_with("dav://127.0.0.1:"));
        adw::init()?;
        glib::MainContext::default().block_on(async {
            let app = gio::Application::builder()
                .application_id("io.github.andershfranzen.Harbor")
                .build();
            app.register(gio::Cancellable::NONE)?;
            let bus = app.dbus_connection().unwrap();
            let updates = Rc::new(RefCell::new(Vec::new()));
            let seen = updates.clone();
            let _watch = bus.subscribe_to_signal(
                bus.unique_name().as_deref(),
                Some("com.canonical.Unity.LauncherEntry"),
                Some("Update"),
                None,
                Some("application://io.github.andershfranzen.Harbor.desktop"),
                gio::DBusSignalFlags::NONE,
                move |signal| {
                    let (_, values) = signal
                        .parameters
                        .get::<(String, std::collections::HashMap<String, glib::Variant>)>()
                        .unwrap();
                    assert_eq!(values.len(), 2);
                    seen.borrow_mut().push((
                        values["progress-visible"].get::<bool>().unwrap(),
                        values["progress"].get::<f64>().unwrap(),
                    ));
                },
            );
            let temp = tempfile::tempdir()?;
            let dir = File::for_path(temp.path());
            let window = gtk::Window::builder()
                .title("Files")
                .default_width(620)
                .default_height(500)
                .build();
            let ops = Ops::new(&window, |_, _| {});
            let header = gtk::HeaderBar::new();
            header.pack_end(&ops.progress_button());
            window.set_titlebar(Some(&header));
            window.present();
            let remote = File::for_uri(&uri);
            let mut workers = vec![];
            for name in ["first.txt", "second.txt"] {
                let (ops, owner, file, dir) =
                    (ops.clone(), window.clone(), remote.child(name), dir.clone());
                workers.push(glib::spawn_future_local(async move {
                    ops.execute(&owner, "transfer", vec![file], dir).await
                }));
            }
            let shelf = &ops.0.shelf;
            wait_until(|| shelf.count.get() == 2).await;
            assert_eq!(shelf.button.label().as_deref(), Some("2 jobs"));
            shelf.button.popup();
            let first = shelf.rows.first_child().unwrap();
            let last = shelf.rows.last_child().unwrap();
            wait_until(|| first.is_mapped() && last.is_mapped()).await;
            if let Some(path) = std::env::var_os("HARBOR_JOBS_SCREENSHOT") {
                glib::timeout_future(Duration::from_millis(300)).await;
                assert!(
                    std::process::Command::new("import")
                        .args(["-window", "root"])
                        .arg(path)
                        .status()?
                        .success()
                );
            }
            let heading = first.first_child().unwrap();
            let cancelled = heading
                .next_sibling()
                .unwrap()
                .downcast::<gtk::Label>()
                .unwrap()
                .text();
            assert!(matches!(cancelled.as_str(), "first.txt" | "second.txt"));
            let remaining = if cancelled == "first.txt" {
                "second.txt"
            } else {
                "first.txt"
            };
            let stop = heading
                .last_child()
                .unwrap()
                .downcast::<gtk::Button>()
                .unwrap();
            stop.emit_clicked();
            wait_until(|| shelf.count.get() == 1).await;
            assert!(last.is_mapped() && shelf.button.is_visible());
            assert!(!stop.is_sensitive());
            let second = gtk::Window::new();
            let next = Ops::new(&second, |_, _| {});
            second.present();
            let overlap = next
                .execute(
                    &second,
                    "transfer",
                    vec![remote.child(remaining)],
                    dir.clone(),
                )
                .await;
            assert!(
                overlap
                    .unwrap_err()
                    .to_string()
                    .contains("Another file operation")
            );
            assert!(
                next.execute(&second, "undo", vec![], dir.clone())
                    .await
                    .is_err()
            );
            window.close();
            wait_until(|| shelf.count.get() == 0).await;
            assert!(last.is_mapped(), "remaining job should detach");
            for worker in workers {
                worker.await.unwrap()?;
            }
            assert!(!last.is_mapped());
            wait_until(|| updates.borrow().last() == Some(&(false, 0.))).await;
            let history = updates.take();
            assert!(
                history
                    .iter()
                    .any(|&(visible, f)| visible && f > 0. && f < 1.)
            );
            assert!(
                history[..history.len() - 1]
                    .iter()
                    .all(|&(visible, _)| visible),
                "Cancelling one job hid a still-active download"
            );
            drop(ops);
            assert!(!temp.path().join(cancelled.as_str()).exists());
            assert_eq!(
                fs::read_dir(temp.path())?.count(),
                1,
                "no staging files left"
            );
            assert_eq!(
                fs::read(temp.path().join(remaining))?,
                vec![remaining.as_bytes()[0]; 4 * 1024 * 1024]
            );

            // The first window no longer exists. Undo and redo its completed
            // download in another window via the real, isolated Trash backend.
            next.execute(&second, "undo", vec![], dir.clone()).await?;
            assert!(!temp.path().join(remaining).exists());
            next.execute(&second, "redo", vec![], dir.clone()).await?;
            assert_eq!(
                fs::metadata(temp.path().join(remaining))?.len(),
                4 * 1024 * 1024
            );
            second.close();
            Ok(())
        })
    }
}
