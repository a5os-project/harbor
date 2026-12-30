//! Shared policy for file, folder, breadcrumb, tab and sidebar drops.
use gdk::{DragAction as Action, ModifierType as Keys};
use gtk::{gdk, gio, glib, prelude::*};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum DropAction {
    Copy,
    Move,
    Link,
}

pub fn drop_actions() -> Action {
    Action::COPY | Action::MOVE | Action::LINK
}

fn requested(keys: Keys) -> Option<Action> {
    let ctrl = keys.contains(Keys::CONTROL_MASK);
    let shift = keys.contains(Keys::SHIFT_MASK);
    if keys.contains(Keys::ALT_MASK) {
        Some(Action::ASK)
    } else if ctrl && shift {
        Some(Action::LINK)
    } else if ctrl {
        Some(Action::COPY)
    } else if shift {
        Some(Action::MOVE)
    } else {
        None
    }
}

fn modifiers(target: &gtk::DropTarget) -> Keys {
    // At delivery the backend may no longer expose the last motion event.
    target.current_event_state()
        | target.current_drop().map_or(Keys::empty(), |d| {
            let device = d.device();
            device.modifier_state()
                | device
                    .seat()
                    .keyboard()
                    .map_or(Keys::empty(), |keyboard| keyboard.modifier_state())
        })
}

async fn filesystem_id(file: &gio::File, flags: gio::FileQueryInfoFlags) -> Option<glib::GString> {
    file.query_info_future("id::filesystem", flags, glib::Priority::DEFAULT)
        .await
        .ok()?
        .attribute_string("id::filesystem")
        .filter(|id| !id.is_empty())
}

async fn same_filesystem(files: &[gio::File], dest: &gio::File) -> bool {
    let Some(to) = filesystem_id(dest, gio::FileQueryInfoFlags::NONE).await else {
        return false;
    };
    for file in files {
        // Moving a link acts on the link, whereas dropping onto a link acts on its target.
        if filesystem_id(file, gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS)
            .await
            .as_ref()
            != Some(&to)
        {
            return false;
        }
    }
    true
}

async fn choose_action(parent: &gtk::Window, offered: Action, local: bool) -> Option<DropAction> {
    let mut buttons = vec!["Cancel"];
    let mut choices = vec![None];
    for (flag, label, action) in [
        (Action::COPY, "Copy Here", DropAction::Copy),
        (Action::MOVE, "Move Here", DropAction::Move),
        (Action::LINK, "Link Here", DropAction::Link),
    ] {
        if offered.contains(flag) && (flag != Action::LINK || local) {
            buttons.push(label);
            choices.push(Some(action));
        }
    }
    let choice = gtk::AlertDialog::builder()
        .message("What would you like to do with these files?")
        .buttons(buttons)
        .cancel_button(0)
        .default_button(0)
        .build()
        .choose_future(Some(parent))
        .await
        .ok()?;
    choices.get(choice as usize).copied().flatten()
}

fn default_action(offered: Action, same: bool) -> Option<DropAction> {
    if same && offered.contains(Action::MOVE) {
        Some(DropAction::Move)
    } else if offered.contains(Action::COPY) {
        Some(DropAction::Copy)
    } else if offered.contains(Action::MOVE) {
        Some(DropAction::Move)
    } else if offered.contains(Action::LINK) {
        Some(DropAction::Link)
    } else {
        None
    }
}

// Some X11 backends can still deliver a button release for a drag after
// GtkDragSource::drag_cancel. Never dispatch that drag to a file operation.
thread_local! {
    static REJECTED: gtk::glib::WeakRef<gdk::Drop> = gtk::glib::WeakRef::new();
    static CANCELLED: gtk::glib::WeakRef<gdk::Drag> = gtk::glib::WeakRef::new();
}
pub(super) fn cancel(drag: &gdk::Drag) {
    CANCELLED.with(|cell| cell.set(Some(drag)));
}
pub(super) fn cancel_target(drop: Option<&gdk::Drop>) {
    REJECTED.with(|cell| cell.set(drop));
}
pub(super) fn cancelled(drop: &gdk::Drop) -> bool {
    if REJECTED.with(|cell| cell.upgrade().as_ref() == Some(drop)) {
        return true;
    }
    CANCELLED.with(|cell| {
        cell.upgrade()
            .is_some_and(|drag| drop.drag().as_ref() == Some(&drag))
    })
}
pub fn dispatch_drop(
    target: &gtk::DropTarget,
    files: Vec<gio::File>,
    dest: gio::File,
    deliver: impl FnOnce(Vec<gio::File>, gio::File, DropAction) + 'static,
) -> bool {
    let Some(drop) = target.current_drop() else {
        return false;
    };
    if cancelled(&drop) {
        return false;
    }
    let offered = drop.drag().map_or_else(|| drop.actions(), |d| d.actions());
    let keys = modifiers(target);
    let window = target
        .widget()
        .and_then(|w| w.root())
        .and_downcast::<gtk::Window>();
    resolve_drop(window.as_ref(), files, dest, offered, keys, deliver)
}

