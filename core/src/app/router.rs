use crate::{
    context::http::{HttpContext, ResponseTarget},
    http::{
        codes::HttpCode,
        cors::Cors,
        entity::{HttpConnection, HttpMethod, Request, Response, ResponseExit, ResponseRet},
        rate_limit::{RateLimit, Scope},
    },
};
use photonyx_diag::{err, log, Error};
use std::collections::HashMap;

type ActionFn = dyn Fn(&mut HttpContext) -> ResponseRet + Sync + Send + 'static;
type MiddlewareFn = dyn Fn(&mut HttpContext) -> MiddlewareResult + Sync + Send + 'static;

#[repr(u8)]
pub enum MiddlewareResult {
    Continue,
    /// Skips the rest of the group, the request itself goes on
    SkipRest,
}

pub struct Route {
    /// Unique in the router
    id: usize,
    /// `None` accepts any method
    method: Option<HttpMethod>,
    param_names: Vec<String>,
    call: Box<ActionFn>,
    // Module name can be used for unloading later
    pub origin_module: Option<String>,
}

// `Static` goes first: the order of variants gives exact segments priority over parameters
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Segment {
    Static(String),
    Param,
}

/// Routes that differ only by method
struct Endpoint {
    segments: Vec<Segment>,
    routes: Vec<Route>,
}

impl Endpoint {
    fn matches(&self, path: &str) -> bool {
        let mut parts = path.split('/');
        for segment in &self.segments {
            let matched = match (segment, parts.next()) {
                (Segment::Static(text), Some(part)) => text == part,
                (Segment::Param, Some(part)) => !part.is_empty(),
                (_, None) => false,
            };

            if !matched {
                return false;
            }
        }

        return parts.next().is_none();
    }

    fn params(&self, route: &Route, path: &str) -> HashMap<String, String> {
        let values = self
            .segments
            .iter()
            .zip(path.split('/'))
            .filter(|(segment, _)| matches!(segment, Segment::Param))
            .map(|(_, part)| part.to_owned());

        return route.param_names.iter().cloned().zip(values).collect();
    }

    fn find(&self, method: HttpMethod) -> Option<&Route> {
        let with_method = |method| self.routes.iter().find(|route| route.method == method);
        return with_method(Some(method)).or_else(|| with_method(None));
    }

    /// Value of the `Allow` header
    fn allow(&self) -> String {
        let mut methods: Vec<&str> = self
            .routes
            .iter()
            .filter_map(|route| route.method)
            .map(HttpMethod::as_str)
            .collect();

        methods.push(HttpMethod::OPTIONS.as_str());
        return methods.join(", ");
    }
}

fn parse_pattern(pattern: &str) -> Result<(Vec<Segment>, Vec<String>), Error> {
    if !pattern.starts_with('/') {
        return Err(err!("path must start with `/`"));
    }

    let mut segments = Vec::new();
    let mut names: Vec<String> = Vec::new();

    for part in pattern.split('/') {
        let name = part
            .strip_prefix('{')
            .and_then(|part| part.strip_suffix('}'));

        if name.unwrap_or(part).contains(['{', '}']) || name == Some("") {
            return Err(err!(
                "`{part}`: a parameter must take the whole segment, like `{{id}}`"
            ));
        }

        let Some(name) = name else {
            segments.push(Segment::Static(part.to_owned()));
            continue;
        };

        if names.iter().any(|existing| existing == name) {
            return Err(err!("parameter `{name}` is used twice"));
        }

        segments.push(Segment::Param);
        names.push(name.to_owned());
    }

    return Ok((segments, names));
}

pub enum RouteMatch<'a> {
    Found(&'a Route, HashMap<String, String>),
    MethodNotAllowed { allow: String },
    NotFound,
}

pub struct Router {
    /// Sorted by segments, so the first match is the most specific one
    endpoints: Vec<Endpoint>,
    /// Failed registrations as (route, reason)
    pub errors: Vec<(String, Error)>,
    limits: Vec<(WildcardMatcher, RateLimit)>,
    middlewares: Vec<(WildcardMatcher, Box<MiddlewareFn>)>,
    middleware_wildcards: Vec<Box<MiddlewareFn>>,
    origin_module: Option<String>,
}

impl Router {
    pub const fn empty() -> Self {
        Router {
            endpoints: Vec::new(),
            errors: Vec::new(),
            limits: Vec::new(),
            middlewares: Vec::new(),
            middleware_wildcards: Vec::new(),
            origin_module: None,
        }
    }

