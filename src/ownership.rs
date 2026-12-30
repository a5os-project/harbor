//! Ownership controls for a single local item, and the filesystem containing it.
//! Never request elevated privileges. Account lookup and filesystem operations
//! run off GTK's event loop.
use gtk::{gio, glib, prelude::*};
use rustix::{
    fs::{self, AtFlags, Gid, Mode, OFlags, Uid},
    process,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Owner {
    uid: u32,
    gid: u32,
}

#[derive(Clone, Copy, Debug)]
struct Item {
    owner: Owner,
    device: u64,
    inode: u64,
}

impl Item {
    fn from_info(info: &gio::FileInfo) -> Option<Self> {
        if !["unix::device", "unix::inode", "unix::uid", "unix::gid"]
            .iter()
            .all(|k| info.has_attribute(k))
            || info.boolean("standard::is-symlink")
            || !matches!(
                info.file_type(),
                gio::FileType::Directory | gio::FileType::Regular
            )
        {
            return None;
        }
        Some(Self {
            owner: Owner {
                uid: info.attribute_uint32("unix::uid"),
                gid: info.attribute_uint32("unix::gid"),
            },
            device: u64::from(info.attribute_uint32("unix::device")),
            inode: info.attribute_uint64("unix::inode"),
        })
    }
}

struct Rights {
    uid: u32,
    groups: Vec<u32>,
    // Linux permits arbitrary UID changes only with CAP_CHOWN.
    chown: bool,
}

impl Rights {
    fn current() -> Self {
        let uid = process::geteuid().as_raw();
        let mut groups = process::getgroups()
            .unwrap_or_default()
            .into_iter()
            .map(|group| group.as_raw())
            .collect::<Vec<_>>();
        groups.push(process::getegid().as_raw());
        groups.sort_unstable();
        groups.dedup();
        let chown = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                let bits = status
                    .lines()
                    .find_map(|line| line.strip_prefix("CapEff:"))?;
                u64::from_str_radix(bits.trim(), 16).ok()
            })
            .is_some_and(|cap| cap & 1 != 0);
        Self { uid, groups, chown }
    }

    fn allows(&self, old: Owner, new: Owner) -> bool {
        new.uid != u32::MAX
            && new.gid != u32::MAX
            && (self.chown
                || (self.uid == old.uid
                    && new.uid == old.uid
                    && (old.gid == new.gid || self.groups.contains(&new.gid))))
    }

    fn editable(&self, current: Owner) -> bool {
        self.chown || (current.uid == self.uid && self.groups.iter().any(|&g| g != current.gid))
    }
}

fn change(path: &Path, item: Item, requested: Owner) -> anyhow::Result<()> {
    anyhow::ensure!(
        Rights::current().allows(item.owner, requested),
        "This change is not allowed for your account."
    );
    // O_PATH also works on an owned file without read access. Pin and verify
    // the object before calling fchownat on the descriptor, never by path again.
    let fd = fs::open(
        path,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let actual = fs::fstat(&fd)?;
    anyhow::ensure!(
        matches!(
            fs::FileType::from_raw_mode(actual.st_mode),
            fs::FileType::Directory | fs::FileType::RegularFile
        ) && actual.st_dev == item.device
            && actual.st_ino == item.inode
            && actual.st_uid == item.owner.uid
            && actual.st_gid == item.owner.gid,
        "This item changed. Reopen Properties before editing ownership."
    );
    if requested == item.owner {
        return Ok(());
    }
    fs::chownat(
        &fd,
        "",
        (requested.uid != item.owner.uid).then(|| Uid::from_raw(requested.uid)),
        (requested.gid != item.owner.gid).then(|| Gid::from_raw(requested.gid)),
        AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW,
    )?;
    Ok(())
}

#[derive(Default)]
struct Accounts(BTreeMap<u32, String>);

impl Accounts {
    // Respect the current system's NSS configuration rather than assuming
    // that every account is in /etc/passwd or /etc/group.
    fn lookup(database: &str, ids: Option<&[u32]>, current: u32) -> Self {
        let mut names = BTreeMap::new();
        let mut command = std::process::Command::new("/usr/bin/getent");
        command.arg(database);
        if let Some(ids) = ids {
            command.args(ids.iter().map(u32::to_string));
            names.extend(ids.iter().map(|&id| (id, id.to_string())));
        }
        if let Ok(output) = command.output() {
            for row in String::from_utf8_lossy(&output.stdout).lines() {
                let mut fields = row.split(':');
                if let Some(name) = fields.next()
                    && let Some(id) = fields.nth(1).and_then(|id| id.parse::<u32>().ok())
                    && id != u32::MAX
                    && ids.is_none_or(|allowed| allowed.contains(&id))
                {
                    names.insert(id, format!("{name} ({id})"));
                }
            }
        }
        names.entry(current).or_insert_with(|| current.to_string());
        Self(names)
    }

    fn dropdown(&self, selected: u32) -> gtk::DropDown {
        let values = self.0.values().map(String::as_str).collect::<Vec<_>>();
        let picker = gtk::DropDown::from_strings(&values);
        picker.set_enable_search(values.len() > 8);
        picker.set_selected(
            self.0
                .keys()
                .position(|&id| id == selected)
                .unwrap_or_default() as u32,
        );
        picker.set_sensitive(values.len() > 1);
        picker
    }
    fn id(&self, picker: &gtk::DropDown) -> Option<u32> {
        self.0.keys().nth(picker.selected() as usize).copied()
    }
}

fn label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(1.0)
        .hexpand(true)
        .selectable(true)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .max_width_chars(28)
        .justify(gtk::Justification::Right)
        .build()
}

