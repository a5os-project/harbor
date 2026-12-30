//! Workers overwrite a single snapshot. Large directory walks and per-chunk
//! callbacks cannot flood the GTK main context or block on a hidden popover.
use super::*;
use std::{
    sync::{Arc, Condvar, Mutex},
    time::Instant,
};

#[derive(Default, Clone)]
pub(super) struct Tracker {
    current: Arc<Mutex<Reading>>,
    changed: Arc<Condvar>,
}

#[derive(Default, Clone)]
struct Reading {
    name: String,
    position: usize,
    items: usize,
    bytes: u64,
    size: u64,
    verifying: bool,
    started: Option<Instant>,
    paused: Option<Instant>,
    queued: bool,
    limit: u64,
    next_chunk: Option<Instant>,
    verify_copies: bool,
    no_pause: bool,
    no_recovery: bool,
}

impl Reading {
    fn fraction(&self) -> Option<f64> {
        (self.size > 0).then(|| (self.bytes as f64 / self.size as f64).min(1.0))
    }

    fn detail(&self) -> String {
        if self.queued {
            return "Waiting for a copy slot".into();
        }
        let amount = glib::format_size(self.bytes);
        let mut detail = if let Some(fraction) = self.fraction() {
            format!(
                "{amount} of {}   ·   {:.0}%",
                glib::format_size(self.size),
                fraction * 100.
            )
        } else if self.bytes > 0 {
            format!("{amount} processed")
        } else {
            "Working…".into()
        };
        // Byte counters are scoped to one file. Avoid misleading estimates
        // during startup, after completion and while the worker is paused.
        if self.paused.is_none()
            && let Some(started) = self.started
            && let elapsed = started.elapsed().as_secs_f64()
            && elapsed >= 0.5
            && self.bytes > 0
            && self.bytes != self.size
        {
            let rate = self.bytes as f64 / elapsed;
            detail += &format!("   ·   {}/s", glib::format_size(rate.round() as u64));
            if self.size > self.bytes {
                let seconds = ((self.size - self.bytes) as f64 / rate).ceil() as u64;
                let eta = match seconds {
                    0..60 => format!("{seconds}s"),
                    60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
                    _ => format!("{}h {}m", seconds / 3600, (seconds / 60) % 60),
                };
                detail += &format!("   ·   {eta} left");
            }
        }
        if self.no_recovery {
            detail += " · Recovery unavailable";
        }
        detail
    }
}

