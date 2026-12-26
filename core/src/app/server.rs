use std::io::Error;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process;
use std::thread;
use std::time::Duration;
use threadpool::ThreadPool;

use super::App;
use crate::app::config::CONFIG;
use crate::context::ws::SocketContext;
use crate::http::cors::{is_request_allowed, Cors};
use crate::http::{codes::HttpCode, entity::*};
use crate::http1::{Http1Connection, Http1Engine};
use crate::websocket::{maintain_websocket, websocket_handshake, HandshakeResult};
use photonyx_diag::log;

pub fn start_server(app: &'static App) {
    let bind_address = format!("{}:{}", CONFIG.http.host, CONFIG.http.port);

    match TcpListener::bind(&bind_address) {
        Ok(listener) => {
            let pool = ThreadPool::new(32);
            log::ok(&format!("Listening on {}", bind_address));

            loop {
                match listener.accept() {
                    Ok(socket) => pool.execute(move || {
                        proceed_connection::<Http1Engine, Http1Connection>(app, socket)
                    }),
                    Err(error) => {
                        log::warning(&format!("Accept connection: {error}"));
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
        Err(error) => {
            log::error(
                &format!("Listen on {bind_address}"),
                &photonyx_diag::Error::from(error),
            );
            process::exit(-1);
        }
    }
}

fn proceed_connection<Http: HttpEngine<Connection> + Send, Connection: HttpConnection>(
    app: &App,
    socket: (TcpStream, SocketAddr),
) {
    let mut connection = Http::handle_connection(socket);

    match connection.parse() {
        ParsingResult::Complete(req) => {
            if is_connection_upgrade(&req) {
                if is_websocket_upgrade(&req) {
                    proceed_websocket::<Connection>(app, connection, req);
                } else {
                    let _ = connection.respond(Response::error(
                        HttpCode::BadRequest,
                        "BadRequest",
                        "Unsupported upgrade protocol",
                    ));
                }
            } else {
                let _ = proceed_http::<Connection>(app, connection, req);
            }
        }
        ParsingResult::Partial => {}
        ParsingResult::Error(res_code) => {
            let _ = connection.respond(parsing_error(res_code));
            let _ = connection.disconnect();
        }
        ParsingResult::Invalid => {
            let _ = connection.disconnect();
        }
    }
}

fn parsing_error(code: HttpCode) -> Response {
    let (error_type, message) = match code {
        HttpCode::MethodNotAllowed => ("MethodNotAllowed", "HTTP method is not supported"),
        HttpCode::RequestTimeout => ("RequestTimeout", "Request was not received in time"),
        HttpCode::LengthRequired => ("LengthRequired", "Content-Length header is required"),
        HttpCode::RequestEntityTooLarge => ("PayloadTooLarge", "Request body is too large"),
        HttpCode::RequestHeaderFieldsTooLarge => {
            ("HeadersTooLarge", "Request headers are too large")
        }
        _ => ("BadRequest", "Malformed HTTP request"),
    };

    return Response::error(code, error_type, message);
}

fn proceed_http<Connection: HttpConnection>(
    app: &App,
    mut connection: Connection,
    req: Request,
) -> Result<(), Error> {
    let mut res;
    let cors = Cors::new(&req);

    let path = req.path.clone();
    let method = req.method;

    if let HttpMethod::OPTIONS = method {
        res = Response::from_status(HttpCode::OK);
        cors.apply_preflight(&mut res);
    } else if !is_request_allowed(&req, &CONFIG.http.cors) {
        res = Response::error(
            HttpCode::Forbidden,
            "CrossOriginForbidden",
            "Cross-origin request is not allowed",
        );
        cors.apply_normal(&mut res);
    } else if let Some(response) = app.router.call_action(&mut connection, req, &cors) {
        res = response;
        cors.apply_normal(&mut res);
    } else {
        res = Response::error(
            HttpCode::NotFound,
            "NotFound",
            &format!("HTTP endpoint '{} {}' not found", method.as_str(), path),
        );
        cors.apply_normal(&mut res);
    }

    connection.respond(res)?;
    return connection.disconnect();
}

fn proceed_websocket<Connection: HttpConnection>(
    app: &App,
    mut connection: Connection,
    req: Request,
) {
    match websocket_handshake(app, &req) {
        HandshakeResult::Ok(endpoint_index, res) => {
            // todo: handle all `let _ = ...`
            let _ = connection.respond(res);
            let ctx = SocketContext::from::<Connection>(connection, req);
            let _ = maintain_websocket(app, ctx, endpoint_index);
        }
        HandshakeResult::Err(res) => {
            let _ = connection.respond(res);
            let _ = connection.disconnect();
        }
    }
}

fn is_connection_upgrade(req: &Request) -> bool {
    matches!(req.headers.get("connection"), Some(value) if value == "Upgrade")
}

fn is_websocket_upgrade(req: &Request) -> bool {
    matches!(req.headers.get("upgrade"), Some(value) if value == "websocket")
}
