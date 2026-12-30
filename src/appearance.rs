//! Shared by Files and the separately activated portal. Standalone installations
//! can use libadwaita without the A5OS theme or the GNOME accent key.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use std::{collections::HashMap, fs};

type Palette = HashMap<String, [String; 2]>;

thread_local! {
    static PALETTE: Palette = glib::system_data_dirs().iter().find_map(|dir| {
        let bytes = fs::read(dir.join("a5os/accents.json")).ok()?;
        serde_json::from_slice(&bytes).ok()
    }).unwrap_or_default();
    pub static PREFS: Option<gio::Settings> = gio::SettingsSchemaSource::default()
        .and_then(|source| source.lookup("org.gnome.desktop.interface", true))
        .filter(|schema| schema.has_key("accent-color"))
        .map(|schema| gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None));
}

pub fn colors(name: &str) -> Option<[String; 2]> {
    PALETTE.with(|palette| palette.get(name).cloned())
}

fn accent(name: &str, dark: bool) -> String {
    let Some([day, dusk]) = colors(name) else {
        return String::new();
    };
    let (color, ink) = if dark {
        (&dusk, "#17171f")
    } else {
        (&day, "white")
    };
    format!(
        "window {{ --accent-bg-color: {color}; --accent-color: {color};
        --accent-fg-color: {ink}; --a5os-tint: {dusk}; --file-ink: #17171f; }}"
    )
}

pub fn install(display: &gdk::Display, style: &adw::StyleManager) {
    PREFS.with(|prefs| {
        let Some(prefs) = prefs else { return };
        a5os_accent::folder_icons::install(display, prefs);
        let css = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let refresh = move |prefs: &gio::Settings, style: &adw::StyleManager| {
            if style.is_high_contrast() {
                css.load_from_string("");
            } else {
                css.load_from_string(&accent(&prefs.string("accent-color"), style.is_dark()));
            }
        };
        refresh(prefs, style);
        let update = refresh.clone();
        prefs.connect_changed(
            Some("accent-color"),
            glib::clone!(
                #[weak]
                style,
                move |prefs, _| update(prefs, &style)
            ),
        );
        let prefs = prefs.clone();
        let update = move |style: &adw::StyleManager| refresh(&prefs, style);
        style.connect_dark_notify(update.clone());
        style.connect_high_contrast_notify(update);
    });
}
