//! Selection preview in the main window. The active tab owns the selection,
//! the window owns a single cancellable renderer and its navigation controls.
use super::{PreviewSize, metadata, preview_content, summary_icon};
use crate::view::View;
use adw::prelude::*;
use gtk::{gio, glib, pango};
use std::{cell::RefCell, collections::HashSet, time::Duration};

type PreviewKey = (glib::GString, u64, Option<u64>);

pub struct Inspector {
    pub split: adw::OverlaySplitView,
    body: adw::Bin,
    pages: gtk::Stack,
    properties: adw::Bin,
    inspected: RefCell<Option<Inspection>>,
    previous: gtk::Button,
    next: gtk::Button,
    position: gtk::Label,
    key: RefCell<Option<PreviewKey>>,
    task: super::RenderTask,
}

struct Inspection {
    view: glib::WeakRef<gtk::Widget>,
    dir: gio::File,
    selection: HashSet<glib::GString>,
    targets: HashSet<glib::GString>,
    cancel: gio::Cancellable,
}

impl Drop for Inspection {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn control(icon: &str, tip: &str, action: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tip)
        .action_name(format!("win.{action}"))
        .focus_on_click(false)
        .css_classes(["flat", "circular"])
        .build()
}

impl Inspector {
    pub fn new(tabs: &impl IsA<gtk::Widget>) -> Self {
        let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 0);
        sidebar.add_css_class("harbor-inspector");
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        top.add_css_class("inspector-header");
        let previous = control("go-previous-symbolic", "Previous item", "preview-previous");
        let next = control("go-next-symbolic", "Next item", "preview-next");
        let position = gtk::Label::builder()
            .hexpand(true)
            .css_classes(["dim-label", "caption", "numeric"])
            .build();
        top.append(&previous);
        top.append(&next);
        top.append(&position);
        top.append(&control(
            "view-fullscreen-symbolic",
            "Larger preview (Space)",
            "preview",
        ));
        top.append(&control(
            "window-close-symbolic",
            "Hide Preview Pane (F8)",
            "preview-pane",
        ));
        sidebar.append(&top);
        let body = adw::Bin::new();
        body.set_vexpand(true);
        sidebar.append(&body);
        let pages = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::SlideLeftRight)
            .transition_duration(185)
            .hhomogeneous(false)
            .vhomogeneous(false)
            .css_classes(["harbor-inspector"])
            .build();
        pages.add_named(&sidebar, Some("preview"));
        let details = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bar.add_css_class("inspector-header");
        bar.append(
            &gtk::Label::builder()
                .label("Properties")
                .margin_start(8)
                .hexpand(true)
                .xalign(0.)
                .css_classes(["heading"])
                .build(),
        );
        bar.append(&control(
            "window-close-symbolic",
            "Close Properties (Esc)",
            "close-properties",
        ));
        details.append(&bar);
        let properties = adw::Bin::new();
        properties.set_vexpand(true);
        details.append(&properties);
        pages.add_named(&details, Some("properties"));
        let hidden = properties.downgrade();
        let preview = body.downgrade();
        pages.connect_transition_running_notify(move |stack| {
            if stack.is_transition_running() {
                return;
            }
            let outgoing = if stack.visible_child_name().as_deref() == Some("preview") {
                &hidden
            } else {
                &preview
            };
            if let Some(bin) = outgoing.upgrade() {
                bin.set_child(None::<&gtk::Widget>);
            }
        });
        let split = adw::OverlaySplitView::builder()
            .sidebar(&pages)
            .content(tabs)
            .sidebar_position(gtk::PackType::End)
            .show_sidebar(false)
            .enable_show_gesture(false)
            .pin_sidebar(true)
            .min_sidebar_width(288.)
            .max_sidebar_width(460.)
            .sidebar_width_fraction(0.41)
            .build();
        Self {
            split,
            body,
            pages,
            properties,
            inspected: RefCell::default(),
            previous,
            next,
            position,
            key: RefCell::default(),
            task: super::RenderTask::default(),
        }
    }

    pub fn show_properties(
        &self,
        parent: &gtk::Window,
        view: &View,
        dir: gio::File,
        files: Vec<gio::File>,
    ) {
        if files.is_empty() {
            return;
        }
        self.task.cancel();
        self.key.take();
        let cancel = gio::Cancellable::new();
        self.inspected.replace(Some(Inspection {
            view: view.widget().downgrade(),
            dir,
            selection: view.selected().iter().map(|f| f.uri()).collect(),
            targets: files.iter().map(|f| f.uri()).collect(),
            cancel: cancel.clone(),
        }));
        self.properties
            .set_child(Some(&super::properties_pane(parent, files, cancel)));
        self.pages.set_visible_child_name("properties");
        if !self.pages.is_transition_running() {
            self.body.set_child(None::<&gtk::Widget>);
        }
        self.split.set_show_sidebar(true);
    }

    pub fn close_properties(&self) -> bool {
        if self.inspected.take().is_none() {
            return false;
        }
        self.pages.set_visible_child_name("preview");
        if !self.pages.is_transition_running() {
            self.properties.set_child(None::<&gtk::Widget>);
        }
        true
    }

    pub fn update(&self, view: &View, dir: &gio::File, enabled: bool) {
        if let Some(p) = self.inspected.borrow_mut().as_mut()
            && p.view.upgrade().as_ref() == Some(&view.widget())
            && p.dir.equal(dir)
        {
            let selected = view.selected().iter().map(|f| f.uri()).collect();
            // FileManager1 can request properties before the folder has
            // finished loading and its pending selection has been applied.
            if p.selection == selected || p.targets == selected {
                p.selection = selected;
                return;
            }
        }
        self.close_properties();
        let Some((file, info, index, count)) = enabled.then(|| view.single_item()).flatten() else {
            self.key.take();
            self.position.set_label("");
            self.split.set_show_sidebar(false);
            self.task.cancel();
            self.body.set_child(None::<&gtk::Widget>);
            return;
        };
        self.previous.set_sensitive(index > 0);
        self.next.set_sensitive(index + 1 < count);
        self.position
            .set_label(&format!("{} of {count}", index + 1));
        let key = (
            file.uri(),
            info.attribute_uint64("time::modified"),
            crate::file_info::size(&info),
        );
        if self.key.borrow().as_ref() == Some(&key) {
            return;
        }
        self.key.replace(Some(key));
        let delay = if self.split.shows_sidebar() { 65 } else { 260 };
        let (body, split) = (self.body.downgrade(), self.split.downgrade());
        self.task.start(async move {
            // Let a double-click or a burst of arrow keys settle before the
            // first reveal can change the grid's column count.
            glib::timeout_future(Duration::from_millis(delay)).await;
            let (Some(body), Some(split)) = (body.upgrade(), split.upgrade()) else {
                return;
            };
            let panel = Panel::new(&info);
            body.set_child(Some(&panel.root));
            split.set_show_sidebar(true);
            panel.render(&file, &info).await;
        });
    }
}

