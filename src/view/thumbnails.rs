//! Optional GNOME desktop thumbnails. The factory uses the system thumbnailers
//! and the freedesktop cache. Missing libraries or unsupported types leave the
//! original file icon in place. No file path is interpolated into a command.
use gtk::{gdk, gdk_pixbuf, gio, glib, graphene, gsk, prelude::*};
use std::{cell::RefCell, collections::VecDeque, thread::LocalKey};

pub(super) enum Frame {
    Icon,
    Media,
    Page,
}

impl Frame {
    pub(super) fn for_mime(mime: &str) -> Self {
        if mime.starts_with("image/") || mime.starts_with("video/") {
            Self::Media
        } else {
            Self::Page
        }
    }

    // Clip the actual content, not the square GtkImage allocation. Keep whole
    // pages visible and limit media cropping to a quarter of the long edge.
    fn paintable(&self, texture: &gdk::Texture, size: f32) -> gdk::Paintable {
        if matches!(self, Self::Icon) {
            return texture.clone().upcast();
        }
        let w = texture.width() as f32;
        let h = texture.height() as f32;
        let mut scale = size / w.max(h);
        if matches!(self, Self::Media) {
            scale = (0.75 * size / w.min(h)).clamp(scale, scale * 4. / 3.);
        }
        let centered = |width: f32, height: f32| {
            graphene::Rect::new((size - width) / 2., (size - height) / 2., width, height)
        };
        let content = centered(w * scale, h * scale);
        let bounds = centered(content.width().min(size), content.height().min(size));
        let snapshot = gtk::Snapshot::new();
        let clip = gsk::RoundedRect::from_rect(bounds, size * 0.11);
        snapshot.push_rounded_clip(&clip);
        snapshot.append_texture(texture, &content);
        snapshot.pop();
        snapshot.append_border(
            &clip,
            &[1.; 4],
            &[gdk::RGBA::new(0.13, 0.13, 0.18, 0.16); 4],
        );
        snapshot
            .to_paintable(Some(&graphene::Size::new(size, size)))
            .unwrap()
    }
}

// GTK may bind hundreds of cells at once. Queue before opening a file so
// slow decoders cannot hold a descriptor and stream for every bound cell.
// Generated thumbnails have their own queue, so an external thumbnailer
// cannot hold up direct reads from the cache or the image folder.
struct Queue<T> {
    waiting: VecDeque<(glib::WeakRef<gtk::Image>, T)>,
    active: usize,
}

impl<T: 'static> Queue<T> {
    const fn new() -> Self {
        Self {
            waiting: VecDeque::new(),
            active: 0,
        }
    }

    fn submit(
        queue: &'static LocalKey<RefCell<Self>>,
        limit: usize,
        icon: &gtk::Image,
        job: T,
        run: impl AsyncFn(glib::WeakRef<gtk::Image>, T) + 'static,
    ) {
        let start = queue.with_borrow_mut(|q| {
            if q.waiting.len() >= 256 && q.waiting.len().is_multiple_of(256) {
                q.waiting.retain(|(icon, _)| icon.upgrade().is_some());
            }
            q.waiting.push_back((icon.downgrade(), job));
            if q.active >= limit {
                return false;
            }
            q.active += 1;
            true
        });
        if start {
            glib::spawn_future_local(async move {
                while let Some((weak, job)) = queue.with_borrow_mut(|q| q.waiting.pop_front()) {
                    if weak.upgrade().is_some() {
                        run(weak, job).await;
                    }
                }
                queue.with_borrow_mut(|q| q.active -= 1);
            });
        }
    }
}

