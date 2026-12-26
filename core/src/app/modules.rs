use crate::{
    app::router::Router,
    c::c_string,
    db::{
        connection::rs_find_db_connection,
        model::{with_attach_context, AttachContext},
    },
};
use bindings::{c::Slice, db::DatabaseImpl, rs::RustFnLinks, session::SessionStoreMeta};
use libloading::{Library, Symbol};
use ouroboros::self_referencing;
use photonyx_diag::{log, Error};
use photonyx_models::runtime::RuntimeModels;
use std::{
    env,
    ffi::{c_char, OsStr},
    fs::read_dir,
    io,
    path::Path,
    sync::Arc,
};

type RsLinkFn = extern "C" fn(links: &'static RustFnLinks);
type InitModuleFn = extern "C" fn(name: Slice<u8>);
type ProvideDatabaseFn = fn() -> Box<dyn DatabaseImpl>;
type ProvideSessionStoreFn = fn() -> Box<dyn SessionStoreMeta>;
type ProvideModelsFn = extern "C" fn();
type ProvideRoutesFn = extern "C" fn(router: *mut Router);
type ProvideMiddlewaresFn = extern "C" fn(router: *mut Router);
type StartupFn = extern "C" fn();

static FN_LINKS: RustFnLinks = RustFnLinks {
    find_db_connection: rs_find_db_connection,
    log_settings: log::settings,
};

#[self_referencing]
pub struct Module {
    name: String,
    /// Runtime description of models from the exported `models_schema`
    models: Option<Arc<RuntimeModels>>,
    lib: Library,

    #[borrows(lib)]
    #[covariant]
    rs_link: Option<Symbol<'this, RsLinkFn>>,
    #[borrows(lib)]
    #[covariant]
    init_module: Option<Symbol<'this, InitModuleFn>>,
    #[borrows(lib)]
    #[covariant]
    provide_database: Option<Symbol<'this, ProvideDatabaseFn>>,
    #[borrows(lib)]
    #[covariant]
    provide_session_store: Option<Symbol<'this, ProvideSessionStoreFn>>,
    #[borrows(lib)]
    #[covariant]
    provide_models: Option<Symbol<'this, ProvideModelsFn>>,
    #[borrows(lib)]
    #[covariant]
    provide_routes: Option<Symbol<'this, ProvideRoutesFn>>,
    #[borrows(lib)]
    #[covariant]
    provide_middlewares: Option<Symbol<'this, ProvideMiddlewaresFn>>,
    #[borrows(lib)]
    #[covariant]
    startup: Option<Symbol<'this, StartupFn>>,
}

impl Module {
    pub fn load<P: AsRef<OsStr>>(name: &str, path: P) -> Result<Self, Error> {
        let lib = unsafe { Library::new(path.as_ref()) }.map_err(load_error)?;
        let models = read_models_schema(&lib)?.map(Arc::new);

        let builder = ModuleBuilder {
            name: name.to_owned(),
            models,
            lib,
            rs_link_builder: |lib: &Library| unsafe { lib.get(b"rs_link") }.ok(),
            init_module_builder: |lib: &Library| unsafe { lib.get(b"init_module") }.ok(),
            provide_database_builder: |lib: &Library| unsafe { lib.get(b"provide_database") }.ok(),
            provide_session_store_builder: |lib: &Library| {
                unsafe { lib.get(b"provide_session_store") }.ok()
            },
            provide_models_builder: |lib: &Library| unsafe { lib.get(b"provide_models") }.ok(),
            provide_routes_builder: |lib: &Library| unsafe { lib.get(b"provide_routes") }.ok(),
            provide_middlewares_builder: |lib: &Library| {
                unsafe { lib.get(b"provide_middlewares") }.ok()
            },
            startup_builder: |lib: &Library| unsafe { lib.get(b"startup") }.ok(),
        };

        let module = builder.build();
        module.with_rs_link(|symbol| {
            if let Some(call) = symbol {
                log::debug(&format!("{}: calling rs_link", name));
                call(&FN_LINKS);
            }
        });

        module.with_init_module(|symbol| {
            if let Some(call) = symbol {
                log::debug(&format!("{}: calling init", name));
                // The module keeps this slice, so it must point to the name owned by `Module`
                call(module.get_name().into());
            }
        });

        log::info(&format!("{name}: loaded"));
        return Ok(module);
    }

    #[inline]
    pub fn get_name(&self) -> &str {
        return &self.borrow_name();
    }

    #[inline]
    pub fn get_models(&self) -> Option<&Arc<RuntimeModels>> {
        return self.borrow_models().as_ref();
    }

    pub fn provide_database(&self) -> Option<Box<dyn DatabaseImpl>> {
        self.with_provide_database(|symbol| {
            if let Some(call) = symbol {
                let name = self.get_name();
                log::debug(&format!("{}: calling provide_database", name));
                return Some(call());
            } else {
                return None;
            }
        })
    }

    pub fn provide_session_store(&self) -> Option<Box<dyn SessionStoreMeta>> {
        self.with_provide_session_store(|symbol| {
            if let Some(call) = symbol {
                let name = self.get_name();
                log::debug(&format!("{}: calling provide_session_store", name));
                return Some(call());
            } else {
                return None;
            }
        })
    }

    pub fn provide_models(&self) {
        self.with_provide_models(|symbol| {
            if let Some(call) = symbol {
                let name = self.get_name();
                log::debug(&format!("{}: calling provide_models", name));

                let context = AttachContext {
                    module: name.to_owned(),
                    models: self.borrow_models().clone(),
                };

                with_attach_context(context, || call());
            }
        });
    }

    pub fn provide_routes(&self, router: &mut Router) {
        self.with_provide_routes(|symbol| {
            if let Some(call) = symbol {
                let name = self.get_name();
                log::debug(&format!("{}: calling provide_routes", name));
                router.with_module(name, |router| call(router));
            }
        });
    }

    pub fn provide_middlewares(&self, router: &mut Router) {
        self.with_provide_middlewares(|symbol| {
            if let Some(call) = symbol {
                let name = self.get_name();
                log::debug(&format!("{}: calling provide_middlewares", name));
                router.with_module(name, |router| call(router));
            }
        });
    }

    pub fn startup(&self) {
        self.with_startup(|symbol| {
            if let Some(call) = symbol {
                let name = self.get_name();
                log::info(&format!("{}: calling startup", name));
                call();
            }
        });
    }
}

fn load_error(error: libloading::Error) -> Error {
    let error = Error::from_deepest(&error);
    if is_missing_symbol(error.message()) {
        return error.detail("Most likely the module is built for another version of the core");
    }

    return error;
}

/// The text comes from the system: the first one is of glibc, the second one is of macOS and musl
fn is_missing_symbol(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    return message.contains("undefined symbol") || message.contains("symbol not found");
}

fn read_models_schema(lib: &Library) -> Result<Option<RuntimeModels>, Error> {
    let symbol: Symbol<*const *const c_char> = match unsafe { lib.get(b"models_schema") } {
        Ok(symbol) => symbol,
        Err(_) => return Ok(None),
    };

    let raw = unsafe { c_string(**symbol) };
    return RuntimeModels::parse(&raw).map(Some);
}

/// Returns `false` if some of the modules are not loaded, their errors are already in the log
pub fn load_modules<P: AsRef<Path>>(modules: &mut Vec<Module>, base_dir: P) -> io::Result<bool> {
    let ext = match env::consts::OS {
        "linux" => ".so",
        "windows" => ".dll",
        "macos" => ".dylib",
        _ => {
            return Err(io::Error::other("Unsupported OS"));
        }
    };

    let mut paths = read_dir(base_dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort();

    let mut all_loaded = true;
    for path in paths {
        let mut name = path.file_name().unwrap().to_str().unwrap();

        if !name.ends_with(ext) {
            continue;
        }

        name = &name[0..(name.len() - ext.len())];

        match Module::load(name, &path) {
            Err(error) => {
                log::error(&format!("Load module `{name}`"), &error);
                all_loaded = false;
            }
            Ok(module) => {
                modules.push(module);
            }
        }
    }

    return Ok(all_loaded);
}

#[cfg(test)]
mod tests {
    use super::is_missing_symbol;

    #[test]
    fn missing_symbol_is_recognized() {
        for message in [
            "modules/shop.so: undefined symbol: url_parse",
            "dlopen(modules/shop.dylib, 0x0005): symbol not found in flat namespace '_url_parse'",
            "Error relocating modules/shop.so: url_parse: symbol not found",
        ] {
            assert!(is_missing_symbol(message), "{message}");
        }

        assert!(!is_missing_symbol("modules/shop.so: file too short"));
    }
}