/// For tab strips or other targets that don't expose the original GtkDropTarget.
pub fn resolve_drop(
    window: Option<&gtk::Window>,
    mut files: Vec<gio::File>,
    dest: gio::File,
    offered: Action,
    keys: Keys,
    deliver: impl FnOnce(Vec<gio::File>, gio::File, DropAction) + 'static,
) -> bool {
    if files.is_empty() || files.iter().any(|f| f.equal(&dest)) {
        return false;
    }
    let explicit = requested(keys);
    let local = dest.is_native() && files.iter().all(|f| f.is_native());
    if let Some(action) = explicit
        && action != Action::ASK
        && (!offered.contains(action) || (action == Action::LINK && !local))
    {
        return false;
    }
    let window = window.cloned();
    glib::spawn_future_local(async move {
        let action = if dest.has_uri_scheme("trash") {
            Some(DropAction::Move)
        } else if dest.has_uri_scheme("starred") {
            Some(DropAction::Copy)
        } else if explicit == Some(Action::ASK) || offered == Action::ASK {
            let Some(parent) = window else {
                return;
            };
            choose_action(&parent, offered, local).await
        } else if let Some(action) = explicit {
            default_action(action, true)
        } else {
            let same = offered.contains(Action::MOVE)
                && (files.iter().all(|file| file.has_uri_scheme("trash"))
                    || same_filesystem(&files, &dest).await);
            default_action(offered, same)
        };
        let Some(action) = action else { return };
        if action == DropAction::Move {
            files.retain(|file| !file.parent().is_some_and(|parent| parent.equal(&dest)));
        }
        if !files.is_empty() && (action != DropAction::Link || local) {
            deliver(files, dest, action);
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drag_modifier_policy() {
        assert_eq!(requested(Keys::empty()), None);
        assert_eq!(requested(Keys::CONTROL_MASK), Some(Action::COPY));
        assert_eq!(requested(Keys::SHIFT_MASK), Some(Action::MOVE));
        assert_eq!(
            requested(Keys::CONTROL_MASK | Keys::SHIFT_MASK),
            Some(Action::LINK)
        );
        assert_eq!(requested(Keys::ALT_MASK), Some(Action::ASK));
    }
    #[test]
    fn default_policy_respects_source_and_destination() {
        assert_eq!(default_action(drop_actions(), true), Some(DropAction::Move));
        assert_eq!(
            default_action(drop_actions(), false),
            Some(DropAction::Copy)
        );
        assert_eq!(default_action(Action::COPY, true), Some(DropAction::Copy));
        assert_eq!(default_action(Action::empty(), true), None);
    }
}

#[cfg(test)]
mod fs_tests {
    use super::*;
    #[test]
    fn moves_within_volume_and_copies_across_volumes() {
        let temp = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir_in("/dev/shm").ok();
        let src = gio::File::for_path(temp.path());
        glib::MainContext::new().block_on(async {
            assert!(same_filesystem(std::slice::from_ref(&src), &src).await);
            assert!(!same_filesystem(&[src.child("missing")], &src).await);
            if let Some(other) = other {
                use std::os::unix::fs::MetadataExt;
                let dst = gio::File::for_path(other.path());
                let same =
                    temp.path().metadata().unwrap().dev() == other.path().metadata().unwrap().dev();
                assert_eq!(same_filesystem(&[src], &dst).await, same);
            }
        });
    }
}
