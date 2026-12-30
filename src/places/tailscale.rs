//! Local peer discovery. Listing a peer never attempts to contact it.
use super::{Places, Section, State, Target, icon};
use gtk::{gio, glib, prelude::*};
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::HashSet,
    net::IpAddr,
    rc::{Rc, Weak},
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Peer {
    pub(super) name: String,
    ip: IpAddr,
    pub(super) online: bool,
    pub(super) symbol: &'static str,
}

fn addresses(node: &Value) -> impl Iterator<Item = IpAddr> + '_ {
    node["TailscaleIPs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str()?.parse().ok())
        .filter(|ip| match ip {
            IpAddr::V4(v) => v.octets()[0] == 100 && (64..128).contains(&v.octets()[1]),
            IpAddr::V6(v) => v.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        })
}

fn peers(bytes: &[u8]) -> Vec<Peer> {
    let Ok(data) = serde_json::from_slice::<Value>(bytes) else {
        return vec![];
    };
    if data["BackendState"] != "Running" {
        return vec![];
    }
    let me = &data["Self"];
    let mut seen: HashSet<_> = addresses(me).chain(addresses(&data)).collect();
    let mut peers = Vec::new();
    for (key, node) in data["Peer"].as_object().into_iter().flatten() {
        if me["PublicKey"].as_str() == Some(key)
            || ["ID", "PublicKey"].iter().any(|field| {
                me[field]
                    .as_str()
                    .is_some_and(|id| !id.is_empty() && node[field] == id)
            })
        {
            continue;
        }
        let Some(ip) = addresses(node).min_by_key(IpAddr::is_ipv6) else {
            continue;
        };
        if addresses(node).any(|addr| seen.contains(&addr)) {
            continue;
        }
        seen.extend(addresses(node));
        // Never use display names in URIs. Show only the machine label,
        // without the tailnet's domain or the account that owns it.
        let name = ["DNSName", "HostName"]
            .into_iter()
            .filter_map(|field| node[field].as_str()?.split('.').next().map(str::trim))
            .find(|s| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || "-_ ".contains(c)))
            .map(|s| s.chars().take(64).collect())
            .unwrap_or_else(|| ip.to_string());
        let symbol = match node["OS"].as_str() {
            Some("ios" | "iOS" | "android") => "phone-symbolic",
            _ => "computer-symbolic",
        };
        peers.push(Peer {
            name,
            ip,
            symbol,
            online: node["Online"].as_bool().unwrap_or_default(),
        });
    }
    peers.sort_by_cached_key(|p| (!p.online, p.name.to_lowercase(), p.ip));
    peers
}

async fn read_status(owner: &Weak<Network>) -> Vec<Peer> {
    let Ok(child) = gio::Subprocess::newv(
        &["tailscale".as_ref(), "status".as_ref(), "--json".as_ref()],
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
    ) else {
        return vec![];
    };
    if let Some(network) = owner.upgrade() {
        network.running.replace(Some(child.clone()));
    }
    let status =
        glib::future_with_timeout(Duration::from_secs(3), child.communicate_future(None)).await;
    if let Some(network) = owner.upgrade() {
        network.running.take();
    } else {
        return vec![];
    }
    match status {
        Ok(Ok((Some(bytes), _))) if child.is_successful() => {
            gio::spawn_blocking(move || peers(&bytes))
                .await
                .unwrap_or_default()
        }
        Err(_) => {
            child.force_exit();
            vec![]
        }
        _ => vec![],
    }
}

thread_local! {
    static SHARED: RefCell<Weak<Network>> = RefCell::default();
}

#[derive(Default)]
pub(super) struct Network {
    windows: RefCell<Vec<Weak<State>>>,
    pub(super) peers: RefCell<Vec<Peer>>,
    running: RefCell<Option<gio::Subprocess>>,
}

impl Drop for Network {
    fn drop(&mut self) {
        if let Some(child) = self.running.get_mut().take() {
            child.force_exit();
        }
    }
}

impl Network {
    pub(super) fn shared() -> Rc<Self> {
        SHARED.with(|slot| {
            if let Some(network) = slot.borrow().upgrade() {
                return network;
            }
            let network = Rc::new(Self::default());
            let weak = Rc::downgrade(&network);
            slot.replace(weak.clone());
            if std::env::var_os("HARBOR_DISABLE_TAILSCALE").as_deref() != Some("1".as_ref()) {
                // Let GTK paint before starting the optional status process.
                glib::MainContext::default().spawn_local_with_priority(
                    glib::Priority::DEFAULT_IDLE,
                    async move {
                        while weak.strong_count() != 0 {
                            let found = read_status(&weak).await;
                            if let Some(network) = weak.upgrade()
                                && found != *network.peers.borrow()
                            {
                                network.peers.replace(found);
                                let windows = network.windows.borrow().clone();
                                for state in windows.into_iter().filter_map(|s| s.upgrade()) {
                                    Places(state).refresh_peers();
                                }
                            }
                            glib::timeout_future(Duration::from_secs(10)).await;
                        }
                    },
                );
            }
            network
        })
    }

