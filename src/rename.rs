//! Batch rename preview. Operations still use the same guarded GIO move path.
use adw::prelude::*;
use gtk::{gio, glib};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::Path,
    rc::Rc,
};

#[derive(Default)]
struct Item {
    parent: String,
    original: String,
    folder: bool,
    tags: HashMap<String, String>,
    dates: HashMap<&'static str, glib::DateTime>,
}

const DATES: [(&str, &str); 3] = [
    ("Date modified", "modified"),
    ("Date created", "created"),
    ("Date taken", "taken"),
];

fn capture_date(path: &Path) -> Option<glib::DateTime> {
    let file = std::fs::File::open(path).ok()?;
    let data = exif::Reader::new()
        .read_from_container(&mut std::io::BufReader::new(file))
        .ok()?;
    let field = data.get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)?;
    let exif::Value::Ascii(parts) = &field.value else {
        return None;
    };
    let d = exif::DateTime::from_ascii(parts.first()?).ok()?;
    // The camera's wall clock must not shift to the computer's timezone.
    glib::DateTime::from_utc(
        d.year.into(),
        d.month.into(),
        d.day.into(),
        d.hour.into(),
        d.minute.into(),
        d.second.into(),
    )
    .ok()
}

fn read_item(file: &gio::File) -> Option<Item> {
    let original = file.basename()?.to_str()?.to_owned();
    let info = file
        .query_info(
            "standard::type,time::modified,time::modified-usec,time::created,time::created-usec",
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            gio::Cancellable::NONE,
        )
        .ok();
    let kind = info.as_ref().map(gio::FileInfo::file_type);
    let mut item = Item {
        parent: file.parent()?.uri().into(),
        original,
        folder: kind == Some(gio::FileType::Directory),
        ..Default::default()
    };
    if let Some(info) = info {
        for key in ["created", "modified"] {
            let attr = format!("time::{key}");
            let us = format!("{attr}-usec");
            if info.has_attribute(&attr)
                && let Ok(mut date) =
                    glib::DateTime::from_unix_local(info.attribute_uint64(&attr) as i64)
            {
                if info.has_attribute(&us)
                    && let Ok(precise) = date.add(glib::TimeSpan::from_microseconds(
                        info.attribute_uint32(&us).into(),
                    ))
                {
                    date = precise;
                }
                item.dates.insert(key, date);
            }
        }
    }
    if kind == Some(gio::FileType::Regular)
        && let Some(path) = file.path()
        && matches!(
            path.extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some(
                "jpg" | "jpeg" | "tiff" | "tif" | "png" | "webp" | "heic" | "heif" | "avif" | "dng"
            )
        )
        && let Some(date) = capture_date(&path)
    {
        item.dates.insert("taken", date);
    }
    if let Some(path) = file.path()
        && kind == Some(gio::FileType::Regular)
        && path.extension().is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().to_str(),
                Some("mp3" | "flac" | "ogg" | "opus" | "m4a" | "wav" | "aac" | "aiff")
            )
        })
        && let Ok(out) = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-protocol_whitelist",
                "file",
                "-of",
                "json",
                "-show_entries",
                "format_tags:stream_tags",
            ])
            .arg(path)
            .output()
        && out.status.success()
        && let Ok(json) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
    {
        for obj in json["streams"]
            .as_array()
            .into_iter()
            .flatten()
            .chain([&json["format"]])
        {
            if let Some(tags) = obj["tags"].as_object() {
                for (key, value) in tags {
                    if let Some(v) = value.as_str() {
                        item.tags
                            .insert(key.to_lowercase(), v.replace(['/', '\n', '\r', '\0'], "-"));
                    }
                }
            }
        }
    }
    for (_, key) in DATES {
        item.tags.remove(key);
        if let Some(date) = item.dates.get(key)
            && let Ok(value) = date.format("%Y-%m-%d")
        {
            item.tags.insert(key.into(), value.into());
        }
    }
    Some(item)
}

