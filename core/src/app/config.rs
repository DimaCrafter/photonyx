use crate::http::{cors::normalize_origin, proxy::IpNet};
use crate::utils::{
    json_read_array, parse_duration,
    sync::{AppStatic, LazyInit},
};
use json::{object, JsonValue};
use photonyx_diag::{err, log, Error};
use std::{
    env, fs,
    ops::{Index, IndexMut},
    path::Path,
    process,
    str::FromStr,
    time::Duration,
};

pub static CONFIG: AppStatic<Config> = AppStatic::new();

pub struct Config {
    /// Source of `obj`, modules read their sections from it
    pub text: String,
    obj: JsonValue,

    pub http: HttpConfig,
    pub session: Option<SessionConfig>,
}

impl Config {
    pub fn default() -> Self {
        Config {
            text: "{}".to_owned(),
            obj: object! {},
            http: HttpConfig::default(),
            session: None,
        }
    }

    pub fn load<P: AsRef<Path>>(&mut self, path: P) {
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => fatal(err.into()),
        };

        match json::parse(&raw) {
            Ok(value) => {
                self.obj = value;
            }
            Err(err) => fatal(err.into()),
        };
        self.text = raw;

        load_log_time(&self.obj["log"]["time"]);
        load_log_level(&self.obj["log"]["level"]);
        self.http.load(&self.obj["http"]);

        if let Some(port) = Config::parse_env("PORT") {
            self.http.port = port;
        }

        if self.obj["session"].is_object() {
            let mut session = SessionConfig::default();
            session.load(&self.obj);
            self.session = Some(session);
        }
    }

    pub fn get_path(&self, path: Vec<&str>) -> &JsonValue {
        let mut anchor = &self.obj;
        for part in path {
            if anchor.is_null() {
                break;
            }

            anchor = &anchor[part];
        }

        return anchor;
    }

    #[inline]
    pub fn get_env(key: &str) -> Option<String> {
        return env::var(key).ok();
    }

    pub fn parse_env<T: FromStr>(key: &str) -> Option<T> {
        let mut result = None;
        if let Ok(value_str) = env::var(key) {
            if let Ok(parsed) = value_str.parse::<T>() {
                result = Some(parsed);
            }
        }

        return result;
    }
}

impl LazyInit for Config {
    fn init() -> Self {
        let mut config = Config::default();
        config.load("config.json");
        return config;
    }
}

impl Index<&str> for Config {
    type Output = JsonValue;

    fn index(&self, index: &str) -> &Self::Output {
        return &self.obj[index];
    }
}

impl IndexMut<&str> for Config {
    fn index_mut(&mut self, index: &str) -> &mut Self::Output {
        return &mut self.obj[index];
    }
}

pub struct HttpConfig {
    pub host: String,
    pub port: u16,
    /// Limit for the request line and headers, bytes
    pub max_header_size: usize,
    /// Limit for the request body, bytes
    pub max_body_size: usize,
    /// Time to receive the whole request
    pub read_timeout: Duration,
    /// Time for a single write to the client
    pub write_timeout: Duration,
    /// Trusted CIDRs to parse `X-Forwarded-For`
    pub trusted_proxies: Vec<IpNet>,
    pub cors: CorsConfig,
}

impl HttpConfig {
    pub fn default() -> Self {
        HttpConfig {
            host: "127.0.0.1".to_owned(),
            port: 8081,
            max_header_size: 16 * 1024,
            max_body_size: 1024 * 1024,
            read_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(30),
            trusted_proxies: Vec::new(),
            cors: CorsConfig::default(),
        }
    }

    fn load(&mut self, http: &JsonValue) {
        if let Some(host) = http["host"].as_str() {
            self.host = host.to_owned();
        }

        if let Some(port) = http["port"].as_u16() {
            self.port = port;
        }

        if let Some(size) = http["maxHeaderSize"].as_usize() {
            self.max_header_size = size;
        }

        if let Some(size) = http["maxBodySize"].as_usize() {
            self.max_body_size = size;
        }

        if let Some(timeout) = read_timeout_option(http, "readTimeout") {
            self.read_timeout = timeout;
        }

        if let Some(timeout) = read_timeout_option(http, "writeTimeout") {
            self.write_timeout = timeout;
        }

        self.trusted_proxies = read_trusted_proxies(&http["trustedProxies"]);
        self.cors.load(&http["cors"]);
    }
}

pub struct CorsConfig {
    pub any_origin: bool,
    pub origins: Vec<String>,
    pub methods: String,
    pub headers: String,
    pub ttl: String,
}

impl CorsConfig {
    pub const fn default() -> Self {
        CorsConfig {
            any_origin: false,
            origins: Vec::new(),
            methods: String::new(),
            headers: String::new(),
            ttl: String::new(),
        }
    }

