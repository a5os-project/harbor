//! Native provider vtables. Each call runs in the disposable worker and
//! providers receive borrowed references unless the public API transfers them.
use super::{
    file::File,
    objects::{List, Obj, object},
};
use glib::{subclass::prelude::*, translate::*};
use gtk::{glib, prelude::*};
use std::{
    ptr::null_mut,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicI32, Ordering},
    },
    time::{Duration, Instant},
};

type Closure = *mut glib::gobject_ffi::GClosure;
type Handle = glib::ffi::gpointer;

macro_rules! provider {
    ($module:ident,$ty:ident,$export:ident,[$($signal:literal),*],$($fn:ident($($arg:ident:$arg_ty:ty),*) -> $ret:ty = $default:expr;)*) => {
        mod $module {
            use super::*;
            #[repr(C)]
            #[derive(Clone,Copy)]
            pub struct Vtable {
                base:glib::gobject_ffi::GTypeInterface,
                $(pub $fn:Option<unsafe extern "C" fn(Obj,$($arg_ty),*)->$ret>,)*
            }
            unsafe impl InterfaceStruct for Vtable {type Type=Provider;}
            pub enum Provider{}
            #[glib::object_interface]
            impl ObjectInterface for Provider {
                const NAME:&'static str=concat!("Nautilus",stringify!($ty));
                type Interface=Vtable;
                type Prerequisites=(glib::Object,);
                fn signals()->&'static [glib::subclass::Signal]{
                    static SIGNALS:OnceLock<Vec<glib::subclass::Signal>>=OnceLock::new();
                    SIGNALS.get_or_init(||vec![$(glib::subclass::Signal::builder($signal).build()),*])
                }
            }
        }
        glib::wrapper! {pub struct $ty(ObjectInterface<$module::Provider>);}
        #[unsafe(no_mangle)]
        extern "C" fn $export()->glib::ffi::GType {$ty::static_type().into_glib()}
        $(#[unsafe(no_mangle)]
        pub unsafe extern "C" fn $fn(obj:Obj,$($arg:$arg_ty),*)->$ret {
            let provider=unsafe{object::<glib::Object>(&obj)};
            let Some(iface)=glib::Interface::<$ty>::from_class(provider.class()) else{return $default};
            let Some(func)=iface.as_ref().$fn else{return $default};
            unsafe{func(obj,$($arg),*)}
        })*
    }
}

provider! {menu,MenuProvider,nautilus_menu_provider_get_type,["items-updated"],
    nautilus_menu_provider_get_file_items(files:List)->List=null_mut();
    nautilus_menu_provider_get_background_items(folder:Obj)->List=null_mut();
}
provider! {properties,PropertiesModelProvider,nautilus_properties_model_provider_get_type,[],
    nautilus_properties_model_provider_get_models(files:List)->List=null_mut();
}
provider! {column,ColumnProvider,nautilus_column_provider_get_type,[],
    nautilus_column_provider_get_columns()->List=null_mut();
}
provider! {info,InfoProvider,nautilus_info_provider_get_type,[],
    nautilus_info_provider_update_file_info(file:Obj,callback:Closure,handle:*mut Handle)->i32=1;
    nautilus_info_provider_cancel_update(handle:Handle)->()=Default::default();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_menu_provider_emit_items_updated_signal(provider: Obj) {
    unsafe { object::<glib::Object>(&provider) }.emit_by_name::<()>("items-updated", &[]);
}

#[derive(Clone, Copy, Debug, glib::Enum)]
#[enum_type(name = "NautilusOperationResult")]
#[repr(i32)]
enum ResultCode {
    #[enum_value(name = "NAUTILUS_OPERATION_COMPLETE")]
    Complete = 0,
    #[enum_value(name = "NAUTILUS_OPERATION_FAILED")]
    Failed = 1,
    #[enum_value(name = "NAUTILUS_OPERATION_IN_PROGRESS")]
    InProgress = 2,
}
#[unsafe(no_mangle)]
extern "C" fn nautilus_operation_result_get_type() -> glib::ffi::GType {
    ResultCode::static_type().into_glib()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn nautilus_info_provider_update_complete_invoke(
    callback: Closure,
    provider: Obj,
    handle: Handle,
    code: i32,
) {
    let callback: glib::Closure = unsafe { from_glib_none(callback) };
    let provider = unsafe { object::<glib::Object>(&provider) };
    let code = match code {
        0 => ResultCode::Complete,
        2 => ResultCode::InProgress,
        _ => ResultCode::Failed,
    };
    unsafe {
        callback.invoke_with_values(
            glib::Type::UNIT,
            &[provider.to_value(), handle.to_value(), code.to_value()],
        );
    }
}

pub fn update(provider: &glib::Object, file: &File, deadline: Instant) -> bool {
    let status = Arc::new(AtomicI32::new(2));
    let state = status.clone();
    let callback = glib::Closure::new(move |args| {
        let code = args
            .get(2)
            .and_then(|v| v.get::<ResultCode>().ok())
            .unwrap_or(ResultCode::Failed);
        state.store(code as i32, Ordering::Release);
        None
    });
    let mut handle = null_mut();
    let code = unsafe {
        nautilus_info_provider_update_file_info(
            provider.as_ptr(),
            file.as_ptr().cast(),
            callback.to_glib_none().0,
            &mut handle,
        )
    };
    if code != 2 {
        return code == 0;
    }
    let ctx = glib::MainContext::default();
    while status.load(Ordering::Acquire) == 2 {
        if Instant::now() >= deadline {
            unsafe { nautilus_info_provider_cancel_update(provider.as_ptr(), handle) };
            return false;
        }
        if !ctx.iteration(false) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    status.load(Ordering::Acquire) == 0
}
