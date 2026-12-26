use crate::net::is_host_name;
use std::net::{Ipv4Addr, Ipv6Addr};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Host {
    Name,
    V4(Ipv4Addr),
    V6(Ipv6Addr),
}

/// Absolute URL, all parts except `scheme` point into the text
#[derive(Debug, PartialEq)]
pub struct Url<'a> {
    /// As written in `UrlOptions::schemes`
    pub scheme: &'a str,
    /// `user:password` as in the URL
    pub login: Option<&'a str>,
    /// As in the URL, IPv6 without brackets
    pub host_text: &'a str,
    pub host: Host,
    /// From the URL or the usual one of `http` and `https`
    pub port: Option<u16>,
    /// As in the URL, not percent-decoded, can be empty
    pub path: &'a str,
    /// Without `?`, not percent-decoded
    pub query: Option<&'a str>,
}

pub struct UrlOptions<'a, Schemes: IntoIterator<Item = &'a str>> {
    /// In lower case
    pub schemes: Schemes,
    pub max_bytes: usize,
    /// Allows `user:password@`
    pub login: bool,
}

/// The text is usually parsed again by a client, so everything that parsers may understand
/// in different ways is rejected here
pub fn parse<'a>(
    text: &'a str,
    options: UrlOptions<'a, impl IntoIterator<Item = &'a str>>,
) -> Option<Url<'a>> {
    if text.len() > options.max_bytes || !text.bytes().all(is_allowed_byte) {
        return None;
    }

    let (own_scheme, rest) = text.split_once("://")?;
    let scheme = options
        .schemes
        .into_iter()
        .find(|scheme| scheme.eq_ignore_ascii_case(own_scheme))?;

    let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let (login, address) = match authority.split_once('@') {
        Some((login, address)) if options.login => (Some(login), address),
        Some(_) => return None,
        None => (None, authority),
    };

    let (host_text, host, port_text) = parse_address(address)?;
    let port = if port_text.is_empty() {
        default_port(scheme)
    } else {
        Some(parse_port(port_text.strip_prefix(':')?)?)
    };

    let before_fragment = tail.split('#').next().unwrap_or("");
    let (path, query) = match before_fragment.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (before_fragment, None),
    };

    return Some(Url {
        scheme,
        login,
        host_text,
        host,
        port,
        path,
        query,
    });
}

fn is_allowed_byte(byte: u8) -> bool {
    return byte.is_ascii_graphic() && !b"\"<>\\^`{|}".contains(&byte);
}

/// The last part is the rest after the host: empty or the port with `:`
fn parse_address(address: &str) -> Option<(&str, Host, &str)> {
    if let Some(address) = address.strip_prefix('[') {
        // Zones like `fe80::1%eth0` are not accepted by `Ipv6Addr`
        let (text, port) = address.split_once(']')?;
        return Some((text, Host::V6(text.parse().ok()?), port));
    }

    let (text, port) = address.split_at(address.find(':').unwrap_or(address.len()));
    if is_host_name(text) {
        return Some((text, Host::Name, port));
    }

    return Some((text, Host::V4(text.parse().ok()?), port));
}

fn parse_port(text: &str) -> Option<u16> {
    // `parse` also accepts `+1`
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }

    return text.parse().ok().filter(|port| *port != 0);
}

fn default_port(scheme: &str) -> Option<u16> {
    return match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_with<'a>(
        text: &'a str,
        schemes: &'a [&'a str],
        max_bytes: usize,
        login: bool,
    ) -> Option<Url<'a>> {
        let schemes = schemes.iter().copied();
        return parse(
            text,
            UrlOptions {
                schemes,
                max_bytes,
                login,
            },
        );
    }

    fn parse_web(text: &str) -> Option<Url<'_>> {
        return parse_with(text, &["http", "https"], 2048, false);
    }

    #[test]
    fn parts() {
        assert_eq!(
            parse_web("HTTPS://cdn.example.org:8443/a%2Fb/c?x=/y?z#q?w"),
            Some(Url {
                scheme: "https",
                login: None,
                host_text: "cdn.example.org",
                host: Host::Name,
                port: Some(8443),
                path: "/a%2Fb/c",
                query: Some("x=/y?z"),
            })
        );

        let bare = parse_web("http://example.org").unwrap();
        assert_eq!((bare.port, bare.path, bare.query), (Some(80), "", None));
        assert_eq!(parse_web("http://example.org?").unwrap().query, Some(""));
        assert_eq!(parse_web("http://example.org#a?b").unwrap().query, None);
    }

    #[test]
    fn addresses() {
        let v4 = parse_web("http://10.0.0.1:1/").unwrap();
        assert_eq!(v4.host, Host::V4(Ipv4Addr::new(10, 0, 0, 1)));

        let v6 = parse_web("https://[::1]:81?a").unwrap();
        assert_eq!(v6.host_text, "::1");
        assert_eq!(v6.host, Host::V6(Ipv6Addr::LOCALHOST));
        assert_eq!(v6.port, Some(81));
        assert_eq!(parse_web("https://[::1]/").unwrap().port, Some(443));
    }

    #[test]
    fn options() {
        let app = parse_with("myapp://callback/x", &["myapp"], 2048, false).unwrap();
        assert_eq!((app.host_text, app.port), ("callback", None));
        assert_eq!(parse_with("http://a.b", &["https"], 2048, false), None);

        let login = parse_with("https://u:p@a.b/@", &["https"], 2048, true).unwrap();
        assert_eq!((login.login, login.host_text), (Some("u:p"), "a.b"));
        assert_eq!(parse_with("https://a@b@c.d/", &["https"], 2048, true), None);

        assert!(parse_with("http://a.b", &["http"], 10, false).is_some());
        assert_eq!(parse_with("http://a.b/", &["http"], 10, false), None);
    }

    #[test]
    fn ambiguous_and_foreign_urls_are_rejected() {
        for text in [
            "",
            "example.org",
            "ftp://example.org/a",
            "//example.org/a",
            "/a",
            "https:example.org",
            "javascript:alert(1)",
            "javascript://example.org/",
            "https://",
            "https:///a",
            "https://user@example.org",
            "https://u:p@example.org/a",
            "https://example.org\\@127.0.0.1/a",
            "https://exa mple.org/a",
            "https://example.org/\n",
            "https://example.org:/a",
            "https://example.org:0/a",
            "https://example.org:99999/a",
            "https://example.org:+1/a",
            "https://127.1/a",
            "https://2130706433/a",
            "https://0x7f000001/a",
            "https://0x7f.0.0.1/a",
            "https://127.0.0.01/a",
            "https://a..b/a",
            "https://[::1/a",
            "https://[::1]x/a",
            "https://[fe80::1%25eth0]/a",
            "https://127.0.0.1./a",
            "https://ex%61mple.org/a",
            "https://[]/a",
            "https://пример.рф/a",
        ] {
            assert_eq!(parse_web(text), None, "{text}");
        }
    }
}