impl Tracker {
    fn lock(&self) -> std::sync::MutexGuard<'_, Reading> {
        self.current.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn prepare(&self, name: String) {
        self.lock().name = name;
    }
    pub(super) fn configure(&self, queued: bool, limit: u64, verify: bool) {
        let mut state = self.lock();
        state.queued = queued;
        state.limit = limit;
        state.verify_copies = verify;
    }
    pub(super) fn disable_pause(&self) {
        let mut current = self.lock();
        current.no_pause = true;
        current.limit = 0;
    }
    pub(super) fn recovery_unavailable(&self) {
        self.lock().no_recovery = true;
    }
    pub(super) fn has_recovery_error(&self) -> bool {
        self.lock().no_recovery
    }
    pub(super) fn queued(&self) -> bool {
        self.lock().queued
    }
    pub(super) fn start(&self) {
        self.lock().queued = false;
    }
    pub(super) fn verifying_copies(&self) -> bool {
        self.lock().verify_copies
    }
    pub(super) fn completed_before_error(&self) -> usize {
        self.lock().position.saturating_sub(1)
    }
    fn toggle_pause(&self) {
        let mut current = self.lock();
        if let Some(paused) = current.paused.take() {
            if let Some(started) = &mut current.started {
                // A worker can start the next file just as Pause is clicked.
                *started += paused.max(*started).elapsed();
            }
            self.changed.notify_all();
        } else {
            current.paused = Some(Instant::now());
        }
    }
    // Called only by the worker. Cancel must also break a paused transfer,
    // including when it comes from the detached window's close request.
    pub(super) fn wait(&self, cancel: &Cancellable) {
        let mut current = self.lock();
        while !cancel.is_cancelled() {
            let interval = Duration::from_millis(100);
            let delay = if current.paused.is_some() {
                interval
            } else if let Some(next) = current.next_chunk
                && let Some(delay) = next.checked_duration_since(Instant::now())
            {
                delay.min(interval)
            } else {
                break;
            };
            current = self
                .changed
                .wait_timeout(current, delay)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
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
        current.started = Some(Instant::now());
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
        let delta = (bytes.max(0) as u64).saturating_sub(current.bytes);
        current.bytes = bytes.max(0) as u64;
        if total > 0 {
            current.size = total as u64;
        }
        // Some backends only report at completion (server-side copies and
        // reflinks). Don't impose a long artificial delay in that case.
        if current.limit > 0 && delta > 0 {
            let now = Instant::now();
            let cost = Duration::from_secs_f64((delta as f64 / current.limit as f64).min(1.));
            // Account for time already spent in the backend since the
            // last report. A slow connection needs no extra throttling.
            let elapsed = current
                .next_chunk
                .or(current.started)
                .map(|at| now.saturating_duration_since(at))
                .unwrap_or_default();
            current.next_chunk = Some(now + cost.saturating_sub(elapsed));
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
        "transfer" | "compare" | "duplicate" => "Copying",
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
        let body = gtk::Box::new(gtk::Orientation::Vertical, 4);
        body.append(&scroll);
        body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let transfers = gtk::Button::builder()
            .label("Show All Transfers")
            .action_name("win.transfers")
            .css_classes(["flat"])
            .build();
        transfers.connect_clicked(glib::clone!(
            #[weak]
            popover,
            move |_| popover.popdown()
        ));
        body.append(&transfers);
        popover.set_child(Some(&body));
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

pub(super) struct Row {
    panel: gtk::Box,
    heading: gtk::Label,
    filename: gtk::Label,
    detail: gtk::Label,
    bar: gtk::ProgressBar,
    cancel_button: gtk::Button,
    cancel: Cancellable,
    title: &'static str,
    pause: Option<gtk::Button>,
}

impl Row {
    pub(super) fn new(action: &str, cancel: &Cancellable, tracker: &Tracker) -> Self {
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
        let pause = matches!(action, "transfer" | "compare" | "duplicate" | "move").then(|| {
            let button = gtk::Button::builder()
                .css_classes(["circular"])
                .icon_name("media-playback-pause-symbolic")
                .tooltip_text("Pause transfer")
                .build();
            let tracker = tracker.clone();
            button.connect_clicked(move |_| tracker.toggle_pause());
            row.append(&button);
            button
        });
        row.append(&cancel_button);
        let filename = gtk::Label::builder()
            .xalign(0.)
            .max_width_chars(38)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .build();
        let bar = gtk::ProgressBar::new();
        let detail = gtk::Label::builder()
            .css_classes(["dim-label", "caption"])
            .wrap(true)
            .max_width_chars(44)
            .xalign(0.)
            .build();
        panel.append(&row);
        panel.append(&filename);
        panel.append(&bar);
        panel.append(&detail);
        Self {
            pause,
            panel,
            heading,
            filename,
            bar,
            detail,
            cancel_button,
            cancel: cancel.clone(),
            title: action_name(action),
        }
    }

    pub(super) fn widget(&self) -> &gtk::Box {
        &self.panel
    }

    pub(super) fn update(&self, tracker: &Tracker) -> (String, String, Option<f64>) {
        let current = tracker.lock().clone();
        let cancelled = self.cancel.is_cancelled();
        let fraction = current
            .fraction()
            .map(|f| (current.position.saturating_sub(1) as f64 + f) / current.items.max(1) as f64);
        if let Some(pause) = &self.pause {
            let paused = current.paused.is_some();
            let (icon, label) = if paused {
                ("media-playback-start-symbolic", "Resume transfer")
            } else {
                ("media-playback-pause-symbolic", "Pause transfer")
            };
            if pause.icon_name().as_deref() != Some(icon) {
                pause.set_icon_name(icon);
                pause.set_tooltip_text(Some(label));
            }
            pause.set_visible(!current.queued && !current.no_pause);
            pause.set_sensitive(!cancelled);
        }
        let title = if cancelled {
            "Cancelling…"
        } else if current.queued {
            "Queued"
        } else if current.paused.is_some() {
            "Paused · slot held"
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
        let detail = current.detail();
        self.detail.set_text(&detail);
        let label = if let Some(fraction) = current.fraction() {
            self.bar.set_fraction(fraction);
            format!("{:.0}%", fraction * 100.)
        } else {
            if current.paused.is_none() && !current.queued {
                self.bar.pulse();
            }
            "…".into()
        };
        (
            label,
            format!("{heading} {}\n{detail}", current.name),
            if cancelled { None } else { fraction },
        )
    }
}

pub(super) struct Display {
    shelf: Shelf,
    row: Row,
    detached: Option<gtk::Window>,
    started: Instant,
}

impl Display {
    pub(super) fn new(
        shelf: &Shelf,
        action: &str,
        cancel: &Cancellable,
        tracker: &Tracker,
    ) -> Self {
        Self {
            shelf: shelf.clone(),
            row: Row::new(action, cancel, tracker),
            detached: None,
            started: Instant::now(),
        }
    }

    // A window can disappear while GTK awaits a worker. Keep the job and its
    // controls available independently, without re-opening a file browser.
    pub(super) fn parent<'a>(&'a mut self, parent: &'a gtk::Window) -> &'a gtk::Window {
        if self.detached.is_none() && !parent.is_visible() {
            self.shelf.remove(&self.row.panel);
            let standalone = gtk::Window::builder()
                .title("Files — File Operation")
                .resizable(false)
                .default_width(360)
                .child(&self.row.panel)
                .build();
            let cancel = self.row.cancel.clone();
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
        activity: Option<&jobs::Activity<'_>>,
    ) {
        self.parent(parent);
        if self.detached.is_none() && self.started.elapsed() < Duration::from_millis(350) {
            return;
        }
        let (label, detail, fraction) = self.row.update(tracker);
        if let Some(active) = activity {
            active.progress(fraction);
        }
        if self.detached.is_none() {
            self.shelf.show(&self.row.panel, &label, &detail);
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.shelf.remove(&self.row.panel);
        if let Some(window) = self.detached.take() {
            window.destroy();
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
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

    #[test]
    fn rate_and_eta_are_scoped_to_the_current_file_and_pause() {
        let tracker = Tracker::default();
        tracker.begin(&File::for_path("/tmp/one"), 5000, false);
        tracker.lock().started = Some(Instant::now() - Duration::from_secs(1));
        tracker.report(1000, 5000);
        let detail = tracker.lock().detail();
        assert!(detail.contains("/s") && detail.contains("left"));
        tracker.toggle_pause();
        assert!(!tracker.lock().detail().contains("/s"));
        tracker.toggle_pause();
        tracker.begin(&File::for_path("/tmp/two"), 10, false);
        assert!(!tracker.lock().detail().contains("left"));
    }

    pub(in crate::ops) async fn wait_until(test: impl Fn() -> bool) {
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
            let ops = Ops::new(&window, crate::state::test_config(), |_| {});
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
            let next = Ops::new(&second, crate::state::test_config(), |_| {});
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
