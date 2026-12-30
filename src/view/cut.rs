//! Show the pending move in every bound file cell. Only the producer supplies
//! URIs here. Never request data from clipboard owners while browsing.
use gtk::{gdk, gio, glib, prelude::*};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};

#[derive(Default)]
struct Cut {
    files: HashSet<glib::GString>,
    cells: HashMap<*mut gtk::ffi::GtkWidget, (glib::WeakRef<gtk::Widget>, glib::GString)>,
    watch: Option<(gdk::Clipboard, glib::SignalHandlerId)>,
}

thread_local! {
    static CUT: RefCell<Cut> = RefCell::default();
}

fn opacity(cut: bool) -> f64 {
    if cut { 0.48 } else { 1.0 }
}

pub(super) fn bind(row: &gtk::Widget, file: &gio::File) {
    let uri = file.uri();
    let cut = CUT.with_borrow_mut(|state| {
        let cut = state.files.contains(&uri);
        state.cells.insert(row.as_ptr(), (row.downgrade(), uri));
        cut
    });
    row.set_opacity(opacity(cut));
}

pub(super) fn unbind(row: &gtk::Widget) {
    CUT.with_borrow_mut(|state| {
        state.cells.remove(&row.as_ptr());
    });
}

fn update(files: HashSet<glib::GString>, watch: Option<(gdk::Clipboard, glib::SignalHandlerId)>) {
    let changes = CUT.with_borrow_mut(|state| {
        if let Some((clipboard, id)) = state.watch.take() {
            clipboard.disconnect(id);
        }
        state.watch = watch;
        let old = std::mem::replace(&mut state.files, files);
        state
            .cells
            .values()
            .filter_map(|(row, uri)| {
                let cut = state.files.contains(uri);
                if cut == old.contains(uri) {
                    return None;
                }
                Some((row.upgrade()?, opacity(cut)))
            })
            .collect::<Vec<_>>()
    });
    for (row, value) in changes {
        row.set_opacity(value);
    }
}

pub(crate) fn mark_cut(
    clipboard: &gdk::Clipboard,
    provider: &gdk::ContentProvider,
    files: &[gio::File],
) {
    if !clipboard.is_local()
        || clipboard.content().as_ref() != Some(provider)
        || !provider
            .formats()
            .contain_mime_type("x-special/gnome-copied-files")
    {
        return;
    }
    let owner = provider.downgrade();
    let watch = clipboard.connect_changed(move |cb| {
        if !cb.is_local() || cb.content().is_none_or(|current| owner != current) {
            update(HashSet::new(), None);
        }
    });
    update(
        files.iter().map(|f| f.uri()).collect(),
        Some((clipboard.clone(), watch)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ops::Ops, view::View};
    use std::{
        fs,
        time::{Duration, Instant},
    };

    fn wait_for(condition: impl Fn() -> bool) {
        let start = Instant::now();
        let context = glib::MainContext::default();
        while !condition() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timed out waiting for GTK"
            );
            context.iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn cells(widget: &gtk::Widget, position: u32) -> Vec<f64> {
        let mut values = Vec::new();
        if widget.widget_name() == format!("harbor-cell-{position}") {
            values.push(widget.opacity());
        }
        let mut current = widget.first_child();
        while let Some(child) = current {
            values.extend(cells(&child, position));
            current = child.next_sibling();
        }
        values
    }

    #[test]
    #[ignore = "requires an isolated display and clipboard via tests/cut.sh"]
    fn clipboard_move_updates_live_and_rebound_cells() {
        assert_eq!(std::env::var("HARBOR_CUT_FIXTURE").as_deref(), Ok("1"));
        adw::init().unwrap();
        let base = tempfile::tempdir().unwrap();
        let dir = gio::File::for_path(base.path());
        let target = dir.child("dest");
        fs::create_dir(target.path().unwrap()).unwrap();
        let file = dir.child("a.txt");
        let other = dir.child("b.txt");
        for item in [&file, &other] {
            fs::write(item.path().unwrap(), "example").unwrap();
        }
        let open = |list| {
            let view = View::new();
            view.set_layout(list, 80, "name", false, true);
            view.load_files(
                &gio::File::for_uri("starred:///"),
                vec![file.clone(), other.clone()],
                "",
                false,
            );
            let window = gtk::Window::builder()
                .child(&view.widget())
                .default_width(620)
                .default_height(420)
                .build();
            window.present();
            (view, window)
        };
        let (grid, window) = open(false);
        let (list, second) = open(true);
        let check = |view: &View, dim: bool| {
            wait_for(|| {
                let first = cells(&view.widget(), 0);
                let next = cells(&view.widget(), 1);
                !first.is_empty()
                    && !next.is_empty()
                    && first.iter().all(|v| (*v < 0.6) == dim)
                    && next.iter().all(|v| *v == 1.)
            });
        };
        check(&grid, false);
        check(&list, false);
        let ops = Ops::new(&window, crate::state::test_config(), |_| {});
        ops.run("cut", vec![file.clone()], dir.clone());
        check(&grid, true);
        check(&list, true);
        grid.set_layout(true, 64, "name", false, true);
        check(&grid, true);
        list.set_layout(false, 80, "name", false, true);
        check(&list, true);
        second.clipboard().set_text("replacement");
        check(&list, false);
        check(&grid, false);
        ops.run("cut", vec![file.clone()], dir.clone());
        check(&grid, true);
        Ops::new(&second, crate::state::test_config(), |_| {}).run("paste", vec![], target.clone());
        wait_for(|| target.child("a.txt").path().unwrap().exists());
        check(&grid, false);
        check(&list, false);
        assert!(!file.path().unwrap().exists());
        window.close();
        second.close();
    }
}
