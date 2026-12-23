use self::router::Router;
use crate::{app::modules::Module, websocket::WebSocketEndpoints};

pub mod config;
pub mod config_c;
pub mod modules;
pub mod router;
pub mod router_c;
pub mod server;

pub struct App {
    pub ws_endpoints: WebSocketEndpoints,
    pub router: Router,
    pub modules: Vec<Module>,
}

impl App {
    pub fn new() -> Self {
        App {
            ws_endpoints: WebSocketEndpoints::empty(),
            router: Router::empty(),
            modules: Vec::new(),
        }
    }
}
