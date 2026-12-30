//! Saved explicitly by the user. An optional snapshot contains names only,
//! never file contents, credentials or attributes from a remote server.
use crate::places::{Places, State, alert, devices};
use gtk::{gio, glib, prelude::*};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io::{BufReader, Read, Write},
    path::Path,
    rc::{Rc, Weak},
};

pub(super) const ICONS: [(&str, &str); 4] = [
    ("Server", "network-server-symbolic"),
    ("Computer", "computer-symbolic"),
    ("Folder", "folder-remote-symbolic"),
    ("Drive", "drive-harddisk-symbolic"),
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Snapshot {
    pub when: i64,
    pub rows: Vec<(String, bool)>,
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Server {
    pub name: String,
    pub uri: String,
    pub icon: u32,
    pub remember: bool,
    pub listing: Option<Snapshot>,
}

impl Server {
    pub fn new(name: &str, address: &str, icon: u32, remember: bool) -> anyhow::Result<Self> {
        let name = name.trim();
        anyhow::ensure!(
            !name.is_empty() && name.chars().count() <= 80 && !name.chars().any(char::is_control),
            "Enter a server name of up to 80 characters."
        );
        anyhow::ensure!(
            address.len() <= 2048
                && !address.contains(['?', '#'])
                && !address.chars().any(char::is_control),
            "Save a server address without a query or fragment."
        );
        let file = devices::address(address)?;
        anyhow::ensure!(file.uri().len() <= 2048, "The server address is too long.");
        anyhow::ensure!((icon as usize) < ICONS.len(), "Choose a server icon.");
        Ok(Self {
            name: name.to_owned(),
            uri: file.uri().to_string(),
            icon,
            remember,
            listing: None,
        })
    }
}

pub(super) enum Edit {
    Save {
        previous: Option<String>,
        server: Server,
    },
    Forget(String),
    Cache(String, Snapshot),
}

fn update(servers: &mut Vec<Server>, edit: Edit) -> anyhow::Result<()> {
    match edit {
        Edit::Save {
            previous,
            mut server,
        } => {
            anyhow::ensure!(
                !servers
                    .iter()
                    .any(|s| s.uri == server.uri && Some(&s.uri) != previous.as_ref()),
                "This server address is already saved."
            );
            if let Some(previous) = previous {
                let old = servers
                    .iter_mut()
                    .find(|s| s.uri == previous)
                    .ok_or_else(|| anyhow::anyhow!("This server has already been removed."))?;
                if previous == server.uri && server.remember {
                    server.listing = old.listing.take();
                }
                *old = server;
            } else {
                anyhow::ensure!(servers.len() < 64, "You can save up to 64 servers.");
                servers.push(server);
            }
        }
        Edit::Forget(uri) => servers.retain(|s| s.uri != uri),
        Edit::Cache(uri, snapshot) => {
            if let Some(server) = servers.iter_mut().find(|s| s.uri == uri && s.remember) {
                server.listing = Some(snapshot);
            }
        }
    }
    Ok(())
}

fn read(path: &Path) -> anyhow::Result<Vec<Server>> {
    let source = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let servers: Vec<Server> =
        serde_json::from_reader(BufReader::new(source.take(16 * 1024 * 1024)))?;
    anyhow::ensure!(servers.len() <= 64, "Too many saved servers.");
    for s in &servers {
        Server::new(&s.name, &s.uri, s.icon, s.remember)?;
        anyhow::ensure!(
            s.listing
                .as_ref()
                .is_none_or(|l| s.remember && l.rows.len() <= 100),
            "Invalid offline listing."
        );
    }
    Ok(servers)
}

fn write(path: &Path, servers: &[Server]) -> anyhow::Result<()> {
    let parent = path.parent().unwrap();
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(&serde_json::to_vec(servers)?)?;
    tmp.persist(path)?;
    Ok(())
}

// All windows share one writer. Publish the result only after the private
// file is replaced, and keep the app alive through a pending write.
#[derive(Default)]
pub(super) struct Profiles {
    pub servers: RefCell<Vec<Server>>,
    ready: Cell<bool>,
    pub load_error: RefCell<Option<String>>,
    busy: Cell<bool>,
    queue: RefCell<VecDeque<Edit>>,
    windows: RefCell<Vec<Weak<State>>>,
}

thread_local! {
    static SHARED: Rc<Profiles> = Rc::default();
}

impl Profiles {
    pub fn shared() -> Rc<Self> {
        SHARED.with(Rc::clone)
    }

    pub fn register(&self, places: &Places) {
        let mut windows = self.windows.borrow_mut();
        windows.retain(|w| w.strong_count() > 0);
        windows.push(Rc::downgrade(&places.0));
    }

    pub fn submit(self: &Rc<Self>, edit: Option<Edit>) {
        if let Some(edit) = edit {
            self.queue.borrow_mut().push_back(edit);
        } else if self.ready.get() {
            return;
        }
        if self.busy.replace(true) {
            return;
        }
        let profiles = self.clone();
        let hold = gio::Application::default().map(|app| app.hold());
        glib::spawn_future_local(async move {
            let _hold = hold;
            loop {
                let edit = profiles.queue.borrow_mut().pop_front();
                let loading = edit.is_none();
                let background = matches!(edit, None | Some(Edit::Cache(..)));
                let result = gio::spawn_blocking(move || -> anyhow::Result<_> {
                    let path = glib::user_config_dir().join("harbor/servers.json");
                    let mut servers = read(&path)?;
                    if let Some(edit) = edit {
                        update(&mut servers, edit)?;
                        write(&path, &servers)?;
                    }
                    Ok(servers)
                })
                .await;
                let windows = profiles.windows.borrow().clone();
                match result {
                    Ok(Ok(servers)) => {
                        profiles.load_error.take();
                        profiles.servers.replace(servers);
                        profiles.ready.set(true);
                        for state in windows.into_iter().filter_map(|w| w.upgrade()) {
                            if background {
                                Places(state).network_devices_changed();
                            } else {
                                Places(state).refresh_network();
                            }
                        }
                    }
                    error => {
                        let detail = match error {
                            Ok(Err(e)) => e.to_string(),
                            _ => "Could not read the server list.".into(),
                        };
                        let mut open = windows.into_iter().filter_map(|w| w.upgrade());
                        if loading {
                            profiles.ready.set(true);
                            profiles.load_error.replace(Some(detail));
                            for state in open {
                                Places(state).network_devices_changed();
                            }
                        } else if let Some(win) = open.find_map(|s| s.window.upgrade()) {
                            alert(&win, format!("Saved servers\n{detail}"));
                        }
                    }
                }
                if profiles.queue.borrow().is_empty() {
                    break;
                }
            }
            profiles.busy.set(false);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_and_tokens_are_never_saved() {
        for address in [
            "sftp://user:pass@server/",
            "sftp://user%3Apass@server/",
            "sftp://user;token=secret@server/",
            "davs://server/share?token=value",
            "davs://server/share#secret",
            "file:///tmp",
        ] {
            assert!(Server::new("Server", address, 0, true).is_err());
        }
    }

    #[test]
    fn saved_servers_keep_only_opted_in_listings_for_the_same_address() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("servers.json");
        let mut list = Vec::new();
        let mut server = Server::new("Home", "ssh://user@server/", 1, true).unwrap();
        let original = server.uri.clone();
        let save = |server: Server| Edit::Save {
            previous: Some(original.clone()),
            server,
        };
        update(
            &mut list,
            Edit::Save {
                previous: None,
                server: server.clone(),
            },
        )
        .unwrap();
        let snapshot = Snapshot {
            when: 42,
            rows: vec![("Manual.pdf".into(), false)],
            more: false,
        };
        let cache = || Edit::Cache(original.clone(), snapshot.clone());
        update(&mut list, cache()).unwrap();
        server.name = "Study".into();
        update(&mut list, save(server.clone())).unwrap();
        write(&path, &list).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(read(&path).unwrap()[0].listing, Some(snapshot.clone()));
        server.remember = false;
        update(&mut list, save(server.clone())).unwrap();
        update(&mut list, cache()).unwrap();
        assert_eq!(list[0].listing, None);
        server.remember = true;
        update(&mut list, save(server.clone())).unwrap();
        update(&mut list, cache()).unwrap();
        server.uri = "sftp://other/".into();
        update(&mut list, save(server)).unwrap();
        assert_eq!(list[0].listing, None);
    }
}
