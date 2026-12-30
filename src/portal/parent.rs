//! Foreign parents aren't GTK windows in this process. Use the native GDK
//! backend only after checking the display and realizing the child surface.
use adw::prelude::*;
use gtk::{gdk, glib::translate::*};
use std::ffi::{c_char, c_int, c_ulong, c_void};

unsafe extern "C" {
    fn gdk_wayland_toplevel_set_transient_for_exported(
        child: *mut gdk::ffi::GdkToplevel,
        handle: *const c_char,
    ) -> c_int;
    fn gdk_x11_display_get_xdisplay(display: *mut gdk::ffi::GdkDisplay) -> *mut c_void;
    fn gdk_x11_surface_get_xid(surface: *mut gdk::ffi::GdkSurface) -> c_ulong;
}
#[link(name = "X11")]
unsafe extern "C" {
    fn XSetTransientForHint(display: *mut c_void, child: c_ulong, parent: c_ulong) -> c_int;
}

pub(super) fn attach(window: &adw::Window, parent: &str) {
    let Some((kind, handle)) = parent.split_once(':').filter(|(_, h)| !h.is_empty()) else {
        return;
    };
    gtk::prelude::WidgetExt::realize(window);
    let Some(surface) = window.surface() else {
        return;
    };
    let display = surface.display();
    match (display.type_().name(), kind) {
        ("GdkWaylandDisplay", "wayland") => {
            if let Some(top) = surface.downcast_ref::<gdk::Toplevel>() {
                // Both arguments live through the call. GDK imports the handle.
                unsafe {
                    gdk_wayland_toplevel_set_transient_for_exported(
                        top.to_glib_none().0,
                        handle.to_glib_none().0,
                    );
                }
            }
        }
        ("GdkX11Display", "x11") => {
            if let Ok(id) = u32::from_str_radix(handle.trim_start_matches("0x"), 16)
                && id != 0
            {
                // The hint writes a property on our own X11 surface.
                unsafe {
                    XSetTransientForHint(
                        gdk_x11_display_get_xdisplay(display.to_glib_none().0),
                        gdk_x11_surface_get_xid(surface.to_glib_none().0),
                        id.into(),
                    );
                }
            }
        }
        _ => {}
    }
}
