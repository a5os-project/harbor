//! Network controls share the sidebar's connection path and Tailscale session.
//! The live local-network listing is still the ordinary network:/// file view.
mod profiles;

use super::{Event, Places, alert, devices};
use adw::prelude::*;
use gtk::{gio, glib};
use profiles::{Edit, ICONS, Profiles, Server, Snapshot};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

pub(super) struct Hub {
    bar: gtk::Box,
    pending: RefCell<Option<(gio::File, glib::JoinHandle<()>)>>,
    failed: RefCell<Option<gio::File>>,
    retrying: Cell<bool>,
    background_update: Cell<bool>,
    focus: gtk::EventControllerFocus,
    profiles: Rc<Profiles>,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            bar: gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .visible(false)
                .build(),
            pending: RefCell::default(),
            failed: RefCell::default(),
            retrying: Cell::default(),
            background_update: Cell::default(),
            focus: gtk::EventControllerFocus::new(),
            profiles: Profiles::shared(),
        }
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        if let Some((_, task)) = self.pending.take() {
            task.abort();
        }
    }
}

fn label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build()
}

fn heading(text: &str) -> gtk::Label {
    let title = label(text);
    title.add_css_class("heading");
    title
}

fn toolbar() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .margin_start(8)
        .margin_end(8)
        .css_classes(["toolbar"])
        .build()
}

fn scroll(child: &impl IsA<gtk::Widget>, height: i32) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .child(child)
        .propagate_natural_height(true)
        .max_content_height(height)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build()
}

fn problem(error: &glib::Error) -> &'static str {
    use gio::IOErrorEnum::*;
    match error.kind() {
        Some(PermissionDenied) => "Check your account and access permissions.",
        Some(HostNotFound) => "Check the server name, DNS or VPN.",
        Some(NotFound | NotDirectory) => "Check the share name and folder path.",
        Some(NetworkUnreachable | HostUnreachable | TimedOut) => {
            "Check the network and whether the server is online."
        }
        Some(ConnectionRefused) => "Check that the server supports this protocol and port.",
        Some(NotSupported) => "Check the protocol and installed GVfs backends.",
        _ => "Check the server address and network connection.",
    }
}

async fn connect(file: &gio::File, parent: &gtk::Window) -> Result<(), glib::Error> {
    let query = || {
        gio::File::for_uri(&file.uri()).query_info_future(
            "standard::type",
            gio::FileQueryInfoFlags::NONE,
            glib::Priority::DEFAULT,
        )
    };
    let mut result = query().await;
    if matches!(&result, Err(e) if crate::places::needs_mount(e)) {
        let op = gtk::MountOperation::new(Some(parent));
        if let Err(e) = file
            .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&op))
            .await
            && !e.matches(gio::IOErrorEnum::AlreadyMounted)
        {
            return Err(e);
        }
        result = query().await;
        // The daemon may announce the replacement before clients invalidate
        // their old D-Bus object. Retry the read only, never the login.
        if result.as_ref().is_err_and(crate::places::needs_mount) {
            glib::timeout_future(std::time::Duration::from_millis(300)).await;
            result = query().await;
        }
    }
    if result?.file_type() == gio::FileType::Regular {
        return Err(glib::Error::new(
            gio::IOErrorEnum::NotDirectory,
            "This address points to a file.",
        ));
    }
    Ok(())
}

