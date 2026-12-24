use crate::db::DatabaseConnection;
use photonyx_diag::log;
use std::sync::OnceLock;

static FN_LINKS: OnceLock<&'static RustFnLinks> = OnceLock::new();

pub struct RustFnLinks {
    pub find_db_connection: fn(key: &str) -> Option<&'static Box<dyn DatabaseConnection>>,
    pub log_settings: fn() -> log::Settings,
}

#[unsafe(no_mangle)]
extern "C" fn rs_link(links: &'static RustFnLinks) {
    FN_LINKS.get_or_init(|| links);
    log::apply_settings((links.log_settings)());
}

#[inline]
pub fn rs_fn() -> &'static RustFnLinks {
    return FN_LINKS.get().unwrap();
}
