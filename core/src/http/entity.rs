use crate::http::codes::HttpCode;
use bufstream::BufStream;
use core::slice;
use std::io::Error;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::str::FromStr;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    GET,
    POST,
    OPTIONS,
    PUT,
    PATCH,
    DELETE,
}

impl HttpMethod {
    pub fn from_str(method: &str) -> Option<HttpMethod> {
        match method {
            "GET" => Some(HttpMethod::GET),
            "POST" => Some(HttpMethod::POST),
            "OPTIONS" => Some(HttpMethod::OPTIONS),
            "PUT" => Some(HttpMethod::PUT),
            "PATCH" => Some(HttpMethod::PATCH),
            "DELETE" => Some(HttpMethod::DELETE),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            HttpMethod::GET => "GET",
            HttpMethod::POST => "POST",
            HttpMethod::OPTIONS => "OPTIONS",
            HttpMethod::PUT => "PUT",
            HttpMethod::PATCH => "PATCH",
            HttpMethod::DELETE => "DELETE",
        }
    }
}

#[derive(Debug)]
pub struct HttpHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug)]
pub struct HttpHeaders {
    contents: Vec<HttpHeader>,
}

impl HttpHeaders {
    pub const fn empty() -> Self {
        HttpHeaders {
            contents: Vec::new(),
        }
    }

    pub fn from_type(content_type: &str) -> Self {
        HttpHeaders::empty().with_type(content_type)
    }

    pub fn with_type(mut self, content_type: &str) -> Self {
        self.set_default("content-type".to_string(), content_type.to_string());
        return self;
    }

    pub fn set(&mut self, name: String, value: String) {
        if let Some(header) = self.contents.iter_mut().find(|h| h.name == name) {
            header.value = value.trim_start().to_string();
        } else {
            self.contents.push(HttpHeader { name, value });
        }
    }

    pub fn set_normal(&mut self, name: String, value: String) {
        self.set(name.to_ascii_lowercase(), value.trim_start().to_string());
    }

    pub fn set_default(&mut self, name: String, value: String) {
        if let None = self.contents.iter_mut().find(|h| h.name == name) {
            self.contents.push(HttpHeader { name, value });
        }
    }

    pub fn remove(&mut self, name: String) {
        let lower_name = name.to_ascii_lowercase();
        if let Some(i) = self.contents.iter().position(|h| h.name == lower_name) {
            self.contents.remove(i);
        }
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        for header in self {
            if header.name.eq_ignore_ascii_case(name) {
                return Some(&header.value);
            }
        }

        return None;
    }

    pub fn get_all<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'s str> + 's {
        return self
            .contents
            .iter()
            .filter(move |header| header.name.eq_ignore_ascii_case(name))
            .map(|header| header.value.as_str());
    }
}

impl<'a> IntoIterator for &'a HttpHeaders {
    type Item = &'a HttpHeader;
    type IntoIter = slice::Iter<'a, HttpHeader>;

    fn into_iter(self) -> Self::IntoIter {
        return self.contents.iter();
    }
}

pub trait ResponseSink {
    fn begin_stream(&mut self, head: &Response) -> Result<(), Error>;
    fn write_stream(&mut self, chunk: &[u8]) -> Result<(), Error>;
    fn finish_stream(&mut self) -> Result<(), Error>;
}

pub trait HttpConnection: ResponseSink + Sized + Send + Sync {
    fn get_address(&self) -> IpAddr;
    fn into_stream(self) -> BufStream<TcpStream>;

    fn parse(&mut self) -> ParsingResult;
    fn respond(&mut self, res: Response) -> Result<(), Error>;
    fn disconnect(self) -> Result<(), Error>;
}

pub type BoxedHttpConnection = Box<dyn HttpConnection + Send>;

pub trait HttpEngine<Connection: HttpConnection> {
    fn handle_connection(socket: (TcpStream, SocketAddr)) -> Connection;
}

pub enum ParsingResult {
    Complete(Request),
    Partial,
    Error(HttpCode),
    Invalid,
}

#[derive(Debug)]
pub struct Response {
    pub code: HttpCode,
    pub headers: HttpHeaders,
    pub payload: ResponseType,
}

pub enum ResponseExit {
    /// Used to exit handler
    Return,
    /// Used to set or replace current response and exit handler
    Replace(Response),
}

pub type ResponseRet<T = ()> = Result<T, ResponseExit>;

impl Response {
    pub const fn empty() -> Self {
        Response {
            code: HttpCode::NotSent,
            headers: HttpHeaders::empty(),
            payload: ResponseType::NoContent,
        }
    }

    /// The body has the same format as `ctx.reject` of photonyx.zig
    pub fn error(code: HttpCode, error_type: &str, message: &str) -> Self {
        let body = json::object! { "type": error_type, "message": message };

        Response {
            code,
            headers: HttpHeaders::from_type("application/json"),
            payload: ResponseType::Payload(body.dump().into_bytes()),
        }
    }

    pub fn from_status(code: HttpCode) -> Self {
        Response {
            code,
            headers: HttpHeaders::empty(),
            payload: ResponseType::NoContent,
        }
    }

    pub fn drop() -> Self {
        Response {
            code: HttpCode::GatewayTimeout,
            headers: HttpHeaders::empty(),
            payload: ResponseType::Drop,
        }
    }
}

#[derive(Debug)]
pub struct Request {
    pub path: String,
    pub query: String,
    pub headers: HttpHeaders,
    pub method: HttpMethod,
    pub body: Vec<u8>,
}

impl Request {
    pub fn new(method: HttpMethod, url_path: String) -> Self {
        let (path, query) = match url_path.split_once('?') {
            Some((path, query_string)) => (path.to_string(), query_string.to_string()),
            None => (url_path, String::new()),
        };

        Self {
            path,
            query,
            method,
            headers: HttpHeaders::empty(),
            body: Vec::new(),
        }
    }

    pub fn parse_content_length(&self) -> Option<usize> {
        return self
            .headers
            .get("Content-Length")
            .and_then(|len| usize::from_str(len).ok());
    }
}

#[derive(Debug)]
pub enum ResponseType {
    NoContent,
    Payload(Vec<u8>),
    Upgrade,
    /// Already sent through `ResponseSink`
    Streamed,
    Drop,
}
