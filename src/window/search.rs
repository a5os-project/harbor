//! Search controls keep their values per tab. Date intervals are half-open in
//! local time so a calendar day also works across daylight saving transitions.
use super::*;

const KINDS: &[(&str, &str)] = &[
    ("any", "All types"),
    ("folder", "Folders"),
    ("image", "Images"),
    ("video", "Videos"),
    ("audio", "Audio"),
    ("document", "Documents"),
    ("archive", "Archives"),
];
const DATE_FIELDS: [&str; 3] = ["modified", "created", "accessed"];
const AGES: [u32; 5] = [0, 1, 7, 30, 365];
const EXACT: u32 = AGES.len() as u32;

fn day_bounds(day: &glib::DateTime) -> Option<(i64, i64)> {
    let start =
        glib::DateTime::from_local(day.year(), day.month(), day.day_of_month(), 0, 0, 0.).ok()?;
    Some((start.to_unix(), start.add_days(1).ok()?.to_unix()))
}

pub(super) struct Filters {
    pub button: gtk::MenuButton,
    kind: gtk::DropDown,
    date: gtk::DropDown,
    age: gtk::DropDown,
    day: gtk::Calendar,
    clear: gtk::Button,
}

impl Filters {
    pub fn new() -> Self {
        let button = gtk::MenuButton::builder()
            .label("Filters")
            .always_show_arrow(true)
            .tooltip_text("Filter results by file type and date")
            .build();
        let popover = gtk::Popover::new();
        button.set_popover(Some(&popover));
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
        panel.set_size_request(310, -1);
        let strings = gtk::StringList::new(&[]);
        for (_, label) in KINDS {
            strings.append(label);
        }
        let mut types = gio::content_types_get_registered();
        types.sort_unstable();
        for mime in types {
            if !mime.starts_with("inode/") {
                strings.append(&mime);
            }
        }
        let kind = gtk::DropDown::builder()
            .model(&strings)
            .expression(gtk::PropertyExpression::new(
                gtk::StringObject::static_type(),
                None::<gtk::Expression>,
                "string",
            ))
            .enable_search(true)
            .search_match_mode(gtk::StringFilterMatchMode::Substring)
            .build();
        let date = gtk::DropDown::from_strings(&["Modified", "Created", "Accessed"]);
        let age = gtk::DropDown::from_strings(&[
            "Any time",
            "Past day",
            "Past week",
            "Past month",
            "Past year",
            "On date",
        ]);
        for (name, widget) in [("File type", &kind), ("Date field", &date), ("When", &age)] {
            let label = gtk::Label::builder()
                .label(name)
                .xalign(0.)
                .css_classes(["heading"])
                .build();
            label.set_mnemonic_widget(Some(widget));
            panel.append(&label);
            panel.append(widget);
        }
        let day = gtk::Calendar::new();
        day.set_visible(false);
        panel.append(&day);
        let clear = gtk::Button::with_label("Clear Filters");
        clear.add_css_class("flat");
        panel.append(&clear);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(480)
            .propagate_natural_height(true)
            .child(&panel)
            .build();
        popover.set_child(Some(&scroll));
        Self {
            button,
            kind,
            date,
            age,
            day,
            clear,
        }
    }

    pub(super) fn kind_label(&self, index: u32) -> Option<String> {
        self.kind
            .model()?
            .item(index)?
            .downcast::<gtk::StringObject>()
            .ok()
            .map(|s| s.string().to_string())
    }

    pub(super) fn restore(&self, tab: &Tab, saved: &SavedTab) {
        // Registered MIME types can change order between sessions.
        let kind = self
            .kind
            .model()
            .and_then(|model| {
                (0..model.n_items()).find(|&i| self.kind_label(i).as_deref() == Some(&saved.kind))
            })
            .unwrap_or(0);
        let date = saved
            .day
            .and_then(|(y, m, d)| glib::DateTime::from_local(y, m, d, 12, 0, 0.).ok());
        let age = if saved.age < EXACT || (saved.age == EXACT && date.is_some()) {
            saved.age
        } else {
            0
        };
        tab.day.replace(date);
        tab.date.set(saved.date.min(2));
        tab.filters.set((kind, age));
    }

