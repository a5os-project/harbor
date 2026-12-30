//! Split view shares the browser's actions and inspector. Each half owns a
//! regular tab view, including its own tab order, selection and navigation.
use super::*;

mod compare;
mod scan;

struct Pane {
    body: gtk::Box,
    tabs: adw::TabView,
    strip: adw::TabBar,
    header: gtk::Box,
    title: gtk::Label,
}

impl Pane {
    fn new(right: bool) -> Self {
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        header.add_css_class("harbor-pane");
        let title = gtk::Label::builder()
            .hexpand(true)
            .xalign(0.)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["heading"])
            .build();
        header.append(&title);
        let copy = if right {
            button("go-previous-symbolic", "Copy to Left Pane", "copy-across")
        } else {
            button("go-next-symbolic", "Copy to Right Pane", "copy-across")
        };
        copy.add_css_class("flat");
        header.append(&copy);
        let actions = gio::Menu::new();
        section(
            &actions,
            &[
                ("Copy to Other Pane", "copy-across"),
                ("Move to Other Pane", "move-across"),
            ],
        );
        section(
            &actions,
            &[
                ("Compare Folders…", "compare"),
                ("Link Scrolling", "link-scroll"),
            ],
        );
        section(
            &actions,
            &[
                ("Switch Pane", "switch-pane"),
                ("Leave Split View", "split"),
            ],
        );
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(if right {
                "Right Pane Options"
            } else {
                "Left Pane Options"
            })
            .menu_model(&actions)
            .css_classes(["flat"])
            .build();
        header.append(&menu);
        header.set_visible(false);
        body.append(&header);
        let tabs = adw::TabView::new();
        tabs.set_vexpand(true);
        let strip = adw::TabBar::new();
        strip.set_view(Some(&tabs));
        body.append(&strip);
        body.append(&tabs);
        body.set_visible(!right);
        Self {
            body,
            tabs,
            strip,
            header,
            title,
        }
    }
}

pub(super) struct Panes {
    pub(super) root: gtk::Paned,
    left: Pane,
    right: Pane,
    right_active: Cell<bool>,
    link: gio::SimpleAction,
    scrolling: Cell<bool>,
    duplicate: RefCell<std::rc::Weak<Tab>>,
}

impl Panes {
    pub(super) fn new() -> Self {
        let left = Pane::new(false);
        let right = Pane::new(true);
        let root = gtk::Paned::builder()
            .orientation(gtk::Orientation::Horizontal)
            .start_child(&left.body)
            .end_child(&right.body)
            .resize_start_child(true)
            .resize_end_child(true)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .build();
        Self {
            root,
            left,
            right,
            right_active: Cell::new(false),
            link: gio::SimpleAction::new_stateful("link-scroll", None, &false.to_variant()),
            scrolling: Cell::new(false),
            duplicate: RefCell::default(),
        }
    }
    fn side(&self, right: bool) -> &Pane {
        if right { &self.right } else { &self.left }
    }
    fn split(&self) -> bool {
        self.left.body.get_visible() && self.right.body.get_visible()
    }
    fn linked(&self) -> bool {
        self.link
            .state()
            .and_then(|v| v.get::<bool>())
            .unwrap_or_default()
    }
}

impl Browser {
    pub(super) fn wire_panes(self: &Rc<Self>, menu: &gio::Menu) {
        for right in [false, true] {
            let pane = self.panes.side(right);
            self.wire_strip(&pane.strip);
            self.wire_tabs(&pane.tabs, menu, right);
            // Capture before the list, context menu or a pane action consumes
            // the click, including right-clicks that don't change focus.
            let click = gtk::GestureClick::new();
            click.set_button(0);
            click.set_propagation_phase(gtk::PropagationPhase::Capture);
            let weak = Rc::downgrade(self);
            click.connect_pressed(move |_, _, _, _| {
                if let Some(b) = weak.upgrade() {
                    b.activate_pane(right);
                }
            });
            pane.body.add_controller(click);
            let focus = gtk::EventControllerFocus::new();
            let weak = Rc::downgrade(self);
            focus.connect_enter(move |_| {
                if let Some(b) = weak.upgrade() {
                    b.activate_pane(right);
                }
            });
            pane.body.add_controller(focus);
        }
        let weak = Rc::downgrade(self);
        self.panes.link.connect_activate(move |action, _| {
            if let Some(b) = weak.upgrade() {
                let enabled = !b.panes.linked();
                action.set_state(&enabled.to_variant());
                if enabled && let Some(t) = b.active() {
                    b.mirror_scroll(&t, &t.view.vertical_scroll());
                }
            }
        });
        self.window.add_action(&self.panes.link);
    }