fn row(list: &gtk::ListBox, name: &str, value: &impl IsA<gtk::Widget>) {
    let line = gtk::Box::builder()
        .spacing(12)
        .margin_start(14)
        .margin_end(14)
        .margin_top(7)
        .margin_bottom(7)
        .build();
    line.append(
        &gtk::Label::builder()
            .label(name)
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["dim-label"])
            .build(),
    );
    line.append(value);
    list.append(
        &gtk::ListBoxRow::builder()
            .child(&line)
            .activatable(false)
            .build(),
    );
}

fn card() -> gtk::ListBox {
    gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build()
}

fn alert(parent: &gtk::Window, detail: &str) {
    gtk::AlertDialog::builder()
        .message("Could not change ownership")
        .detail(detail)
        .build()
        .show(Some(parent));
}

async fn edit(
    parent: &gtk::Window,
    path: PathBuf,
    item: Item,
    owner_label: &gtk::Label,
    group_label: &gtk::Label,
) -> Option<Owner> {
    use adw::prelude::{AlertDialogExt, AlertDialogExtManual};
    let old = item.owner;
    let Ok((owners, groups)) = gio::spawn_blocking(move || {
        let rights = Rights::current();
        let owners = Accounts::lookup(
            "passwd",
            (!rights.chown).then_some([old.uid].as_slice()),
            old.uid,
        );
        let groups = Accounts::lookup(
            "group",
            (!rights.chown).then_some(rights.groups.as_slice()),
            old.gid,
        );
        (owners, groups)
    })
    .await
    else {
        alert(parent, "Could not look up local users and groups.");
        return None;
    };
    if !parent.is_visible() {
        return None;
    }
    let uid = owners.dropdown(old.uid);
    let gid = groups.dropdown(old.gid);
    let list = card();
    row(&list, "Owner", &uid);
    row(&list, "Group", &gid);
    let filename = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let message = format!(
        "Only {filename} will change. Changing ownership can clear file capabilities or special permission bits."
    );
    let dialog = adw::AlertDialog::builder()
        .heading("Change Ownership")
        .body(message)
        .body_use_markup(false)
        .extra_child(&list)
        .close_response("cancel")
        .default_response("cancel")
        .build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("apply", "Apply");
    dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
    dialog.set_response_enabled("apply", false);
    for dropdown in [&uid, &gid] {
        let weak = dialog.downgrade();
        let other = if dropdown == &uid {
            gid.downgrade()
        } else {
            uid.downgrade()
        };
        let initial = dropdown.selected();
        let second = other.upgrade()?.selected();
        dropdown.connect_selected_notify(move |picker| {
            if let (Some(dialog), Some(other)) = (weak.upgrade(), other.upgrade()) {
                dialog.set_response_enabled(
                    "apply",
                    picker.selected() != initial || other.selected() != second,
                );
            }
        });
    }
    if dialog.choose_future(Some(parent)).await != "apply" {
        return None;
    }
    let requested = Owner {
        uid: owners.id(&uid)?,
        gid: groups.id(&gid)?,
    };
    match gio::spawn_blocking(move || change(&path, item, requested)).await {
        Ok(Ok(())) => {
            owner_label.set_label(&owners.0[&requested.uid]);
            group_label.set_label(&groups.0[&requested.gid]);
            Some(requested)
        }
        Ok(Err(e)) => {
            alert(parent, &e.to_string());
            None
        }
        Err(_) => {
            alert(parent, "The operation did not finish.");
            None
        }
    }
}