    pub fn register<Caller: Fn(&mut HttpContext) -> ResponseRet + Sync + Send + 'static>(
        &mut self,
        method: Option<HttpMethod>,
        pattern: String,
        action: Caller,
    ) {
        let origin = self.origin_module.as_deref().unwrap_or("core").to_owned();
        let title = format!("{} {pattern}", method.map_or("ANY", HttpMethod::as_str));

        match self.add_route(method, &pattern, Box::new(action)) {
            Ok(()) => log::debug(&format!("{origin}: registered route '{title}'")),
            Err(error) => self.errors.push((format!("{origin}: {title}"), error)),
        }
    }

    fn add_route(
        &mut self,
        method: Option<HttpMethod>,
        pattern: &str,
        call: Box<ActionFn>,
    ) -> Result<(), Error> {
        let (segments, param_names) = parse_pattern(pattern)?;

        let index = match self
            .endpoints
            .binary_search_by(|endpoint| endpoint.segments.cmp(&segments))
        {
            Ok(index) => index,
            Err(index) => {
                let routes = Vec::new();
                self.endpoints.insert(index, Endpoint { segments, routes });
                index
            }
        };

        let id = self.endpoints.iter().map(|item| item.routes.len()).sum();
        let routes = &mut self.endpoints[index].routes;
        if let Some(existing) = routes.iter().find(|route| route.method == method) {
            return Err(err!(
                "already registered by {}",
                existing.origin_module.as_deref().unwrap_or("core")
            ));
        }

        routes.push(Route {
            id,
            method,
            param_names,
            call,
            origin_module: self.origin_module.clone(),
        });

        return Ok(());
    }

    pub fn use_middleware<
        Caller: Fn(&mut HttpContext) -> MiddlewareResult + Sync + Send + 'static,
    >(
        &mut self,
        pattern: String,
        middleware: Caller,
    ) {
        let origin = self.origin_module.as_deref().unwrap_or("core");
        log::debug(&format!("{origin}: registered middleware '{pattern}'"));

        if pattern == "*" {
            self.middleware_wildcards.push(Box::new(middleware));
        } else {
            self.middlewares
                .push((WildcardMatcher::from_pattern(pattern), Box::new(middleware)));
        }
    }

    pub fn limit(&mut self, pattern: String, limit: RateLimit) {
        let origin = self.origin_module.as_deref().unwrap_or("core");
        if limit.max == 0 || limit.window_secs == 0 {
            self.errors.push((
                format!("{origin}: limit {pattern}"),
                err!("`max` and `window_secs` must be greater than 0"),
            ));
            return;
        }

        log::debug(&format!("{origin}: registered limit '{pattern}'"));
        self.limits
            .push((WildcardMatcher::from_pattern(pattern), limit));
    }

    pub fn match_action(&self, method: HttpMethod, path: &str) -> RouteMatch<'_> {
        let Some(endpoint) = self.endpoints.iter().find(|item| item.matches(path)) else {
            return RouteMatch::NotFound;
        };

        return match endpoint.find(method) {
            Some(route) => RouteMatch::Found(route, endpoint.params(route, path)),
            None => RouteMatch::MethodNotAllowed {
                allow: endpoint.allow(),
            },
        };
    }

    pub fn call_action<Connection: HttpConnection>(
        &self,
        connection: &mut Connection,
        req: Request,
        cors: &Cors,
    ) -> Option<Response> {
        let (route, params) = match self.match_action(req.method, &req.path) {
            RouteMatch::Found(route, params) => (route, params),
            RouteMatch::MethodNotAllowed { allow } => {
                let mut res = Response::error(
                    HttpCode::MethodNotAllowed,
                    "MethodNotAllowed",
                    "Method is not allowed",
                );
                res.headers.set("Allow".to_owned(), allow);
                return Some(res);
            }
            RouteMatch::NotFound => return None,
        };

        let address = connection.get_address();
        let mut ctx = HttpContext::from(
            address,
            req,
            params,
            Some(ResponseTarget {
                sink: connection,
                cors,
            }),
        );
        ctx.route = route.id;

        for (index, (pattern, limit)) in self.limits.iter().enumerate() {
            if pattern.exec(&ctx.req.path) && !ctx.limit(Scope::Rule(index), &[], *limit) {
                return Some(ctx.finalize());
            }
        }

        for (pattern, middleware) in &self.middlewares {
            if pattern.exec(&ctx.req.path) {
                let result = middleware(&mut ctx);
                if !ctx.can_respond() {
                    return Some(ctx.finalize());
                }

                if let MiddlewareResult::SkipRest = result {
                    break;
                }
            }
        }

        for middleware in &self.middleware_wildcards {
            let result = middleware(&mut ctx);
            if !ctx.can_respond() {
                return Some(ctx.finalize());
            }

            if let MiddlewareResult::SkipRest = result {
                break;
            }
        }

        match (route.call)(&mut ctx) {
            Err(ResponseExit::Replace(response)) => {
                // The client has already received the status of a started stream
                if !ctx.is_streaming() {
                    ctx.res = response;
                }

                return Some(ctx.finalize());
            }
            _ => {
                return Some(ctx.finalize());
            }
        }
    }

    pub fn with_module<C: Fn(&mut Self)>(&mut self, name: &str, consume: C) {
        self.origin_module = Some(name.to_owned());
        consume(self);
        self.origin_module = None;
    }
}

