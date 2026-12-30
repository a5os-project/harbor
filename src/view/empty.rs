//! Reuse each illustration while typing a query, even when each keystroke
//! produces another empty result. Only keep textures for the current accent.
use crate::appearance;
use gtk::{gdk, gdk_pixbuf, gio, prelude::*};
use std::cell::RefCell;

#[derive(Clone, Copy)]
enum Art {
    Folder,
    Trash,
    Search,
}

impl Art {
    fn render(self, name: &str) -> Option<gdk::Paintable> {
        let svg = match self {
            Self::Folder => include_str!("../../data/empty-folder.svg"),
            Self::Trash => include_str!("../../data/empty-trash.svg"),
            Self::Search => include_str!("../../data/no-results.svg"),
        };
        let svg = match appearance::colors(name) {
            Some([day, dusk]) if name != "orange" => svg
                .replace("#cd5536", &day)
                .replace("#a0452a", &day)
                .replace("#ffa36c", &dusk)
                .replace("#ff9566", &dusk),
            _ => svg.to_owned(),
        };
        gdk_pixbuf::Pixbuf::from_read(std::io::Cursor::new(svg))
            .ok()
            .map(|pixbuf| gdk::Texture::for_pixbuf(&pixbuf).upcast())
    }

    fn image(self, name: &str) -> Option<gdk::Paintable> {
        #[derive(Default)]
        struct Cache {
            name: String,
            images: [Option<gdk::Paintable>; 3],
        }
        thread_local! {
            static CACHE: RefCell<Cache> = RefCell::default();
        }
        CACHE.with_borrow_mut(|cache| {
            if cache.name != name {
                cache.name = name.to_owned();
                cache.images = Default::default();
            }
            let image = &mut cache.images[self as usize];
            if image.is_none() {
                *image = self.render(name);
            }
            image.clone()
        })
    }
}

pub(super) fn show(status: &adw::StatusPage, folder: Option<&gio::File>, search: bool) {
    let (art, title) = match folder {
        _ if search => (Art::Search, "No Results"),
        Some(dir) if dir.equal(&gio::File::for_uri("trash:///")) => (Art::Trash, "Trash Is Empty"),
        Some(dir) if dir.has_uri_scheme("recent") => (Art::Folder, "No Recent Files"),
        Some(dir) if dir.has_uri_scheme("network") => (Art::Folder, "No Locations Found"),
        Some(dir) if dir.has_uri_scheme("starred") => (Art::Folder, "No Favorites"),
        Some(dir) if dir.has_uri_scheme("harbor-tag") => (Art::Folder, "No Tagged Files"),
        _ => (Art::Folder, "This Folder Is Empty"),
    };
    appearance::PREFS.with(|prefs| {
        if let Some(prefs) = prefs {
            prefs
                .bind("accent-color", status, "paintable")
                .get_only()
                .mapping(move |value, _| Some(art.image(value.str()?).to_value()))
                .build();
        } else {
            status.set_paintable(art.image("orange").as_ref());
        }
    });
    status.set_title(title);
    status.set_description(search.then_some("Try another name or change the filters."));
}