// proc(5) escapes these four bytes, including literal backslashes. Decode
// backslashes last so a filename containing the text '\040' stays literal.
fn mount_text(value: &str) -> String {
    value
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}
fn mount_entry(table: &str, id: u64) -> Option<(String, Option<String>)> {
    table.lines().find_map(|line| {
        let (left, right) = line.split_once(" - ")?;
        let mut fields = left.split_ascii_whitespace();
        if fields.next()?.parse::<u64>().ok()? != id {
            return None;
        }
        let at = mount_text(fields.nth(3)?);
        let device = right
            .split_ascii_whitespace()
            .nth(1)
            .filter(|s| s.starts_with("/dev/"))
            .map(mount_text);
        Some((at, device))
    })
}
fn mount(path: &Path) -> Option<(String, Option<String>)> {
    let stat = fs::statx(
        fs::CWD,
        path,
        AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT,
        fs::StatxFlags::MNT_ID,
    )
    .ok()?;
    if stat.stx_mask & fs::StatxFlags::MNT_ID.bits() == 0 {
        return None;
    }
    let table = std::fs::read("/proc/self/mountinfo").ok()?;
    mount_entry(&String::from_utf8_lossy(&table), stat.stx_mnt_id)
}

fn storage(body: &gtk::Box, file: gio::File, button: gtk::Button) {
    let expand = gtk::Expander::builder()
        .label("Storage")
        .visible(false)
        .build();
    let list = card();
    list.set_margin_top(8);
    expand.set_child(Some(&list));
    body.append(&expand);
    glib::spawn_future_local(async move {
        let path = file.path().filter(|_| file.is_native());
        let attrs = "filesystem::size,filesystem::free,filesystem::used,filesystem::readonly,filesystem::type";
        if let Ok(info) = file
            .query_filesystem_info_future(attrs, glib::Priority::LOW)
            .await
        {
            let read_only =
                info.has_attribute("filesystem::readonly") && info.boolean("filesystem::readonly");
            if read_only {
                button.set_visible(false);
            }
            if let Some(kind) = info.attribute_string("filesystem::type") {
                row(
                    &list,
                    "Filesystem",
                    &label(&format!(
                        "{kind}{}",
                        if read_only { " (read-only)" } else { "" }
                    )),
                );
            }
            let size = info
                .has_attribute("filesystem::size")
                .then(|| info.attribute_uint64("filesystem::size"))
                .filter(|v| *v > 0);
            let free = info
                .has_attribute("filesystem::free")
                .then(|| info.attribute_uint64("filesystem::free"));
            if let Some(size) = size {
                row(&list, "Capacity", &label(&glib::format_size(size)));
                if let Some(free) = free {
                    let free = glib::format_size(free);
                    expand.set_label(Some(&format!("Storage    ·    {free} available")));
                    row(&list, "Available", &label(&free));
                }
                let used = info
                    .has_attribute("filesystem::used")
                    .then(|| info.attribute_uint64("filesystem::used"))
                    .or_else(|| free.map(|n| size.saturating_sub(n)));
                if let Some(used) = used {
                    let bar = gtk::ProgressBar::builder()
                        .fraction(used.min(size) as f64 / size as f64)
                        .text(glib::format_size(used))
                        .show_text(true)
                        .width_request(165)
                        .build();
                    row(
                        &list,
                        if info.has_attribute("filesystem::used") {
                            "Used"
                        } else {
                            "Used or reserved"
                        },
                        &bar,
                    );
                }
            }
        }
        if let Some(path) = path
            && let Ok(Some((at, device))) = gio::spawn_blocking(move || mount(&path)).await
        {
            row(&list, "Mounted at", &label(&at));
            if let Some(device) = device {
                row(&list, "Device", &label(&device));
            }
        }
        expand.set_visible(list.first_child().is_some());
    });
}

