use super::*;

fn wait_for(condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(3), "GTK timed out");
        glib::MainContext::default().iteration(false);
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "requires HARBOR_VIEW_FIXTURE=1 in a private GTK session"]
fn navigation_keeps_focus_and_honors_reduced_motion() {
    assert_eq!(std::env::var("HARBOR_VIEW_FIXTURE").as_deref(), Ok("1"));
    adw::init().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("test.txt"), "test").unwrap();
    let folder = gio::File::for_path(tmp.path());
    let view = View::new();
    view.set_layout(false, 80, "name", false, true);
    let settings = view.0.root.settings();
    settings.set_gtk_enable_animations(true);
    let window = gtk::Window::builder()
        .child(&view.widget())
        .default_width(620)
        .default_height(420)
        .build();
    window.present();
    wait_for(|| view.widget().is_mapped());
    assert_eq!(view.widget().opacity(), 1.);
    let animating = || view.0.entrance.state() == adw::AnimationState::Playing;
    let load = || {
        view.load(&folder, "", false, false, false);
        wait_for(|| !view.0.spinner.is_spinning());
    };
    load();
    assert!(animating());
    wait_for(|| view.widget().opacity() < 1.);
    wait_for(|| !animating());
    assert_eq!(view.widget().opacity(), 1.);
    load();
    assert!(!animating(), "same folder reload must stay steady");
    let file = view.focus_first().unwrap();
    let check_focus = || {
        let focused = gtk::prelude::GtkWindowExt::focus(&window).unwrap();
        assert!(focused.is_ancestor(&view.widget()));
        assert_eq!(view.selected(), vec![file.clone()]);
    };
    check_focus();
    let order = view.0.sorted.sorter().unwrap();
    view.set_layout(true, 80, "name", false, true);
    assert!(animating());
    check_focus();
    wait_for(|| !animating());
    view.set_layout(true, 96, "name", false, true);
    assert!(!animating(), "zoom must not animate");
    assert_eq!(view.0.sorted.sorter().unwrap(), order);
    settings.set_gtk_enable_animations(false);
    view.set_layout(false, 80, "name", false, true);
    assert!(!animating());
    assert_eq!(view.widget().opacity(), 1.);
    check_focus();
    let second = tempfile::tempdir().unwrap();
    view.load(&gio::File::for_path(second.path()), "", false, false, false);
    wait_for(|| !view.0.spinner.is_spinning());
    assert!(!animating());
    assert_eq!(view.widget().opacity(), 1.);

    // The same status page serves an empty folder, a failed search, Trash
    // and real errors. No image or hint should leak into the next state.
    let status = &view.0.status;
    assert_eq!(status.title(), "This Folder Is Empty");
    let empty = status.paintable().unwrap();
    view.load(&folder, "absent", false, false, false);
    wait_for(|| !view.0.spinner.is_spinning());
    assert_eq!(status.title(), "No Results");
    let search = status.paintable().unwrap();
    assert_ne!(empty, search);
    assert!(status.description().is_some());
    view.start(Some(gio::File::for_uri("trash:///")), false);
    view.finish(None, false);
    assert_eq!(status.title(), "Trash Is Empty");
    let trash = status.paintable().unwrap();
    assert_ne!(trash, empty);
    assert_ne!(trash, search);
    assert!(status.description().is_none_or(|s| s.is_empty()));
    view.load(&folder.child("missing"), "", false, false, false);
    wait_for(|| !view.0.spinner.is_spinning());
    assert_eq!(status.title(), "Cannot Open Folder");
    assert!(status.paintable().is_none());
    assert_eq!(status.icon_name().as_deref(), Some("dialog-error-symbolic"));

    // A folder can share an archive suffix. Keep the row types in display
    // order even when a pending search is superseded by navigation.
    std::fs::create_dir(tmp.path().join("folder.zip")).unwrap();
    std::fs::write(tmp.path().join("other.zip"), "").unwrap();
    view.load(&folder, "other", false, false, false);
    load();
    assert!(!status.is_visible());
    view.select_all();
    let rows = view
        .selected_rows()
        .map(|(f, folder)| (f.basename().unwrap(), folder))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        vec![
            ("folder.zip".into(), true),
            ("other.zip".into(), false),
            ("test.txt".into(), false),
        ]
    );
    // The preview may still show a different file from the first selection.
    assert!(view.select_adjacent(&file, true).is_none());
    let other = view.select_adjacent(&file, false).unwrap();
    assert!(other.equal(&folder.child("other.zip")));
    view.set_layout(false, 80, "name", true, true);
    assert!(view.select_adjacent(&other, false).unwrap().equal(&file));
    view.set_date_filter("folder", None, "modified");
    assert_eq!(view.0.selection.n_items(), 1);
    view.clear_filter();
    assert!(view.0.filtered.filter().is_none());
    assert_eq!(view.0.selection.n_items(), 3);

    // Keep an early selection as later batches move it in the sorted list.
    for i in 0..FIRST_BATCH * 2 {
        std::fs::write(tmp.path().join(format!("extra-{i}.txt")), "plain").unwrap();
    }
    view.load(&folder, "", false, false, false);
    wait_for(|| view.0.selection.n_items() != 0);
    assert!(view.is_loading());
    let early = view.focus_first().unwrap();
    // Monitor bursts shouldn't cancel a scan or follow us to another folder.
    view.queue_refresh();
    view.queue_refresh();
    assert!(view.0.refresh.borrow().is_none());
    wait_for(|| !view.is_loading());
    assert_eq!(view.selected(), vec![early]);
    assert_eq!(view.0.selection.n_items(), 3 + 2 * FIRST_BATCH as u32);
    let rows = (0..view.0.selection.n_items())
        .map(|pos| view.0.selection.item(pos).and_downcast().unwrap())
        .collect::<Vec<_>>();
    assert!(view.0.refresh.borrow().is_some());
    view.load(&gio::File::for_path(second.path()), "", false, false, false);
    assert!(view.0.refresh.borrow().is_none());
    wait_for(|| !view.is_loading());
    assert_eq!(view.0.selection.n_items(), 0);

    // Replay the sorted rows in reverse batches so each insertion pushes
    // the previous first item well below the viewport.
    view.set_layout(true, 80, "name", true, true);
    view.start(None, false);
    let scroll = view.0.scroll.vadjustment();
    view.append_entries(&rows[80..]);
    wait_for(|| scroll.upper() > scroll.page_size() * 2.);
    let previous = scroll.upper();
    view.append_entries(&rows[40..80]);
    wait_for(|| scroll.upper() > previous);
    assert_eq!(scroll.value(), 0.);
    scroll.set_value(scroll.page_size());
    let previous = scroll.upper();
    view.append_entries(&rows[..40]);
    wait_for(|| scroll.upper() > previous);
    assert!(scroll.value() > 0.);
    view.finish(None, false);
    window.destroy();
}

