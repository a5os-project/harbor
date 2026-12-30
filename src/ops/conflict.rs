use super::*;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Decision {
    Cancel,
    Skip,
    Keep,
    Rename(String),
    Proceed,
}

pub(super) struct Details {
    filename: String,
    location: String,
    incoming: Option<String>,
    existing: Option<String>,
}

fn describe(file: &File, cancel: &Cancellable) -> Option<String> {
    let info = file
        .query_info(
            "standard::size,standard::type,time::modified",
            NOFOLLOW,
            Some(cancel),
        )
        .ok()?;
    describe_info(&info)
}

fn describe_info(info: &gio::FileInfo) -> Option<String> {
    let time = (info.attribute_type("time::modified") == gio::FileAttributeType::Uint64)
        .then(|| info.attribute_uint64("time::modified") as i64)
        .and_then(|seconds| glib::DateTime::from_unix_local(seconds).ok())
        .and_then(|date| date.format("%x %H:%M").ok());
    let size = if info.file_type() == gio::FileType::Directory {
        Some("Folder".to_string())
    } else {
        crate::file_info::size(info).map(|bytes| glib::format_size(bytes).to_string())
    };
    match (size, time) {
        (Some(size), Some(time)) => Some(format!("{size}   ·   {time}")),
        (Some(size), None) => Some(size),
        (None, time) => time.map(String::from),
    }
}

impl Job {
    pub(super) fn conflict(
        &mut self,
        source: Option<&File>,
        dest: &File,
        mode: Conflict,
    ) -> Result<Decision> {
        self.check()?;
        let answer =
            if let Some((_, decision)) = self.choices.iter().find(|(kind, _)| *kind == mode) {
                decision.clone()
            } else {
                let details = Details {
                    filename: name(dest)?,
                    location: dest
                        .parent()
                        .context("No parent directory")?
                        .parse_name()
                        .to_string(),
                    incoming: source.and_then(|file| describe(file, &self.cancel)),
                    existing: describe(dest, &self.cancel),
                };
                let (send, recv) = mpsc::channel();
                self.notices
                    .send(Notice::Conflict(details, mode, send))
                    .map_err(|_| anyhow!("Window closed"))?;
                let (decision, repeat) = recv.recv()?;
                if repeat
                    && matches!(
                        decision,
                        Decision::Keep | Decision::Skip | Decision::Proceed
                    )
                {
                    self.choices.push((mode, decision.clone()));
                }
                decision
            };
        match &answer {
            Decision::Cancel => {
                self.cancel.cancel();
                bail!("Cancelled");
            }
            Decision::Skip => self.skipped = true,
            Decision::Rename(new_name) => validate(new_name)?,
            Decision::Proceed => ensure!(mode != Conflict::KeepBoth, "Cannot replace this item."),
            Decision::Keep => {}
        }
        Ok(answer)
    }
}

pub(super) async fn choose(
    parent: &gtk::Window,
    details: Details,
    mode: Conflict,
) -> (Decision, bool) {
    let dialog = adw::AlertDialog::builder()
        .heading(format!("“{}” already exists", details.filename))
        .heading_use_markup(false)
        .body_use_markup(false)
        .build();
    let mut body = format!("In {}", details.location);
    if let Some(existing) = details.existing {
        body.push_str(&format!("\nExisting    {existing}"));
    }
    if let Some(incoming) = details.incoming {
        body.push_str(&format!("\nIncoming    {incoming}"));
    }
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("skip", "Skip");
    dialog.add_response("keep", "Keep Both");
    match mode {
        Conflict::Merge => {
            dialog.add_response("proceed", "Merge");
            body.push_str("\n\nMerge these folders and resolve file conflicts separately.");
        }
        Conflict::Replace => {
            dialog.add_response("proceed", "Replace");
            dialog.set_response_appearance("proceed", adw::ResponseAppearance::Destructive);
            body.push_str("\n\nReplace sends the existing file to Trash first.");
        }
        Conflict::KeepBoth => {}
    }
    dialog.set_body(&body);
    dialog.set_default_response(Some("keep"));
    dialog.set_close_response("cancel");
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let name = gtk::Entry::builder()
        .placeholder_text("New name (optional)")
        .activates_default(true)
        .build();
    let repeat = gtk::CheckButton::with_label("Apply to similar conflicts in this operation");
    let weak = dialog.downgrade();
    let check = repeat.clone();
    name.connect_changed(move |entry| {
        let Some(dialog) = weak.upgrade() else {
            return;
        };
        let text = entry.text();
        let empty = text.is_empty();
        dialog.set_response_label("keep", if empty { "Keep Both" } else { "Rename" });
        dialog.set_response_enabled("keep", empty || validate(&text).is_ok());
        if mode != Conflict::KeepBoth {
            dialog.set_response_enabled("proceed", empty);
        }
        check.set_sensitive(empty);
        if !empty {
            check.set_active(false);
        }
    });
    panel.append(&name);
    panel.append(&repeat);
    dialog.set_extra_child(Some(&panel));
    let answer = dialog.choose_future(Some(parent)).await;
    let decision = match answer.as_str() {
        "skip" => Decision::Skip,
        "keep" if !name.text().is_empty() => Decision::Rename(name.text().to_string()),
        "keep" => Decision::Keep,
        "proceed" => Decision::Proceed,
        _ => Decision::Cancel,
    };
    (decision, repeat.is_active())
}