    fn wire_tabs(self: &Rc<Self>, tabs: &adw::TabView, menu: &gio::Menu, right: bool) {
        let weak = Rc::downgrade(self);
        let key = gtk::EventControllerKey::new();
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        key.connect_key_pressed(move |_, key, _, state| {
            let Some(b) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if key == gdk::Key::F2
                || (key == gdk::Key::space
                    && !state.intersects(
                        gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                    ))
            {
                b.action(if key == gdk::Key::F2 {
                    "rename"
                } else {
                    "preview"
                });
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape {
                b.escape();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        tabs.add_controller(key);

        tabs.set_menu_model(Some(menu));
        let weak = Rc::downgrade(self);
        tabs.connect_setup_menu(move |tabs, page| {
            if let Some(page) = page
                && let Some(b) = weak.upgrade()
            {
                b.activate_pane(right);
                tabs.set_selected_page(page)
            }
        });
        let weak = Rc::downgrade(self);
        tabs.connect_selected_page_notify(move |_| {
            if let Some(b) = weak.upgrade() {
                b.sync()
            }
        });
        let weak = Rc::downgrade(self);
        tabs.connect_create_window(move |_| {
            let b = weak.upgrade()?;
            let app = b.window.application().and_downcast::<adw::Application>()?;
            Some(Self::show(&app, b.settings.clone(), &[]).tabs().clone())
        });
        let weak = Rc::downgrade(self);
        tabs.connect_page_attached(move |_, page, _| {
            let moved = MOVING_TABS.with_borrow_mut(|ts| {
                ts.iter()
                    .position(|t| t.page == *page)
                    .map(|pos| ts.remove(pos))
            });
            if let (Some(b), Some(t)) = (weak.upgrade(), moved) {
                b.wire_tab(&t);
                b.pages.borrow_mut().push(t.clone());
                b.select_tab(&t);
                b.sync();
            }
        });
        let weak = Rc::downgrade(self);
        tabs.connect_page_detached(move |tabs, page, _| {
            if let Some(b) = weak.upgrade() {
                b.pages.borrow_mut().retain(|t| {
                    if t.page == *page {
                        if tabs.is_transferring_page() {
                            MOVING_TABS.with_borrow_mut(|tabs| tabs.push(t.clone()));
                        } else {
                            b.closed.borrow_mut().push(t.dir());
                        }
                        false
                    } else {
                        true
                    }
                });
                b.locations_changed();
                if tabs.n_pages() == 0 {
                    let other = b.panes.side(!right);
                    if other.tabs.n_pages() == 0 {
                        b.window.close();
                    } else {
                        b.panes.right_active.set(!right);
                        b.panes.side(right).body.set_visible(false);
                        b.panes.link.set_state(&false.to_variant());
                        b.sync();
                        if let Some(t) = b.active() {
                            t.view.focus_folder();
                        }
                    }
                }
            }
        });
    }

    pub(super) fn tabs(&self) -> &adw::TabView {
        &self.panes.side(self.right_active()).tabs
    }

    pub(super) fn right_active(&self) -> bool {
        self.panes.right_active.get()
    }

    pub(super) fn pane_groups(&self) -> Vec<(Vec<Rc<Tab>>, usize)> {
        let pages = self.pages.borrow();
        [&self.panes.left, &self.panes.right]
            .into_iter()
            .filter_map(|pane| {
                let tabs = &pane.tabs;
                let selected = tabs.selected_page()?;
                let group = (0..tabs.n_pages())
                    .filter_map(|i| {
                        let page = tabs.nth_page(i);
                        pages.iter().find(|t| t.page == page).cloned()
                    })
                    .collect::<Vec<_>>();
                let index = group.iter().position(|tab| tab.page == selected)?;
                Some((group, index))
            })
            .collect()
    }

    pub(super) fn select_tab(self: &Rc<Self>, tab: &Rc<Tab>) {
        for right in [false, true] {
            let tabs = &self.panes.side(right).tabs;
            if (0..tabs.n_pages()).any(|i| tabs.nth_page(i) == tab.page) {
                self.activate_pane(right);
                tabs.set_selected_page(&tab.page);
                return;
            }
        }
    }

    fn activate_pane(self: &Rc<Self>, right: bool) {
        let pane = self.panes.side(right);
        if pane.body.get_visible()
            && pane.tabs.n_pages() != 0
            && self.panes.right_active.replace(right) != right
        {
            self.sync();
        }
    }

    fn selected_in(&self, right: bool) -> Option<Rc<Tab>> {
        let page = self.panes.side(right).tabs.selected_page()?;
        self.pages.borrow().iter().find(|t| t.page == page).cloned()
    }

    fn other_tab(&self) -> Option<Rc<Tab>> {
        self.selected_in(!self.right_active())
    }

    pub(super) fn sync_panes(&self) {
        let split = self.panes.split();
        for right in [false, true] {
            let pane = self.panes.side(right);
            pane.header.set_visible(split);
            if split && let Some(t) = self.selected_in(right) {
                let dir = t.dir();
                pane.title.set_text(&name(&dir));
                pane.title.set_tooltip_text(Some(&dir.parse_name()));
                if right == self.right_active() {
                    pane.header.add_css_class("active");
                } else {
                    pane.header.remove_css_class("active");
                }
            }
        }
    }

    pub(super) fn start_right(self: &Rc<Self>, dir: gio::File) {
        self.start_pane(true, dir);
    }

    fn start_pane(self: &Rc<Self>, right: bool, dir: gio::File) {
        self.panes.side(right).body.set_visible(true);
        let width = self.panes.root.width();
        if width > 0 {
            self.panes.root.set_position(width / 2);
        }
        self.panes.right_active.set(right);
        self.add_tab(dir);
        if let Some(t) = self.active() {
            t.view.focus_folder();
        }
    }

    pub(super) fn toggle_split(self: &Rc<Self>) {
        let Some(t) = self.active() else { return };
        if !self.panes.split() {
            let dir = match t.view.selected().as_slice() {
                [file] if t.view.is_folder(file) => file.clone(),
                _ => t.dir(),
            };
            let duplicate = dir.equal(&t.dir());
            if self.right_active() {
                self.start_pane(false, dir)
            } else {
                self.start_right(dir)
            }
            if duplicate && let Some(tab) = self.active() {
                self.panes.duplicate.replace(Rc::downgrade(&tab));
            }
            return;
        }
        // Keep the other pane's work as tabs. Discard only the redundant
        // unpinned duplicate created by splitting an unchanged folder.
        let tabs = self.tabs();
        let other = &self.panes.side(!self.right_active()).tabs;
        if let Some(copy) = self.panes.duplicate.take().upgrade()
            && !copy.page.is_pinned()
            && !copy.searching()
            && copy.view.selection_count() == 0
            && copy.history.borrow().back.is_empty()
            && copy.history.borrow().forward.is_empty()
            && self
                .other_tab()
                .is_some_and(|tab| tab.dir().equal(&t.dir()))
        {
            for group in [tabs, other] {
                if group.n_pages() == 1 && group.nth_page(0) == copy.page {
                    group.close_page(&copy.page);
                    return;
                }
            }
        }
        let mut groups = self.pane_groups();
        if groups.len() != 2 {
            return;
        }
        let (group, _) = groups.remove(usize::from(!self.right_active()));
        for tab in group {
            let position = if tab.page.is_pinned() {
                tabs.n_pinned_pages()
            } else {
                tabs.n_pages()
            };
            other.transfer_page(&tab.page, tabs, position);
        }
        tabs.set_selected_page(&t.page);
        t.view.focus_folder();
    }

    pub(super) fn switch_pane(self: &Rc<Self>) {
        if !self.panes.split() {
            return;
        }
        self.activate_pane(!self.right_active());
        if let Some(t) = self.active() {
            t.view.focus_folder();
            t.view.focus_selection();
        }
    }

    pub(super) fn transfer_across(&self, files: Vec<gio::File>, moving: bool) {
        let Some(target) = self.other_tab() else {
            return;
        };
        let dir = target.dir();
        if files.is_empty() {
            self.notify("Select files in this pane first");
        } else if files.iter().any(virtual_dir) {
            self.notify("Select files in a regular folder");
        } else if virtual_dir(&dir) || target.searching() {
            self.notify("Open a regular folder in the other pane");
        } else if files
            .iter()
            .any(|f| f.parent().is_some_and(|p| p.equal(&dir)))
        {
            self.notify("Choose a different destination folder");
        } else {
            self.ops.get().unwrap().transfer(files, dir, moving);
        }
    }

    pub(super) fn link_scroll(self: &Rc<Self>, tab: &Rc<Tab>) {
        let weak = Rc::downgrade(self);
        let tab_ref = Rc::downgrade(tab);
        let adjustment = tab.view.vertical_scroll();
        if let Some(id) = tab.scroll_watch.take() {
            adjustment.disconnect(id);
        }
        let id = adjustment.connect_value_changed(move |adjustment| {
            if let (Some(b), Some(tab)) = (weak.upgrade(), tab_ref.upgrade()) {
                b.mirror_scroll(&tab, adjustment);
            }
        });
        tab.scroll_watch.replace(Some(id));
    }

    fn mirror_scroll(&self, tab: &Tab, from: &gtk::Adjustment) {
        if self.panes.scrolling.get()
            || !self.panes.linked()
            || self.tabs().selected_page().as_ref() != Some(&tab.page)
        {
            return;
        }
        let Some(other) = self.other_tab() else {
            return;
        };
        let to = other.view.vertical_scroll();
        let range = |a: &gtk::Adjustment| a.upper() - a.page_size() - a.lower();
        if range(from) > 0. && range(&to) > 0. {
            self.panes.scrolling.set(true);
            let fraction = (from.value() - from.lower()) / range(from);
            to.set_value(to.lower() + fraction * range(&to));
            self.panes.scrolling.set(false);
        }
    }
}
