use std::{ffi::c_void, net::IpAddr};

use crate::{
    c::{c_slice, c_unwrap},
    context::{
        http::{HttpContext, ResponseState},
        locals::{LocalDestroy, LocalStatus},
        session::Session,
    },
    http::{
        entity::{HttpMethod, Request, Response},
        rate_limit::{RateLimit, Scope},
    },
    log_c::{log_text, module_error},
};
use bindings::c::{OptStringRef, Slice, StringRef};
use photonyx_diag::log;

#[no_mangle]
pub extern "C" fn http_context_get_body_ref(ctx: &HttpContext) -> Slice<u8> {
    return Slice::for_vec(&ctx.req.body);
}

/// Text form of the client address (see `http.trustedProxies`), valid until the handler returns
#[no_mangle]
pub extern "C" fn http_context_get_address(ctx: &mut HttpContext) -> Slice<u8> {
    return ctx.get_address_text().into();
}

/// Text form of the request address, valid until the handler returns
#[no_mangle]
pub extern "C" fn http_context_get_peer_address(ctx: &mut HttpContext) -> Slice<u8> {
    return ctx.get_peer_address_text().into();
}

#[repr(C)]
pub struct CIpAddress {
    /// 4 or 6
    pub family: u8,
    /// IPv4 takes the first 4 bytes
    pub bytes: [u8; 16],
}

impl From<IpAddr> for CIpAddress {
    fn from(ip: IpAddr) -> Self {
        let mut bytes = [0u8; 16];

        return match ip {
            IpAddr::V4(v4) => {
                bytes[..4].copy_from_slice(&v4.octets());
                CIpAddress { family: 4, bytes }
            }
            IpAddr::V6(v6) => CIpAddress {
                family: 6,
                bytes: v6.octets(),
            },
        };
    }
}

/// Binary form of the client address
#[no_mangle]
pub extern "C" fn http_context_get_ip(ctx: &HttpContext) -> CIpAddress {
    return ctx.address.into();
}

/// Counts the request by the address of the client and `key`, separately for each route.
/// Returns `false` when the limit is reached and 429 is already the answer.
#[no_mangle]
pub unsafe extern "C" fn http_context_limit(
    ctx: &mut HttpContext,
    key: Slice<u8>,
    max: u32,
    window_secs: u32,
) -> bool {
    let scope = Scope::Route(ctx.route);
    return ctx.limit(scope, key.as_slice(), RateLimit { max, window_secs });
}

#[no_mangle]
pub extern "C" fn http_context_get_method(ctx: &HttpContext) -> HttpMethod {
    return ctx.req.method;
}

/// Raw value of the path parameter, valid until the handler returns.
/// The pointer is null when the route has no such parameter.
#[no_mangle]
pub extern "C" fn http_context_get_param(ctx: &HttpContext, name: StringRef) -> OptStringRef {
    // SAFETY: the caller of the C ABI passes a valid string
    let name = unsafe { name.to_str() };
    return name
        .and_then(|name| ctx.params.get(name))
        .map(String::as_str)
        .into();
}

/// Query string as it is in the URL, without `?`, valid until the handler returns
#[no_mangle]
pub extern "C" fn http_context_get_query_string(ctx: &HttpContext) -> StringRef {
    return ctx.req.query.as_str().into();
}

/// Decoded value of the first query parameter `name`, valid until the handler returns.
/// The pointer is null when there is no such parameter.
#[no_mangle]
pub extern "C" fn http_context_get_query(ctx: &mut HttpContext, name: StringRef) -> OptStringRef {
    // SAFETY: the caller of the C ABI passes a valid string
    let name = unsafe { name.to_str() };
    return name.and_then(|name| ctx.get_query().get(name)).into();
}

#[no_mangle]
pub extern "C" fn http_context_query_count(ctx: &mut HttpContext) -> usize {
    return ctx.get_query().len();
}

#[repr(C)]
pub struct CQueryPair {
    pub name: OptStringRef,
    pub value: OptStringRef,
}

/// Decoded query parameter, valid until the handler returns.
/// Both pointers are null when `index` is out of bounds.
#[no_mangle]
pub extern "C" fn http_context_query_at(ctx: &mut HttpContext, index: usize) -> CQueryPair {
    let pair = ctx.get_query().at(index);
    return CQueryPair {
        name: pair.map(|pair| pair.name.as_str()).into(),
        value: pair.map(|pair| pair.value.as_str()).into(),
    };
}

