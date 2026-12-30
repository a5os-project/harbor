//! Optional crash recovery for local copies. The private file exists only
//! while a job runs. A crash leaves a request for review, never a command to
//! replay. No passwords, remote URIs or destructive operations are journaled.
use super::*;
use serde::{Deserialize, Serialize};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

const MAX_REQUEST: u64 = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Source {
    uri: String,
    id: String,
    etag: String,
}

#[derive(Serialize, Deserialize)]
struct Request {
    sources: Vec<Source>,
    dest: String,
    directory_id: String,
}

fn folder() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| glib::home_dir().join(".local/state"))
        .join("harbor/transfers")
}

fn file(uri: &str) -> Option<File> {
    let path = uri.strip_prefix("file:///")?;
    if path.is_empty() || uri.contains('\0') {
        return None;
    }
    let file = File::for_uri(uri);
    (file.uri().as_str() == uri).then_some(file)
}

pub(in crate::ops) fn record(
    files: &[File],
    dir: &File,
    cancel: &Cancellable,
) -> Option<tempfile::NamedTempFile> {
    save(&folder(), files, dir, cancel)
}

pub(in crate::ops) fn stage_name(path: &Path) -> Result<String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("Invalid request name")?;
    ensure!(name.starts_with("copy-"), "Invalid request name");
    Ok(format!(".harbor-{name}"))
}

fn partial(path: &Path, dest: &File) -> Option<File> {
    let stage = dest.child(stage_name(path).ok()?);
    let meta = fs::symlink_metadata(stage.path()?).ok()?;
    meta.is_dir().then_some(stage)
}

fn save(
    root: &Path,
    files: &[File],
    dir: &File,
    cancel: &Cancellable,
) -> Option<tempfile::NamedTempFile> {
    if !dir.has_uri_scheme("file")
        || files.len() > 4096
        || files.iter().any(|f| !f.has_uri_scheme("file"))
    {
        return None;
    }
    let mut sources = Vec::new();
    for source in files {
        if cancel.is_cancelled() {
            return None;
        }
        let stamp = Stamp::read(source)?;
        sources.push(Source {
            uri: source.uri().into(),
            id: stamp.id.into(),
            etag: stamp.etag.into(),
        });
    }
    let request = Request {
        sources,
        dest: dir.uri().into(),
        directory_id: Stamp::read(dir)?.id.into(),
    };
    let bytes = serde_json::to_vec(&request).ok()?;
    if bytes.len() as u64 > MAX_REQUEST {
        return None;
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)
        .ok()?;
    let mut guard = tempfile::Builder::new()
        .prefix("copy-")
        .tempfile_in(root)
        .ok()?;
    guard.as_file().try_lock().ok()?;
    guard.write_all(&bytes).ok()?;
    guard.as_file().sync_data().ok()?;
    Some(guard)
}

fn read(path: &Path) -> Option<Request> {
    let mut handle = fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)
        .ok()?;
    handle.try_lock().ok()?;
    if !handle.metadata().ok()?.is_file() {
        return None;
    }
    let request: Request = serde_json::from_reader((&mut handle).take(MAX_REQUEST)).ok()?;
    if request.sources.is_empty() || request.sources.len() > 4096 {
        return None;
    }
    file(&request.dest)?;
    for item in &request.sources {
        file(&item.uri)?;
    }
    Some(request)
}

// Re-read identity stamps only after Review. Never replay a replacement or a
// merge, including when a crash occurred between publication and cleanup.
fn pending(path: &Path) -> Result<CopyRequest> {
    let request = read(path).context("The saved request is no longer available.")?;
    let dir = file(&request.dest).context("Invalid destination")?;
    ensure!(
        Stamp::read(&dir).is_some_and(|s| s.id == request.directory_id),
        "The original destination is no longer available."
    );
    let mut files = vec![];
    for item in request.sources {
        let source = file(&item.uri).context("Invalid source")?;
        let Some(stamp) = Stamp::read(&source) else {
            continue;
        };
        if stamp.id != item.id || stamp.etag != item.etag {
            continue;
        }
        let target = dir.child(source.basename().context("Missing file name")?);
        if matches!(target.query_info("standard::type", NOFOLLOW, Cancellable::NONE), Err(e) if e.matches(gio::IOErrorEnum::NotFound))
        {
            files.push(source);
        }
    }
    ensure!(
        !files.is_empty(),
        "No unchanged items with missing destinations remain."
    );
    Ok(CopyRequest { files, dir })
}

