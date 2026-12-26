use std::{
    net::{IpAddr, ToSocketAddrs},
    sync::LazyLock,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

impl IpNet {
    pub fn parse(text: &str) -> Option<IpNet> {
        let (addr_text, prefix_text) = match text.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix)),
            None => (text, None),
        };

        let addr = addr_text.parse::<IpAddr>().ok()?.to_canonical();

        let prefix = match prefix_text {
            Some(value) if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => {
                value.parse::<u8>().ok()?
            }
            Some(_) => return None,
            None => max_prefix(addr),
        };

        return IpNet::new(addr, prefix);
    }

    pub fn new(addr: IpAddr, prefix: u8) -> Option<IpNet> {
        if prefix > max_prefix(addr) {
            return None;
        }

        return Some(IpNet {
            addr: mask(addr, prefix),
            prefix,
        });
    }

    pub fn addr(&self) -> IpAddr {
        return self.addr;
    }

    pub fn prefix(&self) -> u8 {
        return self.prefix;
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();

        if ip.is_ipv4() != self.addr.is_ipv4() {
            return false;
        }

        return mask(ip, self.prefix) == self.addr;
    }
}

fn max_prefix(addr: IpAddr) -> u8 {
    return if addr.is_ipv4() { 32 } else { 128 };
}

fn mask(addr: IpAddr, prefix: u8) -> IpAddr {
    return match addr {
        IpAddr::V4(ip) => {
            let bits = u32::from(ip);
            let kept = if prefix == 0 {
                0
            } else {
                bits & (u32::MAX << (32 - prefix))
            };
            IpAddr::V4(kept.into())
        }
        IpAddr::V6(ip) => {
            let bits = u128::from(ip);
            let kept = if prefix == 0 {
                0
            } else {
                bits & (u128::MAX << (128 - prefix))
            };
            IpAddr::V6(kept.into())
        }
    };
}

fn parse_all(texts: &[&str]) -> Vec<IpNet> {
    return texts
        .iter()
        .map(|text| IpNet::parse(text).expect("networks below are valid"))
        .collect();
}

/// IANA IPv4 Special-Purpose Address Registry, multicast and reserved
static SPECIAL_V4: LazyLock<Vec<IpNet>> = LazyLock::new(|| {
    parse_all(&[
        "0.0.0.0/8",
        "10.0.0.0/8",
        "100.64.0.0/10",
        "127.0.0.0/8",
        "169.254.0.0/16",
        "172.16.0.0/12",
        "192.0.0.0/24",
        "192.0.2.0/24",
        "192.88.99.0/24",
        "192.168.0.0/16",
        "198.18.0.0/15",
        "198.51.100.0/24",
        "203.0.113.0/24",
        "224.0.0.0/4",
        "240.0.0.0/4",
    ])
});

static GLOBAL_V6: LazyLock<Vec<IpNet>> = LazyLock::new(|| parse_all(&["2000::/3"]));

/// Teredo and 6to4 contain an IPv4 address, which would not be checked
static SPECIAL_V6: LazyLock<Vec<IpNet>> =
    LazyLock::new(|| parse_all(&["2001::/23", "2001:db8::/32", "2002::/16", "3fff::/20"]));

fn contains_any(networks: &[IpNet], ip: IpAddr) -> bool {
    return networks.iter().any(|network| network.contains(ip));
}

/// `::ffff:10.0.0.1` becomes `10.0.0.1`. Zones like `fe80::1%eth0` are not accepted.
pub fn parse_ip(text: &str) -> Option<IpAddr> {
    return text.parse::<IpAddr>().ok().map(|ip| ip.to_canonical());
}