    fn load(&mut self, cors: &JsonValue) {
        self.read_origins(&cors["origins"]);

        let methods = json_read_array(&cors["methods"], JsonValue::as_str, || {
            fatal(err!("`http.cors.methods`: expected an array of strings"))
        });

        if let Some(list) = methods {
            self.methods = list.join(",");
        } else {
            self.methods = "GET,POST".to_owned();
        }

        let headers = json_read_array(&cors["headers"], JsonValue::as_str, || {
            fatal(err!("`http.cors.headers`: expected an array of strings"))
        });

        if let Some(list) = headers {
            self.headers = list.join(",");
        } else {
            self.headers = "content-type,session".to_owned();
        }

        if let Some(ttl) = cors["ttl"].as_u32() {
            self.ttl = ttl.to_string();
        } else {
            self.ttl = "86400".to_owned();
        }
    }
}

impl CorsConfig {
    fn read_origins(&mut self, value: &JsonValue) {
        let fail = |got: String| -> ! {
            fatal(err!("`http.cors.origins`: expected an array of `\"*\"` or origins like `https://example.com`, got `{got}`"))
        };

        let list = match value {
            JsonValue::Null => return,
            JsonValue::Array(list) => list,
            other => fail(other.dump()),
        };

        for item in list {
            match item.as_str() {
                Some("*") => self.any_origin = true,
                Some(text) => self
                    .origins
                    .push(normalize_origin(text).unwrap_or_else(|| fail(item.dump()))),
                None => fail(item.dump()),
            }
        }
    }
}

fn read_trusted_proxies(value: &JsonValue) -> Vec<IpNet> {
    let fail = |got: String| -> ! {
        fatal(err!("`http.trustedProxies`: expected an array of addresses or subnets like `10.0.0.0/8`, got `{got}`"))
    };

    let list = match value {
        JsonValue::Null => return Vec::new(),
        JsonValue::Array(list) => list,
        other => fail(other.dump()),
    };

    return list
        .iter()
        .map(|item| {
            item.as_str()
                .and_then(IpNet::parse)
                .unwrap_or_else(|| fail(item.dump()))
        })
        .collect();
}

fn read_timeout_option(http: &JsonValue, key: &str) -> Option<Duration> {
    let value = http[key].as_str()?;

    match parse_duration(value) {
        Some(duration) if !duration.is_zero() => Some(duration),
        _ => fatal(err!(
            "`http.{key}`: expected a positive duration like `30s`, got `{value}`"
        )),
    }
}

fn load_log_time(value: &JsonValue) {
    if value.is_null() {
        return;
    }

    match value.as_bool() {
        Some(enabled) => log::set_time(enabled),
        None => fatal(err!(
            "`log.time`: expected true or false, got `{}`",
            value.dump()
        )),
    }
}

fn load_log_level(value: &JsonValue) {
    const EXPECTED: &str = "expected \"debug\", \"info\", \"warn\" or \"error\"";

    if let Some(name) = Config::get_env("LOG_LEVEL") {
        if !log::set_level(&name) {
            fatal(err!(
                "environment variable `LOG_LEVEL`: {EXPECTED}, got \"{name}\""
            ));
        }
        return;
    }

    if !value.is_null() && !value.as_str().is_some_and(log::set_level) {
        fatal(err!("`log.level`: {EXPECTED}, got `{}`", value.dump()));
    }
}

fn fatal(error: Error) -> ! {
    log::error("Read config.json", &error);
    process::exit(-1);
}

pub struct SessionConfig {
    pub ttl: Duration,
    pub secret: String,
    pub store: String,
    pub store_arg: String,
}

impl SessionConfig {
    pub const fn default() -> Self {
        SessionConfig {
            ttl: Duration::ZERO,
            secret: String::new(),
            store: String::new(),
            store_arg: String::new(),
        }
    }

    fn load(&mut self, config: &JsonValue) {
        let ttl_json = &config["session"]["ttl"];
        if let Some(ttl_str) = ttl_json.as_str() {
            if let Some(ttl) = parse_duration(ttl_str) {
                self.ttl = ttl;
            }
        }

        if let Some(secret) = config["session"]["secret"].as_str() {
            self.secret = secret.to_owned();
        } else {
            fatal(err!(
                "`session.secret` is required when `session` is present"
            ));
        }

        if let Some(store) = config["session"]["store"].as_str() {
            let (name, arg) = match store.split_once(':') {
                Some(pair) => pair,
                None => (store, ""),
            };

            self.store = name.to_owned();
            self.store_arg = arg.to_owned();
        } else {
            fatal(err!(
                "`session.store` is required when `session` is present"
            ));
        }
    }
}
