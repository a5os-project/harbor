//! A GMount, its GVolume and the parent GDrive have independent capabilities.
//! Keep the actual objects for an action, even if a different device later
//! appears at the same path.
use super::{Event, Places, alert};
use crate::places::{Section, Target};
use gtk::{gio, gio::DriveStartStopType as Kind, glib, prelude::*};
use std::{cell::RefCell, collections::HashSet, rc::Rc};

#[derive(Clone, Copy)]
pub(in crate::places) enum Open {
    Here,
    Tab,
    Window,
    MountOnly,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Mount,
    Unmount,
    EjectMount,
    EjectVolume,
    EjectDrive,
    Start,
    Stop,
    Poll,
}

#[derive(Default)]
struct Capabilities {
    mount: bool,
    encrypted: bool,
    unmount: bool,
    remote: bool,
    eject_mount: bool,
    eject_volume: bool,
    eject_drive: bool,
    kind: Option<Kind>,
    start: bool,
    degraded: bool,
    stop: bool,
    poll: bool,
    empty_reader: bool,
}

impl Capabilities {
    fn actions(&self) -> Vec<(Action, &'static str)> {
        use Action::*;
        // An empty slot can still advertise Eject. Keep an entry point only
        // when the user needs to start the drive or check for media manually.
        if self.empty_reader && !self.start && !self.degraded && !self.poll {
            return Vec::new();
        }
        let mut items = Vec::new();
        if self.mount {
            items.push((
                Mount,
                if self.encrypted {
                    "Unlock and Mount…"
                } else {
                    "Mount"
                },
            ));
        }
        if self.unmount {
            items.push((Unmount, if self.remote { "Disconnect" } else { "Unmount" }));
        }
        if self.start || self.degraded {
            items.push((
                Start,
                match self.kind {
                    _ if self.degraded => "Start Degraded Array…",
                    Some(Kind::Password) => "Unlock…",
                    Some(Kind::Network) => "Connect",
                    Some(Kind::Shutdown) => "Power On",
                    Some(Kind::Multidisk) => "Start Array",
                    _ => "Start Drive",
                },
            ));
        }
        if self.poll {
            items.push((Poll, "Check for Media"));
        }
        // Keep one eject control, preferring the most specific API available.
        if self.eject_mount {
            items.push((EjectMount, "Eject"));
        } else if self.eject_volume {
            items.push((EjectVolume, "Eject"));
        } else if self.eject_drive {
            items.push((EjectDrive, "Eject Drive"));
        }
        if self.stop {
            items.push((
                Stop,
                match self.kind {
                    Some(Kind::Password) => "Lock Drive…",
                    Some(Kind::Network) => "Disconnect Drive…",
                    Some(Kind::Multidisk) => "Stop Array…",
                    _ => "Safely Remove Drive…",
                },
            ));
        }
        items
    }

    fn activation(&self) -> Option<Action> {
        // A normal click must never disconnect a device.
        self.actions()
            .into_iter()
            .map(|(a, _)| a)
            .find(|a| matches!(a, Action::Mount | Action::Start | Action::Poll))
    }

    fn warning(&self, action: Action, siblings: bool) -> Option<&'static str> {
        use Action::*;
        match action {
            Start if self.degraded => {
                Some("One or more disks are missing. Starting the array may put your data at risk.")
            }
            Stop | EjectDrive => Some("This will disconnect all volumes on the drive."),
            EjectMount | EjectVolume if siblings => {
                Some("Other volumes on this drive may also be disconnected.")
            }
            _ => None,
        }
    }

    fn removal(&self) -> Option<(Action, &'static str)> {
        use Action::*;
        let items = self.actions();
        items
            .iter()
            .find(|(a, _)| matches!(a, EjectMount | EjectVolume | EjectDrive))
            .or_else(|| items.iter().find(|(a, _)| matches!(a, Unmount | Stop)))
            .copied()
    }
}

// All windows share the GVolumeMonitor. Suppress duplicate authentication
// prompts and conflicting requests to different partitions of the same drive.
thread_local! {
    static PENDING: RefCell<HashSet<glib::Object>> = RefCell::default();
}

struct Pending(glib::Object);