impl Places {
    pub fn network_bar(&self) -> gtk::Box {
        let hub = &self.0.network;
        let weak = Rc::downgrade(&self.0);
        hub.focus.connect_leave(move |_| {
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(state) = weak.upgrade()
                    && state.network.background_update.take()
                {
                    Places(state).network_devices_changed();
                }
            });
        });
        hub.bar.add_controller(hub.focus.clone());
        self.0.network.profiles.register(self);
        self.0.network.profiles.submit(None);
        self.0.network.bar.clone()
    }

    pub fn record_listing(&self, dir: &gio::File, view: &crate::view::View) {
        if !devices::remote(dir) {
            return;
        }
        let profiles = &self.0.network.profiles;
        let servers = profiles.servers.borrow();
        let Some(server) = servers
            .iter()
            .find(|s| s.remember && dir.equal(&gio::File::for_uri(&s.uri)))
        else {
            return;
        };
        let (rows, more) = view.listing(100);
        let when = glib::real_time() / 1_000_000;
        profiles.submit(Some(Edit::Cache(
            server.uri.clone(),
            Snapshot { rows, more, when },
        )));
    }

    // Pending requests belong to the originating location. A tab switch,
    // a new location or another connection cancels all remaining GIO work.
    pub fn cancel_connection(&self) {
        let pending = self.0.network.pending.take();
        if let Some((_, task)) = pending {
            task.abort();
            self.refresh_network();
        }
    }

    pub fn remount(&self, file: gio::File) {
        self.connect_remote(file, false, Event::Mounted);
    }

    pub(super) fn connect_remote(
        &self,
        file: gio::File,
        bookmark: bool,
        open: fn(gio::File) -> Event,
    ) {
        let Some(parent) = self.0.window.upgrade() else {
            return;
        };
        self.cancel_connection();
        self.0.network.retrying.set(false);
        self.emit(Event::Connecting);
        let weak = Rc::downgrade(&self.0);
        let target = file.clone();
        let task = glib::spawn_future_local(async move {
            loop {
                let result = connect(&target, &parent).await;
                let Some(state) = weak.upgrade() else { return };
                let places = Places(state);
                match result {
                    Ok(()) => {
                        places.0.network.pending.take();
                        places.0.network.failed.take();
                        places.refresh_network();
                        if bookmark {
                            places.bookmark(&target);
                        }
                        places.emit(open(target));
                        return;
                    }
                    Err(e)
                        if e.matches(gio::IOErrorEnum::FailedHandled)
                            || e.matches(gio::IOErrorEnum::Cancelled) =>
                    {
                        break;
                    }
                    // A stale mount can disappear between the first query and
                    // the mount request. Retry one transport failure only, never
                    // an authentication error, a write or an explicit disconnect.
                    Err(e)
                        if matches!(
                            e.kind(),
                            Some(
                                gio::IOErrorEnum::BrokenPipe
                                    | gio::IOErrorEnum::NotConnected
                                    | gio::IOErrorEnum::NetworkUnreachable
                            )
                        ) && !places.0.network.retrying.replace(true) =>
                    {
                        places.refresh_network();
                        drop(places);
                        glib::timeout_future(std::time::Duration::from_secs(2)).await;
                    }
                    Err(e) => {
                        places.0.network.failed.replace(Some(target.clone()));
                        let dialog = gtk::AlertDialog::builder()
                            .message("Could not connect to the server")
                            .detail(format!("{}\n\n{}", e.message(), problem(&e)))
                            .buttons(["Cancel", "Retry"])
                            .cancel_button(0)
                            .default_button(1)
                            .build();
                        drop(places);
                        if !matches!(dialog.choose_future(Some(&parent)).await, Ok(1)) {
                            break;
                        }
                    }
                }
            }
            if let Some(state) = weak.upgrade() {
                state.network.pending.take();
                Places(state).refresh_network();
            }
        });
        self.0.network.pending.replace(Some((file, task)));
        self.refresh_network();
    }

    fn network_button(
        &self,
        text: &str,
        icon: Option<&str>,
        action: impl Fn(&Places) + 'static,
    ) -> gtk::Button {
        let button = if let Some(icon) = icon {
            let b = gtk::Button::from_icon_name(icon);
            b.set_tooltip_text(Some(text));
            b.update_property(&[gtk::accessible::Property::Label(text)]);
            b
        } else {
            gtk::Button::with_label(text)
        };
        let weak = Rc::downgrade(&self.0);
        button.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                action(&Self(state));
            }
        });
        button
    }

    // Keep an open peer popover and the focused button intact during
    // volume-monitor updates. Explicit user actions take effect immediately.
    pub(super) fn network_devices_changed(&self) {
        if self.0.network.focus.contains_focus() {
            self.0.network.background_update.set(true);
        } else {
            self.refresh_network();
        }
    }

    pub(super) fn refresh_network(&self) {
        let hub = &self.0.network;
        hub.background_update.set(false);
        let bar = &hub.bar;
        let network = self
            .0
            .current
            .borrow()
            .as_ref()
            .is_some_and(|f| f.has_uri_scheme("network"));
        while let Some(c) = bar.first_child() {
            bar.remove(&c)
        }
        bar.set_visible(network || hub.pending.borrow().is_some());
        if let Some((file, _)) = hub.pending.borrow().as_ref() {
            let row = toolbar();
            row.append(&gtk::Spinner::builder().spinning(true).build());
            let host = glib::Uri::parse(&file.uri(), glib::UriFlags::NONE)
                .ok()
                .and_then(|u| u.host())
                .unwrap_or_default();
            let action = if hub.retrying.get() {
                "Reconnecting"
            } else {
                "Connecting"
            };
            row.append(&label(&format!("{action} to {host}…")));
            row.append(&self.network_button("Cancel", None, Self::cancel_connection));
            bar.append(&row);
        }
        if !network {
            return;
        }
        if let Some(error) = hub.profiles.load_error.borrow().as_ref() {
            let message = label("Saved servers could not be loaded.");
            message.add_css_class("error");
            message.set_tooltip_text(Some(error));
            bar.append(&message);
        }
        let controls = toolbar();
        let servers = hub.profiles.servers.borrow();
        let refresh = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .action_name("win.reload")
            .tooltip_text("Refresh Local Network")
            .build();
        if servers.is_empty() {
            controls.append(&heading("Local Network"));
            controls.append(&refresh);
        } else {
            controls.append(&heading("Saved Servers"));
        }
        let add = self.network_button("Add Server…", None, |s| s.edit_server(None));
        add.set_child(Some(
            &adw::ButtonContent::builder()
                .icon_name("list-add-symbolic")
                .label("Add Server…")
                .can_shrink(true)
                .build(),
        ));
        controls.append(&add);
        if !self.0.tailnet.peers.borrow().is_empty() {
            controls.append(&self.peer_button());
        }
        if let Some(app) = glib::find_program_in_path("a5os-settings") {
            controls.append(&self.network_button(
                "Network Settings",
                Some("preferences-system-symbolic"),
                move |s| {
                    if let Err(e) = gio::Subprocess::newv(
                        &[app.as_os_str(), "network".as_ref()],
                        gio::SubprocessFlags::NONE,
                    ) && let Some(win) = s.0.window.upgrade()
                    {
                        alert(&win, e.message());
                    }
                },
            ));
        }
        let connect = self.network_button("Connect to Server…", None, Self::connect_server);
        connect.add_css_class("suggested-action");
        controls.append(&connect);
        bar.append(&controls);
        if !servers.is_empty() {
            let list = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .margin_start(12)
                .margin_end(12)
                .spacing(2)
                .build();
            for server in servers.iter() {
                list.append(&self.server_row(server));
            }
            bar.append(&scroll(&list, 128));
            let local = toolbar();
            local.append(&heading("Local Network"));
            local.append(&refresh);
            bar.append(&local);
        }
    }

    fn peer_button(&self) -> gtk::MenuButton {
        let peers = self.0.tailnet.peers.borrow();
        let list = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .width_request(250)
            .build();
        let pop = gtk::Popover::builder()
            .child(&scroll(&list, 260))
            .has_arrow(false)
            .build();
        for peer in peers.iter() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.append(&gtk::Image::from_icon_name(peer.symbol));
            row.append(&label(&peer.name));
            let status = gtk::Label::new(Some(if peer.online { "Online" } else { "Offline" }));
            status.add_css_class(if peer.online { "success" } else { "dim-label" });
            status.add_css_class("caption");
            row.append(&status);
            let peer = peer.clone();
            let popup = pop.downgrade();
            let button = self.network_button("", None, move |s| {
                if let Some(pop) = popup.upgrade() {
                    pop.popdown()
                }
                if s.0.tailnet.peers.borrow().contains(&peer) {
                    s.open_peer(&peer, false);
                }
            });
            button.set_child(Some(&row));
            button.set_tooltip_text(Some("Open via SFTP"));
            button.add_css_class("flat");
            list.append(&button);
        }
        gtk::MenuButton::builder()
            .label(format!("Tailscale ({})", peers.len()))
            .popover(&pop)
            .build()
    }

    fn server_row(&self, server: &Server) -> gtk::Box {
        let file = gio::File::for_uri(&server.uri);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let main = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        main.append(&gtk::Image::from_icon_name(ICONS[server.icon as usize].1));
        let labels = gtk::Box::new(gtk::Orientation::Vertical, 2);
        labels.append(&heading(&server.name));
        let url = label(&server.uri);
        url.add_css_class("dim-label");
        url.add_css_class("caption");
        labels.append(&url);
        main.append(&labels);
        let mounted = self.0.volumes.get().is_some_and(|v| {
            v.mounts()
                .iter()
                .any(|m| file.equal(&m.root()) || file.has_prefix(&m.root()))
        });
        let hub = &self.0.network;
        let pending = hub
            .pending
            .borrow()
            .as_ref()
            .is_some_and(|(target, _)| target.equal(&file));
        let failed = hub
            .failed
            .borrow()
            .as_ref()
            .is_some_and(|target| target.equal(&file));
        let (state, style) = if pending {
            ("Connecting…", "dim-label")
        } else if failed {
            ("Retry", "warning")
        } else if mounted {
            ("Connected", "success")
        } else {
            ("Connect", "accent")
        };
        let status = gtk::Label::new(Some(state));
        status.add_css_class(style);
        main.append(&status);
        let open = self.network_button("", None, move |s| s.open_place(file.clone(), false));
        open.set_sensitive(!pending);
        open.set_hexpand(true);
        open.add_css_class("flat");
        open.set_child(Some(&main));
        row.append(&open);
        if server.listing.is_some() {
            let copy = server.clone();
            row.append(&self.network_button(
                "View Offline Listing",
                Some("document-open-recent-symbolic"),
                move |s| s.offline_listing(&copy),
            ));
        }
        let copy = server.clone();
        row.append(
            &self.network_button("Edit Server", Some("document-edit-symbolic"), move |s| {
                s.edit_server(Some(copy.clone()))
            }),
        );
        row
    }

    fn edit_server(&self, server: Option<Server>) {
        let Some(win) = self.0.window.upgrade() else {
            return;
        };
        let dialog = adw::AlertDialog::builder()
            .heading(if server.is_some() {"Edit Server"} else {"Add Server"})
            .body("Use a server address such as smb://server/share or sftp://user@server/. You’ll be asked for a password when needed.")
            .build();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let name = gtk::Entry::builder()
            .placeholder_text("Server name")
            .max_length(80)
            .activates_default(true)
            .build();
        let url = gtk::Entry::builder()
            .placeholder_text("Server address")
            .max_length(2048)
            .activates_default(true)
            .build();
        name.update_property(&[gtk::accessible::Property::Label("Server name")]);
        url.update_property(&[gtk::accessible::Property::Label("Server address")]);
        body.append(&name);
        body.append(&url);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let icon = gtk::DropDown::from_strings(&ICONS.map(|i| i.0));
        icon.update_property(&[gtk::accessible::Property::Label("Server icon")]);
        let preview = gtk::Image::from_icon_name(ICONS[0].1);
        icon.connect_selected_notify(glib::clone!(
            #[weak]
            preview,
            move |menu| {
                if let Some((_, name)) = ICONS.get(menu.selected() as usize) {
                    preview.set_icon_name(Some(name));
                }
            }
        ));
        row.append(&preview);
        row.append(&label("Server icon"));
        row.append(&icon);
        body.append(&row);
        let remember = gtk::CheckButton::with_label("Keep a listing for offline viewing");
        body.append(&remember);
        body.append(&gtk::Label::builder().label("Save up to 100 names from this folder on this computer. File contents stay on the server.")
            .wrap(true).xalign(0.).css_classes(["caption","dim-label"]).build());
        if let Some(existing) = &server {
            name.set_text(&existing.name);
            url.set_text(&existing.uri);
            icon.set_selected(existing.icon);
            remember.set_active(existing.remember);
        }
        let error = gtk::Label::builder()
            .wrap(true)
            .xalign(0.)
            .css_classes(["error", "caption"])
            .build();
        body.append(&error);
        dialog.set_extra_child(Some(&body));
        if server.is_some() {
            dialog.add_response("forget", "Forget");
            dialog.set_response_appearance("forget", adw::ResponseAppearance::Destructive);
        }
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("save", "Save");
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("save"));
        dialog.set_focus(Some(&name));

        let previous = server.as_ref().map(|s| s.uri.clone());
        let profiles = self.0.network.profiles.clone();
        let validate = glib::clone!(
            #[weak]
            dialog,
            #[weak]
            name,
            #[weak]
            url,
            move |_: &gtk::Entry| {
                let present = !name.text().trim().is_empty() && !url.text().trim().is_empty();
                let result = Server::new(&name.text(), &url.text(), 0, false).and_then(|s| {
                    let servers = profiles.servers.borrow();
                    anyhow::ensure!(
                        !servers.iter().any(
                            |other| other.uri == s.uri && previous.as_ref() != Some(&other.uri)
                        ),
                        "This server address is already saved."
                    );
                    anyhow::ensure!(
                        previous.is_some() || servers.len() < 64,
                        "You can save up to 64 servers."
                    );
                    Ok(())
                });
                dialog.set_response_enabled("save", present && result.is_ok());
                error.set_visible(present && result.is_err());
                if let Err(e) = result {
                    error.set_text(&e.to_string());
                }
            }
        );
        validate(&name);
        name.connect_changed(validate.clone());
        url.connect_changed(validate);

        let profiles = self.0.network.profiles.clone();
        dialog.connect_response(None, move |_, response| {
            let previous = server.as_ref().map(|s| s.uri.clone());
            match response {
                "save" => {
                    if let Ok(server) = Server::new(
                        &name.text(),
                        &url.text(),
                        icon.selected(),
                        remember.is_active(),
                    ) {
                        profiles.submit(Some(Edit::Save { previous, server }));
                    }
                }
                "forget" => {
                    if let Some(uri) = previous {
                        profiles.submit(Some(Edit::Forget(uri)));
                    }
                }
                _ => {}
            }
        });
        dialog.present(Some(&win));
    }

    fn offline_listing(&self, server: &Server) {
        let (Some(win), Some(snapshot)) = (self.0.window.upgrade(), server.listing.as_ref()) else {
            return;
        };
        let stamp = glib::DateTime::from_unix_local(snapshot.when)
            .and_then(|date| date.format("%x %H:%M"))
            .unwrap_or_default();
        let subtitle = if snapshot.more {
            "Partial listing"
        } else {
            "Offline listing"
        };
        let dialog = adw::AlertDialog::builder()
            .heading(&server.name)
            .body(format!(
                "{subtitle} · {stamp}\nNames only. The server may have changed."
            ))
            .build();
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        for (name, folder) in &snapshot.rows {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.append(&gtk::Image::from_icon_name(if *folder {
                "folder-symbolic"
            } else {
                "text-x-generic-symbolic"
            }));
            let name = label(name);
            name.set_tooltip_text(Some(&name.text()));
            row.append(&name);
            body.append(&row);
        }
        if snapshot.rows.is_empty() {
            body.append(&label("No items were listed."));
        }
        dialog.set_extra_child(Some(&scroll(&body, 260)));
        dialog.add_response("close", "Close");
        dialog.add_response("connect", "Connect");
        dialog.set_close_response("close");
        dialog.set_response_appearance("connect", adw::ResponseAppearance::Suggested);
        let places = self.clone();
        let file = gio::File::for_uri(&server.uri);
        dialog.connect_response(Some("connect"), move |_, _| {
            places.open_place(file.clone(), false)
        });
        dialog.present(Some(&win));
    }
}
