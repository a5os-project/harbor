//! One trusted provider library per process and request. The browser only
//! exchanges JSON with this helper. No plugin pointer crosses that boundary.
#[path = "../extensions/file.rs"]
mod file;
#[path = "../extensions/objects.rs"]
mod objects;
#[path = "../extensions/protocol.rs"]
mod protocol;
#[path = "../extensions/provider.rs"]
mod provider;

use anyhow::{Context, Result, ensure};
use glib::{subclass::prelude::*, translate::*};
use gtk::{gio, glib, prelude::*};
use libloading::Library;
use objects::{Column, MenuItem, Model, Property};
use protocol::{ColumnSpec, Item, Query, Request, Response};
use provider::*;
use std::{
    path::Path,
    ptr::null,
    time::{Duration, Instant},
};

mod imp {
    use super::*;
    #[derive(Default)]
    pub struct Module;
    #[glib::object_subclass]
    impl ObjectSubclass for Module {
        const NAME: &'static str = "HarborExtensionModule";
        type Type = super::Module;
        type ParentType = glib::TypeModule;
        type Interfaces = (glib::TypePlugin,);
    }
    impl ObjectImpl for Module {}
    impl TypePluginImpl for Module {}
    impl TypeModuleImpl for Module {
        fn load(&self) -> bool {
            true
        }
        fn unload(&self) {}
    }
}
glib::wrapper! {pub struct Module(ObjectSubclass<imp::Module>) @extends glib::TypeModule, @implements glib::TypePlugin;}

type Initialize = unsafe extern "C" fn(*mut glib::gobject_ffi::GTypeModule);
type ListTypes = unsafe extern "C" fn(*mut *const glib::ffi::GType, *mut i32);
type Shutdown = unsafe extern "C" fn();

// GType retains references to module code for the life of this process.
// Leave both library and module pinned until the worker exits.
fn load(path: &Path) -> Result<(Vec<glib::Object>, Shutdown)> {
    let module = glib::Object::new::<Module>();
    ensure!(
        glib::prelude::TypeModuleExt::use_(&module),
        "Cannot activate module"
    );
    unsafe {
        let lib = Box::leak(Box::new(Library::new(path)?));
        let init = lib.get::<Initialize>(b"nautilus_module_initialize")?;
        let types = lib.get::<ListTypes>(b"nautilus_module_list_types")?;
        let shutdown = *lib.get::<Shutdown>(b"nautilus_module_shutdown")?;
        init(module.upcast_ref::<glib::TypeModule>().as_ptr());
        let mut ptr = null();
        let mut len = 0;
        types(&mut ptr, &mut len);
        ensure!(
            (0..=1024).contains(&len) && (len == 0 || !ptr.is_null()),
            "Invalid module type list"
        );
        let mut providers = Vec::new();
        for i in 0..len {
            let ty: glib::Type = from_glib(*ptr.add(i as usize));
            if ty.is_a(glib::Type::OBJECT) {
                providers.push(glib::Object::with_type(ty));
            }
        }
        Ok((providers, shutdown))
    }
}

fn describe(
    menu: &MenuItem,
    parent: &[String],
    activate: Option<&[String]>,
    active: &mut bool,
) -> Item {
    let mut path = parent.to_vec();
    path.push(menu.name().to_string());
    let mut item = Item {
        label: menu.label().to_string(),
        icon: menu.icon().unwrap_or_default().to_string(),
        enabled: menu.sensitive(),
        path,
        children: vec![],
    };
    let activate = activate.filter(|_| item.enabled);
    if let Some(submenu) = menu.menu() {
        if item.path.len() < 16 {
            item.children = submenu
                .children()
                .iter()
                .map(|m| describe(m, &item.path, activate, active))
                .collect();
        }
    } else if !*active && activate == Some(&item.path) {
        menu.emit_by_name::<()>("activate", &[]);
        *active = true;
    }
    item
}