struct Panel {
    root: gtk::ScrolledWindow,
    stage: adw::Bin,
    content: gtk::Box,
    menu: gtk::PopoverMenu,
    mime: glib::GString,
}

impl Panel {
    fn new(info: &gio::FileInfo) -> Self {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.add_css_class("inspector-content");
        let root = gtk::ScrolledWindow::builder()
            .child(&content)
            .vexpand(true)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        let mime = info
            .content_type()
            .unwrap_or_else(|| "application/octet-stream".into());
        let stage = adw::Bin::builder()
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["inspector-stage"])
            .height_request(184)
            .build();
        let spinner = gtk::Spinner::builder()
            .spinning(true)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        stage.set_child(Some(&spinner));
        content.append(&stage);
        let name = info.display_name();
        let title = gtk::Label::builder()
            .label(name.as_str())
            .tooltip_text(name.as_str())
            .wrap(true)
            .lines(2)
            .wrap_mode(pango::WrapMode::WordChar)
            .ellipsize(pango::EllipsizeMode::Middle)
            .max_width_chars(24)
            .xalign(0.)
            .selectable(true)
            .css_classes(["title-3"])
            .hexpand(true)
            .build();
        let heading = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        heading.set_margin_top(14);
        heading.append(&title);
        let actions = gio::Menu::new();
        actions.append(Some("Open"), Some("win.open"));
        actions.append(Some("Properties"), Some("win.properties"));
        if mime.starts_with("image/") {
            let colors = gio::MenuItem::new(None, None);
            colors.set_attribute_value("custom", Some(&"colors".to_variant()));
            actions.append_item(&colors);
        }
        let popover = gtk::PopoverMenu::from_model(Some(&actions));
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("Preview Options")
            .popover(&popover)
            .css_classes(["flat", "circular"])
            .valign(gtk::Align::Center)
            .build();
        menu.set_focus_on_click(false);
        heading.append(&menu);
        content.append(&heading);
        let mut description = gio::content_type_get_description(&mime).to_string();
        if info.file_type() == gio::FileType::Directory {
            description = "Folder".into();
        } else if let Some(size) = crate::file_info::size(info) {
            description.push_str(&format!("  ·  {}", glib::format_size(size)));
        }
        let subtitle = gtk::Label::builder()
            .label(&description)
            .tooltip_text(&description)
            .margin_top(3)
            .xalign(0.)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["dim-label"])
            .build();
        content.append(&subtitle);
        Self {
            root,
            stage,
            content,
            menu: popover,
            mime,
        }
    }

    fn field(&self, key: &str, value: &str) {
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        line.set_margin_top(12);
        let name = gtk::Label::builder()
            .label(key)
            .xalign(0.)
            .css_classes(["dim-label"])
            .build();
        let value = gtk::Label::builder()
            .label(value)
            .tooltip_text(value)
            .xalign(1.)
            .hexpand(true)
            .selectable(true)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        line.append(&name);
        line.append(&value);
        self.content.append(&line);
    }

    fn fallback(&self, file: &gio::File, info: &gio::FileInfo, caption: Option<&str>) {
        let item = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .valign(gtk::Align::Center)
            .halign(gtk::Align::Center)
            .build();
        item.append(&summary_icon(file, info));
        if let Some(text) = caption {
            item.append(
                &gtk::Label::builder()
                    .label(text)
                    .css_classes(["dim-label", "caption"])
                    .build(),
            );
        }
        self.stage.set_child(Some(&item));
    }

    async fn render(&self, file: &gio::File, info: &gio::FileInfo) {
        if !file.has_uri_scheme("file") {
            self.fallback(file, info, Some("Press Space to preview"));
            return;
        }
        if info.file_type() == gio::FileType::Directory {
            self.fallback(file, info, None);
            if let Ok(dir) = file
                .enumerate_children_future(
                    "standard::name",
                    gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                    glib::Priority::LOW,
                )
                .await
                && let Ok(children) = dir.next_files_future(101, glib::Priority::LOW).await
            {
                let count = if children.len() == 101 {
                    "100+".into()
                } else {
                    children.len().to_string()
                };
                self.field("Items", &count);
            }
            return;
        }
        if info.file_type() != gio::FileType::Regular || info.boolean("standard::is-symlink") {
            self.fallback(file, info, None);
            return;
        }
        let mime = self.mime.as_str();
        let Some(path) = file.path() else {
            self.fallback(file, info, None);
            return;
        };
        let picture = mime.starts_with("image/");
        let media =
            mime.starts_with("video/") || mime.starts_with("audio/") || mime == "application/ogg";
        if picture {
            if crate::file_info::size(info).is_none_or(|size| size > 128 * 1024 * 1024) {
                self.fallback(file, info, Some("Press Space to preview"));
                return;
            }
            let Ok(image) = super::preview_image(file).await else {
                self.fallback(file, info, Some("Preview unavailable"));
                return;
            };
            let pic = PreviewSize::Pane.picture(&gtk::gdk::Texture::for_pixbuf(&image));
            pic.set_can_shrink(true);
            pic.set_content_fit(gtk::ContentFit::Contain);
            let portrait = image.height() > image.width();
            self.stage
                .set_height_request(if portrait { 298 } else { 160 });
            if portrait {
                // Keep portrait photos fully visible above the details.
                let viewport = gtk::Overlay::new();
                viewport.add_overlay(&pic);
                self.stage.set_child(Some(&viewport));
            } else {
                self.stage.set_child(Some(&pic));
            }
            if let Some(colors) = super::palette::swatches(&image) {
                self.menu.add_child(&colors, "colors");
            }
        } else if media
            || mime == "application/pdf"
            || super::is_text(mime)
            || crate::view::office_document(mime)
        {
            match preview_content(file, PreviewSize::Pane).await {
                Ok(widget) => {
                    if widget.is::<gtk::ScrolledWindow>() {
                        self.stage.set_height_request(262);
                    } else if mime == "application/pdf" {
                        self.stage.set_height_request(302);
                    }
                    self.stage.set_child(Some(&widget));
                }
                Err(_) => {
                    self.fallback(file, info, Some("Preview unavailable"));
                    return;
                }
            }
        } else if crate::ops::can_extract(&info.display_name())
            && let Some(entries) = super::archive_preview::preview(path.clone()).await
        {
            self.stage.set_child(Some(&entries));
        } else {
            self.fallback(file, info, None);
        }
        if let Some((key, value)) = metadata(path, mime)
            .await
            .into_iter()
            .find(|(key, _)| matches!(*key, "Dimensions" | "Pages" | "Duration" | "Words"))
        {
            self.field(key, &value);
        }
    }
}