impl Job {
    // Prepare a full copy on the target volume before retiring an existing
    // file. Cancellation and read errors during staging leave both originals
    // alone. The same-volume move case only needs an atomic rename.
    pub(super) fn replace(
        &mut self,
        src: &File,
        dest: &File,
        moving: bool,
        source: &Stamp,
        previous: &Stamp,
    ) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let origin = src.path().context("Expected a local source")?;
        let target = dest.path().context("Expected a local destination")?;
        let direct =
            moving && fs::symlink_metadata(&origin)?.dev() == fs::symlink_metadata(&target)?.dev();
        let staging = if direct {
            None
        } else {
            let dir = tempfile::Builder::new()
                .prefix(".harbor-")
                .tempdir_in(target.parent().context("No destination directory")?)?;
            let incoming = File::for_path(dir.path().join("incoming"));
            self.copy_tree_into(src, &incoming)?;
            ensure!(
                incoming.query_file_type(NOFOLLOW, Some(&self.cancel)) == gio::FileType::Regular,
                "Source changed during transfer."
            );
            Some((dir, incoming))
        };
        self.check()?;
        source.verify(src)?;
        previous.verify(dest)?;
        let start = self.moves.len();
        self.trash(dest)?;
        let prepared = staging.as_ref().map(|(_, f)| f).unwrap_or(src);
        if let Err(error) = self.move_file(prepared, dest) {
            // Recover only our own verified backup. No overwrite if the
            // destination was filled in the meantime, even after cancellation.
            if let Some(Step::Restore {
                entry, stamp, date, ..
            }) = self.moves.get(start)
                && let Ok(info) = entry.query_info(TRASH_INFO, NOFOLLOW, Cancellable::NONE)
                && matches_trash(&info, dest, stamp).as_ref() == Some(date)
                && entry
                    .move_(dest, CopyFlags::NOFOLLOW_SYMLINKS, Cancellable::NONE, None)
                    .is_ok()
            {
                self.moves.truncate(start);
                return Err(error);
            }
            return Err(error.context("The previous file was moved to Trash."));
        }
        if direct {
            self.remember_move(src, dest);
        } else {
            self.record_created(dest);
            if moving {
                source.verify(src)?;
                self.trash(src).context(
                    "The replacement was copied. The source could not be moved to Trash.",
                )?;
            }
        }
        Ok(())
    }
}

#[test]
fn conflict_details_omit_missing_attributes() {
    let info = gio::FileInfo::new();
    info.set_file_type(gio::FileType::Regular);
    assert_eq!(describe_info(&info), None);
    info.set_attribute_uint64("time::modified", 1_800_000_000);
    let date = describe_info(&info).unwrap();
    assert!(!date.contains('·'));
    info.set_size(0);
    assert_eq!(
        describe_info(&info),
        Some(format!("{}   ·   {date}", glib::format_size(0)))
    );
    info.set_file_type(gio::FileType::Directory);
    assert_eq!(describe_info(&info), Some(format!("Folder   ·   {date}")));
}
