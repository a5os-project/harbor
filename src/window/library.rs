//! Explicitly saved layouts and searches. Restoring a workspace never replaces
//! a window or contacts a server during application startup.
use super::{tools::*, *};
use std::collections::BTreeSet;

const TAGS: [(&str, &str); 7] = [
    ("Red", "error"),
    ("Orange", "warning"),
    ("Green", "success"),
    ("Blue", "accent"),
    ("Purple", "tag-purple"),
    ("Yellow", "tag-yellow"),
    ("Gray", "dim-label"),
];

fn can_save(uri: &str) -> bool {
    let flags = glib::UriFlags::HAS_PASSWORD | glib::UriFlags::HAS_AUTH_PARAMS;
    let Ok(uri) = glib::Uri::parse(uri, flags) else {
        return false;
    };
    uri.password().is_none()
        && !uri.user().is_some_and(|user| user.contains(':'))
        && uri.auth_params().is_none()
        && uri.fragment().is_none()
        && uri.query().is_none()
        && matches!(
            uri.scheme().as_str(),
            "file"
                | "trash"
                | "starred"
                | "recent"
                | "network"
                | "smb"
                | "sftp"
                | "ftp"
                | "ftps"
                | "dav"
                | "davs"
                | "nfs"
                | "afp"
                | "harbor-tag"
        )
}

#[derive(Clone, Copy)]
enum Saved {
    Workspace,
    Search,
}

impl Browser {
    fn saved_tab(&self, t: &Tab) -> Option<SavedTab> {
        let uri = t.dir().uri().to_string();
        if !can_save(&uri) {
            return None;
        }
        let (kind, age) = t.filters.get();
        Some(SavedTab {
            uri,
            pinned: t.page.is_pinned(),
            query: t.query.borrow().clone(),
            contents: t.contents.get(),
            kind: if kind == 0 {
                String::new()
            } else {
                self.filters.kind_label(kind)?
            },
            date: t.date.get(),
            age,
            day: t
                .day
                .borrow()
                .as_ref()
                .map(|d| (d.year(), d.month(), d.day_of_month())),
        })
    }

    fn snapshot_workspace(&self) -> Option<Workspace> {
        let groups = self.pane_groups();
        let right_active = groups.len() == 2 && self.right_active();
        let panes = groups
            .into_iter()
            .map(|(tabs, selected)| {
                Some((
                    tabs.iter()
                        .map(|t| self.saved_tab(t))
                        .collect::<Option<_>>()?,
                    selected,
                ))
            })
            .collect::<Option<_>>()?;
        Some(Workspace {
            panes,
            right_active,
        })
    }

    fn restore_tab(self: &Rc<Self>, saved: &SavedTab, right: bool) -> Option<Rc<Tab>> {
        let file = gio::File::for_uri(&saved.uri);
        if right {
            self.start_right(file)
        } else {
            self.add_tab(file)
        }
        let tab = self.active()?;
        if saved.pinned {
            self.tabs().set_page_pinned(&tab.page, true);
        }
        if !saved.query.is_empty() || !saved.kind.is_empty() || saved.age != 0 {
            tab.contents.set(saved.contents);
            tab.query.replace(saved.query.clone());
            self.filters.restore(&tab, saved);
            self.sync();
            self.apply_filters();
            self.reload(&tab);
        }
        Some(tab)
    }

    fn restore_workspace(self: &Rc<Self>, workspace: &Workspace) {
        if !(1..=2).contains(&workspace.panes.len())
            || workspace
                .panes
                .iter()
                .any(|(tabs, i)| *i >= tabs.len() || tabs.iter().any(|t| !can_save(&t.uri)))
        {
            self.notify("This workspace contains an invalid location.");
            return;
        }
        let Some(app) = self.window.application().and_downcast::<adw::Application>() else {
            return;
        };
        let browser = Self::show(&app, self.settings.clone(), &[]);
        let mut selected = Vec::new();
        for (pane, (tabs, current)) in workspace.panes.iter().enumerate() {
            for (i, tab) in tabs.iter().enumerate() {
                if let Some(t) = browser.restore_tab(tab, pane == 1 && i == 0)
                    && i == *current
                {
                    selected.push(t);
                }
            }
        }
        if !workspace.right_active {
            selected.reverse()
        }
        for tab in selected {
            browser.select_tab(&tab);
        }
    }

