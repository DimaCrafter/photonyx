use crate::url::{self, Host, UrlOptions};
use bindings::c::{OptStringRef, Slice, StringRef};

#[repr(C)]
pub struct CUrlOptions {
    /// In lower case
    pub schemes: Slice<StringRef>,
    pub max_bytes: usize,
    pub login: bool,
}

#[repr(C)]
pub struct CUrl {
    /// Points into `CUrlOptions::schemes`, other parts point into the text
    pub scheme: StringRef,
    pub login: OptStringRef,
    pub host_text: StringRef,
    pub path: StringRef,
    pub query: OptStringRef,
    /// IPv4 takes the first 4 bytes
    pub ip: [u8; 16],
    /// 4, 6 or 0 for a name
    pub ip_family: u8,
    /// 0 if there is no port
    pub port: u16,
}

/// Returns `false` and leaves `out` as it is if the URL is not valid. There is nothing to free.
#[no_mangle]
pub unsafe extern "C" fn url_parse(text: StringRef, options: &CUrlOptions, out: &mut CUrl) -> bool {
    let options = UrlOptions {
        schemes: options
            .schemes
            .as_slice()
            .iter()
            .filter_map(|scheme| scheme.to_str()),
        max_bytes: options.max_bytes,
        login: options.login,
    };

    let Some(url) = text.to_str().and_then(|text| url::parse(text, options)) else {
        return false;
    };

    let mut ip = [0; 16];
    let ip_family = match url.host {
        Host::Name => 0,
        Host::V4(v4) => {
            ip[..4].copy_from_slice(&v4.octets());
            4
        }
        Host::V6(v6) => {
            ip = v6.octets();
            6
        }
    };

    *out = CUrl {
        scheme: url.scheme.into(),
        login: url.login.into(),
        host_text: url.host_text.into(),
        path: url.path.into(),
        query: url.query.into(),
        ip,
        ip_family,
        port: url.port.unwrap_or(0),
    };
    return true;
}