    pub fn sync(&self, t: &Tab) {
        let (kind, age) = t.filters.get();
        self.kind.set_selected(kind);
        self.age.set_selected(age);
        self.date.set_selected(t.date.get());
        let selected = t.day.borrow().clone();
        if let Some(day) = selected {
            self.day.select_day(&day);
        } else if let Ok(today) = glib::DateTime::now_local() {
            self.day.select_day(&today);
        }
        self.update_label(kind, age);
    }

    fn update_label(&self, kind: u32, age: u32) {
        self.day.set_visible(age == EXACT);
        let count = u32::from(kind != 0) + u32::from(age != 0);
        self.clear.set_sensitive(count > 0);
        let title = match count {
            0 => "Filters".to_string(),
            1 if kind > 0 => KINDS.get(kind as usize).map_or("File type", |k| k.1).into(),
            1 if age == EXACT => self
                .day
                .date()
                .format("%x")
                .map_or("On date".into(), |d| d.to_string()),
            1 => self
                .age
                .selected_item()
                .and_downcast::<gtk::StringObject>()
                .map_or("Date".into(), |d| d.string().to_string()),
            _ => "2 filters".into(),
        };
        self.button.set_label(&title);
    }

    pub fn connect(&self, browser: &Rc<Browser>) {
        for dropdown in [&self.kind, &self.age, &self.date] {
            let weak = Rc::downgrade(browser);
            dropdown.connect_selected_notify(move |_| {
                if let Some(b) = weak.upgrade() {
                    b.apply_filters();
                }
            });
        }
        let weak = Rc::downgrade(browser);
        self.day.connect_day_selected(move |_| {
            if let Some(b) = weak.upgrade()
                && b.filters.age.selected() == EXACT
            {
                b.apply_filters();
            }
        });
        let weak = Rc::downgrade(browser);
        self.clear.connect_clicked(move |_| {
            if let Some(b) = weak.upgrade() {
                b.filters.kind.set_selected(0);
                b.filters.age.set_selected(0);
                b.filters.button.popdown();
                b.search.grab_focus();
            }
        });
    }
}
impl Browser {
    pub(super) fn apply_filters(&self) {
        if !self.showing("search") {
            return;
        }
        let Some(t) = self.active() else { return };
        let filters = &self.filters;
        let (kind, age) = (filters.kind.selected(), filters.age.selected());
        let Some(field) = DATE_FIELDS.get(filters.date.selected() as usize) else {
            return;
        };
        let Some(label) = filters
            .kind
            .selected_item()
            .and_downcast::<gtk::StringObject>()
        else {
            return;
        };
        let mime = label.string();
        let key = KINDS.get(kind as usize).map_or(mime.as_str(), |k| k.0);
        let range = if age == EXACT {
            let day = filters.day.date();
            t.day.replace(Some(day.clone()));
            day_bounds(&day)
        } else {
            AGES.get(age as usize)
                .filter(|days| **days > 0)
                .map(|days| {
                    (
                        glib::real_time() / 1_000_000 - i64::from(*days) * 86_400,
                        i64::MAX,
                    )
                })
        };
        let was_filtered = t.filters.get() != (0, 0);
        t.filters.set((kind, age));
        t.date.set(filters.date.selected());
        filters.update_label(kind, age);
        t.view.set_date_filter(key, range, field);
        // A filter alone is a search. Start or stop the recursive walk when
        // transitioning between an ordinary directory and filtered results.
        if t.query.borrow().is_empty() && was_filtered != ((kind, age) != (0, 0)) {
            self.reload(&t);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_date_includes_only_the_selected_local_day() {
        for (month, day) in [(3, 29), (10, 25), (12, 31)] {
            let noon = glib::DateTime::from_local(2026, month, day, 12, 0, 0.).unwrap();
            let (start, end) = day_bounds(&noon).unwrap();
            assert!((start..end).contains(&noon.to_unix()));
            assert_eq!(day_bounds(&noon.add_days(1).unwrap()).unwrap().0, end);
            assert_eq!(day_bounds(&noon.add_days(-1).unwrap()).unwrap().1, start);
        }
    }
}
