use super::http::HttpContext;
use crate::http::entity::{HttpConnection, Request};
use bufstream::BufStream;
use std::{collections::HashMap, net::TcpStream};
use tungstenite::{protocol::Role, WebSocket};

pub struct SocketContext {
    pub http: HttpContext<'static>,
    pub stream: WebSocket<BufStream<TcpStream>>,
}

impl SocketContext {
    pub fn from<Connection: HttpConnection>(connection: Connection, req: Request) -> Self {
        let http = HttpContext::from(connection.get_address(), req, HashMap::new(), None);
        let stream = connection.into_stream();
        let ws_stream = WebSocket::from_raw_socket(stream, Role::Server, None);

        SocketContext {
            http,
            stream: ws_stream,
        }
    }

    pub fn text(&mut self, event: &str, message: &str) {
        let mut payload = event.to_string();
        payload += ":";
        payload += "[\"";
        payload += &message.replace("\"", "\\\"");
        payload += "\"]";

        // todo: report write error?
        let _ = self.stream.send(tungstenite::Message::text(payload));
    }
}
