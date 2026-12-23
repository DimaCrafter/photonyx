use crate::{
    c::{c_str, c_string},
    context::session::Session,
};
use json::JsonValue;

#[no_mangle]
pub extern "C" fn session_get_data(session: &mut Session) -> *mut JsonValue {
    return session.get_data();
}

#[no_mangle]
pub extern "C" fn session_is_none(session: &Session) -> bool {
    return session.is_none();
}

#[no_mangle]
pub extern "C" fn session_destroy(session: &mut Session) {
    session.destroy();
}

/// Returns null when the key is absent
#[no_mangle]
pub unsafe extern "C" fn session_get_value(session: &Session, key: c_str) -> *const JsonValue {
    return match session.get_value(&c_string(key)) {
        Some(value) => value,
        None => std::ptr::null(),
    };
}