impl Pending {
    fn begin(key: glib::Object) -> Option<Self> {
        PENDING.with_borrow_mut(|pending| pending.insert(key.clone()).then(|| Self(key)))
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        PENDING.with_borrow_mut(|pending| pending.remove(&self.0));
    }
}

#[derive(Clone)]
pub(in crate::places) struct Device {
    mount: Option<gio::Mount>,
    volume: Option<gio::Volume>,
    drive: Option<gio::Drive>,
}

impl Device {
    pub(in crate::places) fn mounted(mount: gio::Mount) -> Self {
        let volume = mount.volume();
        let drive = mount.drive().or_else(|| volume.as_ref()?.drive());
        Self {
            mount: Some(mount),
            volume,
            drive,
        }
    }

    fn pending(&self) -> Option<Pending> {
        let key = self
            .drive
            .as_ref()
            .map(|d| d.upcast_ref::<glib::Object>())
            .or_else(|| self.volume.as_ref().map(|v| v.upcast_ref()))
            .or_else(|| self.mount.as_ref().map(|m| m.upcast_ref()))?;
        Pending::begin(key.clone())
    }

    fn capabilities(&self) -> Capabilities {
        let mount = self.mount.as_ref();
        let volume = self.volume.as_ref();
        let drive = self.drive.as_ref();
        let kind = drive.map(|d| d.start_stop_type());
        let start = drive.is_some_and(|d| d.can_start());
        let bare_drive = drive.filter(|_| mount.is_none() && volume.is_none());
        let empty_reader = bare_drive.is_some_and(|d| d.is_media_removable() && !d.has_media());
        Capabilities {
            mount: mount.is_none()
                && volume.is_some_and(|v| v.get_mount().is_none() && v.can_mount()),
            encrypted: kind == Some(Kind::Password)
                || volume.is_some_and(|v| {
                    v.symbolic_icon()
                        .downcast::<gio::ThemedIcon>()
                        .is_ok_and(|icon| {
                            icon.names().iter().any(|name| name.contains("encrypted"))
                        })
                }),
            unmount: mount.is_some_and(|m| m.can_unmount()),
            remote: mount.is_some_and(|m| !m.default_location().is_native()),
            eject_mount: mount.is_some_and(|m| m.can_eject()),
            eject_volume: volume.is_some_and(|v| v.can_eject()),
            eject_drive: drive.is_some_and(|d| d.can_eject()),
            kind,
            start,
            degraded: !start && drive.is_some_and(|d| d.can_start_degraded()),
            stop: drive.is_some_and(|d| d.can_stop()),
            empty_reader,
            poll: bare_drive.is_some_and(|d| {
                d.can_poll_for_media() && !(empty_reader && d.is_media_check_automatic())
            }),
        }
    }

    async fn run(&self, action: Action, parent: &gtk::Window) -> Result<(), glib::Error> {
        use Action::*;
        let flags = gio::MountUnmountFlags::NONE;
        let op = gtk::MountOperation::new(Some(parent));
        let op = Some(&op);
        match (action, &self.mount, &self.volume, &self.drive) {
            (Mount, _, Some(v), _) => v.mount_future(gio::MountMountFlags::NONE, op).await,
            (Unmount, Some(m), _, _) => m.unmount_with_operation_future(flags, op).await,
            (EjectMount, Some(m), _, _) => m.eject_with_operation_future(flags, op).await,
            (EjectVolume, _, Some(v), _) => v.eject_with_operation_future(flags, op).await,
            (EjectDrive, _, _, Some(d)) => d.eject_with_operation_future(flags, op).await,
            (Start, _, _, Some(d)) => d.start_future(gio::DriveStartFlags::NONE, op).await,
            (Stop, _, _, Some(d)) => d.stop_future(flags, op).await,
            (Poll, _, _, Some(d)) => d.poll_for_media_future().await,
            _ => Err(glib::Error::new(
                gio::IOErrorEnum::NotFound,
                "The device is no longer available.",
            )),
        }
    }
}