    pub(super) fn save_workspace(self: &Rc<Self>, search: bool) {
        let Some(tab) = self.active() else { return };
        let (title, message, value) = if search {
            if !tab.searching() {
                self.notify("Enter a search or apply a filter first.");
                return;
            }
            (
                "Save Search",
                "Reopen this search with the same folder and filters.",
                self.saved_tab(&tab).map(|t| Workspace {
                    panes: vec![(vec![t], 0)],
                    right_active: false,
                }),
            )
        } else {
            (
                "Save Workspace",
                "Save tabs, panes and searches from this window. Open them again from Workspaces.",
                self.snapshot_workspace(),
            )
        };
        let Some(value) = value else {
            self.notify(
                "Only folder addresses without passwords or query parameters can be saved.",
            );
            return;
        };
        let dialog = adw::AlertDialog::builder()
            .heading(title)
            .body(message)
            .build();
        let entry = gtk::Entry::builder()
            .activates_default(true)
            .max_length(80)
            .text(if search {
                tab.query.borrow().clone()
            } else {
                name(&tab.dir())
            })
            .placeholder_text("Name")
            .build();
        entry.update_property(&[gtk::accessible::Property::Label("Name")]);
        dialog.set_extra_child(Some(&entry));
        dialog.set_focus(Some(&entry));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("save", "Save");
        dialog.set_default_response(Some("save"));
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        let settings = self.settings.clone();
        let update = glib::clone!(
            #[weak]
            dialog,
            move |entry: &gtk::Entry| {
                let text = entry.text();
                let name = text.trim();
                let s = settings.borrow();
                let exists = if search {
                    s.searches.contains_key(name)
                } else {
                    s.workspaces.contains_key(name)
                };
                dialog.set_response_label("save", if exists { "Replace" } else { "Save" });
                dialog.set_response_enabled("save", !name.is_empty());
            }
        );
        update(&entry);
        entry.connect_changed(update);
        let weak = Rc::downgrade(self);
        dialog.connect_response(Some("save"), move |_, _| {
            let Some(b) = weak.upgrade() else { return };
            let name = entry.text().trim().to_owned();
            if name.is_empty() {
                return;
            }
            if search {
                let mut t = value.panes[0].0[0].clone();
                t.pinned = false;
                b.settings.borrow_mut().searches.insert(name, t);
            } else {
                b.settings
                    .borrow_mut()
                    .workspaces
                    .insert(name, value.clone());
            }
            b.save();
        });
        dialog.present(Some(self.parent()));
    }

