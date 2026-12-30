//! Native send dialogs and the freedesktop CloudProviders account interface.
//! Discovering an account never starts its service or sends a file.
use super::{tools::*, *};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
};

impl Browser {
    pub(super) fn share(self: &Rc<Self>, files: Vec<gio::File>) {
        let paths = files
            .iter()
            .filter(|f| f.has_uri_scheme("file"))
            .filter_map(gio::File::path)
            .collect::<Vec<_>>();
        let Some(t) = self.active() else { return };
        if paths.is_empty()
            || paths.len() != files.len()
            || files.iter().any(|f| {
                t.view
                    .info(f)
                    .is_none_or(|i| i.is_symlink() || i.file_type() != gio::FileType::Regular)
            })
        {
            self.notify("Choose regular files on this computer.");
            return;
        }
        let title = if files.len() == 1 {
            name(&files[0])
        } else {
            format!("{} files", files.len())
        };
        let panel = Panel::new("Send to Device", &title);
        let list = panel.group("Nearby");
        if glib::find_program_in_path("bluetooth-sendto").is_some() {
            let item = row(
                &list,
                "bluetooth-active-symbolic",
                "Bluetooth…",
                "Choose a nearby device in Bluetooth Transfer",
            );
            let files = paths.clone();
            activate(&item, &panel.dialog, self, move |b| {
                b.program("bluetooth-sendto", &files, None)
            });
        }
        if glib::find_program_in_path("a5os-settings").is_some() {
            let item = row(
                &list,
                "preferences-system-symbolic",
                "Bluetooth Settings",
                "Pair a new device",
            );
            activate(&item, &panel.dialog, self, |b| {
                b.program("a5os-settings", &["bluetooth".into()], None)
            });
        }
        if list.first_child().is_none() {
            row(
                &list,
                "bluetooth-disabled-symbolic",
                "Bluetooth Transfer unavailable",
                "Install bluetooth-sendto to choose a nearby device.",
            );
        }
        let peers = self.places.online_peers();
        if !peers.is_empty() {
            let list = panel.group("Tailscale");
            for (device, ip) in peers {
                let item = row(&list, "computer-symbolic", &device, &ip.to_string());
                let files = paths.clone();
                let title = title.clone();
                activate(&item, &panel.dialog, self, move |b| {
                    b.confirm_send(&title, &files, &device, ip)
                });
            }
            note(
                &panel.body,
                "Taildrop is available between your own supported devices. Confirm the recipient before sending.",
            );
        }
        panel.present(self);
    }

    fn confirm_send(self: &Rc<Self>, title: &str, files: &[PathBuf], device: &str, ip: IpAddr) {
        let confirm = adw::AlertDialog::builder()
            .heading(format!("Send to {device}?"))
            .body(format!("{title}\nTaildrop · {ip}"))
            .close_response("cancel")
            .default_response("cancel")
            .build();
        confirm.add_response("cancel", "Cancel");
        confirm.add_response("send", "Send");
        confirm.set_response_appearance("send", adw::ResponseAppearance::Suggested);
        let paths = files.to_vec();
        let weak = Rc::downgrade(self);
        confirm.connect_response(Some("send"), move |_, _| {
            if let Some(b) = weak.upgrade() {
                b.send_taildrop(&paths, ip);
            }
        });
        confirm.present(Some(self.parent()));
    }

    fn send_taildrop(self: &Rc<Self>, paths: &[PathBuf], ip: IpAddr) {
        let dest = match ip {
            IpAddr::V4(_) => format!("{ip}:"),
            IpAddr::V6(_) => format!("[{ip}]:"),
        };
        let mut args = vec![
            OsStr::new("tailscale"),
            OsStr::new("file"),
            OsStr::new("cp"),
        ];
        args.extend(paths.iter().map(|p| p.as_os_str()));
        args.push(OsStr::new(&dest));
        let flags = gio::SubprocessFlags::STDERR_SILENCE | gio::SubprocessFlags::STDOUT_SILENCE;
        let proc = match gio::Subprocess::newv(&args, flags) {
            Ok(p) => p,
            Err(e) => {
                self.notify(e.message());
                return;
            }
        };
        let dialog = adw::AlertDialog::builder()
            .heading("Sending Files")
            .body(format!("Taildrop · {ip}"))
            .close_response("cancel")
            .build();
        dialog.add_response("cancel", "Cancel");
        dialog.set_extra_child(Some(&gtk::Spinner::builder().spinning(true).build()));
        let cancelled = Rc::new(Cell::new(false));
        let stop = cancelled.clone();
        let process = proc.clone();
        dialog.connect_response(Some("cancel"), move |_, _| {
            if process.identifier().is_some() {
                stop.set(true);
                process.force_exit();
            }
        });
        dialog.present(Some(self.parent()));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = proc.wait_check_future().await;
            dialog.close();
            if let Some(b) = weak.upgrade() {
                let message = if cancelled.get() {
                    "Transfer cancelled"
                } else if result.is_ok() {
                    "Files sent"
                } else {
                    "Taildrop failed. Check that the device is online and accepts files from this account."
                };
                b.notify(message);
            }
        });
    }
}

