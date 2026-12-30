use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{ffi::OsStr, fs, path::Path};

fn error(parent: &gtk::Window, title: &str, message: impl AsRef<str>) {
    gtk::AlertDialog::builder()
        .message(title)
        .detail(message.as_ref())
        .build()
        .show(Some(parent));
}

pub fn destination(parent: &gtk::Window, action: &str, done: impl Fn(gio::File) + 'static) {
    let (title, label) = match action {
        "move-to" => ("Move to Folder", "Move Here"),
        "extract" => ("Extract to Folder", "Extract Here"),
        "compress" => ("Create Archive in Folder", "Select Folder"),
        _ => ("Copy to Folder", "Copy Here"),
    };
    let chooser = gtk::FileDialog::builder()
        .title(title)
        .accept_label(label)
        .modal(true)
        .build();
    let weak = parent.downgrade();
    chooser.select_folder(Some(parent), gio::Cancellable::NONE, move |result| {
        let Some(win) = weak.upgrade() else { return };
        match result {
            Ok(dir) => done(dir),
            Err(e)
                if e.matches(gtk::DialogError::Dismissed)
                    || e.matches(gtk::DialogError::Cancelled)
                    || e.matches(gio::IOErrorEnum::Cancelled) => {}
            Err(e) => error(&win, "Could not choose a destination", e.message()),
        }
    });
}

pub fn templates() -> Vec<(String, gio::File)> {
    let home = glib::home_dir();
    let root = glib::user_special_dir(glib::UserDirectory::Templates)
        .unwrap_or_else(|| home.join("Templates"));
    if root == home {
        // XDG uses the home directory to mean that templates are disabled.
        return vec![];
    }
    template_files(&root)
}

fn template_files(root: &Path) -> Vec<(String, gio::File)> {
    let mut result = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    // Keep menu construction bounded, even with unexpected XDG configuration.
    let mut remaining = 512;
    while let Some(folder) = pending.pop() {
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten().take(remaining) {
            remaining -= 1;
            let name = entry.file_name();
            let text = name.to_string_lossy();
            if text.starts_with('.') || text.ends_with('~') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                let Ok(relative) = path.strip_prefix(root) else {
                    continue;
                };
                let title = relative
                    .iter()
                    .map(|component| component.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" › ");
                result.push((title, gio::File::for_path(path)));
            }
        }
        if remaining == 0 {
            break;
        }
    }
    result.sort_by_cached_key(|(name, _)| name.to_lowercase());
    result
}

pub fn wallpaper(parent: &gtk::Window, file: gio::File) {
    let parent = parent.clone();
    glib::spawn_future_local(async move {
        if let Err(e) = set_background(&parent, &file).await {
            error(&parent, "Could not set the background", e.to_string());
        }
    });
}

async fn set_background(parent: &gtk::Window, file: &gio::File) -> anyhow::Result<()> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    anyhow::ensure!(
        desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("GNOME")),
        "This feature needs a GNOME desktop session."
    );
    let schema = gio::SettingsSchemaSource::default()
        .and_then(|source| source.lookup("org.gnome.desktop.background", true))
        .filter(|schema| schema.has_key("picture-uri"))
        .ok_or_else(|| anyhow::anyhow!("GNOME background settings are unavailable."))?;
    let settings = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, None);
    let dark = schema.has_key("picture-uri-dark");
    let disabled =
        schema.has_key("picture-options") && settings.string("picture-options") == "none";
    anyhow::ensure!(
        settings.is_writable("picture-uri")
            && (!dark || settings.is_writable("picture-uri-dark"))
            && (!disabled || settings.is_writable("picture-options")),
        "Background settings are locked."
    );
    anyhow::ensure!(
        file.is_native(),
        "Save this image on the computer before using it as a background."
    );
    let info = file
        .query_info_future(
            "standard::type,standard::content-type,standard::display-name",
            gio::FileQueryInfoFlags::NONE,
            glib::Priority::DEFAULT,
        )
        .await?;
    anyhow::ensure!(
        info.file_type() == gio::FileType::Regular
            && info
                .content_type()
                .is_some_and(|kind| kind.starts_with("image/")),
        "Choose a regular image file."
    );
    let input = file.read_future(glib::Priority::DEFAULT).await?;
    let pixels =
        gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale_future(&input, 640, 360, true).await?;
    let pixels = pixels.apply_embedded_orientation().unwrap_or(pixels);
    let preview = gtk::Picture::for_paintable(&gdk::Texture::for_pixbuf(&pixels));
    preview.set_size_request(300, 168);
    preview.set_content_fit(gtk::ContentFit::Contain);
    let confirm = adw::AlertDialog::builder()
        .heading("Set Desktop Background?")
        .body(format!(
            "Use {} as the background{}. Keep the original file in place.",
            info.display_name(),
            if dark {
                " for both light and dark styles"
            } else {
                ""
            }
        ))
        .extra_child(&preview)
        .close_response("cancel")
        .default_response("cancel")
        .build();
    confirm.add_response("cancel", "Cancel");
    confirm.add_response("apply", "Set Background");
    confirm.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
    if confirm.choose_future(Some(parent)).await != "apply" {
        return Ok(());
    }
    let uri = file.uri();
    settings.delay();
    settings.set_string("picture-uri", &uri)?;
    if dark {
        settings.set_string("picture-uri-dark", &uri)?;
    }
    if disabled {
        settings.set_string("picture-options", "zoom")?;
    }
    settings.apply();
    Ok(())
}

