pub(crate) mod archive_preview;
mod inspector;
mod palette;
use gtk::{gdk, gio, glib, prelude::*};
pub use inspector::Inspector;
use std::{cell::Cell, ffi::OsStr, time::Duration};

const PRIORITY: glib::Priority = glib::Priority::DEFAULT;
const INFO: &str = "standard::*,time::*,owner::*,unix::uid,unix::gid,unix::mode,unix::device,unix::inode,access::can-write,metadata::custom-icon";

fn error(parent: &gtk::Window, detail: &str) {
    gtk::AlertDialog::builder()
        .message("Could not complete the request")
        .detail(detail)
        .build()
        .show(Some(parent));
}

fn window(
    parent: &gtk::Window,
    title: &str,
    width: i32,
    height: i32,
) -> (gtk::Window, gtk::HeaderBar) {
    let win = gtk::Window::builder()
        .transient_for(parent)
        .destroy_with_parent(true)
        .title(title)
        .default_width(width)
        .default_height(height)
        .build();
    let bar = gtk::HeaderBar::new();
    win.set_titlebar(Some(&bar));
    let keys = gtk::EventControllerKey::new();
    let weak = win.downgrade();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            if let Some(win) = weak.upgrade() {
                win.close();
            }
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    win.add_controller(keys);
    (win, bar)
}

fn panel() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(14)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(20)
        .margin_end(20)
        .build()
}

fn card() -> gtk::ListBox {
    gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build()
}

fn field(parent: &gtk::ListBox, key: &str, value: &str) -> gtk::Label {
    let line = gtk::Box::builder()
        .spacing(12)
        .margin_start(14)
        .margin_end(14)
        .margin_top(7)
        .margin_bottom(7)
        .build();
    line.append(
        &gtk::Label::builder()
            .label(key)
            .xalign(0.0)
            .css_classes(["dim-label"])
            .build(),
    );
    let label = gtk::Label::builder()
        .label(value)
        .selectable(true)
        .wrap(true)
        .hexpand(true)
        .xalign(1.0)
        .justify(gtk::Justification::Right)
        .max_width_chars(32)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    line.append(&label);
    parent.append(
        &gtk::ListBoxRow::builder()
            .child(&line)
            .activatable(false)
            .build(),
    );
    label
}

fn summary_icon(file: &gio::File, info: &gio::FileInfo) -> gtk::Image {
    let image = gtk::Image::new();
    if let Some(icon) = crate::places::file_icon(file, info) {
        image.set_from_gicon(&icon);
    }
    image.set_pixel_size(72);
    image
}

type Properties = Vec<(&'static str, String)>;

fn add_property(data: &mut Properties, key: &'static str, value: &str) {
    let value = value.trim().trim_matches('"');
    if !value.is_empty() && value != "N/A" && !data.iter().any(|(label, _)| *label == key) {
        data.push((key, value.replace('\0', "�").chars().take(512).collect()));
    }
}

fn exif_data(path: &std::path::Path) -> Properties {
    use exif::{In, Tag};
    let mut result = Vec::new();
    if let Ok(file) = std::fs::File::open(path)
        && let Ok(data) =
            exif::Reader::new().read_from_container(&mut std::io::BufReader::new(file))
    {
        for (key, tag) in [
            ("Date taken", Tag::DateTimeOriginal),
            ("Manufacturer", Tag::Make),
            ("Camera", Tag::Model),
            ("Lens", Tag::LensModel),
            ("Exposure", Tag::ExposureTime),
            ("Aperture", Tag::FNumber),
            ("Focal length", Tag::FocalLength),
            ("ISO", Tag::PhotographicSensitivity),
            ("Artist", Tag::Artist),
            ("Copyright", Tag::Copyright),
        ] {
            if let Some(field) = data.get_field(tag, In::PRIMARY) {
                add_property(
                    &mut result,
                    key,
                    &field.display_value().with_unit(&data).to_string(),
                );
            }
        }
    }
    result
}

fn office_data(path: &std::path::Path) -> Properties {
    use std::io::Read;
    let mut result = Vec::new();
    let Ok(input) = std::fs::File::open(path) else {
        return result;
    };
    let Ok(mut archive) = zip::ZipArchive::new(input) else {
        return result;
    };
    for name in ["meta.xml", "docProps/core.xml", "docProps/app.xml"] {
        let Ok(entry) = archive.by_name(name) else {
            continue;
        };
        let mut xml = String::new();
        if entry.take(1024 * 1024).read_to_string(&mut xml).is_err() {
            continue;
        }
        let Ok(doc) = roxmltree::Document::parse(&xml) else {
            continue;
        };
        for node in doc.descendants().filter(|n| n.is_element()) {
            let tag = node.tag_name().name();
            if tag == "document-statistic" {
                for attr in node.attributes() {
                    let label = match attr.name() {
                        "page-count" => "Pages",
                        "word-count" => "Words",
                        "table-count" => "Tables",
                        "character-count" => "Characters",
                        _ => continue,
                    };
                    add_property(&mut result, label, attr.value());
                }
            }
            let label = match tag {
                "title" => "Title",
                "subject" => "Subject",
                "creator" | "initial-creator" => "Author",
                "lastModifiedBy" => "Last editor",
                "generator" | "Application" => "Application",
                "Pages" => "Pages",
                "Words" => "Words",
                "Characters" => "Characters",
                "Slides" => "Slides",
                "Company" => "Company",
                _ => continue,
            };
            if let Some(value) = node.text() {
                add_property(&mut result, label, value);
            }
        }
    }
    result
}

fn pdf_data(raw: &str) -> Properties {
    let mut result = Vec::new();
    for line in raw.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let label = match key {
            "Title" => "Title",
            "Author" => "Author",
            "Subject" => "Subject",
            "Creator" => "Creator",
            "Pages" => "Pages",
            "Page size" => "Page size",
            "PDF version" => "PDF version",
            "Encrypted" => "Encrypted",
            "Producer" => "Producer",
            _ => continue,
        };
        add_property(&mut result, label, value);
    }
    result
}

