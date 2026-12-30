mod controls;
use super::{Event, Places, alert};
pub(super) use controls::{Device, Open};
use gtk::{gio, glib, prelude::*};

pub(super) fn remote(file: &gio::File) -> bool {
    matches!(
        file.uri_scheme().as_deref(),
        Some("smb" | "sftp" | "ftp" | "ftps" | "dav" | "davs" | "nfs" | "afp" | "ssh")
    )
}

fn address(text: &str) -> anyhow::Result<gio::File> {
    let value = text.trim();
    let value = if let Some(share) = value.strip_prefix(r"\\") {
        format!("smb://{}", share.replace('\\', "/"))
    } else if let Some(host) = value.strip_prefix("ssh://") {
        format!("sftp://{host}")
    } else {
        value.to_string()
    };
    let uri = glib::Uri::parse(&value, glib::UriFlags::HAS_PASSWORD)?;
    anyhow::ensure!(
        uri.host().is_some_and(|s| !s.is_empty()),
        "Enter a server name."
    );
    anyhow::ensure!(
        uri.password().is_none(),
        "Leave passwords out of the address. You will be asked for credentials when required."
    );
    let file = gio::File::for_uri(&value);
    anyhow::ensure!(
        remote(&file),
        "Enter an address such as smb://server/share or sftp://server/."
    );
    Ok(file)
}

impl Places {
    pub(super) fn open_place(&self, file: gio::File, bookmark: bool) {
        self.open_connection(file, bookmark, false);
    }

    pub(super) fn open_connection(&self, file: gio::File, bookmark: bool, new_tab: bool) {
        let open = if new_tab { Event::Tab } else { Event::Open };
        if !remote(&file) {
            self.emit(open(file));
            return;
        }
        let Some(parent) = self.0.window.upgrade() else {
            return;
        };
        let places = self.clone();
        glib::spawn_future_local(async move {
            let query = || {
                file.query_info_future(
                    "standard::type",
                    gio::FileQueryInfoFlags::NONE,
                    glib::Priority::DEFAULT,
                )
            };
            let mut result = query().await;
            if matches!(&result,Err(e) if e.matches(gio::IOErrorEnum::NotMounted)) {
                let op = gtk::MountOperation::new(Some(&parent));
                if let Err(e) = file
                    .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&op))
                    .await
                    && !e.matches(gio::IOErrorEnum::AlreadyMounted)
                {
                    if !e.matches(gio::IOErrorEnum::FailedHandled)
                        && !e.matches(gio::IOErrorEnum::Cancelled)
                    {
                        alert(&parent, e.message());
                    }
                    return;
                }
                result = query().await;
            }
            if let Err(e) = result {
                alert(&parent, e.message());
                return;
            }
            if bookmark {
                places.bookmark(&file);
            }
            places.emit(open(file));
        });
    }

    pub(super) fn connect_server(&self) {
        let Some(parent) = self.0.window.upgrade() else {
            return;
        };
        let dialog = gtk::Window::builder()
            .title("Connect to Server")
            .transient_for(&parent)
            .modal(true)
            .destroy_with_parent(true)
            .resizable(false)
            .default_width(430)
            .build();
        let bar = gtk::HeaderBar::new();
        let connect = gtk::Button::with_label("Connect");
        connect.add_css_class("suggested-action");
        bar.pack_end(&connect);
        dialog.set_titlebar(Some(&bar));
        dialog.set_default_widget(Some(&connect));
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_top(18)
            .margin_start(18)
            .margin_end(18)
            .margin_bottom(18)
            .build();
        let entry = gtk::Entry::builder()
            .placeholder_text("sftp://server.example.com/")
            .activates_default(true)
            .build();
        let save = gtk::CheckButton::with_label("Bookmark after connecting");
        body.append(
            &gtk::Label::builder()
                .label("Server address")
                .xalign(0.)
                .css_classes(["heading"])
                .build(),
        );
        body.append(&entry);
        body.append(
            &gtk::Label::builder()
                .label("SMB, SFTP, WebDAV, FTP, NFS or AFP")
                .xalign(0.)
                .css_classes(["dim-label", "caption"])
                .build(),
        );
        body.append(&save);
        dialog.set_child(Some(&body));
        let weak = dialog.downgrade();
        let places = self.clone();
        connect.connect_clicked(move |_| {
            let Some(dialog) = weak.upgrade() else { return };
            let file = match address(&entry.text()) {
                Ok(file) => file,
                Err(e) => {
                    alert(&dialog, e.to_string());
                    return;
                }
            };
            places.open_place(file, save.is_active());
            dialog.close();
        });
        let keys = gtk::EventControllerKey::new();
        let weak = dialog.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape
                && let Some(dialog) = weak.upgrade()
            {
                dialog.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        dialog.add_controller(keys);
        dialog.present();
    }

    pub(super) fn find_mount(&self, file: &gio::File) -> Option<gio::Mount> {
        self.0
            .volumes
            .get()?
            .mounts()
            .into_iter()
            .find(|m| !m.is_shadowed() && m.default_location().equal(file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn server_schemes() {
        assert_eq!(
            address(r"\\server\share")
                .unwrap()
                .uri()
                .trim_end_matches('/'),
            "smb://server/share"
        );
        assert!(address("ssh://server/path").unwrap().has_uri_scheme("sftp"));
        assert!(address("sftp://user:password@server/").is_err());
        assert!(address("file:///tmp").is_err());
        assert!(address("smb:///").is_err());
    }
}
