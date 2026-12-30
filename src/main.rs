mod appearance;
mod desktop;
mod details;
mod extensions;
mod extras;
mod file_info;
mod index;
mod ops;
mod ownership;
mod places;
mod portal;
mod rename;
mod renderer;
mod state;
mod view;
mod window;

use adw::prelude::*;
use gtk::{gio, glib};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};
use window::Browser;

fn main() -> glib::ExitCode {
    glib::set_application_name("Files");
    // A separate D-Bus service process, with no browser actions or extensions.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--portal")
    {
        return match portal::run() {
            Ok(()) => glib::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Harbor file chooser: {error}");
                glib::ExitCode::FAILURE
            }
        };
    }
    let app = adw::Application::builder()
        .application_id("io.github.andershfranzen.Harbor")
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE | gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    for (name, key, description) in [
        ("version", b'V', "Print the installed version"),
        ("new-window", b'w', "Open locations in a new window"),
        (
            "select",
            b's',
            "Show items selected in their parent folders",
        ),
        (
            "no-default-window",
            0,
            "Start the file manager service without opening a folder",
        ),
        ("quit", b'q', "Close all Files windows"),
        (
            "file-manager",
            0,
            "Offer org.freedesktop.FileManager1 if the name is free",
        ),
    ] {
        app.add_main_option(
            name,
            key.into(),
            glib::OptionFlags::NONE,
            glib::OptionArg::None,
            description,
            None,
        );
    }
    app.connect_handle_local_options(|_, options| {
        if options.contains("version") {
            println!("Files {}", env!("CARGO_PKG_VERSION"));
            return ControlFlow::Break(glib::ExitCode::SUCCESS);
        }
        ControlFlow::Continue(())
    });
    let config: state::Config = Rc::new(std::cell::LazyCell::new(|| {
        RefCell::new(state::Settings::load())
    }));
    // Export objects before GApplication acquires its bus name. An activation
    // request can otherwise reach the connection during GTK startup.
    let _bus = desktop::register(&app, config.clone())
        .map_err(|e| eprintln!("Desktop integration unavailable: {e}"));
    app.connect_startup(|app| {
        Browser::install_accelerators(app);
        extensions::discover();
        install_style();
    });
    let settings = config.clone();
    app.connect_activate(move |app| {
        Browser::present(app, settings.clone(), &[state::home()]);
    });
    let settings = config.clone();
    app.connect_open(move |app, files, _| {
        Browser::external(app, settings.clone(), files, false);
    });
    let owner = RefCell::new(None);
    app.connect_command_line(move |app, line| {
        let opts = line.options_dict();
        if opts.contains("quit") {
            if let Some(id) = owner.take() {
                gio::bus_unown_name(id);
            }
            for w in app.windows() {
                w.close();
            }
            app.set_inactivity_timeout(0);
            drop(app.hold());
            return glib::ExitCode::SUCCESS;
        }
        if opts.contains("no-default-window") && app.windows().is_empty() {
            app.set_inactivity_timeout(15000);
            drop(app.hold());
        }
        if opts.contains("file-manager")
            && owner.borrow().is_none()
            && app.dbus_connection().is_some()
        {
            // Keep FileManager1 between windows until --quit or loss of the name.
            let service = RefCell::new(opts.contains("no-default-window").then(|| app.hold()));
            // The session bus is shared with GApplication. On disconnect GIO
            // passes a null connection, which only bus_own_name can represent.
            let weak = app.downgrade();
            owner.replace(Some(gio::bus_own_name(
                gio::BusType::Session,
                "org.freedesktop.FileManager1",
                gio::BusNameOwnerFlags::DO_NOT_QUEUE,
                |_, _| {},
                |_, _| {},
                move |connection, _| {
                    if connection.is_some() {
                        eprintln!("Another file manager owns the desktop interface.");
                    } else if let Some(app) = weak.upgrade() {
                        // No more activation requests can arrive on this bus.
                        app.set_inactivity_timeout(0);
                    }
                    service.take();
                },
            )));
        }
        let files: Vec<_> = line
            .arguments()
            .iter()
            .skip(1)
            .map(|p| line.create_file_for_arg(p))
            .collect();
        if files.is_empty() {
            if opts.contains("new-window") {
                Browser::show(app, config.clone(), &[state::home()]);
            } else if !opts.contains("no-default-window") {
                app.activate()
            }
        } else if opts.contains("select") {
            Browser::reveal(app, config.clone(), &files);
        } else {
            Browser::external(app, config.clone(), &files, opts.contains("new-window"));
        }
        glib::ExitCode::SUCCESS
    });
    app.run()
}

fn install_style() {
    let css = gtk::CssProvider::new();
    let display = gtk::gdk::Display::default().unwrap();
    gtk::style_context_add_provider_for_display(
        &display,
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let style = adw::StyleManager::for_display(&display);
    appearance::install(&display, &style);
    // The standalone file manager also runs without an A5OS installation.
    let chrome = glib::system_data_dirs()
        .iter()
        .find_map(|dir| std::fs::read_to_string(dir.join("themes/A5OS/gtk-4.0/windows.css")).ok())
        .unwrap_or_default();
    let light = [
        chrome.as_str(),
        include_str!("style.css"),
        include_str!("horizon.css"),
    ]
    .join("\n");
    let dark = format!("{light}\n{}", include_str!("dark.css"));
    let refresh = move |style: &adw::StyleManager| {
        css.load_from_string(match (style.is_high_contrast(), style.is_dark()) {
            (true, _) => include_str!("style.css"),
            (false, true) => &dark,
            (false, false) => &light,
        });
    };
    refresh(&style);
    style.connect_dark_notify(refresh.clone());
    style.connect_high_contrast_notify(refresh);
}
