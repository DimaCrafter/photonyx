use crate::{
    app::App,
    context::ws::SocketContext,
    http::{
        codes::HttpCode,
        entity::{HttpHeaders, Request, Response, ResponseType},
    },
};
use base64::{prelude::BASE64_STANDARD, Engine};
use photonyx_diag::log;
use sha1::{Digest, Sha1};
use tungstenite::{Error, Message};

type EventCallerType = dyn Fn(&mut SocketContext) + Sync + Send + 'static;

pub enum HandshakeResult {
    /* endpoint, response */
    Ok(usize, Response),
    Err(Response),
}

impl HandshakeResult {
    pub fn err(code: HttpCode, error_type: &str, message: &str) -> Self {
        HandshakeResult::Err(Response::error(code, error_type, message))
    }

    pub fn ok(endpoint: usize, res_headers: HttpHeaders) -> Self {
        HandshakeResult::Ok(
            endpoint,
            Response {
                code: HttpCode::SwitchingProtocols,
                headers: res_headers,
                payload: ResponseType::Upgrade,
            },
        )
    }
}

pub fn websocket_handshake(app: &App, req: &Request) -> HandshakeResult {
    let endpoint = {
        match app.ws_endpoints.get_pair(&req.path) {
            Some(value) => value,
            None => {
                return HandshakeResult::err(
                    HttpCode::NotFound,
                    "NotFound",
                    &format!("WebSocket endpoint '{}' not found!", &req.path),
                );
            }
        }
        .0
    };

    let mut res_headers = HttpHeaders::empty();
    res_headers.set("connection".to_string(), "Upgrade".to_string());
    res_headers.set("upgrade".to_string(), "websocket".to_string());

    if matches!(req.headers.get("sec-websocket-version"), Some(version) if version == "13") {
        res_headers.set("sec-websocket-version".to_string(), "13".to_string());
    } else {
        return HandshakeResult::err(
            HttpCode::Forbidden,
            "UnsupportedWebSocketVersion",
            "Unsupported WebSocket version",
        );
    }

    if let Some(client_key) = req.headers.get("sec-websocket-key") {
        let hash: &[u8] = &Sha1::digest(format!(
            "{}258EAFA5-E914-47DA-95CA-C5AB0DC85B11",
            client_key
        ))[..];
        res_headers.set(
            "sec-websocket-accept".to_string(),
            BASE64_STANDARD.encode(hash),
        );
    } else {
        return HandshakeResult::err(
            HttpCode::BadRequest,
            "WebSocketKeyRequired",
            "Sec-WebSocket-Key header is required",
        );
    }

    return HandshakeResult::ok(endpoint, res_headers);
}

pub fn maintain_websocket(
    app: &App,
    mut ctx: SocketContext,
    endpoint_index: usize,
) -> Result<(), ()> {
    loop {
        match ctx.stream.read() {
            Ok(msg) => {
                dispatch_websocket_message(app, &mut ctx, msg, endpoint_index);
            }
            Err(err) => {
                if let Error::ConnectionClosed = err {
                    // todo: fire "close" event
                    break;
                }

                // todo: fire "error" event
                log::warning(&format!("Read WebSocket message: {err}"));
            }
        }
    }

    return Ok(());
}

pub fn dispatch_websocket_message(
    app: &App,
    ctx: &mut SocketContext,
    msg: Message,
    endpoint_index: usize,
) {
    match msg {
        Message::Text(content) => {
            let (event_name, _payload) = split_socket_message(&content);

            let endpoint = app.ws_endpoints.at(endpoint_index).unwrap();
            let handler_opt = endpoint.handlers.get(event_name);

            if let Some(handler) = handler_opt {
                handler.call(ctx);
            } else {
                // todo: prettify
                return ctx.text(
                    "error",
                    format!("Event {} not defined", event_name).as_str(),
                );
            }
        }
        Message::Close(frame) => {
            if let Some(frame) = frame {
                log::debug(&log::escape(&format!("WebSocket closed: {}", frame.reason)));
            }
        }
        _ => {}
    }
}

fn split_socket_message(payload: &str) -> (&str, &str) {
    if let Some(delim_index) = payload.find(':') {
        return (&payload[0..delim_index], &payload[delim_index + 1..]);
    } else {
        return (payload, "");
    }
}

pub struct WebSocketEndpoints(Vec<WebSocketEndpoint>);
impl WebSocketEndpoints {
    pub const fn empty() -> Self {
        WebSocketEndpoints(Vec::new())
    }

    pub fn get(&self, path: &str) -> Option<&WebSocketEndpoint> {
        for endpoint in &self.0 {
            if endpoint.path == path {
                return Some(endpoint);
            }
        }

        return None;
    }

    pub fn get_pair(&self, path: &str) -> Option<(usize, &WebSocketEndpoint)> {
        for pair in self.0.iter().enumerate() {
            if pair.1.path == path {
                return Some(pair);
            }
        }

        return None;
    }

    pub fn at(&self, index: usize) -> Option<&WebSocketEndpoint> {
        return self.0.get(index);
    }

    pub fn register<Caller: Fn(&mut SocketContext) + Sync + Send + 'static>(
        &mut self,
        path: &str,
        event: &str,
        method: Caller,
    ) {
        let handler = SocketEventHandler {
            event: event.to_string(),
            method: Box::new(method),
        };
        for endpoint in &mut self.0 {
            if endpoint.path == path {
                endpoint.handlers.push(handler);
                return;
            }
        }

        self.0.push(WebSocketEndpoint::new(path, handler));
    }
}

pub struct WebSocketEndpoint {
    pub path: String,
    pub handlers: WebSocketHandlers,
}

impl WebSocketEndpoint {
    pub fn new(path: &str, handler: SocketEventHandler) -> Self {
        WebSocketEndpoint {
            path: path.to_string(),
            handlers: WebSocketHandlers(vec![handler]),
        }
    }
}

pub struct WebSocketHandlers(Vec<SocketEventHandler>);

impl WebSocketHandlers {
    pub fn get(&self, name: &str) -> Option<&SocketEventHandler> {
        for handler in &self.0 {
            if handler.event == name {
                return Some(handler);
            }
        }

        return None;
    }

    #[inline]
    pub fn push(&mut self, handler: SocketEventHandler) {
        self.0.push(handler)
    }
}

pub struct SocketEventHandler {
    pub event: String,
    pub method: Box<EventCallerType>,
}

impl SocketEventHandler {
    pub fn call(&self, ctx: &mut SocketContext) {
        (self.method)(ctx);
    }
}