fn registrations(dir: &Path, out: &mut BTreeSet<(String, String)>) {
    let Ok(items) = fs::read_dir(dir) else { return };
    for item in items.take(4096).flatten() {
        let path = item.path();
        if !path
            .extension()
            .is_some_and(|ext| ext == "ini" || ext == "desktop" || ext == "cloudprovider")
            || !path
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= 256 * 1024)
        {
            continue;
        }
        let key = glib::KeyFile::new();
        if key.load_from_file(path, glib::KeyFileFlags::NONE).is_err() {
            continue;
        }
        for group in key.groups().iter().filter(|g| {
            g.as_str() == "Cloud Providers"
                || g.as_str().starts_with("org.freedesktop.CloudProviders")
        }) {
            if let (Ok(bus), Ok(path)) = (
                key.string(group, "BusName"),
                key.string(group, "ObjectPath"),
            ) && gio::dbus_is_name(&bus)
                && !bus.starts_with(':')
                && glib::Variant::is_object_path(&path)
            {
                out.insert((bus.into(), path.into()));
            }
        }
    }
}

struct Account {
    name: String,
    folder: PathBuf,
    status: String,
}

fn account(props: &glib::Variant) -> Option<Account> {
    let d = glib::VariantDict::new(Some(props));
    let text = |key| d.lookup::<String>(key).ok().flatten();
    let folder = PathBuf::from(text("Path")?);
    if !folder.is_absolute() {
        return None;
    }
    let state = match d.lookup::<i32>("Status").ok().flatten() {
        Some(1) => "Idle",
        Some(2) => "Syncing",
        Some(3) => "Sync error",
        _ => "Status unavailable",
    };
    let status = text("StatusDetails")
        .filter(|s| !s.trim().is_empty())
        .map_or_else(|| state.into(), |s| format!("{state} · {s}"));
    Some(Account {
        name: text("Name")?,
        folder,
        status,
    })
}

async fn accounts() -> Vec<Account> {
    let registrations = gio::spawn_blocking(|| {
        let mut providers = BTreeSet::new();
        for dir in std::iter::once(glib::user_data_dir()).chain(glib::system_data_dirs()) {
            registrations(&dir.join("cloud-providers"), &mut providers);
            registrations(&dir.join("applications"), &mut providers);
        }
        providers
    })
    .await
    .unwrap_or_default();
    let mut result = Vec::new();
    if registrations.is_empty() {
        return result;
    }
    let Ok(bus) = gio::bus_get_future(gio::BusType::Session).await else {
        return result;
    };
    for (name, path) in registrations.into_iter().take(32) {
        let Ok(reply) = bus
            .call_future(
                Some(&name),
                &path,
                "org.freedesktop.DBus.ObjectManager",
                "GetManagedObjects",
                None,
                Some(glib::VariantTy::new("(a{oa{sa{sv}}})").unwrap()),
                gio::DBusCallFlags::NO_AUTO_START,
                1000,
            )
            .await
        else {
            continue;
        };
        for entry in reply.child_value(0).iter().take(128) {
            for interface in entry.child_value(1).iter() {
                if interface.child_value(0).str() == Some("org.freedesktop.CloudProviders.Account")
                    && let Some(account) = account(&interface.child_value(1))
                {
                    result.push(account);
                }
            }
        }
    }
    result
}

impl Browser {
    pub(super) fn cloud(self: &Rc<Self>) {
        let panel = Panel::new("Cloud Folders", "Accounts on this computer");
        let spin = loading(&panel.body, "Checking running providers…");
        panel.present(self);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let accounts = accounts().await;
            let Some(b) = weak.upgrade() else { return };
            panel.body.remove(&spin);
            if accounts.is_empty() {
                let hint = "Start a sync client that supports Cloud Providers, then reopen this view. Mounted cloud drives are also available in the sidebar.";
                let page = adw::StatusPage::builder()
                    .title("No Cloud Folders")
                    .icon_name("folder-remote-symbolic")
                    .description(hint)
                    .build();
                panel.body.append(&page);
                return;
            }
            let list = panel.group("Sync status");
            for account in accounts {
                let r = row(
                    &list,
                    "folder-remote-symbolic",
                    &account.name,
                    &format!("{}\n{}", account.status, account.folder.display()),
                );
                activate(&r, &panel.dialog, &b, move |b| {
                    b.add_tab(gio::File::for_path(&account.folder))
                });
            }
            note(
                &panel.body,
                "Status is reported by the provider when this view opens. Offline availability depends on your sync client.",
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cloud_registration_and_sync_status() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join("sync.desktop"),
            "[org.freedesktop.CloudProviders]\nBusName=org.example.Sync\nObjectPath=/Sync\n",
        )
        .unwrap();
        let mut regs = BTreeSet::new();
        registrations(temp.path(), &mut regs);
        assert!(regs.contains(&("org.example.Sync".into(), "/Sync".into())));
        let props = glib::VariantDict::new(None);
        props.insert("Name", "Test account");
        props.insert("Status", 2i32);
        props.insert("Path", "/home/demo/Cloud");
        let a = account(&props.end()).unwrap();
        assert_eq!(a.status, "Syncing");
        assert_eq!(a.name, "Test account");
    }
}