fn render(
    item: &Item,
    number: usize,
    pattern: &str,
    replacement: Option<&str>,
) -> Result<String, String> {
    let path = Path::new(&item.original);
    let stem = if item.folder {
        &item.original
    } else {
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&item.original)
    };
    let mut out = String::new();
    if let Some(to) = replacement {
        if pattern.is_empty() {
            return Err("Enter the text to find.".into());
        }
        out = stem.replace(pattern, to);
    } else {
        let mut rest = pattern;
        while !rest.is_empty() {
            if rest.starts_with('#') {
                let width = rest.bytes().take_while(|c| *c == b'#').count();
                if width > 12 {
                    return Err("Use up to twelve digits for numbering.".into());
                }
                out.push_str(&format!("{number:0width$}"));
                rest = &rest[width..];
            } else if rest.starts_with('{')
                && let Some((token, tail)) = rest[1..].split_once('}')
            {
                let value = if token == "name" {
                    stem
                } else {
                    item.tags
                        .get(token)
                        .ok_or_else(|| format!("Missing {token} on {}", item.original))?
                };
                out.push_str(value);
                rest = tail;
            } else {
                let c = rest.chars().next().unwrap();
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    if out.is_empty() || out.contains(['/', '\0']) || matches!(out.as_str(), "." | "..") {
        return Err("Enter a valid filename without slashes.".into());
    }
    out.push_str(&item.original[stem.len()..]);
    Ok(out)
}

#[derive(Clone, Copy)]
enum Order {
    Selection,
    Name,
    Date(&'static str),
}

// Only sort indices. Both the displayed preview and the operation worker
// expect names in the original selection order.
fn numbers(items: &[Item], order: Order, descending: bool) -> Vec<usize> {
    let mut indices = (0..items.len()).collect::<Vec<_>>();
    match order {
        Order::Selection => {
            if descending {
                indices.reverse();
            }
        }
        Order::Name => {
            let keys = items
                .iter()
                .map(|item| glib::FilenameCollationKey::from(item.original.to_lowercase()))
                .collect::<Vec<_>>();
            indices.sort_by(|&a, &b| {
                if descending {
                    keys[b].cmp(&keys[a])
                } else {
                    keys[a].cmp(&keys[b])
                }
            });
        }
        Order::Date(key) => indices.sort_by(|&a, &b| {
            let (a, b) = if descending { (b, a) } else { (a, b) };
            items[a].dates.get(key).cmp(&items[b].dates.get(key))
        }),
    }
    let mut result = vec![0; items.len()];
    for (n, index) in indices.into_iter().enumerate() {
        result[index] = n + 1;
    }
    result
}

fn plan(
    items: &[Item],
    pattern: &str,
    replacement: Option<&str>,
    ranks: &[usize],
) -> Result<Vec<String>, String> {
    let originals: HashSet<_> = items
        .iter()
        .map(|i| (&i.parent, i.original.as_str()))
        .collect();
    let mut used = HashSet::new();
    let mut changed = false;
    let mut output = vec![];
    for (i, item) in items.iter().enumerate() {
        let n = ranks[i];
        let next = render(item, n, pattern, replacement)?;
        if !used.insert((&item.parent, next.clone()))
            || (next != item.original && originals.contains(&(&item.parent, next.as_str())))
        {
            return Err(format!("“{next}” conflicts with another selected item."));
        }
        changed |= next != item.original;
        output.push(next);
    }
    if !changed {
        return Err("No names would change.".into());
    }
    Ok(output)
}

pub async fn prompt(parent: &gtk::Window, files: &[gio::File]) -> Option<Vec<String>> {
    let sources = files.to_vec();
    let rows =
        gio::spawn_blocking(move || sources.iter().map(read_item).collect::<Option<Vec<Item>>>())
            .await
            .ok()
            .flatten();
    let Some(rows) = rows else {
        gtk::AlertDialog::builder()
            .message("These names cannot be represented as UTF-8.")
            .build()
            .show(Some(parent));
        return None;
    };
    let dialog = adw::AlertDialog::builder()
        .heading(format!("Rename {} items", rows.len()))
        .build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("apply", "Rename");
    dialog.set_default_response(Some("apply"));
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let mode = gtk::DropDown::from_strings(&["Rename using a template", "Find and replace text"]);
    let template = gtk::Entry::builder()
        .text("{name} ##")
        .activates_default(true)
        .build();
    let find = gtk::Entry::builder().placeholder_text("Find text").build();
    let replace = gtk::Entry::builder()
        .placeholder_text("Replace with")
        .activates_default(true)
        .build();
    let mut orders = vec![("Selection order", Order::Selection), ("Name", Order::Name)];
    for (title, key) in DATES {
        if rows.iter().all(|i| i.dates.contains_key(key)) {
            orders.push((title, Order::Date(key)));
        }
    }
    let numbering = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let order = gtk::DropDown::from_strings(&orders.iter().map(|o| o.0).collect::<Vec<_>>());
    order.set_hexpand(true);
    let direction = gtk::DropDown::from_strings(&["Ascending", "Descending"]);
    numbering.append(&gtk::Label::new(Some("Number by")));
    numbering.append(&order);
    numbering.append(&direction);
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    template.set_hexpand(true);
    let tokens = gtk::MenuButton::builder().label("Add").build();
    let pop = gtk::Popover::new();
    let choices = gtk::Box::new(gtk::Orientation::Vertical, 2);
    for (title, token) in [
        ("Original name", "{name}"),
        ("Number", "#"),
        ("Number 01, 02…", "##"),
        ("Date modified", "{modified}"),
        ("Date created", "{created}"),
        ("Date taken", "{taken}"),
        ("Artist", "{artist}"),
        ("Title", "{title}"),
        ("Album", "{album}"),
        ("Track", "{track}"),
        ("Year / date", "{date}"),
        ("Genre", "{genre}"),
    ] {
        if token.starts_with('{')
            && token != "{name}"
            && !rows
                .iter()
                .all(|i| i.tags.contains_key(&token[1..token.len() - 1]))
        {
            continue;
        }
        let btn = gtk::Button::with_label(title);
        btn.add_css_class("flat");
        btn.connect_clicked(glib::clone!(
            #[weak]
            template,
            #[weak]
            pop,
            move |_| {
                template.delete_selection();
                let mut pos = template.position();
                template.insert_text(token, &mut pos);
                pop.popdown();
                template.grab_focus();
                template.set_position(pos);
            }
        ));
        choices.append(&btn);
    }
    pop.set_child(Some(&choices));
    tokens.set_popover(Some(&pop));
    line.append(&template);
    line.append(&tokens);
    let preview = gtk::Label::builder()
        .xalign(0.)
        .wrap(true)
        .max_width_chars(50)
        .selectable(true)
        .build();
    let scroll = gtk::ScrolledWindow::builder()
        .min_content_width(375)
        .min_content_height(145)
        .child(&preview)
        .build();
    body.append(&mode);
    body.append(&line);
    body.append(&numbering);
    body.append(&find);
    body.append(&replace);
    body.append(
        &gtk::Label::builder()
            .label("Preview")
            .xalign(0.)
            .css_classes(["heading"])
            .build(),
    );
    body.append(&scroll);
    let result = Rc::new(RefCell::new(None));
    let ranks = RefCell::new(((0, 0), numbers(&rows, Order::Selection, false)));
    let callback = Rc::new(glib::clone!(
        #[weak]
        dialog,
        #[weak]
        mode,
        #[weak]
        line,
        #[weak]
        template,
        #[weak]
        numbering,
        #[weak]
        order,
        #[weak]
        direction,
        #[weak]
        find,
        #[weak]
        replace,
        #[weak]
        preview,
        #[strong]
        result,
        move || {
            let template_mode = mode.selected() == 0;
            line.set_visible(template_mode);
            numbering.set_visible(template_mode);
            find.set_visible(!template_mode);
            replace.set_visible(!template_mode);
            let selected = (order.selected(), direction.selected());
            if ranks.borrow().0 != selected {
                ranks.replace((
                    selected,
                    numbers(&rows, orders[selected.0 as usize].1, selected.1 == 1),
                ));
            }
            let names = if template_mode {
                plan(&rows, &template.text(), None, &ranks.borrow().1)
            } else {
                plan(
                    &rows,
                    &find.text(),
                    Some(&replace.text()),
                    &ranks.borrow().1,
                )
            };
            dialog.set_response_enabled("apply", names.is_ok());
            match names {
                Ok(names) => {
                    let mut lines = rows
                        .iter()
                        .zip(&names)
                        .take(100)
                        .map(|(item, new)| format!("{}   →   {new}", item.original))
                        .collect::<Vec<_>>();
                    if rows.len() > 100 {
                        lines.push(format!("… and {} more", rows.len() - 100))
                    }
                    preview.set_text(&lines.join("\n"));
                    result.replace(Some(names));
                }
                Err(msg) => {
                    preview.set_text(&msg);
                    result.take();
                }
            }
        }
    ));
    for e in [&template, &find, &replace] {
        let cb = callback.clone();
        e.connect_changed(move |_| cb());
    }
    let cb = callback.clone();
    mode.connect_selected_notify(move |_| cb());
    for control in [&order, &direction] {
        let cb = callback.clone();
        control.connect_selected_notify(move |_| cb());
    }
    dialog.set_extra_child(Some(&body));
    dialog.set_focus(Some(&template));
    callback();
    if dialog.choose_future(Some(parent)).await == "apply" {
        result.take()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn file(name: &str) -> Item {
        Item {
            original: name.into(),
            ..Default::default()
        }
    }
    #[test]
    fn patterns() {
        let items = [file("λ.1.txt"), file("z.pdf")];
        assert_eq!(
            plan(&items, "## {name}", None, &[2, 1]).unwrap(),
            ["02 λ.1.txt", "01 z.pdf"]
        );
        assert_eq!(
            plan(&items, "λ", Some("北"), &[1, 2]).unwrap(),
            ["北.1.txt", "z.pdf"]
        );
        assert!(plan(&items, "../bad", None, &[1, 2]).is_err());
        assert!(plan(&[file("a.txt"), file("b.txt")], "same", None, &[1, 2]).is_err());
    }
    #[test]
    fn numbering_preserves_original_rows_and_stable_ties() {
        let mut items = [file("file10.txt"), file("file2.txt"), file("file1.txt")];
        assert_eq!(numbers(&items, Order::Selection, false), [1, 2, 3]);
        assert_eq!(numbers(&items, Order::Selection, true), [3, 2, 1]);
        assert_eq!(numbers(&items, Order::Name, true), [1, 2, 3]);
        let ranks = numbers(&items, Order::Name, false);
        assert_eq!(
            plan(&items, "## {name}", None, &ranks).unwrap(),
            ["03 file10.txt", "02 file2.txt", "01 file1.txt"]
        );
        for (_, key) in DATES {
            for (item, seconds) in items.iter_mut().zip([10, 5, 10]) {
                item.dates
                    .insert(key, glib::DateTime::from_unix_utc(seconds).unwrap());
            }
            assert_eq!(numbers(&items, Order::Date(key), false), [2, 1, 3]);
            assert_eq!(numbers(&items, Order::Date(key), true), [1, 3, 2]);
        }
    }

    #[test]
    fn camera_and_file_dates_are_distinct() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("photo.TIF");
        // Little-endian TIFF with an Exif IFD pointer and DateTimeOriginal.
        let image = b"II*\0\x08\0\0\0\x01\0\x69\x87\x04\0\x01\0\0\0\x1a\0\0\0\0\0\0\0\x01\0\x03\x90\x02\0\x14\0\0\0\x2c\0\0\0\0\0\0\x002020:02:29 23:59:55\0";
        std::fs::write(&path, image).unwrap();
        let photo = read_item(&gio::File::for_path(&path)).unwrap();
        assert_eq!(
            render(&photo, 1, "{taken} {name}", None).unwrap(),
            "2020-02-29 photo.TIF"
        );
        assert_eq!(photo.tags["modified"].len(), 10);
        if photo.dates.contains_key("created") {
            assert_eq!(photo.tags["created"].len(), 10);
        }
        std::fs::write(&path, b"not a photo").unwrap();
        let missing = read_item(&gio::File::for_path(path)).unwrap();
        assert!(render(&missing, 1, "{taken}", None).is_err());
    }

    #[test]
    fn music() {
        let mut song = file("demo.flac");
        song.tags.insert("artist".into(), "A#".into());
        assert_eq!(
            render(&song, 2, "{artist} - {name}", None).unwrap(),
            "A# - demo.flac"
        );
    }
}