impl Places {
    pub(in crate::places) fn add_unmounted_devices(&self, monitor: &gio::VolumeMonitor) {
        for volume in monitor
            .volumes()
            .into_iter()
            .filter(|v| v.get_mount().is_none())
        {
            let device = Device {
                mount: None,
                volume: Some(volume.clone()),
                drive: volume.drive(),
            };
            self.unmounted_row(&volume.name(), volume.symbolic_icon(), device);
        }
        // Some drives need to start, unlock or scan before they expose a volume.
        for drive in monitor
            .connected_drives()
            .into_iter()
            .filter(|d| !d.has_volumes())
        {
            let device = Device {
                mount: None,
                volume: None,
                drive: Some(drive.clone()),
            };
            self.unmounted_row(&drive.name(), drive.symbolic_icon(), device);
        }
    }

    fn unmounted_row(&self, name: &str, icon: gio::Icon, device: Device) {
        let caps = device.capabilities();
        let actions = caps.actions();
        if actions.is_empty() {
            return;
        }
        let (row, body) = self.row(name, icon, Target::Device(device.clone()), Section::Devices);
        let primary = caps.activation();
        row.set_activatable(primary.is_some());
        if let Some((_, label)) = actions.iter().find(|(a, _)| Some(*a) == primary) {
            row.set_tooltip_text(Some(label));
        }
        self.device_button(&body, &device, &caps);
    }

    pub(in crate::places) fn mounted_button(&self, body: &gtk::Box, mount: gio::Mount) {
        let device = Device::mounted(mount);
        self.device_button(body, &device, &device.capabilities());
    }