pub fn append(parent: &gtk::Window, body: &gtk::Box, file: &gio::File, info: &gio::FileInfo) {
    let list = card();
    let text = |name: &str, id: &str| {
        let name = info.attribute_string(name);
        let id = info.has_attribute(id).then(|| info.attribute_uint32(id));
        match (name, id) {
            (Some(name), Some(id)) if name != id.to_string() => format!("{name} ({id})"),
            (Some(name), _) => name.to_string(),
            (_, Some(id)) => id.to_string(),
            _ => String::new(),
        }
    };
    let owner = label(&text("owner::user", "unix::uid"));
    let group = label(&text("owner::group", "unix::gid"));
    if !owner.text().is_empty() {
        row(&list, "Owner", &owner);
    }
    if !group.text().is_empty() {
        row(&list, "Group", &group);
    }
    let button = gtk::Button::builder()
        .label("Change Ownership…")
        .css_classes(["flat"])
        .visible(false)
        .build();
    if list.first_child().is_some() {
        body.append(&list);
    }
    if file.is_native()
        && let Some(path) = file.path()
        && let Some(item) = Item::from_info(info)
        && Rights::current().editable(item.owner)
    {
        let current = std::rc::Rc::new(std::cell::Cell::new(item));
        let weak = parent.downgrade();
        button.set_visible(true);
        list.append(
            &gtk::ListBoxRow::builder()
                .child(&button)
                .activatable(false)
                .build(),
        );
        button.connect_clicked(move |btn| {
            let Some(parent) = weak.upgrade() else { return };
            let path = path.clone();
            let owner = owner.clone();
            let group = group.clone();
            let btn = btn.clone();
            let item = current.get();
            let current = current.clone();
            btn.set_sensitive(false);
            glib::spawn_future_local(async move {
                if let Some(owner) = edit(&parent, path, item, &owner, &group).await {
                    current.set(Item { owner, ..item });
                    btn.set_visible(Rights::current().editable(owner));
                }
                btn.set_sensitive(true);
            });
        });
    }
    let volume = if info.boolean("standard::is-symlink") {
        file.parent().unwrap_or_else(|| file.clone())
    } else {
        file.clone()
    };
    storage(body, volume, button);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, symlink};
    fn inspect(path: &Path) -> anyhow::Result<Option<Item>> {
        let info = gio::File::for_path(path).query_info(
            "standard::*,unix::device,unix::inode,unix::uid,unix::gid",
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            gio::Cancellable::NONE,
        )?;
        Ok(Item::from_info(&info))
    }

    #[test]
    fn only_owners_can_change_to_their_own_groups() {
        let user = Rights {
            uid: 10,
            groups: vec![21, 22],
            chown: false,
        };
        let owned = Owner { uid: 10, gid: 20 };
        assert!(user.editable(owned));
        assert!(user.allows(owned, Owner { uid: 10, gid: 21 }));
        assert!(!user.allows(owned, Owner { uid: 10, gid: 42 }));
        assert!(!user.allows(owned, Owner { uid: 11, gid: 21 }));
        let theirs = Owner { uid: 11, gid: 20 };
        assert!(!user.editable(theirs));
        assert!(!user.allows(theirs, Owner { uid: 11, gid: 21 }));
        let admin = Rights {
            chown: true,
            ..user
        };
        assert!(admin.allows(theirs, owned));
        assert!(!admin.allows(
            theirs,
            Owner {
                uid: u32::MAX,
                gid: 1
            }
        ));
    }

    #[test]
    fn live_change_of_disposable_file_and_replacement_guard() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sample");
        let alias = dir.path().join("alias");
        std::fs::write(&path, "fixture")?;
        symlink(&path, &alias)?;
        assert!(inspect(&alias)?.is_none());
        let item = inspect(&path)?.unwrap();
        assert!(change(&alias, item, item.owner).is_err());
        let rights = Rights::current();
        if let Some(&group) = rights.groups.iter().find(|&&id| id != item.owner.gid) {
            let next = Owner {
                gid: group,
                ..item.owner
            };
            change(&path, item, next)?;
            assert_eq!(std::fs::metadata(&path)?.gid(), group);
            assert!(change(&path, item, item.owner).is_err());
            change(&path, inspect(&path)?.unwrap(), item.owner)?;
        }
        let other = dir.path().join("other");
        std::fs::rename(&path, &other)?;
        std::fs::write(&path, "replacement")?;
        assert!(change(&path, item, item.owner).is_err());
        Ok(())
    }

    #[test]
    fn mount_table_uses_the_matching_id_without_showing_remote_addresses() {
        let sample = r"18 3 8:1 / /media/Big\040Drive rw shared:1 - ext4 /dev/sda1 rw
19 2 0:42 / /mnt/share rw - cifs //server/share rw";
        assert_eq!(
            mount_entry(sample, 18),
            Some((
                "/media/Big Drive".to_string(),
                Some("/dev/sda1".to_string())
            ))
        );
        assert_eq!(
            mount_entry(sample, 19),
            Some(("/mnt/share".to_string(), None))
        );
        assert_eq!(mount_entry(sample, 20), None);
    }
}