fn media_data(raw: &str) -> Properties {
    let mut result = Vec::new();
    let Ok(data) = serde_json::from_str::<serde_json::Value>(raw) else {
        return result;
    };
    let fmt = &data["format"];
    if let Some(tags) = fmt["tags"].as_object() {
        for (name, value) in tags {
            let label = match name.to_lowercase().as_str() {
                "title" => "Title",
                "artist" => "Artist",
                "album" => "Album",
                "date" => "Date",
                "genre" => "Genre",
                "track" => "Track",
                _ => continue,
            };
            if let Some(text) = value.as_str() {
                add_property(&mut result, label, text);
            }
        }
    }
    if let Some(s) = fmt["duration"]
        .as_str()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.)
    {
        let seconds = s.round() as u64;
        add_property(
            &mut result,
            "Duration",
            &format!(
                "{}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            ),
        );
    }
    if let Some(rate) = fmt["bit_rate"].as_str().and_then(|v| v.parse::<u64>().ok()) {
        add_property(&mut result, "Bit rate", &format!("{} kb/s", rate / 1000));
    }
    for stream in data["streams"].as_array().into_iter().flatten() {
        let codec = stream["codec_long_name"]
            .as_str()
            .or_else(|| stream["codec_name"].as_str())
            .unwrap_or_default();
        match stream["codec_type"].as_str() {
            Some("audio") => {
                add_property(&mut result, "Audio codec", codec);
                if let Some(rate) = stream["sample_rate"].as_str() {
                    add_property(&mut result, "Sample rate", &format!("{rate} Hz"));
                }
                if let Some(channels) = stream["channels"].as_u64() {
                    add_property(&mut result, "Channels", &channels.to_string());
                }
            }
            Some("video") if stream["disposition"]["attached_pic"] != 1 => {
                add_property(&mut result, "Video codec", codec);
                if let (Some(w), Some(h)) = (stream["width"].as_u64(), stream["height"].as_u64()) {
                    add_property(&mut result, "Dimensions", &format!("{w} × {h} px"));
                }
                if let Some((a, b)) = stream["avg_frame_rate"]
                    .as_str()
                    .and_then(|v| v.split_once('/'))
                    && let (Ok(a), Ok(b)) = (a.parse::<u64>(), b.parse::<u64>())
                    && b > 0
                    && a > 0
                {
                    add_property(
                        &mut result,
                        "Frame rate",
                        &format!("{:.2} fps", a as f64 / b as f64),
                    );
                }
            }
            _ => {}
        }
    }
    result
}

// A detached GLib task keeps reading and decoding the old selection. Tie each
// renderer to its owner and replace it on navigation, including PDF page turns.
#[derive(Default)]
struct RenderTask(Cell<Option<glib::JoinHandle<()>>>);

impl RenderTask {
    fn start(&self, render: impl Future<Output = ()> + 'static) {
        self.cancel();
        self.0.set(Some(glib::spawn_future_local(render)));
    }