pub struct WildcardMatcher {
    parts: Vec<String>,
}

impl WildcardMatcher {
    pub fn from_pattern(pattern: String) -> Self {
        return WildcardMatcher {
            parts: pattern.split('*').map(str::to_owned).collect(),
        };
    }

    pub fn exec(&self, path: &str) -> bool {
        let (first, rest) = self
            .parts
            .split_first()
            .expect("split gives at least one part");
        let Some((last, middle)) = rest.split_last() else {
            return path == first;
        };

        let Some(mut tail) = path.strip_prefix(first.as_str()) else {
            return false;
        };

        for part in middle {
            match tail.find(part.as_str()) {
                Some(index) => tail = &tail[index + part.len()..],
                None => return false,
            }
        }

        return tail.len() >= last.len() && tail.ends_with(last.as_str());
    }
}

#[cfg(test)]
mod tests {
    use super::{RouteMatch, Router, WildcardMatcher};
    use crate::{
        context::http::HttpContext,
        http::{entity::HttpMethod, rate_limit::RateLimit},
    };

    const GET: Option<HttpMethod> = Some(HttpMethod::GET);
    const POST: Option<HttpMethod> = Some(HttpMethod::POST);
    const DELETE: Option<HttpMethod> = Some(HttpMethod::DELETE);

    // The name of the module identifies the matched route
    fn router(routes: &[(&str, Option<HttpMethod>, &str)]) -> Router {
        let mut router = Router::empty();
        for (name, method, pattern) in routes {
            router.with_module(name, |router| {
                router.register(*method, pattern.to_string(), |_: &mut HttpContext| Ok(()))
            });
        }
        return router;
    }

    fn find(router: &Router, method: HttpMethod, path: &str) -> String {
        return match router.match_action(method, path) {
            RouteMatch::Found(route, params) => {
                let mut params: Vec<String> = params
                    .iter()
                    .map(|(name, value)| format!(" {name}={value}"))
                    .collect();
                params.sort();
                format!(
                    "{}{}",
                    route.origin_module.as_ref().unwrap(),
                    params.concat()
                )
            }
            RouteMatch::MethodNotAllowed { allow } => format!("405 {allow}"),
            RouteMatch::NotFound => "404".to_owned(),
        };
    }

    #[test]
    fn route_methods() {
        let router = router(&[
            ("read", GET, "/session"),
            ("drop", DELETE, "/session"),
            ("any", None, "/ping"),
            ("ping-post", POST, "/ping"),
        ]);
        assert!(router.errors.is_empty());

        assert_eq!(find(&router, HttpMethod::GET, "/session"), "read");
        assert_eq!(find(&router, HttpMethod::DELETE, "/session"), "drop");
        assert_eq!(
            find(&router, HttpMethod::POST, "/session"),
            "405 GET, DELETE, OPTIONS"
        );
        assert_eq!(find(&router, HttpMethod::POST, "/sessions"), "404");

        assert_eq!(find(&router, HttpMethod::POST, "/ping"), "ping-post");
        assert_eq!(find(&router, HttpMethod::PATCH, "/ping"), "any");
    }

    #[test]
    fn route_params() {
        let router = router(&[
            ("item", GET, "/item/{id}"),
            ("part", GET, "/item/{item_id}/part/{id}"),
            ("drop", DELETE, "/item/{key}"),
        ]);
        assert!(router.errors.is_empty());

        assert_eq!(find(&router, HttpMethod::GET, "/item/42"), "item id=42");
        assert_eq!(find(&router, HttpMethod::GET, "/item/я"), "item id=я");
        assert_eq!(find(&router, HttpMethod::DELETE, "/item/42"), "drop key=42");
        assert_eq!(
            find(&router, HttpMethod::GET, "/item/1/part/2"),
            "part id=2 item_id=1"
        );

        for path in [
            "/item",
            "/item/",
            "/item/1/",
            "/item/1/part",
            "/item//part/2",
        ] {
            assert_eq!(find(&router, HttpMethod::GET, path), "404", "{path}");
        }
    }

