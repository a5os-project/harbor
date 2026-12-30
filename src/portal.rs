//! Private FileChooser backend. xdg-desktop-portal owns client identity,
//! document exports and access rights. Harbor only returns local file URIs.
mod chooser;
mod options;
mod parent;

use adw::prelude::*;
use gtk::{gio, glib};
use std::rc::Rc;

const BACKEND: &str = "org.freedesktop.impl.portal.desktop.harbor";
const BROKER: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const INTERFACE: &str = "org.freedesktop.impl.portal.FileChooser";
const REQUEST: &str = "org.freedesktop.impl.portal.Request";
const API: &str = r#"<node>
<interface name="org.freedesktop.impl.portal.FileChooser">
<method name="OpenFile">
<arg type="o"/><arg type="s"/><arg type="s"/><arg type="s"/><arg type="a{sv}"/>
<arg type="u" direction="out"/><arg type="a{sv}" direction="out"/>
</method>
<method name="SaveFile">
<arg type="o"/><arg type="s"/><arg type="s"/><arg type="s"/><arg type="a{sv}"/>
<arg type="u" direction="out"/><arg type="a{sv}" direction="out"/>
</method>
<method name="SaveFiles">
<arg type="o"/><arg type="s"/><arg type="s"/><arg type="s"/><arg type="a{sv}"/>
<arg type="u" direction="out"/><arg type="a{sv}" direction="out"/>
</method>
</interface>
<interface name="org.freedesktop.impl.portal.Request"><method name="Close"/></interface>
</node>"#;

pub fn run() -> anyhow::Result<()> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    let broker = gio::DBusProxy::new_sync(
        &bus,
        gio::DBusProxyFlags::DO_NOT_AUTO_START
            | gio::DBusProxyFlags::DO_NOT_LOAD_PROPERTIES
            | gio::DBusProxyFlags::DO_NOT_CONNECT_SIGNALS,
        None,
        Some(BROKER),
        PATH,
        "org.freedesktop.portal.FileChooser",
        gio::Cancellable::NONE,
    )?;
    let node = gio::DBusNodeInfo::for_xml(API)?;
    let request = node.lookup_interface(REQUEST).unwrap();
    bus.register_object(PATH, &node.lookup_interface(INTERFACE).unwrap())
        .method_call(move |bus, sender, _, _, method, args, reply| {
            let Some(owner) = broker.name_owner().filter(|s| Some(s.as_str()) == sender) else {
                denied(reply);
                return;
            };
            let handle = args.child_value(0);
            let options = glib::VariantDict::new(Some(&args.child_value(4)));
            let Ok(options) = options::Options::parse(method, &options) else {
                respond(reply, 2, Default::default());
                return;
            };
            // libadwaita reads the Settings portal on startup. Initializing here
            // avoids circular activation while the broker is loading backends.
            if !gtk::is_initialized() {
                if adw::init().is_err() {
                    respond(reply, 2, Default::default());
                    return;
                }
                crate::install_style();
            }
            let dialog = chooser::Chooser::new(options, &args.child_get::<String>(3));
            // The request export owns the dialog until exactly one exit path
            // unregisters it. Widget callbacks only keep weak references.
            let active = dialog.clone();
            let export = bus
                .register_object(handle.str().unwrap(), &request)
                .method_call(move |_, sender, _, _, _, _, close| {
                    if sender != Some(owner.as_str()) {
                        denied(close);
                        return;
                    }
                    close.return_value(None);
                    active.cancel();
                })
                .build();
            let Ok(id) = export else {
                respond(reply, 2, Default::default());
                dialog.cancel();
                return;
            };
            let weak = Rc::downgrade(&dialog);
            let signal = broker.connect_notify_local(Some("g-name-owner"), move |_, _| {
                if let Some(dialog) = weak.upgrade() {
                    dialog.cancel();
                }
            });
            let broker = broker.clone();
            dialog.present(
                &args.child_get::<String>(2),
                Box::new(move |result| {
                    broker.disconnect(signal);
                    let _ = bus.unregister_object(id);
                    match result {
                        Some(results) => respond(reply, 0, results),
                        None => respond(reply, 1, Default::default()),
                    }
                }),
            );
        })
        .build()?;
    let main = glib::MainLoop::new(None, false);
    let loop_ = main.clone();
    gio::bus_own_name(
        gio::BusType::Session,
        BACKEND,
        gio::BusNameOwnerFlags::DO_NOT_QUEUE,
        |_, _| {},
        |_, _| {},
        move |_, _| loop_.quit(),
    );
    main.run();
    Ok(())
}

type Results = std::collections::HashMap<String, glib::Variant>;
type Completion = Box<dyn FnOnce(Option<Results>)>;

fn denied(reply: gio::DBusMethodInvocation) {
    reply.return_dbus_error(
        "org.freedesktop.DBus.Error.AccessDenied",
        "Only the desktop portal can issue this request",
    );
}

fn respond(reply: gio::DBusMethodInvocation, code: u32, results: Results) {
    reply.return_value(Some(&(code, results).to_variant()));
}