    pub(super) fn workspaces(self: &Rc<Self>) {
        let panel = Panel::new("Workspaces", "Saved windows, searches and tags");
        let add = gtk::Button::builder().label("Save Current…").build();
        panel.header.pack_start(&add);
        let weak = Rc::downgrade(self);
        add.connect_clicked(glib::clone!(
            #[weak(rename_to = dialog)]
            panel.dialog,
            move |_| {
                if let Some(b) = weak.upgrade() {
                    dialog.close();
                    b.save_workspace(false);
                }
            }
        ));
        let settings = self.settings.borrow();
        for (kind, title, labels) in [
            (
                Saved::Workspace,
                "Windows",
                settings.workspaces.keys().collect::<Vec<_>>(),
            ),
            (
                Saved::Search,
                "Saved Searches",
                settings.searches.keys().collect(),
            ),
        ] {
            let list = panel.group(title);
            if labels.is_empty() {
                let (title, subtitle) = match kind {
                    Saved::Workspace => (
                        "No saved windows",
                        "Save your open tabs to return to them later.",
                    ),
                    Saved::Search => (
                        "No saved searches",
                        "Choose Save Search while searching a folder.",
                    ),
                };
                row(&list, "", title, subtitle);
            }
            for label in labels {
                let r = match kind {
                    Saved::Workspace => {
                        let space = settings.workspaces[label].clone();
                        let count: usize = space.panes.iter().map(|(tabs, _)| tabs.len()).sum();
                        let summary = if count == 1 {
                            "1 tab".to_string()
                        } else {
                            format!("{count} tabs")
                        };
                        let summary = if space.panes.len() == 2 {
                            format!("{summary} · Split view")
                        } else {
                            summary
                        };
                        let r = row(&list, "window-new-symbolic", label, &summary);
                        activate(&r, &panel.dialog, self, move |b| {
                            b.restore_workspace(&space)
                        });
                        r
                    }
                    Saved::Search => {
                        let saved = settings.searches[label].clone();
                        let r = row(
                            &list,
                            "system-search-symbolic",
                            label,
                            &gio::File::for_uri(&saved.uri).parse_name(),
                        );
                        activate(&r, &panel.dialog, self, move |b| {
                            if can_save(&saved.uri) {
                                b.restore_tab(&saved, false);
                            }
                        });
                        r
                    }
                };
                let weak = Rc::downgrade(self);
                let label = label.clone();
                suffix(&r, "edit-delete-symbolic", &format!("Remove {label}")).connect_clicked(
                    glib::clone!(
                        #[weak]
                        list,
                        #[weak]
                        r,
                        move |_| {
                            let Some(b) = weak.upgrade() else { return };
                            match kind {
                                Saved::Workspace => {
                                    b.settings.borrow_mut().workspaces.remove(&label);
                                }
                                Saved::Search => {
                                    b.settings.borrow_mut().searches.remove(&label);
                                }
                            }
                            list.remove(&r);
                            b.save();
                        }
                    ),
                );
            }
        }
        let list = panel.group("Tags");
        for (label, style) in TAGS {
            let count = settings.tags.get(label).map_or(0, BTreeSet::len);
            if count == 0 {
                continue;
            }
            let r = tag_row(&list, label, style);
            r.set_subtitle(&if count == 1 {
                "1 item".into()
            } else {
                format!("{count} items")
            });
            activate(&r, &panel.dialog, self, move |b| b.add_tab(tag_file(label)));
        }
        if list.first_child().is_none() {
            row(
                &list,
                "media-record-symbolic",
                "No tags yet",
                "Select files and choose Tags to group them by color.",
            );
        }
        panel.present(self);
    }

    pub(super) fn edit_tags(self: &Rc<Self>, files: Vec<gio::File>) {
        if files.is_empty() || files.iter().any(|f| !f.has_uri_scheme("file")) {
            self.notify("Choose local files or folders to tag.");
            return;
        }
        let selected = files
            .iter()
            .map(|f| f.uri().to_string())
            .collect::<BTreeSet<_>>();
        let panel = Panel::new(
            "Tags",
            &if files.len() == 1 {
                name(&files[0])
            } else {
                format!("{} items", files.len())
            },
        );
        let list = panel.group("Show tagged files in Workspaces");
        for (label, style) in TAGS {
            let r = tag_row(&list, label, style);
            let toggle = gtk::CheckButton::new();
            let count = self
                .settings
                .borrow()
                .tags
                .get(label)
                .map_or(0, |set| set.intersection(&selected).count());
            toggle.set_active(count == selected.len());
            toggle.set_inconsistent(count > 0 && count < selected.len());
            r.add_suffix(&toggle);
            r.set_activatable_widget(Some(&toggle));
            let weak = Rc::downgrade(self);
            let selected = selected.clone();
            toggle.connect_toggled(move |check| {
                let Some(b) = weak.upgrade() else { return };
                check.set_inconsistent(false);
                let mut settings = b.settings.borrow_mut();
                let set = settings.tags.entry(label.into()).or_default();
                if check.is_active() {
                    set.extend(selected.iter().cloned());
                } else {
                    set.retain(|uri| !selected.contains(uri));
                }
                drop(settings);
                b.save();
                for window in Self::windows() {
                    for t in window.pages.borrow().iter() {
                        if t.dir().equal(&tag_file(label)) {
                            window.reload(t);
                        }
                    }
                }
            });
        }
        panel.present(self);
    }
}