    fn cancel(&self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl Drop for RenderTask {
    fn drop(&mut self) {
        self.cancel();
    }
}

// Cancelling a GIO read or wait does not stop the child. Keep the guard
// alive across both operations, including timeout and early return paths.
struct PreviewProcess(gio::Subprocess);

impl Drop for PreviewProcess {
    fn drop(&mut self) {
        if self.0.identifier().is_some() {
            self.0.force_exit();
        }
    }
}

impl PreviewProcess {
    async fn output(self, limit: usize, timeout: Duration) -> Option<glib::Bytes> {
        glib::future_with_timeout(timeout, async {
            let stream = self.0.stdout_pipe()?;
            let mut data = Vec::new();
            loop {
                let bytes = stream.read_bytes_future(64 * 1024, PRIORITY).await.ok()?;
                if bytes.is_empty() {
                    break;
                }
                if bytes.len() > limit - data.len() {
                    return None;
                }
                data.extend_from_slice(&bytes);
            }
            self.0.wait_check_future().await.ok()?;
            Some(glib::Bytes::from_owned(data))
        })
        .await
        .ok()?
    }
}

async fn inspect(path: &std::path::Path, args: &[&str]) -> String {
    let mut argv = args.iter().map(OsStr::new).collect::<Vec<_>>();
    argv.push(path.as_os_str());
    let launcher = gio::SubprocessLauncher::new(
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
    );
    launcher.setenv("LC_ALL", "C.UTF-8", true);
    let Ok(child) = launcher.spawn(&argv) else {
        return String::new();
    };
    PreviewProcess(child)
        .output(1024 * 1024, Duration::from_secs(8))
        .await
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

async fn metadata(path: std::path::PathBuf, mime: &str) -> Properties {
    if mime.starts_with("image/") {
        let mut rows = Vec::new();
        if let Ok(Some((format, w, h))) =
            gtk::gdk_pixbuf::Pixbuf::file_info_future(path.clone()).await
        {
            rows.push(("Dimensions", format!("{w} × {h} px")));
            if let Some(name) = format.name() {
                rows.push(("Format", name.to_uppercase()));
            }
        }
        rows.extend(
            gio::spawn_blocking(move || exif_data(&path))
                .await
                .unwrap_or_default(),
        );
        rows
    } else if mime == "application/pdf" {
        pdf_data(&inspect(&path, &["pdfinfo", "-enc", "UTF-8"]).await)
    } else if mime.starts_with("audio/") || mime.starts_with("video/") || mime == "application/ogg"
    {
        media_data(&inspect(&path,&["ffprobe","-v","error","-protocol_whitelist","file",
            "-show_entries","format=duration,bit_rate:format_tags=title,artist,album,date,genre,track:stream=codec_type,codec_name,codec_long_name,width,height,avg_frame_rate,sample_rate,channels:stream_disposition=attached_pic",
            "-of","json","-i"]).await)
    } else if mime.starts_with("application/vnd.openxmlformats-officedocument.")
        || mime.starts_with("application/vnd.oasis.opendocument.")
    {
        gio::spawn_blocking(move || office_data(&path))
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    }
}

const CUSTOM_ICON: &str = "metadata::custom-icon";
fn property_icon(win: &gtk::Window, file: &gio::File, info: &gio::FileInfo) -> gtk::Box {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    line.set_halign(gtk::Align::Center);
    let image = summary_icon(file, info);
    if !file.is_native() || info.boolean("standard::is-symlink") {
        line.append(&image);
        return line;
    }
    let custom = info
        .attribute_string(CUSTOM_ICON)
        .map(|uri| gio::File::for_uri(&uri))
        .filter(|f| f.is_native());
    if let Some(icon) = &custom {
        image.set_from_gicon(&gio::FileIcon::new(icon));
    }
    let choose = gtk::Button::builder()
        .child(&image)
        .tooltip_text("Choose custom icon…")
        .css_classes(["flat"])
        .build();
    let reset = gtk::Button::builder()
        .icon_name("edit-undo-symbolic")
        .tooltip_text("Restore default icon")
        .valign(gtk::Align::Center)
        .visible(custom.is_some())
        .css_classes(["flat", "circular"])
        .build();
    line.append(&choose);
    line.append(&reset);
    let current = file.clone();
    let weak = win.downgrade();
    let original = crate::places::file_icon(file, info);
    let target = image.clone();
    reset.connect_clicked(move |btn| {
        let Some(win) = weak.upgrade() else { return };
        let uri = current.uri();
        let image = target.clone();
        let btn = btn.clone();
        let original = original.clone();
        glib::spawn_future_local(async move {
            let args = ["gio", "set", "-n", "-d", uri.as_str(), CUSTOM_ICON].map(OsStr::new);
            let result = match gio::Subprocess::newv(&args, gio::SubprocessFlags::STDERR_SILENCE) {
                Ok(command) => command.wait_check_future().await,
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                error(&win, e.message());
                return;
            }
            if let Some(icon) = original {
                image.set_from_gicon(&icon);
            }
            btn.set_visible(false);
        });
    });
    let weak = win.downgrade();
    let file = file.clone();
    choose.connect_clicked(move |_| {
        let Some(win) = weak.upgrade() else { return };
        let image = image.clone();
        let reset = reset.clone();
        let file = file.clone();
        glib::spawn_future_local(async move {
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Images"));
            filter.add_pixbuf_formats();
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            let chooser = gtk::FileDialog::builder()
                .title("Choose an Icon")
                .filters(&filters)
                .build();
            let selected = match chooser.open_future(Some(&win)).await {
                Ok(f) => f,
                Err(e)
                    if e.matches(gtk::DialogError::Cancelled)
                        || e.matches(gtk::DialogError::Dismissed) =>
                {
                    return;
                }
                Err(e) => {
                    error(&win, e.message());
                    return;
                }
            };
            let Some(path) = selected.path().filter(|_| selected.is_native()) else {
                error(&win, "Choose a local image.");
                return;
            };
            if !matches!(
                gtk::gdk_pixbuf::Pixbuf::file_info_future(path).await,
                Ok(Some(_))
            ) {
                error(&win, "The image format is not supported.");
                return;
            }
            let values = gio::FileInfo::new();
            values.set_attribute_string(CUSTOM_ICON, &selected.uri());
            match file
                .set_attributes_future(
                    &values,
                    gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                    PRIORITY,
                )
                .await
            {
                Ok(_) => {
                    image.set_from_gicon(&gio::FileIcon::new(&selected));
                    reset.set_visible(true);
                }
                Err(e) => error(&win, e.message()),
            }
        });
    });
    line
}

#[derive(Default)]
struct ModeChanges {
    changed: usize,
    skipped: usize,
    failed: usize,
    cancelled: bool,
}

// All descendant lookups stay beneath an already opened directory. NO_XDEV
// also excludes bind mounts. Set permissions on the opened object itself,
// after visiting children, so making a directory private won't block its scan.
fn apply_tree(
    path: &std::path::Path,
    identity: (u64, u64),
    mode: u32,
    cancel: &gio::Cancellable,
) -> anyhow::Result<ModeChanges> {
    use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags, ResolveFlags};
    let flags =
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    let root = fs::openat2(
        fs::CWD,
        path,
        flags | OFlags::DIRECTORY,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?;
    let root_info = fs::fstat(&root)?;
    anyhow::ensure!(
        (root_info.st_dev, root_info.st_ino) == identity,
        "The folder changed while Properties was open. Reopen it and try again."
    );
    let mut stack = vec![Dir::new(root)?];
    let mut report = ModeChanges::default();
    while let Some(dir) = stack.last_mut() {
        if cancel.is_cancelled() {
            report.cancelled = true;
            break;
        }
        let Some(next) = dir.read() else {
            let fd = dir.fd()?;
            let result = fs::fstat(fd).and_then(|current| {
                let requested = (current.st_mode & 0o7000) | (mode & 0o777);
                fs::fchmod(fd, Mode::from_raw_mode(requested))
            });
            if result.is_ok() {
                report.changed += 1;
            } else {
                report.failed += 1;
            }
            stack.pop();
            continue;
        };
        let Ok(entry) = next else {
            report.failed += 1;
            stack.pop();
            continue;
        };
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let fd = dir.fd()?;
        let Ok(before) = fs::statat(fd, name, AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT)
        else {
            report.failed += 1;
            continue;
        };
        let file_type = FileType::from_raw_mode(before.st_mode);
        if !matches!(file_type, FileType::RegularFile | FileType::Directory) {
            report.skipped += 1;
            continue;
        }
        let child = match fs::openat2(
            fd,
            name,
            flags,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV | ResolveFlags::BENEATH,
        ) {
            Ok(child) => child,
            Err(rustix::io::Errno::XDEV | rustix::io::Errno::LOOP) => {
                report.skipped += 1;
                continue;
            }
            Err(_) => {
                report.failed += 1;
                continue;
            }
        };
        let Ok(info) = fs::fstat(&child) else {
            report.failed += 1;
            continue;
        };
        if info.st_dev != before.st_dev
            || info.st_ino != before.st_ino
            || FileType::from_raw_mode(info.st_mode) != file_type
        {
            report.skipped += 1;
            continue;
        }
        if file_type == FileType::Directory {
            match Dir::new(child) {
                Ok(sub) => stack.push(sub),
                Err(_) => report.failed += 1,
            }
        } else if info.st_nlink != 1 || info.st_mode & 0o6000 != 0 {
            report.skipped += 1;
        } else {
            let requested = (mode & 0o666) | (info.st_mode & 0o7111);
            if fs::fchmod(&child, Mode::from_raw_mode(requested)).is_ok() {
                report.changed += 1;
            } else {
                report.failed += 1;
            }
        }
    }
    Ok(report)
}

async fn recursive_permissions(
    parent: &gtk::Window,
    path: std::path::PathBuf,
    identity: (u64, u64),
    mode: u32,
) -> bool {
    let confirmation=gtk::AlertDialog::builder()
        .message("Change permissions throughout this folder?")
        .detail(format!("Apply {:03o} to {} and every subfolder, including hidden ones. Files receive the selected read and write permissions and keep their execute bits. Links, special files, privileged executables and nested mounts are skipped. This cannot be undone.",mode&0o777,path.display()))
        .buttons(["Cancel","Apply Recursively"]).default_button(0).cancel_button(0).build();
    if confirmation.choose_future(Some(parent)).await != Ok(1) {
        return false;
    }
    let (progress, _) = window(parent, "Changing Permissions", 350, 120);
    progress.set_modal(true);
    let cancel = gio::Cancellable::new();
    let stop = gtk::Button::with_label("Stop");
    let body = panel();
    body.append(&gtk::Spinner::builder().spinning(true).build());
    body.append(&stop);
    progress.set_child(Some(&body));
    let signal = cancel.clone();
    stop.connect_clicked(move |btn| {
        signal.cancel();
        btn.set_sensitive(false);
    });
    let signal = cancel.clone();
    progress.connect_close_request(move |_| {
        signal.cancel();
        glib::Propagation::Proceed
    });
    progress.present();
    let result = gio::spawn_blocking(move || apply_tree(&path, identity, mode, &cancel)).await;
    progress.close();
    match result {
        Ok(Ok(report)) => {
            let title = if report.cancelled {
                "Permission changes stopped"
            } else {
                "Permissions updated"
            };
            gtk::AlertDialog::builder()
                .message(title)
                .detail(format!(
                    "{} applied, {} skipped, {} failed.",
                    report.changed, report.skipped, report.failed
                ))
                .build()
                .show(Some(parent));
            !report.cancelled && report.failed == 0
        }
        Ok(Err(e)) => {
            error(parent, &e.to_string());
            false
        }
        Err(_) => {
            error(parent, "The permissions task stopped unexpectedly.");
            false
        }
    }
}

fn permissions(parent: &gtk::Window, body: &gtk::Box, file: &gio::File, info: &gio::FileInfo) {
    let mode = info.attribute_uint32("unix::mode");
    let identity = (info.file_type() == gio::FileType::Directory
        && info.has_attribute("unix::device")
        && info.has_attribute("unix::inode")
        && file.parent().is_some())
    .then(|| {
        (
            u64::from(info.attribute_uint32("unix::device")),
            info.attribute_uint64("unix::inode"),
        )
    });

    let expander = gtk::Expander::new(Some("Permissions"));
    let grid = gtk::Grid::builder()
        .row_spacing(8)
        .column_spacing(18)
        .margin_top(10)
        .halign(gtk::Align::Center)
        .build();
    for (i, title) in ["Read", "Write", "Execute"].iter().enumerate() {
        grid.attach(&gtk::Label::new(Some(title)), i as i32 + 1, 0, 1, 1);
    }
    let mut buttons = Vec::new();
    for (r, role) in ["Owner", "Group", "Others"].iter().enumerate() {
        grid.attach(
            &gtk::Label::builder().label(*role).xalign(0.0).build(),
            0,
            r as i32 + 1,
            1,
            1,
        );
        for (c, right) in ["read", "write", "execute"].iter().enumerate() {
            let bit = 0o400 >> (r * 3 + c);
            let toggle = gtk::CheckButton::builder()
                .active(mode & bit != 0)
                .tooltip_text(format!("{role} {right}"))
                .halign(gtk::Align::Center)
                .build();
            grid.attach(&toggle, c as i32 + 1, r as i32 + 1, 1, 1);
            buttons.push((bit, toggle));
        }
    }
    let apply = gtk::Button::with_label("Apply Permissions");
    apply.add_css_class("suggested-action");
    apply.set_sensitive(false);
    let recursive = gtk::CheckButton::with_label("Also apply to enclosed items");
    if identity.is_some() {
        grid.attach(&recursive, 0, 4, 4, 1);
    }
    for toggle in buttons.iter().map(|(_, b)| b).chain([&recursive]) {
        let weak = apply.downgrade();
        toggle.connect_toggled(move |_| {
            if let Some(btn) = weak.upgrade() {
                btn.set_sensitive(true)
            }
        });
    }
    let file = file.clone();
    let weak = parent.downgrade();
    let weak_grid = grid.downgrade();
    apply.connect_clicked(move |btn| {
        let (Some(parent), Some(grid)) = (weak.upgrade(), weak_grid.upgrade()) else {
            return;
        };
        let permissions = buttons
            .iter()
            .filter(|(_, b)| b.is_active())
            .fold(mode & 0o7000, |bits, (bit, _)| bits | bit);
        let recursive_target = identity.zip(file.path()).filter(|_| recursive.is_active());
        let attributes = gio::FileInfo::new();
        attributes.set_attribute_uint32("unix::mode", permissions);
        let file = file.clone();
        let btn = btn.clone();
        grid.set_sensitive(false);
        glib::spawn_future_local(async move {
            if let Some((id, path)) = recursive_target {
                let success = recursive_permissions(&parent, path, id, permissions).await;
                grid.set_sensitive(true);
                btn.set_sensitive(!success);
                return;
            }
            let result = file
                .set_attributes_future(
                    &attributes,
                    gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                    PRIORITY,
                )
                .await;
            grid.set_sensitive(true);
            btn.set_sensitive(result.is_err());
            if let Err(e) = result {
                error(&parent, e.message());
            }
        });
    });
    grid.attach(&apply, 0, 5, 4, 1);
    expander.set_child(Some(&grid));
    body.append(&expander);
}

fn properties_pane(
    parent: &gtk::Window,
    files: Vec<gio::File>,
    cancel: gio::Cancellable,
) -> gtk::ScrolledWindow {
    let body = panel();
    body.set_margin_top(0);
    body.set_margin_start(16);
    body.set_margin_end(16);
    body.set_spacing(12);
    let scroll = gtk::ScrolledWindow::builder()
        .child(&body)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    let spinner = gtk::Spinner::builder().spinning(true).build();
    body.append(&spinner);
    let parent = parent.downgrade();
    glib::spawn_future_local(async move {
        let file = &files[0];
        let flags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;
        let result = file.query_info_future(INFO, flags, PRIORITY).await;
        body.remove(&spinner);
        if cancel.is_cancelled() {
            return;
        }
        let Some(win) = parent.upgrade() else { return };
        let info = match result {
            Ok(info) => info,
            Err(e) => {
                body.append(&gtk::Label::builder().label(e.message()).wrap(true).build());
                return;
            }
        };
        let single = files.len() == 1;
        let title = if single {
            info.display_name().to_string()
        } else {
            format!("{} items", files.len())
        };
        if single {
            body.append(&property_icon(&win, file, &info));
        }
        body.append(
            &gtk::Label::builder()
                .label(title)
                .css_classes(["title-2"])
                .selectable(true)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .justify(gtk::Justification::Center)
                .build(),
        );
        let meta = card();
        body.append(&meta);
        let panel = body.downgrade();
        crate::extensions::properties(&files, move |title, fields| {
            let Some(panel) = panel.upgrade() else { return };
            let group = card();
            panel.append(
                &gtk::Label::builder()
                    .label(title)
                    .xalign(0.)
                    .css_classes(["heading"])
                    .build(),
            );
            for (name, value) in fields {
                field(&group, &name, &value);
            }
            panel.append(&group);
        });
        let size = field(&meta, "Size", "Calculating…");
        size.add_css_class("heading");
        let contents = (single && info.file_type() == gio::FileType::Directory)
            .then(|| field(&meta, "Contents", "Counting…"));
        if let Some(folder) = file
            .parent()
            .filter(|p| files.iter().all(|f| f.parent().is_some_and(|x| x.equal(p))))
        {
            let home = crate::state::home();
            let location = if folder.equal(&home) {
                "~".to_owned()
            } else if let Some(path) = home.relative_path(&folder) {
                format!("~/{}", path.to_string_lossy())
            } else {
                folder.parse_name().to_string()
            };
            field(&meta, "Location", &location).set_tooltip_text(Some(&folder.parse_name()));
        }
        if single {
            let kind = info
                .content_type()
                .unwrap_or_else(|| "application/octet-stream".into());
            field(&meta, "Type", &gio::content_type_get_description(&kind))
                .set_tooltip_text(Some(&kind));
            if info.has_attribute("standard::symlink-target")
                && let Some(target) = info.symlink_target()
            {
                field(&meta, "Link target", &target.to_string_lossy());
            }
            if info.file_type() == gio::FileType::Regular
                && file.is_native()
                && let Some(path) = file.path()
            {
                let extra = card();
                extra.set_visible(false);
                body.append(&extra);
                let cancel = cancel.clone();
                glib::spawn_future_local(async move {
                    let Ok(fields) =
                        gio::CancellableFuture::new(metadata(path, &kind), cancel).await
                    else {
                        return;
                    };
                    for (key, value) in fields {
                        field(&extra, key, &value);
                    }
                    extra.set_visible(extra.first_child().is_some());
                });
            }
            let times = card();
            let timestamp = |key: &str| {
                if !info.has_attribute(key) {
                    return None;
                }
                glib::DateTime::from_unix_local(info.attribute_uint64(key) as i64).ok()
            };
            for (label, date) in [
                ("Created", timestamp("time::created")),
                ("Modified", timestamp("time::modified")),
                ("Accessed", timestamp("time::access")),
            ] {
                if let Some(date) = date
                    && let Ok(value) = date.format("%b %e, %Y   %H:%M:%S")
                {
                    field(&times, label, &value);
                }
            }
            if times.first_child().is_some() {
                body.append(&times);
            }
            crate::ownership::append(&win, &body, file, &info);
            if info.has_attribute("unix::mode")
                && !info.boolean("standard::is-symlink")
                && file.is_native()
            {
                permissions(&win, &body, file, &info);
            }
            if info.file_type() == gio::FileType::Regular {
                let button = gtk::Button::with_label("Change Default Application…");
                let weak = win.downgrade();
                let file = file.clone();
                button.connect_clicked(move |_| {
                    if let Some(win) = weak.upgrade() {
                        choose_application(&win, vec![file.clone()], true)
                    }
                });
                body.append(&button);
            }
        }
        if single && info.file_type() != gio::FileType::Directory {
            let Some(bytes) = crate::file_info::size(&info) else {
                size.set_label("Unknown");
                return;
            };
            if bytes < 1000 {
                size.set_label(&glib::format_size(bytes));
            } else {
                size.set_label(&format!("{} ({bytes} bytes)", glib::format_size(bytes)));
            }
            return;
        }
        drop(win);
        let mut bytes = 0u64;
        let mut items = 0u64;
        let mut failed = 0usize;
        for item in &files {
            if cancel.is_cancelled() {
                return;
            }
            let flags = gio::FileMeasureFlags::APPARENT_SIZE
                | gio::FileMeasureFlags::NO_XDEV
                | gio::FileMeasureFlags::REPORT_ANY_ERROR;
            let source = item.clone();
            let cancel_measure = cancel.clone();
            let status = size.clone();
            let measurement = gio::GioFuture::new(item, move |_, _, send| {
                source.measure_disk_usage_async(
                    flags,
                    glib::Priority::LOW,
                    Some(&cancel_measure),
                    Some(Box::new(move |reporting, amount, _, _| {
                        if reporting && amount > 0 {
                            status.set_label(&format!(
                                "{}…",
                                glib::format_size(bytes.saturating_add(amount))
                            ));
                        }
                    })),
                    move |result| send.resolve(result),
                );
            })
            .await;
            if cancel.is_cancelled() {
                return;
            }
            match measurement {
                Ok((amount, dirs, count)) => {
                    bytes = bytes.saturating_add(amount);
                    items = items.saturating_add(
                        dirs.saturating_add(count).saturating_sub(u64::from(single)),
                    );
                }
                Err(_) => failed += 1,
            }
        }
        if failed == files.len() {
            size.set_label("Unavailable");
            if let Some(label) = contents {
                label.set_label("Unavailable");
            }
            return;
        }
        let suffix = if failed > 0 { " (partial)" } else { "" };
        size.set_label(&format!("{}{suffix}", glib::format_size(bytes)));
        size.set_tooltip_text(Some(&format!("{bytes} bytes{suffix}")));
        if let Some(label) = contents {
            label.set_label(&format!(
                "{items} item{}",
                if items == 1 { "" } else { "s" }
            ));
        }
    });
    scroll
}

pub fn open_with(parent: &gtk::Window, files: Vec<gio::File>) {
    choose_application(parent, files, false);
}

fn choose_application(parent: &gtk::Window, files: Vec<gio::File>, configure: bool) {
    let weak = parent.downgrade();
    glib::spawn_future_local(async move {
        let Some(file) = files.first() else { return };
        let kind = file
            .query_info_future(
                "standard::content-type",
                gio::FileQueryInfoFlags::NONE,
                PRIORITY,
            )
            .await
            .ok()
            .and_then(|i| i.content_type())
            .unwrap_or_else(|| gio::content_type_guess(file.basename(), None).0);
        if let Some(parent) = weak.upgrade() {
            application_list(&parent, files, kind, configure)
        }
    });
}
fn application_list(
    parent: &gtk::Window,
    files: Vec<gio::File>,
    kind: glib::GString,
    configure: bool,
) {
    let (win, _) = window(
        parent,
        if configure {
            "Default Application"
        } else {
            "Open With"
        },
        440,
        540,
    );
    win.set_modal(true);
    let body = panel();
    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search applications")
        .build();
    body.append(&search);
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_activate_on_single_click(false);
    let scroll = gtk::ScrolledWindow::builder()
        .child(&list)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    body.append(&scroll);
    let remember = gtk::CheckButton::with_label(&format!(
        "Always use for {}",
        gio::content_type_get_description(&kind)
    ));
    remember.set_visible(!configure && files.len() == 1);
    body.append(&remember);
    let default = gio::AppInfo::default_for_type(&kind, false);
    if let Some(app) = &default {
        let desc = gtk::Label::builder()
            .label(format!("Currently opens with {}", app.display_name()))
            .wrap(true)
            .css_classes(["dim-label"])
            .build();
        body.append(&desc);
    }
    let submit = gtk::Button::builder()
        .label(if configure { "Set as Default" } else { "Open" })
        .css_classes(["suggested-action"])
        .build();
    body.append(&submit);
    win.set_child(Some(&body));
    let mut apps = gio::AppInfo::recommended_for_type(&kind);
    let mut all = gio::AppInfo::all()
        .into_iter()
        .filter(|app| app.should_show() && (app.supports_files() || app.supports_uris()))
        .collect::<Vec<_>>();
    all.sort_by_key(|a| a.display_name().to_lowercase());
    for app in all {
        if !apps.iter().any(|a| a.equal(&app)) {
            apps.push(app);
        }
    }
    if let Some(default) = default {
        apps.retain(|a| !a.equal(&default));
        apps.insert(0, default);
    }
    for app in &apps {
        let line = gtk::Box::builder()
            .spacing(12)
            .margin_start(12)
            .margin_end(12)
            .margin_top(7)
            .margin_bottom(7)
            .build();
        let icon = gtk::Image::new();
        if let Some(image) = app.icon() {
            icon.set_from_gicon(&image);
        }
        icon.set_pixel_size(30);
        line.append(&icon);
        line.append(
            &gtk::Label::builder()
                .label(app.display_name())
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build(),
        );
        list.append(&line);
    }
    let lookup = apps
        .iter()
        .map(|app| app.display_name().to_lowercase())
        .collect::<Vec<_>>();
    let weak = list.downgrade();
    search.connect_search_changed(move |entry| {
        let Some(list) = weak.upgrade() else { return };
        let search = entry.text().to_lowercase();
        let mut first = None;
        for (i, name) in lookup.iter().enumerate() {
            if let Some(row) = list.row_at_index(i as i32) {
                let show = name.contains(&search);
                row.set_visible(show);
                if show && first.is_none() {
                    first = Some(row);
                }
            }
        }
        list.select_row(first.as_ref());
    });
    list.select_row(list.row_at_index(0).as_ref());
    let weak = submit.downgrade();
    list.connect_row_activated(move |list, row| {
        list.select_row(Some(row));
        if let Some(button) = weak.upgrade() {
            button.emit_clicked();
        }
    });
    let weak = submit.downgrade();
    search.connect_activate(move |_| {
        if let Some(btn) = weak.upgrade() {
            btn.emit_clicked();
        }
    });
    let apps = std::rc::Rc::new(apps);
    if configure {
        let add = gtk::Button::with_label("Add to Recommended Applications");
        let weak = win.downgrade();
        let kind = kind.clone();
        let list = list.clone();
        let apps = apps.clone();
        add.connect_clicked(move |_| {
            let (Some(win), Some(row)) = (weak.upgrade(), list.selected_row()) else {
                return;
            };
            let Some(app) = apps.get(row.index() as usize) else {
                return;
            };
            match app.add_supports_type(&kind) {
                Ok(()) => win.close(),
                Err(e) => error(&win, e.message()),
            }
        });
        body.append(&add);
    }
    let weak = win.downgrade();
    submit.connect_clicked(move |_| {
        let (Some(win), Some(row)) = (weak.upgrade(), list.selected_row()) else {
            return;
        };
        let Some(app) = apps.get(row.index() as usize) else {
            return;
        };
        if !configure && let Err(e) = app.launch(&files, gio::AppLaunchContext::NONE) {
            error(&win, e.message());
            return;
        }
        if (configure || remember.is_active())
            && let Err(e) = app.set_as_default_for_type(&kind)
        {
            error(&win, e.message());
            return;
        }
        win.close();
    });
    win.present();
    search.grab_focus();
}

pub fn preview(parent: &gtk::Window, file: gio::File, view: crate::view::View) {
    use std::{cell::RefCell, rc::Rc};
    let (win, bar) = window(parent, "Preview", 760, 550);
    let current = Rc::new(RefCell::new(file));
    let task = Rc::new(RenderTask::default());
    let open = gtk::Button::with_label("Open With…");
    let weak = win.downgrade();
    let chosen = current.clone();
    open.connect_clicked(move |_| {
        if let Some(win) = weak.upgrade() {
            open_with(&win, vec![chosen.borrow().clone()]);
        }
    });
    bar.pack_end(&open);
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    controls.add_css_class("linked");
    let prev = gtk::Button::from_icon_name("go-previous-symbolic");
    let next = gtk::Button::from_icon_name("go-next-symbolic");
    prev.set_tooltip_text(Some("Previous file (Left)"));
    next.set_tooltip_text(Some("Next file (Right)"));
    controls.append(&prev);
    controls.append(&next);
    bar.pack_start(&controls);
    let weak = win.downgrade();
    let previous = prev.downgrade();
    let following = next.downgrade();
    let show = move |step: Option<bool>| {
        let Some(win) = weak.upgrade() else { return };
        if let Some(forward) = step {
            let neighbor = view.select_adjacent(&current.borrow(), forward);
            let Some(file) = neighbor else { return };
            current.replace(file);
        }
        let file = current.borrow().clone();
        for (button, forward) in [(&previous, false), (&following, true)] {
            if let Some(b) = button.upgrade() {
                b.set_sensitive(view.adjacent(&file, forward).is_some());
            }
        }
        win.set_title(Some(&crate::state::name(&file)));
        win.set_child(Some(&gtk::Spinner::builder().spinning(true).build()));
        let weak = win.downgrade();
        task.start(async move {
            let result = preview_content(&file, PreviewSize::Full).await;
            if let Some(win) = weak.upgrade() {
                match result {
                    Ok(content) => win.set_child(Some(&content)),
                    Err(e) => win.set_child(Some(
                        &gtk::Label::builder()
                            .label(e.to_string())
                            .wrap(true)
                            .max_width_chars(50)
                            .build(),
                    )),
                }
            }
        });
    };
    show(None);
    let navigate = show.clone();
    prev.connect_clicked(move |_| navigate(Some(false)));
    let navigate = show.clone();
    next.connect_clicked(move |_| navigate(Some(true)));
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = win.downgrade();
    keys.connect_key_pressed(move |_, key, _, state| {
        let Some(win) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if state.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) {
            return glib::Propagation::Proceed;
        }
        match key {
            gdk::Key::space | gdk::Key::Escape => win.close(),
            gdk::Key::f | gdk::Key::F | gdk::Key::F11 => {
                if win.is_fullscreen() {
                    win.unfullscreen()
                } else {
                    win.fullscreen()
                }
            }
            gdk::Key::Left | gdk::Key::Right => show(Some(key == gdk::Key::Right)),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    win.add_controller(keys);
    win.present();
}

#[derive(Clone, Copy)]
enum PreviewSize {
    Pane,
    Full,
}

impl PreviewSize {
    // The pane can letterbox a portrait or a PDF, so round the page itself.
    // Space still opens the full image with every pixel visible.
    fn picture(self, texture: &gdk::Texture) -> gtk::Picture {
        if matches!(self, Self::Full) {
            return gtk::Picture::for_paintable(texture);
        }
        let w = texture.width() as f32;
        let h = texture.height() as f32;
        let bounds = gtk::graphene::Rect::new(0., 0., w, h);
        let snapshot = gtk::Snapshot::new();
        snapshot.push_rounded_clip(&gtk::gsk::RoundedRect::from_rect(bounds, w.min(h) * 0.04));
        snapshot.append_texture(texture, &bounds);
        snapshot.pop();
        let image = snapshot
            .to_paintable(Some(&gtk::graphene::Size::new(w, h)))
            .unwrap();
        gtk::Picture::for_paintable(&image)
    }
}

async fn pdf_preview(path: std::path::PathBuf, size: PreviewSize) -> gtk::Widget {
    let meta = inspect(&path, &["pdfinfo"]).await;
    let pages = meta
        .lines()
        .find_map(|s| s.strip_prefix("Pages:")?.trim().parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    controls.set_halign(gtk::Align::Center);
    controls.append(&gtk::Label::new(Some("Page")));
    let number = gtk::SpinButton::with_range(1., pages.into(), 1.);
    number.set_value(1.);
    controls.append(&number);
    controls.append(&gtk::Label::new(Some(&format!("of {pages}"))));
    controls.set_visible(pages > 1);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.set_vexpand(true);
    panel.append(&content);
    panel.append(&controls);
    let weak = content.downgrade();
    let task = RenderTask::default();
    let render = move |number: &gtk::SpinButton| {
        let Some(content) = weak.upgrade() else {
            return;
        };
        let page = number.value_as_int().to_string();
        let args = [
            "pdftoppm",
            "-f",
            &page,
            "-l",
            &page,
            "-singlefile",
            "-scale-to",
            "1600",
            "-png",
        ];
        let mut argv = args.iter().map(OsStr::new).collect::<Vec<_>>();
        argv.push(path.as_os_str());
        while let Some(c) = content.first_child() {
            content.remove(&c)
        }
        let Ok(process) = gio::Subprocess::newv(
            &argv,
            gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
        ) else {
            task.cancel();
            content.append(&gtk::Label::new(Some(
                "Install poppler-utils to preview PDFs.",
            )));
            return;
        };
        let process = PreviewProcess(process);
        let spinner = gtk::Spinner::builder().spinning(true).vexpand(true).build();
        content.append(&spinner);
        let weak = weak.clone();
        task.start(async move {
            // A 1600 × 1600 page needs under 10 MiB even as uncompressed RGBA.
            let result = process
                .output(12 * 1024 * 1024, Duration::from_secs(12))
                .await;
            let Some(content) = weak.upgrade() else {
                return;
            };
            if spinner.parent().is_none() {
                return;
            }
            content.remove(&spinner);
            if let Some(bytes) = result
                && let Ok(texture) = gdk::Texture::from_bytes(&bytes)
            {
                let pic = size.picture(&texture);
                pic.set_vexpand(true);
                content.append(&pic);
            } else {
                content.append(&gtk::Label::new(Some(
                    "This PDF page could not be displayed.",
                )));
            }
        });
    };
    render(&number);
    number.connect_value_changed(render);
    panel.upcast()
}

fn is_text(mime: &str) -> bool {
    gio::content_type_is_a(mime, "text/plain")
        || matches!(
            mime,
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/x-zerosize"
        )
}

async fn preview_image(file: &gio::File) -> anyhow::Result<gtk::gdk_pixbuf::Pixbuf> {
    let input = file.read_future(PRIORITY).await?;
    let pixbuf =
        gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale_future(&input, 1600, 1200, true).await?;
    Ok(pixbuf.apply_embedded_orientation().unwrap_or(pixbuf))
}

async fn preview_content(file: &gio::File, size: PreviewSize) -> anyhow::Result<gtk::Widget> {
    let info = file
        .query_info_future("standard::*", gio::FileQueryInfoFlags::NONE, PRIORITY)
        .await?;
    let mime = info
        .content_type()
        .unwrap_or_else(|| "application/octet-stream".into());
    if info.file_type() == gio::FileType::Regular {
        if mime.starts_with("image/") {
            let pixbuf = preview_image(file).await?;
            return Ok(size.picture(&gdk::Texture::for_pixbuf(&pixbuf)).upcast());
        }
        if mime.starts_with("audio/") || mime.starts_with("video/") || mime == "application/ogg" {
            let video = gtk::Video::for_file(Some(file));
            video.set_autoplay(false);
            return Ok(video.upcast());
        }
        if mime == "application/pdf"
            && let Some(path) = file.path()
        {
            return Ok(pdf_preview(path, size).await);
        }
        if is_text(&mime) || crate::view::office_document(&mime) {
            const LIMIT: usize = 256 * 1024;
            let office = crate::view::office_document(&mime);
            let mut text = if office {
                crate::view::office_preview(file, LIMIT)
                    .await
                    .ok_or_else(|| anyhow::anyhow!("No readable document text"))?
            } else {
                let input = file.read_future(PRIORITY).await?;
                let bytes = input.read_bytes_future(LIMIT, PRIORITY).await?;
                let mut text = String::from_utf8_lossy(&bytes).replace('\0', "�");
                if crate::file_info::size(&info).is_some_and(|size| size > bytes.len() as u64) {
                    text.push_str("\n\n… Preview truncated");
                }
                text
            };
            if office {
                text.insert_str(0, "Document text\n\n");
            }
            let view = gtk::TextView::builder()
                .editable(false)
                .monospace(!office)
                .wrap_mode(gtk::WrapMode::WordChar)
                .left_margin(20)
                .right_margin(20)
                .top_margin(18)
                .bottom_margin(18)
                .build();
            view.buffer().set_text(&text);
            return Ok(gtk::ScrolledWindow::builder().child(&view).build().upcast());
        }
    }
    let body = panel();
    body.set_valign(gtk::Align::Center);
    body.append(&summary_icon(file, &info));
    body.append(
        &gtk::Label::builder()
            .label(info.display_name())
            .css_classes(["title-2"])
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .build(),
    );
    body.append(&gtk::Label::new(Some(&gio::content_type_get_description(
        &mime,
    ))));
    if info.file_type() == gio::FileType::Regular
        && let Some(bytes) = crate::file_info::size(&info)
    {
        body.append(&gtk::Label::new(Some(&glib::format_size(bytes))));
    }
    Ok(body.upcast())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    };
    fn identity(path: &std::path::Path) -> (u64, u64) {
        let meta = fs::metadata(path).unwrap();
        (meta.dev(), meta.ino())
    }
    #[test]
    fn tree_permissions_respect_links_and_execute_bits() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("tree");
        let nested = target.join("nested");
        fs::create_dir_all(&nested).unwrap();
        let external = temp.path().join("other");
        fs::write(&external, "outside").unwrap();
        fs::set_permissions(&external, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&external, nested.join("hard")).unwrap();
        symlink(&external, nested.join("link")).unwrap();
        symlink(temp.path(), nested.join("loop")).unwrap();
        for (name, mode) in [("plain", 0o600), ("run", 0o700)] {
            let file = nested.join(name);
            fs::write(&file, name).unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
        }
        let report =
            apply_tree(&target, identity(&target), 0o750, &gio::Cancellable::new()).unwrap();
        assert_eq!((report.changed, report.skipped, report.failed), (4, 3, 0));
        assert_eq!(fs::metadata(&external).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(nested.join("plain")).unwrap().mode() & 0o777,
            0o640
        );
        assert_eq!(
            fs::metadata(nested.join("run")).unwrap().mode() & 0o777,
            0o740
        );
        assert_eq!(fs::metadata(&nested).unwrap().mode() & 0o777, 0o750);
        assert!(apply_tree(&target, identity(&nested), 0o777, &gio::Cancellable::new()).is_err());
    }
    #[test]
    fn cancelled_tree_does_not_change_permissions() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path();
        let prior = fs::metadata(path).unwrap().mode();
        let cancel = gio::Cancellable::new();
        cancel.cancel();
        let report = apply_tree(path, identity(path), 0o777, &cancel).unwrap();
        assert!(report.cancelled);
        assert_eq!(fs::metadata(path).unwrap().mode(), prior);
    }
    #[test]
    fn preview_process_bounds_output_and_stops_on_timeout() {
        let start = |args: [&str; 2]| {
            gio::Subprocess::newv(&args.map(OsStr::new), gio::SubprocessFlags::STDOUT_PIPE).unwrap()
        };
        glib::MainContext::new().block_on(async {
            let timeout = Duration::from_secs(3);
            let echo = || PreviewProcess(start(["/usr/bin/printf", "pages"]));
            assert_eq!(echo().output(5, timeout).await.unwrap().as_ref(), b"pages");
            assert!(echo().output(4, timeout).await.is_none());
            let slow = start(["/usr/bin/sleep", "10"]);
            assert!(
                PreviewProcess(slow.clone())
                    .output(5, Duration::from_millis(10))
                    .await
                    .is_none()
            );
            glib::future_with_timeout(timeout, slow.wait_future())
                .await
                .unwrap()
                .unwrap();
            assert!(slow.has_signaled());
        });
    }

    #[test]
    fn metadata_handles_embedded_separators_and_missing_fields() {
        assert_eq!(
            pdf_data("Title: Example: file\nPages: 12\nUnknown: ignore"),
            vec![("Title", "Example: file".into()), ("Pages", "12".into())]
        );
        assert_eq!(
            media_data(
                r#"{"format":{"duration":"63.1"},"streams":[{"codec_type":"video","avg_frame_rate":"0/0"}]}"#
            ),
            vec![("Duration", "0:01:03".into())]
        );
    }
}