    #[test]
    fn exact_segments_win_in_any_order() {
        let mut routes = [
            ("param", GET, "/module/{id}"),
            ("list", GET, "/module/list"),
            ("param-tail", GET, "/{kind}/{id}/x"),
            ("list-tail", GET, "/module/{id}/x"),
        ];

        for _ in 0..2 {
            let router = router(&routes);
            assert_eq!(find(&router, HttpMethod::GET, "/module/list"), "list");
            assert_eq!(find(&router, HttpMethod::GET, "/module/7"), "param id=7");
            assert_eq!(
                find(&router, HttpMethod::GET, "/module/7/x"),
                "list-tail id=7"
            );
            assert_eq!(
                find(&router, HttpMethod::GET, "/other/7/x"),
                "param-tail id=7 kind=other"
            );
            routes.reverse();
        }
    }

    #[test]
    fn trailing_slash_is_another_path() {
        let router = router(&[("root", GET, "/"), ("list", GET, "/list")]);
        assert_eq!(find(&router, HttpMethod::GET, "/"), "root");
        assert_eq!(find(&router, HttpMethod::GET, "/list"), "list");
        assert_eq!(find(&router, HttpMethod::GET, "/list/"), "404");
        assert_eq!(find(&router, HttpMethod::GET, ""), "404");
    }

    #[test]
    fn empty_limits_are_reported() {
        let mut router = Router::empty();
        for (max, window_secs) in [(10, 60), (0, 60), (10, 0)] {
            router.limit("/login".to_owned(), RateLimit { max, window_secs });
        }

        assert_eq!(router.limits.len(), 1);
        assert_eq!(router.errors.len(), 2);
        assert_eq!(router.errors[0].0, "core: limit /login");
    }

    #[test]
    fn route_ids_are_unique() {
        let router = router(&[
            ("a", GET, "/b"),
            ("b", POST, "/b"),
            ("c", GET, "/a"),
            ("d", GET, "/c"),
        ]);

        let mut ids: Vec<usize> = router
            .endpoints
            .iter()
            .flat_map(|endpoint| &endpoint.routes)
            .map(|route| route.id)
            .collect();
        ids.sort();
        assert_eq!(ids, [0, 1, 2, 3]);
    }

    #[test]
    fn invalid_routes_are_reported() {
        let router = router(&[
            ("a", GET, "/item/{id}"),
            ("b", GET, "/item/{name}"),
            ("c", None, "/ping"),
            ("d", None, "/ping"),
            ("e", GET, "ping"),
            ("f", GET, "/file-{name}"),
            ("g", GET, "/{}"),
            ("h", GET, "/{id"),
            ("i", GET, "/{id}/{id}"),
        ]);

        let failed: Vec<&str> = router
            .errors
            .iter()
            .map(|(route, _)| route.as_str())
            .collect();
        assert_eq!(
            failed,
            [
                "b: GET /item/{name}",
                "d: ANY /ping",
                "e: GET ping",
                "f: GET /file-{name}",
                "g: GET /{}",
                "h: GET /{id",
                "i: GET /{id}/{id}",
            ]
        );
    }

    fn matches(pattern: &str, path: &str) -> bool {
        return WildcardMatcher::from_pattern(pattern.to_owned()).exec(path);
    }

    #[test]
    fn wildcard() {
        assert!(matches("/order/confirm", "/order/confirm"));
        assert!(!matches("/order/confirm", "/order/confirm/x"));
        assert!(!matches("/order/confirm", "/order"));

        assert!(matches("/profile/*", "/profile/ping"));
        assert!(matches("/profile/*", "/profile/a/b"));
        assert!(matches("/profile/*", "/profile/"));
        assert!(!matches("/profile/*", "/profile"));
        assert!(!matches("/profile/*", "/profiles/x"));

        assert!(matches("/admin*", "/admin"));
        assert!(matches("/admin*", "/admin-users/ping"));
        assert!(!matches("/admin*", "/adm"));

        assert!(matches("*", "/anything"));
        assert!(matches("/a/*/c", "/a/b/c"));
        assert!(!matches("/a/*/c", "/a/b/d"));
        assert!(matches("*.json", "/x/y.json"));
        assert!(!matches("/a*a", "/a"));
    }
}