fn tag_row(list: &gtk::ListBox, name: &str, style: &str) -> adw::ActionRow {
    let r = row(list, "", name, "");
    let dot = gtk::Image::from_icon_name("media-record-symbolic");
    dot.add_css_class(style);
    r.add_prefix(&dot);
    r
}

fn tag_file(label: &str) -> gio::File {
    gio::File::for_uri(&format!("harbor-tag:///{label}"))
}

pub(super) fn remove_tags(settings: &mut Settings, removed: &[gio::File]) -> bool {
    if removed.is_empty() {
        return false;
    }
    let mut changed = false;
    for set in settings.tags.values_mut() {
        let n = set.len();
        set.retain(|uri| {
            let file = gio::File::for_uri(uri);
            !removed
                .iter()
                .any(|old| file.equal(old) || file.has_prefix(old))
        });
        changed |= set.len() != n;
    }
    changed
}

pub(super) fn relocate_saved(settings: &mut Settings, old: &gio::File, new: &gio::File) -> bool {
    if !can_save(new.uri().as_str()) {
        return false;
    }
    let mut changed = false;
    for tab in settings
        .workspaces
        .values_mut()
        .flat_map(|w| w.panes.iter_mut())
        .flat_map(|(tabs, _)| tabs)
        .chain(settings.searches.values_mut())
    {
        if let Some(f) = relocated(&gio::File::for_uri(&tab.uri), old, new) {
            tab.uri = f.uri().to_string();
            changed = true;
        }
    }
    for set in settings.tags.values_mut() {
        let next = set
            .iter()
            .map(|uri| {
                relocated(&gio::File::for_uri(uri), old, new)
                    .map_or_else(|| uri.clone(), |f| f.uri().to_string())
            })
            .collect();
        if *set != next {
            *set = next;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_save_folder_uris_without_secrets() {
        for address in [
            "file:///tmp/project",
            "sftp://reader@server/path",
            "network:///",
            "harbor-tag:///Blue",
        ] {
            assert!(can_save(address));
        }
        for address in [
            "sftp://reader:password@server/",
            "sftp://reader%3Apassword@server/",
            "davs://example/doc?token=s",
            "https://example/",
            "file:///tmp#secret",
        ] {
            assert!(!can_save(address));
        }
    }
    #[test]
    fn trashing_a_folder_clears_its_tags_without_touching_siblings() {
        let mut settings = Settings::default();
        let tags = settings.tags.entry("Red".into()).or_default();
        tags.extend(
            [
                "file:///tmp/docs",
                "file:///tmp/docs/a",
                "file:///tmp/docs2",
            ]
            .map(String::from),
        );
        assert!(remove_tags(
            &mut settings,
            &[gio::File::for_path("/tmp/docs")]
        ));
        assert_eq!(
            settings.tags["Red"],
            BTreeSet::from(["file:///tmp/docs2".to_owned()])
        );
    }
    #[test]
    fn tags_and_searches_follow_renamed_folder() {
        let mut s = Settings::default();
        s.tags
            .insert("Blue".into(), BTreeSet::from(["file:///old/note".into()]));
        s.searches.insert(
            "Notes".into(),
            SavedTab {
                uri: "file:///old".into(),
                ..Default::default()
            },
        );
        assert!(relocate_saved(
            &mut s,
            &gio::File::for_path("/old"),
            &gio::File::for_path("/new")
        ));
        assert!(s.tags["Blue"].contains("file:///new/note"));
        assert_eq!(s.searches["Notes"].uri, "file:///new");
    }
}