#[no_mangle]
pub extern "C" fn http_context_stream_begin(ctx: &mut HttpContext) -> bool {
    return ctx.stream_begin();
}

#[no_mangle]
pub unsafe extern "C" fn http_context_stream_write(
    ctx: &mut HttpContext,
    ptr: *const u8,
    size: usize,
) -> bool {
    return ctx.stream_write(c_slice(ptr, size));
}

#[no_mangle]
pub extern "C" fn http_context_get_response_state(ctx: &HttpContext) -> ResponseState {
    return ctx.response_state();
}

#[no_mangle]
pub extern "C" fn http_context_get_request(ctx: &mut HttpContext) -> *const Request {
    return &ctx.req;
}

#[no_mangle]
pub extern "C" fn http_context_get_response(ctx: &mut HttpContext) -> *mut Response {
    return &mut ctx.res;
}

#[no_mangle]
pub extern "C" fn http_context_get_session(ctx: &mut HttpContext) -> *mut Session {
    return ctx.get_session();
}

#[no_mangle]
pub unsafe extern "C" fn http_context_set_response(ctx: &mut HttpContext, res: *mut Response) {
    ctx.res = c_unwrap(res);
}

/// With an empty `headline` the request itself becomes the headline.
/// See `log_error` for the other arguments.
#[no_mangle]
pub unsafe extern "C" fn http_context_log_error(
    ctx: &HttpContext,
    module: Slice<u8>,
    headline: Slice<u8>,
    chain: Slice<Slice<u8>>,
    details: Slice<Slice<u8>>,
) {
    let path = ctx.req.path.split('?').next().unwrap_or("");
    let request = log::escape(&format!("{} {path}", ctx.req.method.as_str()));
    let error = module_error(&module, &chain, &details);

    let headline = log_text(&headline);
    if headline.is_empty() {
        log::error(&format!("Handle {request}"), &error);
    } else {
        log::error(&headline, &error.context(request));
    }
}

fn utf8_key(key: &Slice<u8>) -> Option<&str> {
    // SAFETY: the caller of the C ABI passes a valid slice
    let bytes = unsafe { key.as_slice() };
    if bytes.is_empty() {
        return None;
    }

    return std::str::from_utf8(bytes).ok();
}

/// For `status` values see [LocalStatus].
/// Returned pointer stays valid until the next `set` or `remove` of the same key.
#[no_mangle]
pub unsafe extern "C" fn http_context_local_get(
    ctx: &mut HttpContext,
    key: Slice<u8>,
    fingerprint: u64,
    status: *mut u8,
) -> *mut c_void {
    let (ptr, result) = match utf8_key(&key) {
        Some(key) => ctx.locals.get(key, fingerprint),
        None => (std::ptr::null_mut(), LocalStatus::Missing),
    };

    if result == LocalStatus::Mismatch {
        let stored = ctx.locals.fingerprint_of(key_text(&key));
        photonyx_diag::log::warning(&format!(
            "Local `{}` was requested with fingerprint {fingerprint:#x}, but stored with {:#x}",
            key_text(&key),
            stored.unwrap_or(0)
        ));
    }

    if !status.is_null() {
        *status = result as u8;
    }

    return ptr;
}

/// Stores or replaces the value under `key` (a previous value is destroyed).
/// `destroy` is called exactly once, when the value is replaced, removed or the request ends.
/// Returns `false` when the key is empty or is not UTF-8.
#[no_mangle]
pub unsafe extern "C" fn http_context_local_set(
    ctx: &mut HttpContext,
    key: Slice<u8>,
    fingerprint: u64,
    ptr: *mut c_void,
    destroy: Option<LocalDestroy>,
) -> bool {
    let Some(key) = utf8_key(&key) else {
        return false;
    };

    ctx.locals.set(key, fingerprint, ptr, destroy);
    return true;
}

/// Returns `false` when there was no value
#[no_mangle]
pub unsafe extern "C" fn http_context_local_remove(ctx: &mut HttpContext, key: Slice<u8>) -> bool {
    return match utf8_key(&key) {
        Some(key) => ctx.locals.remove(key),
        None => false,
    };
}

fn key_text(key: &Slice<u8>) -> &str {
    return utf8_key(key).unwrap_or("");
}