pub(super) fn load(panel: &Rc<Panel>) {
    let weak = Rc::downgrade(panel);
    glib::spawn_future_local(async move {
        let entries = gio::spawn_blocking(|| {
            fs::read_dir(folder())
                .into_iter()
                .flatten()
                .flatten()
                .filter(|f| f.file_name().as_encoded_bytes().starts_with(b"copy-"))
                .filter_map(|f| {
                    let request = read(&f.path())?;
                    Some((
                        f.path(),
                        request.sources.len(),
                        location(&file(&request.dest)?),
                        partial(&f.path(), &file(&request.dest)?),
                    ))
                })
                .take(32)
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let Some(panel) = weak.upgrade() else { return };
        if entries.is_empty() || !panel.is_current() {
            return;
        }
        for (path, count, target, stage) in entries {
            let item = adw::ActionRow::builder()
                .use_markup(false)
                .title_lines(1)
                .build();
            item.set_title(&format!("Interrupted copy to {target}"));
            item.set_subtitle(&format!("{count} originally selected"));
            if let Some(stage) = stage {
                item.set_subtitle(
                    "Partial files remain. Inspect them before retrying or forgetting.",
                );
                let inspect = gtk::Button::builder()
                    .icon_name("folder-open-symbolic")
                    .tooltip_text("Open the folder containing partial files")
                    .valign(gtk::Align::Center)
                    .build();
                let config = panel.ops.0.settings.clone();
                inspect.connect_clicked(move |_| {
                    if let Some(app) =
                        gio::Application::default().and_downcast::<adw::Application>()
                    {
                        crate::window::Browser::present(
                            &app,
                            config.clone(),
                            std::slice::from_ref(&stage),
                        );
                    }
                });
                item.add_suffix(&inspect);
            }
            let review = gtk::Button::builder()
                .label("Review…")
                .valign(gtk::Align::Center)
                .build();
            let dismiss = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text("Forget this request")
                .css_classes(["flat", "circular"])
                .valign(gtk::Align::Center)
                .build();
            review.connect_clicked(glib::clone!(
                #[weak]
                panel,
                #[strong]
                path,
                #[weak]
                item,
                move |button| {
                    let Some(parent) = panel.window.upgrade() else {
                        return;
                    };
                    button.set_sensitive(false);
                    let button = button.clone();
                    let path = path.clone();
                    let ops = panel.ops.clone();
                    glib::spawn_future_local(async move {
                        let request = path.clone();
                        let result = gio::spawn_blocking(move || pending(&request))
                            .await
                            .unwrap_or_else(|_| {
                                Err(anyhow!("Could not read the interrupted copy."))
                            });
                        if !parent.is_visible() {
                            return;
                        }
                        match result {
                            Ok(copy) => {
                                if confirm(&ops, &parent, copy).await {
                                    if matches!(gio::spawn_blocking(move || fs::remove_file(path)).await, Ok(Ok(()))) {
                                        if let Some(list) = item.parent().and_downcast::<gtk::ListBox>() {
                                            list.remove(&item);
                                        }
                                        ops.0.session.transfers.refresh();
                                    } else if parent.is_visible() {
                                        gtk::AlertDialog::builder().message("Copy completed, but the recovery request could not be removed.").build().show(Some(&parent));
                                    }
                                }
                            }
                            Err(err) => gtk::AlertDialog::builder()
                                .message("Cannot Resume Copy")
                                .detail(err.to_string())
                                .build()
                                .show(Some(&parent)),
                        }
                        button.set_sensitive(true);
                    });
                }
            ));
            dismiss.connect_clicked(glib::clone!(
                #[weak]
                panel,
                #[weak]
                item,
                move |_| {
                    let path = path.clone();
                    let panel = panel.clone();
                    glib::spawn_future_local(async move {
                        if matches!(
                            gio::spawn_blocking(move || fs::remove_file(path)).await,
                            Ok(Ok(()))
                        ) {
                            panel.recovery.remove(&item);
                            panel.refresh();
                        }
                    });
                }
            ));
            item.add_suffix(&review);
            item.add_suffix(&dismiss);
            panel.recovery.append(&item);
        }
        panel.refresh();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_interrupted_unchanged_unpublished_local_sources_are_eligible() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let dir = File::for_path(root.join("out"));
        fs::create_dir(root.join("out"))?;
        let files = ["a", "b", "c"].map(|name| File::for_path(root.join(name)));
        for f in &files {
            fs::write(f.path().unwrap(), b"old")?;
        }
        let journal = root.join("requests");
        let cancel = Cancellable::new();
        assert!(
            save(
                &journal,
                &[File::for_uri("sftp://example.invalid/a")],
                &dir,
                &cancel
            )
            .is_none()
        );
        let guard = save(&journal, &files, &dir, &cancel).unwrap();
        assert!(read(guard.path()).is_none());
        let stage = dir.child(stage_name(guard.path())?);
        fs::create_dir(stage.path().unwrap())?;
        assert!(partial(guard.path(), &dir).is_some_and(|p| p.equal(&stage)));
        let (_, path) = guard.keep()?;
        fs::write(root.join("out/a"), b"keep")?;
        fs::rename(root.join("b"), root.join("old-b"))?;
        fs::write(root.join("b"), b"changed")?;
        let candidate = pending(&path)?;
        assert_eq!(candidate.files.len(), 1);
        assert!(candidate.files[0].equal(&files[2]));
        assert!(candidate.dir.equal(&dir));
        fs::write(root.join("out/c"), b"done")?;
        assert!(pending(&path).is_err());
        assert_eq!(fs::read(root.join("out/a"))?, b"keep");
        Ok(())
    }
}