    fn device_button(&self, body: &gtk::Box, device: &Device, caps: &Capabilities) {
        let Some((action, label)) = caps.removal() else {
            return;
        };
        let button = gtk::Button::builder()
            .icon_name("media-eject-symbolic")
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .tooltip_text(label)
            .build();
        let weak = Rc::downgrade(&self.0);
        let device = device.clone();
        button.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                Self(state).perform(&device, action, Open::Here);
            }
        });
        body.append(&button);
    }

    pub(in crate::places) fn device_menu(
        &self,
        pop: &gtk::Popover,
        body: &gtk::Box,
        device: &Device,
    ) {
        let caps = device.capabilities();
        if caps.mount {
            for (name, open) in [
                ("Open in New Tab", Open::Tab),
                ("Open in New Window", Open::Window),
            ] {
                let device = device.clone();
                self.menu_button(pop, body, name, move |s| s.activate_device(&device, open));
            }
        }
        for (action, label) in caps.actions() {
            let device = device.clone();
            self.menu_button(pop, body, label, move |s| {
                s.perform(&device, action, Open::MountOnly)
            });
        }
    }

    pub(in crate::places) fn activate_device(&self, device: &Device, open: Open) {
        if let Some(action) = device.capabilities().activation()
            && (matches!(open, Open::Here) || action == Action::Mount)
        {
            self.perform(device, action, open);
        }
    }

    fn perform(&self, device: &Device, action: Action, open: Open) {
        let Some(parent) = self.0.window.upgrade() else {
            return;
        };
        let weak = Rc::downgrade(&self.0);
        let device = device.clone();
        glib::spawn_future_local(async move {
            use Action::*;
            let Some(_pending) = device.pending() else {
                return;
            };
            let caps = device.capabilities();
            let Some((_, label)) = caps.actions().into_iter().find(|(a, _)| *a == action) else {
                return;
            };
            if let Some(drive) = &device.drive
                && let Some(detail) = caps.warning(action, drive.volumes().len() > 1)
            {
                let verb = label.trim_end_matches('…');
                let confirm = gtk::AlertDialog::builder()
                    .message(format!("{verb} — {}?", drive.name()))
                    .detail(detail)
                    .buttons(["Cancel", verb])
                    .default_button(0)
                    .cancel_button(0)
                    .build();
                if confirm.choose_future(Some(&parent)).await != Ok(1)
                    || !device.capabilities().actions().contains(&(action, label))
                {
                    return;
                }
            }
            if let Err(e) = device.run(action, &parent).await
                && !(action == Mount && e.matches(gio::IOErrorEnum::AlreadyMounted))
            {
                if !e.matches(gio::IOErrorEnum::FailedHandled)
                    && !e.matches(gio::IOErrorEnum::Cancelled)
                {
                    alert(&parent, e.message());
                }
                return;
            }
            let Some(state) = weak.upgrade() else { return };
            let places = Self(state);
            places.queue_devices();
            if action == Mount
                && let Some(mount) = device.volume.as_ref().and_then(|v| v.get_mount())
            {
                let file = mount.default_location();
                match open {
                    Open::Here => places.emit(Event::Open(file)),
                    Open::Tab => places.emit(Event::Tab(file)),
                    Open::Window => places.emit(Event::Window(file)),
                    Open::MountOnly => {}
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Action::*, *};

    #[test]
    fn duplicate_operations_wait_for_the_previous_request_to_finish() {
        let disk = gio::SimpleAction::new("disk", None).upcast::<glib::Object>();
        let other = gio::SimpleAction::new("other", None).upcast::<glib::Object>();
        let guard = Pending::begin(disk.clone()).unwrap();
        assert!(Pending::begin(disk.clone()).is_none());
        assert!(Pending::begin(other).is_some());
        drop(guard);
        assert!(Pending::begin(disk).is_some());
    }

    #[test]
    fn encrypted_volumes_and_drives_with_no_visible_volume_have_an_entry_point() {
        let volume = Capabilities {
            mount: true,
            encrypted: true,
            eject_volume: true,
            ..Default::default()
        };
        assert_eq!(volume.activation(), Some(Mount));
        assert_eq!(
            volume.actions(),
            [(Mount, "Unlock and Mount…"), (EjectVolume, "Eject")]
        );
        let mut drive = Capabilities {
            kind: Some(Kind::Password),
            start: true,
            ..Default::default()
        };
        assert_eq!(drive.actions(), [(Start, "Unlock…")]);
        drive.start = false;
        drive.stop = true;
        assert_eq!(drive.activation(), None);
        assert_eq!(drive.removal(), Some((Stop, "Lock Drive…")));
        assert!(drive.warning(Stop, false).is_some());
    }

    #[test]
    fn unmount_is_separate_from_eject_and_only_one_eject_api_is_offered() {
        let mut caps = Capabilities {
            unmount: true,
            eject_mount: true,
            eject_volume: true,
            eject_drive: true,
            stop: true,
            ..Default::default()
        };
        assert_eq!(
            caps.actions(),
            [
                (Unmount, "Unmount"),
                (EjectMount, "Eject"),
                (Stop, "Safely Remove Drive…")
            ]
        );
        assert!(caps.warning(EjectMount, true).is_some());
        assert!(caps.warning(Unmount, true).is_none());
        caps.eject_mount = false;
        assert_eq!(caps.removal(), Some((EjectVolume, "Eject")));
        caps.eject_volume = false;
        assert_eq!(caps.removal(), Some((EjectDrive, "Eject Drive")));
        assert!(caps.warning(EjectDrive, false).is_some());
        assert!(caps.activation().is_none());
    }

    #[test]
    fn empty_reader_does_not_get_a_row_just_for_eject() {
        let mut reader = Capabilities {
            empty_reader: true,
            eject_drive: true,
            ..Default::default()
        };
        assert!(reader.actions().is_empty());
        reader.empty_reader = false;
        assert_eq!(reader.removal(), Some((EjectDrive, "Eject Drive")));
        reader.empty_reader = true;
        reader.start = true;
        assert_eq!(reader.activation(), Some(Start));
    }

    #[test]
    fn network_disconnect_and_idle_media_scan_never_trigger_drive_removal() {
        let remote = Capabilities {
            unmount: true,
            remote: true,
            ..Default::default()
        };
        assert_eq!(remote.removal(), Some((Unmount, "Disconnect")));
        let optical = Capabilities {
            empty_reader: true,
            poll: true,
            eject_drive: true,
            ..Default::default()
        };
        assert_eq!(optical.activation(), Some(Poll));
        assert_eq!(optical.removal(), Some((EjectDrive, "Eject Drive")));
        assert!(Capabilities::default().actions().is_empty());
    }

    #[test]
    fn starting_a_degraded_array_has_a_separate_warning() {
        let mut raid = Capabilities {
            kind: Some(Kind::Multidisk),
            degraded: true,
            ..Default::default()
        };
        assert_eq!(raid.actions(), [(Start, "Start Degraded Array…")]);
        assert!(raid.warning(Start, false).is_some());
        raid.degraded = false;
        raid.start = true;
        assert_eq!(raid.actions(), [(Start, "Start Array")]);
        assert!(raid.warning(Start, false).is_none());
    }
}
