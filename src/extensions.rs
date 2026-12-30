//! Opt-in native extensions. No provider is linked into the file manager.
mod metadata;
mod protocol;
use gtk::{gio, glib, prelude::*};
pub use metadata::{Info, watch};
use protocol::{ColumnSpec, Item, Query, Request, Response};
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    path::PathBuf,
    time::Duration,
};

struct Module {
    name: OsString,
    features: Response,
}
thread_local! {
    static MODULES:RefCell<Vec<Module>>=const{RefCell::new(Vec::new())};
    static LOADING:Cell<bool>=const{Cell::new(false)};
}

fn helper() -> Option<PathBuf> {
    let bin = std::env::current_exe().ok()?;
    let sibling = bin.with_file_name("harbor-extension-host");
    if sibling.is_file() {
        return Some(sibling);
    }
    let private = bin
        .parent()?
        .parent()?
        .join("lib/harbor/harbor-extension-host");
    private.is_file().then_some(private)
}

async fn ask(name: &OsString, query: Query, uris: Vec<String>) -> Option<Response> {
    let host = helper()?;
    let interactive = matches!(
        query,
        Query::Menu {
            activate: Some(_),
            ..
        }
    );
    let body = glib::Bytes::from_owned(serde_json::to_vec(&Request { query, uris }).ok()?);
    let flags = gio::SubprocessFlags::STDIN_PIPE | gio::SubprocessFlags::STDOUT_PIPE;
    let child = gio::Subprocess::newv(&[host.as_os_str(), name], flags).ok()?;
    let run = child.communicate_future(Some(&body));
    let result = if interactive {
        // An explicitly invoked action may present a dialog.
        run.await
    } else {
        match glib::future_with_timeout(Duration::from_secs(8), run).await {
            Ok(result) => result,
            Err(_) => {
                child.force_exit();
                return None;
            }
        }
    };
    let (Some(data), _) = result.ok()? else {
        return None;
    };
    if !child.is_successful() {
        return None;
    }
    serde_json::from_slice(&data).ok()
}

pub fn discover() {
    let path = glib::user_data_dir().join("harbor/extensions-4");
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    let mut names: Vec<_> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|s| s == "so") && e.path().is_file())
        .map(|e| e.file_name())
        .collect();
    if names.is_empty() {
        return;
    }
    names.sort();
    LOADING.set(true);
    glib::spawn_future_local(async move {
        for name in names {
            if let Some(features) = ask(&name, Query::Inspect, vec![]).await {
                MODULES.with_borrow_mut(|m| m.push(Module { name, features }));
            } else {
                eprintln!("Files could not start extension {name:?}");
            }
        }
        LOADING.set(false);
        crate::window::Browser::extensions_ready();
    });
}

async fn providers(enabled: fn(&Response) -> bool) -> Vec<OsString> {
    while LOADING.get() {
        glib::timeout_future(Duration::from_millis(25)).await;
    }
    MODULES.with_borrow(|modules| {
        modules
            .iter()
            .filter(|m| enabled(&m.features))
            .map(|m| m.name.clone())
            .collect()
    })
}

pub fn columns() -> Vec<ColumnSpec> {
    MODULES.with_borrow(|modules| {
        let mut cols = Vec::<ColumnSpec>::new();
        for c in modules.iter().flat_map(|m| &m.features.columns) {
            if !cols.iter().any(|other| other.attribute == c.attribute) {
                cols.push(c.clone());
            }
        }
        cols
    })
}
impl ColumnSpec {
    pub fn id(&self) -> String {
        format!("extension:{}", self.attribute)
    }
    pub fn enabled(&self, settings: &[String]) -> bool {
        let id = self.id();
        settings.contains(&id) || (self.visible && !settings.contains(&format!("!{id}")))
    }
}

pub fn properties(files: &[gio::File], append: impl Fn(String, Vec<(String, String)>) + 'static) {
    if !LOADING.get() && !MODULES.with_borrow(|m| m.iter().any(|p| p.features.has_properties)) {
        return;
    }
    let uris: Vec<_> = files.iter().map(|f| f.uri().to_string()).collect();
    glib::spawn_future_local(async move {
        for name in providers(|p| p.has_properties).await {
            if let Some(response) = ask(&name, Query::Properties, uris.clone()).await {
                for (title, rows) in response.properties {
                    append(title, rows);
                }
            }
        }
    });
}

#[derive(Clone)]
struct Selection {
    module: OsString,
    uris: Vec<String>,
    background: bool,
    group: gio::SimpleActionGroup,
    window: glib::WeakRef<gtk::Window>,
}
impl Selection {
    fn append(&self, menu: &gio::Menu, items: Vec<Item>) {
        for item in items {
            let row = gio::MenuItem::new(Some(&item.label), None);
            if !item.icon.is_empty() {
                row.set_icon(&gio::ThemedIcon::new(&item.icon));
            }
            if !item.children.is_empty() {
                let sub = gio::Menu::new();
                self.append(&sub, item.children);
                row.set_submenu(Some(&sub));
            } else {
                let id = format!("action{}", self.group.list_actions().len());
                let action = gio::SimpleAction::new(&id, None);
                action.set_enabled(item.enabled);
                let (name, uris, background, window) = (
                    self.module.clone(),
                    self.uris.clone(),
                    self.background,
                    self.window.clone(),
                );
                action.connect_activate(move |_, _| {
                    let (name, uris, window) = (name.clone(), uris.clone(), window.clone());
                    let query = Query::Menu {
                        background,
                        activate: Some(item.path.clone()),
                    };
                    glib::spawn_future_local(async move {
                        if ask(&name, query, uris).await.is_none()
                            && let Some(parent) = window.upgrade()
                        {
                            gtk::AlertDialog::builder()
                                .message("The extension could not perform this action.")
                                .build()
                                .show(Some(&parent));
                        }
                    });
                });
                self.group.add_action(&action);
                row.set_detailed_action(&format!("provider.{id}"));
            }
            menu.append_item(&row);
        }
    }
}

pub fn menu(
    pop: &gtk::PopoverMenu,
    menu: &gio::Menu,
    window: &gtk::Window,
    files: &[gio::File],
    dir: &gio::File,
) {
    if !LOADING.get() && !MODULES.with_borrow(|m| m.iter().any(|p| p.features.has_menu)) {
        return;
    }
    let background = files.is_empty();
    let uris: Vec<_> = if background {
        vec![dir.uri().to_string()]
    } else {
        files.iter().map(|f| f.uri().to_string()).collect()
    };
    let group = gio::SimpleActionGroup::new();
    pop.insert_action_group("provider", Some(&group));
    let (menu, pop, window) = (menu.clone(), pop.downgrade(), window.downgrade());
    glib::spawn_future_local(async move {
        let actions = gio::Menu::new();
        for module in providers(|p| p.has_menu).await {
            if pop.upgrade().is_none() {
                return;
            }
            let query = Query::Menu {
                background,
                activate: None,
            };
            if let Some(result) = ask(&module, query, uris.clone()).await
                && !result.items.is_empty()
                && pop.upgrade().is_some()
            {
                let first = actions.n_items() == 0;
                let selection = Selection {
                    module,
                    uris: uris.clone(),
                    background,
                    group: group.clone(),
                    window: window.clone(),
                };
                selection.append(&actions, result.items);
                if first {
                    menu.append_submenu(Some("Extensions"), &actions);
                }
            }
        }
    });
}