/// `false` for loopback, link-local, private and all other addresses that are not in the public internet
pub fn is_public(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    if ip.is_ipv4() {
        return !contains_any(&SPECIAL_V4, ip);
    }

    return contains_any(&GLOBAL_V6, ip) && !contains_any(&SPECIAL_V6, ip);
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Family {
    V4,
    V6,
}

#[derive(Debug, Default)]
pub struct ResolveOptions {
    /// Addresses of the other family are dropped before the check
    pub family: Option<Family>,
    /// Networks that are allowed in addition to public addresses
    pub allow: Vec<IpNet>,
    /// Drop forbidden addresses instead of rejecting a name that also has allowed ones
    pub skip_forbidden: bool,
}

#[derive(Debug, PartialEq)]
pub enum Resolution {
    /// Never empty
    Addresses(Vec<IpAddr>),
    /// The first address that is not allowed
    Forbidden(IpAddr),
    NotFound,
}

/// Finds addresses of `host`, a name or an IP, that the server may connect to. Blocks the thread.
pub fn resolve(host: &str, options: &ResolveOptions) -> Resolution {
    if let Some(ip) = parse_ip(host) {
        return check_found([ip], options);
    }

    if !is_host_name(host) {
        return Resolution::NotFound;
    }

    return match (host, 0).to_socket_addrs() {
        Ok(found) => check_found(found.map(|address| address.ip()), options),
        Err(_) => Resolution::NotFound,
    };
}

fn check_found(found: impl IntoIterator<Item = IpAddr>, options: &ResolveOptions) -> Resolution {
    let mut allowed = Vec::new();
    let mut forbidden = None;
    for ip in found {
        let ip = ip.to_canonical();
        let family = if ip.is_ipv4() { Family::V4 } else { Family::V6 };
        if options.family.is_some_and(|needed| needed != family) {
            continue;
        }

        if is_public(ip) || contains_any(&options.allow, ip) {
            allowed.push(ip);
        } else {
            forbidden = forbidden.or(Some(ip));
        }
    }

    return match forbidden {
        Some(ip) if allowed.is_empty() || !options.skip_forbidden => Resolution::Forbidden(ip),
        _ if allowed.is_empty() => Resolution::NotFound,
        _ => Resolution::Addresses(allowed),
    };
}

/// `127.1`, `0x7f000001` and `2130706433` are addresses for `getaddrinfo`, so the last label
/// can not start with a digit
pub fn is_host_name(text: &str) -> bool {
    if text.len() > 253 {
        return false;
    }

    let name = text.strip_suffix('.').unwrap_or(text);
    let is_label = |label: &str| {
        (1..=63).contains(&label.len())
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    };

    return name.split('.').all(is_label)
        && !name
            .rsplit('.')
            .next()
            .is_some_and(|label| label.starts_with(|char: char| char.is_ascii_digit()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        return parse_ip(text).unwrap();
    }

    fn ips(texts: &[&str]) -> Vec<IpAddr> {
        return texts.iter().map(|text| ip(text)).collect();
    }

    #[test]
    fn parse_ips() {
        for text in [
            "",
            "example.com",
            "1.2.3",
            "1.2.3.4.5",
            "256.1.1.1",
            "127.0.0.01",
            "127.1",
            "1.2.3.4:80",
            "[::1]",
            "::1/64",
            "fe80::1%eth0",
            "fe80::1%25lo",
            "-c",
            " 1.1.1.1",
            "1.1.1.1.",
        ] {
            assert_eq!(parse_ip(text), None, "{text}");
        }

        assert!(ip("::ffff:10.0.0.1").is_ipv4());
    }

    #[test]
    fn public_addresses() {
        for text in [
            "1.1.1.1",
            "5.253.188.27",
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "151.101.2.132",
            "172.15.255.255",
            "172.32.0.0",
            "192.0.1.1",
            "192.169.0.0",
            "198.17.0.1",
            "198.20.0.1",
            "223.255.255.255",
            "2a04:4e42::644",
            "2001:200::1",
            "2606:4700:4700::1111",
            "2a0a:6044:6201:ffff::",
            "::ffff:1.1.1.1",
            "2001:4860:4860::8888",
        ] {
            assert!(is_public(ip(text)), "{text}");
        }
    }

    #[test]
    fn private_and_reserved_addresses() {
        for text in [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.8",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fe80::1",
            "fc00::1",
            "fd12::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::7f00:1",
            "::7f00:1",
            "2001::1",
            "2001:0:1::1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "3fff::1",
        ] {
            assert!(!is_public(ip(text)), "{text}");
        }

        // Not from `parse_ip`, which has already made it IPv4
        assert!(!is_public("::ffff:127.0.0.1".parse().unwrap()));
        assert!(is_public("::ffff:1.0.0.1".parse().unwrap()));
    }

    #[test]
    fn parse_nets() {
        assert_eq!(IpNet::parse("10.1.2.3/8"), IpNet::parse("10.0.0.0/8"));
        assert!(IpNet::parse("1.2.3.4").is_some());
        assert!(IpNet::parse("1.2.3.4/32").is_some());
        assert!(IpNet::parse("::/128").is_some());
        assert!(IpNet::parse("1.2.3.4/33").is_none());
        assert!(IpNet::parse("::/129").is_none());
        assert!(IpNet::parse("1.2.3.4/").is_none());
        assert!(IpNet::parse("1.2.3.4/+8").is_none());
        assert!(IpNet::parse("1.2.3.4/8/8").is_none());
        assert!(IpNet::parse("abc").is_none());
        assert!(IpNet::parse("").is_none());
    }

    #[test]
    fn invalid_nets() {
        for text in [
            "",
            "/8",
            "10.0.0.0/33",
            "10.0.0/8",
            "example.org",
            "10.0.0.0/",
            "10.0.0.0/+8",
            "10.0.0.0/8/8",
            "::/129",
            "::ffff:10.0.0.0/104",
        ] {
            assert_eq!(IpNet::parse(text), None, "{text}");
        }
    }

    #[test]
    fn networks() {
        let allowed = parse_all(&["10.1.2.3/16", "192.168.5.7", "fd00:1::/32", "172.16.0.0/13"]);
        for text in [
            "10.1.200.3",
            "::ffff:10.1.200.3",
            "192.168.5.7",
            "fd00:1::5",
            "172.23.255.255",
        ] {
            assert!(contains_any(&allowed, text.parse().unwrap()), "{text}");
        }
        for text in [
            "10.2.0.1",
            "192.168.5.8",
            "127.0.0.1",
            "fd00:2::5",
            "172.24.0.0",
            "::1",
            "1.1.1.1",
        ] {
            assert!(!contains_any(&allowed, ip(text)), "{text}");
        }

        let any = parse_all(&["0.0.0.0/0"]);
        assert!(contains_any(&any, ip("8.8.8.8")));
        assert!(!contains_any(&any, ip("2001:db8::1")));
    }

    #[test]
    fn allowed_and_forbidden_addresses() {
        let found = ips(&["1.1.1.1", "10.0.0.5", "2606:4700:4700::1111"]);
        let check = |found: &[IpAddr], options: ResolveOptions| {
            check_found(found.iter().copied(), &options)
        };
        let forbidden = Resolution::Forbidden(ip("10.0.0.5"));

        assert_eq!(check(&found, ResolveOptions::default()), forbidden);
        assert_eq!(
            check(
                &found,
                ResolveOptions {
                    skip_forbidden: true,
                    ..Default::default()
                }
            ),
            Resolution::Addresses(ips(&["1.1.1.1", "2606:4700:4700::1111"]))
        );
        assert_eq!(
            check(
                &found[1..2],
                ResolveOptions {
                    skip_forbidden: true,
                    ..Default::default()
                }
            ),
            forbidden
        );

        let allow = parse_all(&["10.0.0.0/8"]);
        assert_eq!(
            check(
                &found,
                ResolveOptions {
                    allow,
                    ..Default::default()
                }
            ),
            Resolution::Addresses(found.clone())
        );
        assert_eq!(check(&[], ResolveOptions::default()), Resolution::NotFound);
    }

    #[test]
    fn other_family_is_not_checked() {
        let found = ips(&["1.1.1.1", "10.0.0.5", "2606:4700:4700::1111"]);
        let v6 = ResolveOptions {
            family: Some(Family::V6),
            ..Default::default()
        };
        let v4 = ResolveOptions {
            family: Some(Family::V4),
            ..Default::default()
        };

        assert_eq!(
            check_found(found.clone(), &v6),
            Resolution::Addresses(ips(&["2606:4700:4700::1111"]))
        );
        assert_eq!(
            check_found(found.clone(), &v4),
            Resolution::Forbidden(ip("10.0.0.5"))
        );
        assert_eq!(check_found(ips(&["1.1.1.1"]), &v6), Resolution::NotFound);
    }

    #[test]
    fn many_addresses() {
        let found = vec![ip("1.1.1.1"); 40];
        assert_eq!(
            check_found(found.clone(), &ResolveOptions::default()),
            Resolution::Addresses(found)
        );
    }

    #[test]
    fn resolve_hosts() {
        let any = ResolveOptions::default();
        let v4 = ResolveOptions {
            family: Some(Family::V4),
            ..Default::default()
        };
        let v6 = ResolveOptions {
            family: Some(Family::V6),
            ..Default::default()
        };

        assert_eq!(
            resolve("1.1.1.1", &any),
            Resolution::Addresses(ips(&["1.1.1.1"]))
        );
        assert_eq!(
            resolve("::ffff:8.8.8.8", &v4),
            Resolution::Addresses(ips(&["8.8.8.8"]))
        );
        assert_eq!(resolve("::1", &any), Resolution::Forbidden(ip("::1")));
        assert_eq!(resolve("1.1.1.1", &v6), Resolution::NotFound);

        // From /etc/hosts
        assert!(matches!(
            resolve("localhost", &any),
            Resolution::Forbidden(_)
        ));
        let loopback = ResolveOptions {
            allow: parse_all(&["127.0.0.0/8"]),
            ..v4
        };
        assert_eq!(
            resolve("localhost", &loopback),
            Resolution::Addresses(ips(&["127.0.0.1"]))
        );

        let long_label = format!("{}.example.com", "a".repeat(64));
        for host in [
            "",
            ".",
            "127.1",
            "2130706433",
            "0x7f000001",
            "a;b.example.com",
            "a b",
            "fe80::1%lo",
            "a..b",
            "localhost.1",
            &long_label,
        ] {
            assert!(!is_host_name(host), "{host}");
            assert_eq!(resolve(host, &any), Resolution::NotFound, "{host}");
        }
        for host in ["localhost", "example.com.", "a_b.example", "1.example"] {
            assert!(is_host_name(host), "{host}");
        }
    }
}