pub fn email(parent: &gtk::Window, files: Vec<gio::File>) {
    if files.is_empty() {
        return;
    }
    let Some(program) = glib::find_program_in_path("xdg-email") else {
        error(
            parent,
            "Could not open a mail draft",
            "Install xdg-utils to compose email with attachments.",
        );
        return;
    };
    let parent = parent.clone();
    glib::spawn_future_local(async move {
        let result = compose(&program, &files).await;
        if let Err(e) = result {
            error(&parent, "Could not open a mail draft", e.to_string());
        }
    });
}

async fn compose(program: &Path, files: &[gio::File]) -> anyhow::Result<()> {
    let mut paths = Vec::new();
    for file in files {
        let Some(path) = file.path().filter(|path| path.is_absolute()) else {
            anyhow::bail!("Download remote files before attaching them.");
        };
        let info = file
            .query_info_future(
                "standard::type",
                gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                glib::Priority::DEFAULT,
            )
            .await?;
        anyhow::ensure!(
            info.file_type() == gio::FileType::Regular,
            "Attach regular files only. Compress folders into an archive first."
        );
        paths.push(path);
    }
    let mut argv = vec![program.as_os_str()];
    for path in &paths {
        argv.extend([OsStr::new("--attach"), path.as_os_str()]);
    }
    // No recipient or send action. The desktop mail app opens an editable draft.
    let process = gio::Subprocess::newv(&argv, gio::SubprocessFlags::NONE)?;
    process.wait_check_future().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn templates_group_subfolders_and_ignore_hidden_backups_and_links() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("Work")).unwrap();
        for path in ["Work/Report.odt", "Letter.txt", ".private", "Letter.txt~"] {
            fs::write(root.join(path), "template").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root, root.join("loop")).unwrap();
        let result = template_files(root);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].0, "Letter.txt");
        assert_eq!(result[1].0, "Work › Report.odt");
        assert_eq!(result[1].1.path().unwrap(), root.join("Work/Report.odt"));
    }
}

pub fn scripts() -> Vec<(String, gio::File)> {
    use std::os::unix::fs::PermissionsExt;
    let mut items = Vec::new();
    for folder in ["harbor/scripts", "nautilus/scripts"] {
        for (name, file) in template_files(&glib::user_data_dir().join(folder)) {
            if file
                .path()
                .and_then(|p| fs::symlink_metadata(p).ok())
                .is_some_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                && !items.iter().any(|(n, _)| n == &name)
            {
                items.push((name, file));
            }
        }
    }
    items
}

fn script_command(program: &Path, dir: &gio::File, files: &[gio::File]) -> std::process::Command {
    use std::os::unix::ffi::OsStringExt;
    let mut command = std::process::Command::new(program);
    let mut paths = Vec::new();
    let mut uris = String::new();
    command.current_dir(dir.path().unwrap_or_else(glib::home_dir));
    for f in files {
        if let Some(path) = f.path() {
            paths.extend(path.as_os_str().as_encoded_bytes());
            paths.push(b'\n');
            if dir.is_native() {
                command.arg(dir.relative_path(f).unwrap_or(path));
            }
        }
        uris.push_str(&f.uri());
        uris.push('\n');
    }
    command
        .env(
            "NAUTILUS_SCRIPT_SELECTED_FILE_PATHS",
            std::ffi::OsString::from_vec(paths),
        )
        .env("NAUTILUS_SCRIPT_SELECTED_URIS", uris)
        .env("NAUTILUS_SCRIPT_CURRENT_URI", dir.uri())
        .stdin(std::process::Stdio::null());
    command
}

pub fn run_script(parent: &gtk::Window, uri: &str, dir: gio::File, files: Vec<gio::File>) {
    let Some(program) = scripts()
        .into_iter()
        .find(|(_, f)| f.uri() == uri)
        .and_then(|(_, f)| f.path())
    else {
        return;
    };
    let mut cmd = script_command(&program, &dir, &files);
    let weak = parent.downgrade();
    glib::spawn_future_local(async move {
        let outcome = gio::spawn_blocking(move || cmd.status()).await;
        let message = match outcome {
            Ok(Ok(status)) if status.success() => return,
            Ok(Ok(status)) => status.to_string(),
            Ok(Err(err)) => err.to_string(),
            Err(_) => "Script execution failed".to_owned(),
        };
        if let Some(win) = weak.upgrade() {
            error(&win, "Could not run script", message);
        }
    });
}

#[test]
fn script_arguments_are_literal_and_relative() {
    let dir = gio::File::for_path("/tmp/Harbor Tests");
    let file = dir.child("one $two.txt");
    let cmd = script_command(Path::new("/example"), &dir, &[file]);
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["one $two.txt"]);
    let vars: std::collections::HashMap<_, _> = cmd.get_envs().collect();
    assert_eq!(
        vars[OsStr::new("NAUTILUS_SCRIPT_SELECTED_FILE_PATHS")],
        Some(OsStr::new("/tmp/Harbor Tests/one $two.txt\n"))
    );
}
