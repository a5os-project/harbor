//! A GIO snapshot for the lifetime of a single provider request.
use super::{
    objects::{List, Obj, object, text},
    protocol::Metadata,
};
use glib::{subclass::prelude::*, translate::*};
use gtk::{gio, glib, prelude::*};
use std::{
    cell::{OnceCell, RefCell},
    collections::HashMap,
    ffi::c_char,
    ptr::null_mut,
};

type Text = *const c_char;
type Owned = *mut c_char;
type Location = *mut gio::ffi::GFile;
type Mount = *mut gio::ffi::GMount;

thread_local! {
    static FILES: RefCell<HashMap<String,File>> = RefCell::default();
}

mod imp {
    use super::*;
    #[derive(Default)]
    pub struct File {
        pub location: OnceCell<gio::File>,
        pub info: OnceCell<gio::FileInfo>,
        pub data: RefCell<Metadata>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for File {
        const NAME: &'static str = "HarborProviderFile";
        type Type = super::File;
        type Interfaces = (FileInfo,);
    }
    impl ObjectImpl for File {}
}
glib::wrapper! {pub struct File(ObjectSubclass<imp::File>) @implements FileInfo;}

impl File {
    fn lookup(f: &gio::File) -> Option<Self> {
        FILES.with_borrow(|files| files.get(f.uri().as_str()).cloned())
    }
    pub fn new(f: gio::File) -> Self {
        if let Some(file) = Self::lookup(&f) {
            return file;
        }
        let file = glib::Object::new::<Self>();
        if let Ok(info) = f.query_info(
            "standard::*,access::can-write,time::*",
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        ) {
            file.imp().info.set(info).unwrap();
        }
        let uri = f.uri().to_string();
        file.imp().location.set(f).unwrap();
        FILES.with_borrow_mut(|files| files.insert(uri, file.clone()));
        file
    }
    pub fn location(&self) -> &gio::File {
        self.imp().location.get().unwrap()
    }
    fn info(&self) -> Option<&gio::FileInfo> {
        self.imp().info.get()
    }
    pub fn metadata(&self) -> Metadata {
        self.imp().data.borrow().clone()
    }
    fn content_type(&self) -> glib::GString {
        self.info()
            .and_then(|i| i.content_type())
            .unwrap_or_else(|| "application/octet-stream".into())
    }
    fn attribute(&self, key: &str) -> Option<String> {
        if let Some(val) = self.imp().data.borrow().attributes.get(key) {
            return Some(val.clone());
        }
        let info = self.info()?;
        Some(match key {
            "name" => info.display_name().to_string(),
            "mime_type" | "mime-type" => self.content_type().to_string(),
            "type" => gio::content_type_get_description(&self.content_type()).to_string(),
            "size" if info.attribute_type("standard::size") == gio::FileAttributeType::Uint64 => {
                glib::format_size(info.attribute_uint64("standard::size")).to_string()
            }
            "uri" => self.location().uri().to_string(),
            "where" => self.location().parent()?.parse_name().to_string(),
            _ if info.has_attribute(key) => info.attribute_as_string(key)?.to_string(),
            _ => return None,
        })
    }
}

fn owned(s: impl AsRef<str>) -> Owned {
    s.as_ref().to_glib_full()
}
fn transfer(file: Option<File>) -> Obj {
    file.map(|f| f.upcast::<glib::Object>()).into_glib_ptr()
}

// Keep the public functions and the vtable in sync. The order here is
// the ABI order, including deprecated slots, not alphabetical order.
macro_rules! file_interface {
    ($($name:ident($this:ident $(,$arg:ident:$ty:ty)*) -> $ret:ty $body:block)*) => {
        #[repr(C)]
        #[derive(Clone,Copy)]
        pub struct Vtable {
            base:glib::gobject_ffi::GTypeInterface,
            $($name:Option<unsafe extern "C" fn(Obj,$($ty),*)->$ret>,)*
        }
        unsafe impl InterfaceStruct for Vtable {type Type=FileInterface;}
        pub enum FileInterface{}
        #[glib::object_interface]
        impl ObjectInterface for FileInterface {
            const NAME:&'static str="NautilusFileInfo";
            type Interface=Vtable;
        }
        glib::wrapper! {pub struct FileInfo(ObjectInterface<FileInterface>);}
        unsafe impl IsImplementable<imp::File> for FileInfo {
            fn interface_init(iface:&mut glib::Interface<Self>){
                let table=iface.as_mut();
                $(table.$name=Some($name);)*
            }
        }
        $(#[unsafe(no_mangle)]
        unsafe extern "C" fn $name(ptr:Obj,$($arg:$ty),*)->$ret {
            let $this=unsafe {object::<File>(&ptr)};
            $body
        })*
    }
}

file_interface! {
    nautilus_file_info_is_gone(f)->i32 {f.info().is_none().into_glib()}
    nautilus_file_info_get_name(f)->Owned {owned(f.location().basename().unwrap_or_default().to_string_lossy())}
    nautilus_file_info_get_uri(f)->Owned {owned(f.location().uri())}
    nautilus_file_info_get_parent_uri(f)->Owned {f.location().parent().map_or(null_mut(),|p|owned(p.uri()))}
    nautilus_file_info_get_uri_scheme(f)->Owned {f.location().uri_scheme().map_or(null_mut(),owned)}
    nautilus_file_info_get_mime_type(f)->Owned {owned(f.content_type())}
    nautilus_file_info_is_mime_type(f, mime:Text)->i32 {gio::content_type_is_a(&f.content_type(),unsafe{text(mime)}).into_glib()}
    nautilus_file_info_is_directory(f)->i32 {f.info().is_some_and(|i|i.file_type()==gio::FileType::Directory).into_glib()}
    nautilus_file_info_add_emblem(f, name:Text)->() {
        let name=unsafe{text(name)};
        let mut data=f.imp().data.borrow_mut();
        if !data.emblems.iter().any(|e|e==name){data.emblems.push(name.into());}
    }
    nautilus_file_info_get_string_attribute(f, name:Text)->Owned {f.attribute(unsafe{text(name)}).map_or(null_mut(),owned)}
    nautilus_file_info_add_string_attribute(f, name:Text,value:Text)->() {
        f.imp().data.borrow_mut().attributes.insert(unsafe{text(name)}.into(),unsafe{text(value)}.into());
    }
    nautilus_file_info_invalidate_extension_info(f)->() {*f.imp().data.borrow_mut()=Metadata::default();}
    nautilus_file_info_get_activation_uri(f)->Owned {owned(f.info().and_then(|i|i.attribute_string("standard::target-uri")).unwrap_or_else(||f.location().uri()))}
    nautilus_file_info_get_file_type(f)->i32 {f.info().map_or(gio::FileType::Unknown,|i|i.file_type()).into_glib()}
    nautilus_file_info_get_location(f)->Location {f.location().clone().into_glib_ptr()}
    nautilus_file_info_get_parent_location(f)->Location {f.location().parent().into_glib_ptr()}
    nautilus_file_info_get_parent_info(f)->Obj {transfer(f.location().parent().map(File::new))}
    nautilus_file_info_get_mount(f)->Mount {f.location().find_enclosing_mount(gio::Cancellable::NONE).ok().into_glib_ptr()}
    nautilus_file_info_can_write(f)->i32 {f.info().is_some_and(|i|i.boolean("access::can-write")).into_glib()}
}

#[unsafe(no_mangle)]
extern "C" fn nautilus_file_info_get_type() -> glib::ffi::GType {
    FileInfo::static_type().into_glib()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_file_info_create(location: Location) -> Obj {
    transfer(Some(File::new(unsafe { from_glib_none(location) })))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_file_info_create_for_uri(uri: Text) -> Obj {
    transfer(Some(File::new(gio::File::for_uri(unsafe { text(uri) }))))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_file_info_lookup(location: Location) -> Obj {
    transfer(File::lookup(&unsafe { from_glib_none(location) }))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_file_info_lookup_for_uri(uri: Text) -> Obj {
    transfer(File::lookup(&gio::File::for_uri(unsafe { text(uri) })))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_file_info_list_copy(list: List) -> List {
    let copy: glib::List<glib::Object> = unsafe { glib::List::from_glib_none(list) };
    copy.into_glib_ptr()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_file_info_list_free(list: List) {
    drop(unsafe { glib::List::<glib::Object>::from_glib_full(list) });
}