fn process(providers: &[glib::Object], request: Request) -> Result<Response> {
    let mut result = Response::default();
    let mut activated = false;
    let files: Vec<_> = request
        .uris
        .iter()
        .map(|uri| file::File::new(gio::File::for_uri(uri)))
        .collect();
    let list: glib::List<glib::Object> = files
        .iter()
        .cloned()
        .map(|f| f.upcast::<glib::Object>())
        .collect();
    let deadline = Instant::now() + Duration::from_secs(5);
    for p in providers {
        let ptr = p.as_ptr();
        match &request.query {
            Query::Inspect => {
                result.has_menu |= p.is::<MenuProvider>();
                result.has_info |= p.is::<InfoProvider>();
                result.has_properties |= p.is::<PropertiesModelProvider>();
                if p.is::<ColumnProvider>() {
                    let columns = unsafe {
                        glib::List::<glib::Object>::from_glib_full(
                            nautilus_column_provider_get_columns(ptr),
                        )
                    };
                    for c in columns
                        .iter()
                        .filter_map(|obj| obj.downcast_ref::<Column>())
                    {
                        if c.attribute().is_empty() {
                            continue;
                        }
                        result.columns.push(ColumnSpec {
                            label: c.label(),
                            attribute: c.attribute(),
                            description: c.description(),
                            visible: c.visible(),
                        });
                    }
                }
            }
            Query::Menu {
                background,
                activate,
            } if p.is::<MenuProvider>() => {
                let raw = if *background {
                    let folder = files.first().context("Missing folder")?;
                    unsafe {
                        nautilus_menu_provider_get_background_items(ptr, folder.as_ptr().cast())
                    }
                } else {
                    unsafe { nautilus_menu_provider_get_file_items(ptr, list.as_ptr().cast_mut()) }
                };
                let items = unsafe { glib::List::<glib::Object>::from_glib_full(raw) };
                for menu in items
                    .iter()
                    .filter_map(|obj| obj.downcast_ref::<MenuItem>())
                {
                    result.items.push(describe(
                        menu,
                        &[p.type_().name().into()],
                        activate.as_deref(),
                        &mut activated,
                    ));
                }
            }
            Query::Properties if p.is::<PropertiesModelProvider>() => {
                let models = unsafe {
                    glib::List::<glib::Object>::from_glib_full(
                        nautilus_properties_model_provider_get_models(
                            ptr,
                            list.as_ptr().cast_mut(),
                        ),
                    )
                };
                for model in models.iter().filter_map(|m| m.downcast_ref::<Model>()) {
                    let Some(rows) = model.model() else { continue };
                    let mut fields = Vec::new();
                    for i in 0..rows.n_items() {
                        if let Some(row) = rows.item(i).and_then(|o| o.downcast::<Property>().ok())
                        {
                            fields.push((row.name().to_string(), row.value().to_string()));
                        }
                    }
                    if !fields.is_empty() {
                        result.properties.push((model.title().to_string(), fields));
                    }
                }
            }
            Query::Metadata if p.is::<InfoProvider>() => {
                for (uri, file) in request.uris.iter().zip(&files) {
                    if Instant::now() >= deadline {
                        break;
                    }
                    if update(p, file, deadline) {
                        result.metadata.insert(uri.clone(), file.metadata());
                    }
                }
            }
            _ => {}
        }
    }
    if matches!(
        request.query,
        Query::Menu {
            activate: Some(_),
            ..
        }
    ) {
        ensure!(activated, "Action is no longer available");
    }
    Ok(result)
}

fn main() -> Result<()> {
    let name = std::env::args_os().nth(1).context("Expected module name")?;
    let name = Path::new(&name);
    ensure!(
        name.file_name() == Some(name.as_os_str())
            && name.extension().is_some_and(|ext| ext == "so"),
        "Invalid module name"
    );
    let path = glib::user_data_dir().join("harbor/extensions-4").join(name);
    let request: Request = serde_json::from_reader(std::io::stdin().lock())?;
    let interactive = matches!(
        request.query,
        Query::Menu {
            activate: Some(_),
            ..
        }
    );
    // Reserve stdout for the response, even if a provider prints diagnostics.
    let output = rustix::io::dup(std::io::stdout())?;
    unsafe {
        glib::ffi::g_set_prgname(c"harbor-extension-host".as_ptr());
    }
    rustix::stdio::dup2_stdout(std::io::stderr())?;
    gtk::init()?;
    let (providers, shutdown) = load(&path)?;
    let result = process(&providers, request)?;
    serde_json::to_writer(std::fs::File::from(output), &result)?;
    if interactive {
        let ctx = glib::MainContext::default();
        while gtk::Window::list_toplevels().iter().any(|w| w.is_visible()) {
            ctx.iteration(true);
        }
    }
    drop(providers);
    unsafe { shutdown() };
    Ok(())
}
