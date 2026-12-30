//! Cell bindings hold weak widget references. Dropping a directory model
//! also drops its pending requests and any cached provider data.
use super::{
    LOADING, MODULES, ask,
    protocol::{Metadata, Query},
    providers,
};
use gtk::{gio, glib, prelude::*};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{HashMap, VecDeque},
    rc::{Rc, Weak},
    time::Duration,
};

type Notify = Box<dyn FnOnce(&Metadata)>;

#[derive(Default)]
pub struct Info {
    data: OnceCell<Metadata>,
    queued: Cell<bool>,
    listeners: RefCell<Vec<Notify>>,
}

thread_local! {
    static QUEUE:RefCell<VecDeque<(String, Weak<Info>)>>=const{RefCell::new(VecDeque::new())};
    static ACTIVE:Cell<bool>=const{Cell::new(false)};
    static SORTERS:RefCell<Vec<glib::WeakRef<gtk::CustomSorter>>>=const{RefCell::new(Vec::new())};
}

pub fn watch(sorter: &gtk::CustomSorter) {
    SORTERS.with_borrow_mut(|s| {
        s.retain(|sort| sort.upgrade().is_some());
        s.push(sorter.downgrade());
    });
}

impl Info {
    pub fn enabled() -> bool {
        LOADING.get() || MODULES.with_borrow(|modules| modules.iter().any(|m| m.features.has_info))
    }
    fn enqueue(self: &Rc<Self>, file: &gio::File) {
        if !self.queued.replace(true) {
            QUEUE.with_borrow_mut(|q| q.push_back((file.uri().into(), Rc::downgrade(self))));
            if !ACTIVE.replace(true) {
                glib::spawn_future_local(drain());
            }
        }
    }
    fn bind(self: &Rc<Self>, file: &gio::File, callback: impl FnOnce(&Metadata) + 'static) {
        if let Some(data) = self.data.get() {
            callback(data);
        } else {
            self.listeners.borrow_mut().push(Box::new(callback));
            self.enqueue(file);
        }
    }
    pub fn attribute(self: &Rc<Self>, file: &gio::File, key: &str) -> Option<String> {
        let attr = key.strip_prefix("extension:")?;
        self.enqueue(file);
        self.data.get()?.attributes.get(attr).cloned()
    }
    pub fn label(self: &Rc<Self>, file: &gio::File, key: &str, label: &gtk::Label) {
        let Some(attr) = key.strip_prefix("extension:").map(str::to_owned) else {
            return;
        };
        let label = label.downgrade();
        self.bind(file, move |data| {
            if let Some(label) = label.upgrade()
                && let Some(value) = data.attributes.get(&attr)
            {
                label.set_label(value);
                label.set_tooltip_text(Some(value));
            }
        });
    }
    pub fn emblems(self: &Rc<Self>, file: &gio::File, overlay: &gtk::Overlay, size: i32) {
        let overlay = overlay.downgrade();
        self.bind(file, move |data| {
            let Some(overlay) = overlay.upgrade() else {
                return;
            };
            for (i, name) in data.emblems.iter().take(3).enumerate() {
                let badge = gtk::Image::from_icon_name(name);
                badge.set_pixel_size((size / 3).clamp(12, 24));
                badge.set_halign(if i == 2 {
                    gtk::Align::Start
                } else {
                    gtk::Align::End
                });
                badge.set_valign(if i == 0 {
                    gtk::Align::End
                } else {
                    gtk::Align::Start
                });
                overlay.add_overlay(&badge);
            }
        });
    }
}

async fn drain() {
    glib::timeout_future(Duration::from_millis(20)).await;
    let modules = providers(|p| p.has_info).await;
    loop {
        let batch = QUEUE.with_borrow_mut(|q| {
            let mut batch: HashMap<String, Vec<Rc<Info>>> = HashMap::new();
            while batch.len() < 64
                && let Some((uri, weak)) = q.pop_front()
            {
                if let Some(info) = weak.upgrade() {
                    batch.entry(uri).or_default().push(info);
                }
            }
            batch
        });
        if batch.is_empty() {
            break;
        }
        let mut results: HashMap<String, Metadata> = HashMap::new();
        for module in &modules {
            if let Some(response) =
                ask(module, Query::Metadata, batch.keys().cloned().collect()).await
            {
                for (uri, metadata) in response.metadata {
                    let data = results.entry(uri).or_default();
                    data.attributes.extend(metadata.attributes);
                    data.emblems.extend(metadata.emblems);
                }
            }
        }
        for (uri, infos) in batch {
            let value = results.remove(&uri).unwrap_or_default();
            for info in infos {
                let _ = info.data.set(value.clone());
                for listener in info.listeners.take() {
                    listener(&value);
                }
            }
        }
        let sorters =
            SORTERS.with_borrow(|s| s.iter().filter_map(|s| s.upgrade()).collect::<Vec<_>>());
        for sorter in sorters {
            sorter.changed(gtk::SorterChange::Different);
        }
    }
    ACTIVE.set(false);
}