    pub(super) fn register(&self, state: &Rc<State>) {
        let mut windows = self.windows.borrow_mut();
        windows.retain(|w| w.strong_count() != 0);
        windows.push(Rc::downgrade(state));
    }
}

impl Peer {
    fn uri(&self, smb: bool, username: &str) -> String {
        let scheme = if smb { "smb" } else { "sftp" };
        let host = match self.ip {
            IpAddr::V4(v) => v.to_string(),
            IpAddr::V6(v) => format!("[{v}]"),
        };
        let user = if username.is_empty() {
            String::new()
        } else {
            format!("{}@", glib::Uri::escape_string(username, None, false))
        };
        format!("{scheme}://{user}{host}/")
    }

    pub(super) fn describe(&self, row: &gtk::ListBoxRow) {
        let status = if self.online { "Online" } else { "Offline" };
        row.set_tooltip_text(Some(&format!(
            "{} · {status}\nTailscale · {}\nOpen via SFTP",
            self.name, self.ip
        )));
        row.update_property(&[gtk::accessible::Property::Description(&format!(
            "Tailscale, {status}, {}, open via SFTP",
            self.ip
        ))]);
    }
}

fn chevron(expanded: bool) -> &'static str {
    if expanded {
        "pan-down-symbolic"
    } else {
        "pan-end-symbolic"
    }
}

impl Places {
    pub(crate) fn online_peers(&self) -> Vec<(String, IpAddr)> {
        self.0
            .tailnet
            .peers
            .borrow()
            .iter()
            .filter(|p| p.online)
            .map(|p| (p.name.clone(), p.ip))
            .collect()
    }

    pub(super) fn refresh_peers(&self) {
        self.network_devices_changed();
        self.clear(Section::Peers);
        let network = self.0.tailnet.peers.borrow();
        if network.is_empty() {
            return;
        }
        let expanded = self.0.show_offline.get();
        let first = network.partition_point(|p| p.online);
        for (i, peer) in network.iter().enumerate() {
            if i == first {
                let (row, body) = self.row(
                    &format!("Offline ({})", network.len() - first),
                    icon(chevron(expanded)),
                    Target::Offline,
                    Section::Peers,
                );
                body.add_css_class("dim-label");
                row.update_state(&[gtk::accessible::State::Expanded(Some(expanded))]);
            }
            let (row, body) = self.row(
                &peer.name,
                icon(peer.symbol),
                Target::Peer(peer.clone()),
                Section::Peers,
            );
            if peer.online {
                let dot = gtk::DrawingArea::builder()
                    .content_width(10)
                    .content_height(10)
                    .valign(gtk::Align::Center)
                    .margin_end(6)
                    .build();
                dot.set_draw_func(|_, cr, _, _| {
                    cr.arc(5., 5., 3.5, 0., std::f64::consts::TAU);
                    cr.set_source_rgb(0.15, 0.69, 0.36);
                    let _ = cr.fill();
                });
                body.append(&dot);
            } else {
                body.add_css_class("dim-label");
                row.set_visible(expanded);
            }
        }
    }

    pub(super) fn toggle_offline(&self, row: &gtk::ListBoxRow) {
        let expanded = !self.0.show_offline.get();
        self.0.show_offline.set(expanded);
        row.update_state(&[gtk::accessible::State::Expanded(Some(expanded))]);
        if let Some(image) = row
            .child()
            .and_then(|b| b.first_child())
            .and_downcast::<gtk::Image>()
        {
            image.set_icon_name(Some(chevron(expanded)));
        }
        let mut index = row.index() + 1;
        while let Some(next) = self.0.list.row_at_index(index) {
            next.set_visible(expanded);
            index += 1;
        }
    }

    pub(super) fn open_peer(&self, peer: &Peer, new_tab: bool) {
        self.open_connection(gio::File::for_uri(&peer.uri(false, "")), false, new_tab);
    }

    pub(super) fn peer_menu(&self, row: &gtk::ListBoxRow, peer: &Peer, x: f64, y: f64) {
        let (pop, body) = Self::popover(row, x, y);
        let add = |title: &str, action: fn(&Self, &Peer)| {
            let item = peer.clone();
            self.menu_button(&pop, &body, title, move |s| action(s, &item));
        };
        add("Open via SFTP", |s, p| s.open_peer(p, false));
        add("Open via SMB", |s, p| {
            s.open_place(gio::File::for_uri(&p.uri(true, "")), false)
        });
        add("Open in New Tab", |s, p| s.open_peer(p, true));
        add("Connect As…", Self::connect_as);
        add("Copy IP Address", |s, p| {
            s.0.list.clipboard().set_text(&p.ip.to_string())
        });
        pop.popup();
    }