#[test]
#[ignore = "requires a private GVfs session via tests/cut.sh"]
fn network_discovery_does_not_block_navigation() {
    assert_eq!(std::env::var("HARBOR_VIEW_FIXTURE").as_deref(), Ok("1"));
    let mounts = std::path::PathBuf::from(std::env::var_os("GVFS_MOUNTABLE_DIR").unwrap());
    adw::init().unwrap();
    let view = View::new();
    let network = gio::File::for_uri("network:///");
    view.load(&network, "", false, false, false);
    wait_for(|| mounts.join("started").exists());
    assert!(view.is_loading());

    // The backend is waiting for us. A synchronous mount here would deadlock.
    let local = tempfile::tempdir().unwrap();
    std::fs::write(local.path().join("local.txt"), "test").unwrap();
    view.load(&gio::File::for_path(local.path()), "", false, false, false);
    wait_for(|| !view.is_loading());
    assert_eq!(view.0.selection.n_items(), 1);

    view.load(&network, "", false, false, false);
    std::fs::write(mounts.join("resume"), "").unwrap();
    wait_for(|| !view.is_loading());
    assert_eq!(view.0.status.title(), "No Locations Found");
    assert!(view.0.monitor.borrow().is_some());
}

#[test]
#[ignore = "requires HARBOR_VIEW_FIXTURE=1 in a private GTK session"]
fn large_collection() {
    assert_eq!(std::env::var("HARBOR_VIEW_FIXTURE").as_deref(), Ok("1"));
    adw::init().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let folder = gio::File::for_path(tmp.path());
    for i in 0..8000 {
        std::fs::write(
            tmp.path().join(format!("bundle-{i:04}.zip")),
            b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
        )
        .unwrap();
    }
    let view = View::new();
    view.set_layout(true, 80, "name", false, true);
    let load = |query: &str| {
        let start = Instant::now();
        view.load(&folder, query, false, false, false);
        let mut first = None;
        while view.is_loading() {
            glib::MainContext::default().iteration(true);
            if first.is_none() && view.0.selection.n_items() > 0 {
                first = Some((start.elapsed(), view.0.selection.n_items()));
            }
        }
        (first.unwrap(), start.elapsed())
    };
    for _ in 0..5 {
        let ((first, rows), listing) = load("");
        assert_eq!(rows, FIRST_BATCH as u32);
        assert_eq!(view.0.selection.n_items(), 8000);
        view.0.selection.select_range(7500, 500, true);
        let start = Instant::now();
        let (sel, folders): (Vec<_>, Vec<_>) = view.selected_rows().unzip();
        assert!(
            !folders.contains(&true)
                && sel
                    .iter()
                    .all(|f| crate::ops::can_extract(&crate::state::name(f)))
        );
        let archives = start.elapsed();
        assert_eq!(sel.len(), 500);
        view.select(&sel[..1]);
        let start = Instant::now();
        let next = view.select_adjacent(&sel[0], true).unwrap();
        let preview = start.elapsed();
        assert!(next.equal(&sel[1]));
        assert_eq!(view.selected(), vec![next]);
        let order = view.0.sorted.sorter().unwrap();
        let start = Instant::now();
        view.clear_filter();
        view.set_layout(true, 80, "name", false, true);
        let reapply = start.elapsed();
        assert_eq!(view.0.sorted.sorter().unwrap(), order);
        assert!(view.0.filtered.filter().is_none());
        assert_eq!(view.selection_count(), 1);
        let (_, search) = load("bundle-7999");
        assert_eq!(view.0.selection.n_items(), 1);
        eprintln!(
            "{first:?} first {rows} rows, {listing:?} listing, {reapply:?} reapply, \
             {archives:?} archives, {preview:?} preview, {search:?} search"
        );
    }
}
