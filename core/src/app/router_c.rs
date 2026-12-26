use crate::{
    app::router::{MiddlewareResult, Router},
    c::{c_str, c_string, c_unwrap},
    context::http::HttpContext,
    http::{
        entity::{HttpMethod, Response, ResponseExit},
        rate_limit::RateLimit,
    },
};

type ActionFnC = extern "C" fn(*mut HttpContext) -> *mut Response;

unsafe fn register(
    router: &mut Router,
    method: Option<HttpMethod>,
    pattern: c_str,
    action: ActionFnC,
) {
    router.register(method, c_string(pattern), move |ctx| {
        let res = (action)(ctx);
        if res.is_null() {
            return Err(ResponseExit::Return);
        } else {
            return Err(ResponseExit::Replace(c_unwrap(res)));
        }
    });
}

#[no_mangle]
pub unsafe extern "C" fn router_register(router: &mut Router, pattern: c_str, action: ActionFnC) {
    register(router, None, pattern, action);
}

#[no_mangle]
pub unsafe extern "C" fn router_register_method(
    router: &mut Router,
    method: HttpMethod,
    pattern: c_str,
    action: ActionFnC,
) {
    register(router, Some(method), pattern, action);
}

#[no_mangle]
pub unsafe extern "C" fn router_use(
    router: &mut Router,
    pattern: c_str,
    middleware: extern "C" fn(*mut HttpContext) -> MiddlewareResult,
) {
    router.use_middleware(c_string(pattern), move |ctx| middleware(ctx));
}

#[no_mangle]
pub unsafe extern "C" fn router_limit(
    router: &mut Router,
    pattern: c_str,
    max: u32,
    window_secs: u32,
) {
    router.limit(c_string(pattern), RateLimit { max, window_secs });
}