    fn connect_as(&self, peer: &Peer) {
        use adw::prelude::{AdwDialogExt, AlertDialogExt};
        let Some(parent) = self.0.window.upgrade() else {
            return;
        };
        let dialog = adw::AlertDialog::builder()
            .heading(format!("Connect to {}", peer.name))
            .body(peer.ip.to_string())
            .build();
        let group = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let entry = gtk::Entry::builder()
            .placeholder_text("Username")
            .activates_default(true)
            .build();
        let protocol = gtk::DropDown::from_strings(&["SFTP", "SMB"]);
        protocol.update_property(&[gtk::accessible::Property::Label("Protocol")]);
        entry.update_property(&[gtk::accessible::Property::Label("Username")]);
        group.append(&entry);
        group.append(&protocol);
        dialog.set_extra_child(Some(&group));
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("connect", "Connect");
        dialog.set_response_appearance("connect", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("connect"));
        dialog.set_response_enabled("connect", false);
        dialog.set_focus(Some(&entry));
        let weak = dialog.downgrade();
        entry.connect_changed(move |e| {
            if let Some(dialog) = weak.upgrade() {
                let value = e.text();
                dialog.set_response_enabled(
                    "connect",
                    !value.trim().is_empty() && !value.contains(':'),
                );
            }
        });
        let places = self.clone();
        let peer = peer.clone();
        dialog.connect_response(Some("connect"), move |_, _| {
            // The account could have changed since this dialog opened.
            if !places
                .0
                .tailnet
                .peers
                .borrow()
                .iter()
                .any(|current| current.ip == peer.ip && current.name == peer.name)
            {
                if let Some(parent) = places.0.window.upgrade() {
                    super::alert(&parent, "This machine is no longer listed by Tailscale.");
                }
                return;
            }
            let uri = peer.uri(protocol.selected() == 1, entry.text().trim());
            places.open_place(gio::File::for_uri(&uri), false);
        });
        dialog.present(Some(&parent));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_other_peers_are_shown_online_first_without_the_tailnet_domain() {
        let data = json!({
            "BackendState": "Running",
            "Self": {"ID": "mine", "PublicKey":"own", "TailscaleIPs":["100.64.1.1"]},
            "Peer": {
                "own": {"HostName":"self","TailscaleIPs":["100.64.1.2"]},
                "x": {"ID":"mine","TailscaleIPs":["100.64.1.3"]},
                "y": {"TailscaleIPs":["100.64.1.1"]},
                "z": {"HostName":"a","Online":false,"TailscaleIPs":["100.64.1.5"]},
                "l": {"HostName":"Zoo","Online":true,"TailscaleIPs":["100.64.1.6"]},
                "m": {"DNSName":"desk.private.test.","Online":true,"TailscaleIPs":["fd7a:115c:a1e0::3","100.64.1.7"]},
                "n": {"HostName":"duplicate","TailscaleIPs":["fd7a:115c:a1e0::3"]}
            }
        });
        let result = peers(data.to_string().as_bytes());
        assert_eq!(
            result.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["desk", "Zoo", "a"]
        );
        assert_eq!(result[0].uri(false, ""), "sftp://100.64.1.7/");
        assert_eq!(
            result[0].uri(true, "first last"),
            "smb://first%20last@100.64.1.7/"
        );
    }

    #[test]
    fn untrusted_names_cannot_change_the_destination() {
        let data = json!({
            "BackendState": "Running",
            "Peer": {
                "a": {"HostName":"bad:pass@host/","TailscaleIPs":["fd7a:115c:a1e0::19"]},
                "b": {"TailscaleIPs":["invalid", "127.0.0.1", "100.63.99.1", "100.128.0.1", "::1"]},
                "c": {"TailscaleIPs":null}
            }
        });
        let result = peers(data.to_string().as_bytes());
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name, "fd7a:115c:a1e0::19");
        assert_eq!(
            result[0].uri(false, "abc@example/test"),
            "sftp://abc%40example%2Ftest@[fd7a:115c:a1e0::19]/"
        );
    }

    #[test]
    fn logged_out_or_invalid_status_clears_the_group() {
        assert!(peers(b"broken").is_empty());
        assert!(peers(br#"{"BackendState":"Running","Peer":null}"#).is_empty());
        for state in ["NeedsLogin", "Stopped", "Starting"] {
            let data = json!({"BackendState":state, "Peer":{"a":{"TailscaleIPs":["100.64.2.1"]}}});
            assert!(peers(data.to_string().as_bytes()).is_empty());
        }
    }
}
