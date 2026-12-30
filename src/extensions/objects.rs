//! GTK-facing data objects for the public 4.1 extension contracts. All
//! allocations are owned by the extension worker, never by the browser.
use glib::{subclass::prelude::*, translate::*};
use gtk::{gio, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_char},
    sync::OnceLock,
};

mod column {
    use super::*;
    #[derive(Default, glib::Properties)]
    #[properties(wrapper_type=super::Column)]
    pub struct Column {
        #[property(get, set)]
        name: RefCell<String>,
        #[property(get, set)]
        attribute: RefCell<String>,
        #[property(get=Self::quark, name="attribute-q", type=u32)]
        _quark: std::marker::PhantomData<u32>,
        #[property(get, set)]
        label: RefCell<String>,
        #[property(get, set)]
        description: RefCell<String>,
        #[property(get, set)]
        visible: Cell<bool>,
        #[property(get, set)]
        default_sort_order: Cell<bool>,
        #[property(get, set, minimum = 0.0, maximum = 1.0)]
        xalign: Cell<f32>,
    }
    impl Column {
        fn quark(&self) -> u32 {
            glib::Quark::from_str(self.attribute.borrow().as_str()).into_glib()
        }
    }
    #[glib::object_subclass]
    impl ObjectSubclass for Column {
        const NAME: &'static str = "NautilusColumn";
        type Type = super::Column;
    }
    #[glib::derived_properties]
    impl ObjectImpl for Column {}

