//! Opening an archive from another app is a preview request. Only an explicit
//! response can start an extraction. Never dispatch back through the default
//! handler here, even when the file is unreadable or has a misleading suffix.
use super::*;

impl Browser {
    pub fn external(
        app: &adw::Application,
        settings: Config,
        files: &[gio::File],
        new_window: bool,
    ) {
        let normal_open = move |app: &adw::Application, settings: Config, files: &[gio::File]| {
            Self::open_locations(app, settings, files, new_window);
        };
        // Mixed locations retain the normal multi-tab behavior. A single
        // destination for "Extract Here" only makes sense in one folder.
        let Some(dir) = files.first().and_then(gio::File::parent).filter(|dir| {
            !virtual_dir(dir)
                && files.iter().all(|f| {
                    crate::ops::opens_as_archive(&name(f))
                        && f.parent().is_some_and(|p| p.equal(dir))
                })
        }) else {
            normal_open(app, settings, files);
            return;
        };

        let files = files.to_vec();
        let app = app.clone();
        let hold = app.hold();
        glib::spawn_future_local(async move {
            let _hold = hold;
            for file in &files {
                let info = file
                    .query_info_future(
                        "standard::type,standard::is-symlink",
                        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                        glib::Priority::DEFAULT,
                    )
                    .await;
                if !info.is_ok_and(|i| i.file_type() == gio::FileType::Regular && !i.is_symlink()) {
                    // For example, a folder named "Documents.zip".
                    normal_open(&app, settings, &files);
                    return;
                }
            }

            let browser = if !new_window && let Some((b, tab)) = Self::existing(&dir) {
                b.select_tab(&tab);
                b.window.present();
                b
            } else {
                Self::show(&app, settings, std::slice::from_ref(&dir))
            };
            browser.archive_dialog(files, dir);
        });
    }

    fn archive_dialog(self: &Rc<Self>, files: Vec<gio::File>, dir: gio::File) {
        let title = match files.as_slice() {
            [file] => name(file),
            many => format!("{} archives", many.len()),
        };
        let dialog = adw::AlertDialog::builder()
            .heading(title)
            .close_response("close")
            .default_response("close")
            .build();
        dialog.add_response("close", "Close");
        if let [file] = files.as_slice()
            && file.has_uri_scheme("file")
            && crate::ops::browse::supported(&name(file))
        {
            dialog.add_response("browse", "Browse…");
        }
        dialog.add_response("choose", "Extract to…");
        dialog.add_response("here", "Extract Here");
        dialog.set_response_appearance("here", adw::ResponseAppearance::Suggested);
        if let [file] = files.as_slice() {
            if file.has_uri_scheme("file")
                && let Some(path) = file.path()
            {
                let weak = dialog.downgrade();
                glib::spawn_future_local(async move {
                    let preview = details::archive_preview::preview(path).await;
                    if let Some(dialog) = weak.upgrade() {
                        if let Some(preview) = preview {
                            dialog.set_extra_child(Some(&preview));
                        } else {
                            dialog.set_body("A preview isn’t available for this archive.");
                        }
                    }
                });
            } else {
                dialog.set_body("This archive will be downloaded when you extract it.");
            }
        } else {
            dialog.set_body(
                &files
                    .iter()
                    .take(5)
                    .map(name)
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        // Selecting an archive starts a second preview in the inspector.
        // Defer selection until dismissal. On extraction, Ops selects its output.
        let tab = self.active().map(|tab| Rc::downgrade(&tab));
        let ops = self.ops.get().unwrap().clone();
        let parent = self.parent().downgrade();
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| match response {
            "browse" => {
                if let Some(b) = weak.upgrade() {
                    b.browse_archive(&files[0]);
                }
            }
            "here" => ops.run("extract", files.clone(), dir.clone()),
            "choose" => {
                if let Some(parent) = parent.upgrade() {
                    let files = files.clone();
                    let ops = ops.clone();
                    crate::extras::destination(&parent, "extract", move |dest| {
                        ops.run("extract", files.clone(), dest);
                    });
                }
            }
            _ => {
                if let Some(tab) = tab.as_ref().and_then(|t| t.upgrade())
                    && tab.dir().equal(&dir)
                {
                    tab.view.select(&files);
                }
            }
        });
        dialog.present(Some(self.parent()));
    }
}
