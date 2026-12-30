//! Shared presentation for on-demand folder tools. Actions always operate on
//! the location captured when the dialog was opened.
use super::*;

pub(super) struct Panel {
    pub dialog: adw::Dialog,
    pub body: gtk::Box,
    pub header: adw::HeaderBar,
}

impl Panel {
    pub fn new(title: &str, subtitle: &str) -> Self {
        let dialog = adw::Dialog::builder()
            .title(title)
            .content_width(580)
            .content_height(540)
            .build();
        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&adw::WindowTitle::new(title, subtitle)));
        toolbar.add_top_bar(&header);
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(14)
            .margin_start(20)
            .margin_end(20)
            .margin_top(12)
            .margin_bottom(24)
            .build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&body)
            .build();
        toolbar.set_content(Some(&scroll));
        dialog.set_child(Some(&toolbar));
        Self {
            dialog,
            body,
            header,
        }
    }

    pub fn group(&self, heading: &str) -> gtk::ListBox {
        group(&self.body, heading)
    }

    pub fn present(&self, browser: &Browser) {
        self.dialog.present(Some(browser.parent()));
    }
}

pub(super) fn group(body: &gtk::Box, heading: &str) -> gtk::ListBox {
    let block = gtk::Box::new(gtk::Orientation::Vertical, 6);
    if !heading.is_empty() {
        let label = gtk::Label::builder()
            .label(heading)
            .xalign(0.)
            .wrap(true)
            .css_classes(["heading"])
            .build();
        block.append(&label);
    }
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    block.append(&list);
    body.append(&block);
    list
}

pub(super) fn row(list: &gtk::ListBox, icon: &str, title: &str, detail: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title_lines(1)
        .subtitle_lines(2)
        .build();
    row.set_title(title);
    row.set_subtitle(detail);
    if !icon.is_empty() {
        row.add_prefix(&gtk::Image::from_icon_name(icon));
    }
    list.append(&row);
    row
}

pub(super) fn suffix(row: &adw::ActionRow, icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .css_classes(["flat", "circular"])
        .build();
    button.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    row.add_suffix(&button);
    button
}

pub(super) fn activate(
    row: &adw::ActionRow,
    dialog: &adw::Dialog,
    browser: &Rc<Browser>,
    action: impl Fn(&Rc<Browser>) + 'static,
) {
    let weak = Rc::downgrade(browser);
    let dialog = dialog.downgrade();
    row.set_activatable(true);
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    row.connect_activated(move |_| {
        if let (Some(browser), Some(dialog)) = (weak.upgrade(), dialog.upgrade()) {
            dialog.close();
            action(&browser);
        }
    });
}

pub(super) fn note(body: &gtk::Box, text: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .xalign(0.)
        .wrap(true)
        .label(text)
        .css_classes(["dim-label", "caption"])
        .build();
    body.append(&label);
    label
}

pub(super) fn loading(body: &gtk::Box, text: &str) -> gtk::Box {
    let line = gtk::Box::builder()
        .spacing(10)
        .halign(gtk::Align::Center)
        .margin_top(36)
        .margin_bottom(24)
        .build();
    line.append(&gtk::Spinner::builder().spinning(true).build());
    line.append(&gtk::Label::new(Some(text)));
    body.append(&line);
    line
}

impl Browser {
    pub(super) fn reveal_item(self: &Rc<Self>, file: &gio::File) {
        if let Some(parent) = file.parent() {
            self.add_tab(parent);
            if let Some(t) = self.active() {
                t.view.select(std::slice::from_ref(file));
                let filename = name(file);
                if !self.settings.borrow().hidden
                    && (filename.starts_with('.') || filename.ends_with('~'))
                {
                    self.notify("Press Ctrl+H to see this hidden item.");
                }
            }
        }
    }
}