const DECODERS: usize = 4;
pub(super) fn load(icon: &gtk::Image, file: gio::File, size: i32, frame: Frame) {
    thread_local! {
        static DECODES: RefCell<Queue<(gio::File, i32, Frame)>> = const { RefCell::new(Queue::new()) };
    }
    Queue::submit(
        &DECODES,
        DECODERS,
        icon,
        (file, size, frame),
        async |weak, (file, size, frame)| {
            let Ok(input) = file.read_future(glib::Priority::LOW).await else {
                return;
            };
            let Some(scale) = weak.upgrade().map(|icon| icon.scale_factor()) else {
                return;
            };
            // Decode enough pixels for both HiDPI and the modest center crop.
            let pixels = if matches!(frame, Frame::Media) {
                size * scale * 4 / 3
            } else {
                size * scale
            };
            if let Ok(pixbuf) =
                gdk_pixbuf::Pixbuf::from_stream_at_scale_future(&input, pixels, pixels, true).await
                && let Some(icon) = weak.upgrade()
            {
                let image = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
                let texture = gdk::Texture::for_pixbuf(&image);
                icon.set_paintable(Some(&frame.paintable(&texture, size as f32)));
            }
        },
    );
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod native {
    use gtk::{gdk_pixbuf, gio, glib, glib::translate::from_glib_full, prelude::*};
    use libloading::Library;
    use std::{
        ffi::{CString, c_char, c_int},
        ptr,
        sync::OnceLock,
    };

    // libgnome-desktop-4.so.2 uses a 64-bit time_t on supported Linux targets.
    type Object = *mut glib::gobject_ffi::GObject;
    type Text = *const c_char;
    type Image = *mut gdk_pixbuf::ffi::GdkPixbuf;
    type Cancel = *mut gio::ffi::GCancellable;
    type Error = *mut *mut glib::ffi::GError;
    type New = unsafe extern "C" fn(c_int) -> Object;
    type Lookup = unsafe extern "C" fn(Object, Text, i64) -> *mut c_char;
    type Can = unsafe extern "C" fn(Object, Text, Text, i64) -> c_int;
    type Generate = unsafe extern "C" fn(Object, Text, Text, Cancel, Error) -> Image;
    type Save = unsafe extern "C" fn(Object, Image, Text, i64, Cancel, Error) -> c_int;

    pub(super) struct Factory {
        object: glib::Object,
        lookup: Lookup,
        can: Can,
        generate: Generate,
        save: Save,
        _library: Library,
    }

    // SAFETY: GNOME documents these four operations as thread-safe. The
    // factory is created on the main thread and held in a static. No other
    // GObject operations are exposed to workers. The library stays loaded.
    unsafe impl Sync for Factory {}
    unsafe impl Send for Factory {}

    impl Factory {
        pub(super) fn get() -> Option<&'static Self> {
            static FACTORY: OnceLock<Option<Factory>> = OnceLock::new();
            if !gtk::is_initialized_main_thread() {
                return None;
            }
            FACTORY.get_or_init(Self::load).as_ref()
        }

        fn load() -> Option<Self> {
            // SAFETY: symbols and signatures are for this SONAME only. The
            // constructor returns one owned GObject reference (size LARGE).
            unsafe {
                let lib = Library::new("libgnome-desktop-4.so.2").ok()?;
                let new = *lib
                    .get::<New>(b"gnome_desktop_thumbnail_factory_new")
                    .ok()?;
                let lookup = *lib
                    .get::<Lookup>(b"gnome_desktop_thumbnail_factory_lookup")
                    .ok()?;
                let can = *lib
                    .get::<Can>(b"gnome_desktop_thumbnail_factory_can_thumbnail")
                    .ok()?;
                let generate = *lib
                    .get::<Generate>(b"gnome_desktop_thumbnail_factory_generate_thumbnail")
                    .ok()?;
                let save = *lib
                    .get::<Save>(b"gnome_desktop_thumbnail_factory_save_thumbnail")
                    .ok()?;
                let raw = new(1);
                if raw.is_null() {
                    return None;
                }
                Some(Self {
                    object: from_glib_full(raw),
                    lookup,
                    can,
                    generate,
                    save,
                    _library: lib,
                })
            }
        }

        pub(super) fn render(&self, uri: &str, mime: &str, mtime: i64) -> Option<glib::GString> {
            let uri = CString::new(uri).ok()?;
            let mime = CString::new(mime).ok()?;
            let obj = self.object.as_ptr();
            // SAFETY: strings and the factory outlive these synchronous calls.
            // lookup and generate both return owned values. GLib accepts NULL
            // for optional cancellables and error outputs.
            unsafe {
                let lookup = || {
                    let path = (self.lookup)(obj, uri.as_ptr(), mtime);
                    if path.is_null() {
                        None
                    } else {
                        Some(from_glib_full(path))
                    }
                };
                if let Some(path) = lookup() {
                    return Some(path);
                }
                if (self.can)(obj, uri.as_ptr(), mime.as_ptr(), mtime) == 0 {
                    return None;
                }
                let raw = (self.generate)(
                    obj,
                    uri.as_ptr(),
                    mime.as_ptr(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                if raw.is_null() {
                    return None;
                }
                let image: gdk_pixbuf::Pixbuf = from_glib_full(raw);
                if (self.save)(
                    obj,
                    image.as_ptr(),
                    uri.as_ptr(),
                    mtime,
                    ptr::null_mut(),
                    ptr::null_mut(),
                ) == 0
                {
                    return None;
                }
                lookup()
            }
        }
    }
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub(super) fn enqueue(icon: &gtk::Image, file: &gio::File, size: i32, mime: &str, mtime: i64) {
    struct Job {
        uri: String,
        mime: String,
        size: i32,
        mtime: i64,
    }
    thread_local! {
        static GENERATE: RefCell<Queue<Job>> = const { RefCell::new(Queue::new()) };
    }
    let Some(factory) = native::Factory::get() else {
        return;
    };
    let job = Job {
        uri: file.uri().to_string(),
        mime: mime.to_owned(),
        size,
        mtime,
    };
    Queue::submit(&GENERATE, 2, icon, job, async move |icon, job| {
        let Job {
            uri,
            mime,
            size,
            mtime,
        } = job;
        let frame = Frame::for_mime(&mime);
        let result = gio::spawn_blocking(move || factory.render(&uri, &mime, mtime)).await;
        if let Ok(Some(path)) = result
            && let Some(icon) = icon.upgrade()
        {
            load(&icon, gio::File::for_path(path), size, frame);
        }
    });
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
pub(super) fn enqueue(_: &gtk::Image, _: &gio::File, _: i32, _: &str, _: i64) {}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires HARBOR_VIEW_FIXTURE=1 in a private GTK session"]
fn many_thumbnails_bound_open_streams() {
    use std::{
        fs,
        time::{Duration, Instant},
    };
    assert_eq!(std::env::var("HARBOR_VIEW_FIXTURE").as_deref(), Ok("1"));
    gtk::init().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("photo.png");
    let source = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 320, 240).unwrap();
    source.fill(0x235687ff);
    source.savev(&path, "png", &[]).unwrap();
    let file = gio::File::for_path(&path);
    // Missing files and recycled cells must not exhaust the workers.
    let missing = gtk::Image::new();
    let gone = gio::File::for_path(tmp.path().join("gone"));
    let icons: Vec<_> = (0..512)
        .map(|_| {
            load(&missing, gone.clone(), 48, Frame::Media);
            load(&gtk::Image::new(), file.clone(), 48, Frame::Media);
            let icon = gtk::Image::new();
            load(&icon, file.clone(), 48, Frame::Media);
            icon
        })
        .collect();
    let start = Instant::now();
    while icons.iter().any(|icon| icon.paintable().is_none()) {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "Thumbnail queue stalled"
        );
        glib::MainContext::default().iteration(true);
        let active = fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .filter_map(|fd| fs::read_link(fd.path()).ok())
            .filter(|target| *target == path)
            .count();
        assert!(active <= DECODERS, "{active} simultaneous image streams");
    }
    assert!(missing.paintable().is_none());
}