    #[derive(Default)]
    pub struct Menu {
        pub items: RefCell<Vec<super::MenuItem>>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for Menu {
        const NAME: &'static str = "NautilusMenu";
        type Type = super::Menu;
    }
    impl ObjectImpl for Menu {}
}
mod menu {
    use super::*;
    #[derive(glib::Properties, Default)]
    #[properties(wrapper_type=super::MenuItem)]
    pub struct MenuItem {
        #[property(get, set)]
        name: RefCell<String>,
        #[property(get, set)]
        label: RefCell<String>,
        #[property(get, set, nullable)]
        tip: RefCell<Option<String>>,
        #[property(get, set, nullable)]
        icon: RefCell<Option<String>>,
        #[property(get, set)]
        priority: Cell<bool>,
        #[property(get, set, default = true, construct)]
        sensitive: Cell<bool>,
        #[property(get, set, nullable)]
        menu: RefCell<Option<super::Menu>>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for MenuItem {
        const NAME: &'static str = "NautilusMenuItem";
        type Type = super::MenuItem;
    }
    #[glib::derived_properties]
    impl ObjectImpl for MenuItem {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIG: OnceLock<Vec<glib::subclass::Signal>> = OnceLock::new();
            SIG.get_or_init(|| vec![glib::subclass::Signal::builder("activate").build()])
        }
    }
}
mod property {
    use super::*;
    #[derive(glib::Properties, Default)]
    #[properties(wrapper_type=super::Property)]
    pub struct Property {
        #[property(get, set)]
        pub name: RefCell<glib::GString>,
        #[property(get, set)]
        pub value: RefCell<glib::GString>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for Property {
        const NAME: &'static str = "NautilusPropertiesItem";
        type Type = super::Property;
    }
    #[glib::derived_properties]
    impl ObjectImpl for Property {}
}
mod model {
    use super::*;
    #[derive(glib::Properties, Default)]
    #[properties(wrapper_type=super::Model)]
    pub struct Model {
        #[property(get, set)]
        pub title: RefCell<glib::GString>,
        #[property(get, set)]
        pub model: RefCell<Option<gio::ListModel>>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for Model {
        const NAME: &'static str = "NautilusPropertiesModel";
        type Type = super::Model;
    }
    #[glib::derived_properties]
    impl ObjectImpl for Model {}
}

glib::wrapper! { pub struct Column(ObjectSubclass<column::Column>); }
glib::wrapper! { pub struct Menu(ObjectSubclass<column::Menu>); }
glib::wrapper! { pub struct MenuItem(ObjectSubclass<menu::MenuItem>); }
glib::wrapper! { pub struct Property(ObjectSubclass<property::Property>); }
glib::wrapper! { pub struct Model(ObjectSubclass<model::Model>); }

impl Menu {
    pub fn children(&self) -> Vec<MenuItem> {
        self.imp().items.borrow().clone()
    }
}

// As in the GObject ABI, the caller keeps borrowed inputs alive throughout
// the call. Constructors transfer one full reference. String accessors below
// borrow the object's GString until its next mutation.
type Text = *const c_char;
pub type Obj = *mut glib::gobject_ffi::GObject;
pub type List = *mut glib::ffi::GList;

pub unsafe fn text<'a>(s: Text) -> &'a str {
    if s.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(s) }.to_str().unwrap_or_default()
}

pub unsafe fn object<T: IsA<glib::Object>>(obj: &Obj) -> &T {
    // The object's pointer is itself the transparent glib-rs wrapper.
    unsafe { glib::Object::from_glib_ptr_borrow(obj) }
        .downcast_ref::<T>()
        .expect("Invalid extension object type")
}

macro_rules! export_type {
    ($fn:ident,$obj:ty) => {
        #[unsafe(no_mangle)]
        extern "C" fn $fn() -> glib::ffi::GType {
            <$obj>::static_type().into_glib()
        }
    };
}

export_type!(nautilus_column_get_type, Column);
export_type!(nautilus_menu_get_type, Menu);
export_type!(nautilus_menu_item_get_type, MenuItem);
export_type!(nautilus_properties_item_get_type, Property);
export_type!(nautilus_properties_model_get_type, Model);

#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_column_new(
    name: Text,
    attr: Text,
    label: Text,
    description: Text,
) -> Obj {
    unsafe {
        glib::Object::builder::<Column>()
            .property("name", text(name))
            .property("attribute", text(attr))
            .property("label", text(label))
            .property("description", text(description))
            .build()
            .upcast::<glib::Object>()
            .into_glib_ptr()
    }
}
#[unsafe(no_mangle)]
extern "C" fn nautilus_menu_new() -> Obj {
    glib::Object::new::<Menu>()
        .upcast::<glib::Object>()
        .into_glib_ptr()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_menu_item_new(name: Text, label: Text, tip: Text, icon: Text) -> Obj {
    unsafe {
        glib::Object::builder::<MenuItem>()
            .property("name", text(name))
            .property("label", text(label))
            .property("tip", (!tip.is_null()).then(|| text(tip)))
            .property("icon", (!icon.is_null()).then(|| text(icon)))
            .build()
            .upcast::<glib::Object>()
            .into_glib_ptr()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_menu_item_set_submenu(item: Obj, menu: Obj) {
    unsafe {
        let menu = from_glib_full::<_, Option<glib::Object>>(menu);
        object::<MenuItem>(&item).set_property("menu", menu);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_menu_item_activate(item: Obj) {
    unsafe { object::<MenuItem>(&item) }.emit_by_name::<()>("activate", &[]);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_menu_append_item(menu: Obj, item: Obj) {
    unsafe {
        object::<Menu>(&menu)
            .imp()
            .items
            .borrow_mut()
            .push(object::<MenuItem>(&item).clone());
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_menu_get_items(menu: Obj) -> List {
    let children = unsafe { object::<Menu>(&menu) }.children();
    let mut list = std::ptr::null_mut();
    for child in children.into_iter().rev() {
        let ptr: Obj = child.upcast::<glib::Object>().into_glib_ptr();
        list = unsafe { glib::ffi::g_list_prepend(list, ptr.cast()) };
    }
    list
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_menu_item_list_free(items: List) {
    drop(unsafe { glib::List::<glib::Object>::from_glib_full(items) });
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_properties_item_new(name: Text, value: Text) -> Obj {
    unsafe {
        glib::Object::builder::<Property>()
            .property("name", text(name))
            .property("value", text(value))
            .build()
            .upcast::<glib::Object>()
            .into_glib_ptr()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_properties_item_get_name(item: Obj) -> Text {
    unsafe { object::<Property>(&item) }
        .imp()
        .name
        .borrow()
        .as_ptr()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_properties_item_get_value(item: Obj) -> Text {
    unsafe { object::<Property>(&item) }
        .imp()
        .value
        .borrow()
        .as_ptr()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_properties_model_new(
    title: Text,
    model: *mut gio::ffi::GListModel,
) -> Obj {
    unsafe {
        let model: gio::ListModel = from_glib_none(model);
        glib::Object::builder::<Model>()
            .property("title", text(title))
            .property("model", model)
            .build()
            .upcast::<glib::Object>()
            .into_glib_ptr()
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_properties_model_get_title(model: Obj) -> Text {
    unsafe { object::<Model>(&model) }
        .imp()
        .title
        .borrow()
        .as_ptr()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_properties_model_set_title(model: Obj, title: Text) {
    unsafe { object::<Model>(&model).set_property("title", text(title)) };
}
#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_properties_model_get_model(model: Obj) -> *mut gio::ffi::GListModel {
    unsafe { object::<Model>(&model) }
        .imp()
        .model
        .borrow()
        .as_ref()
        .map_or(std::ptr::null_mut(), |m| m.as_ptr())
}
