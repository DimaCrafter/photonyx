use crate::net::IpNet;
use std::net::IpAddr;

fn is_trusted(ip: IpAddr, trusted: &[IpNet]) -> bool {
    return trusted.iter().any(|net| net.contains(ip));
}

pub fn resolve_client<'h>(
    peer: IpAddr,
    forwarded: impl Iterator<Item = &'h str>,
    trusted: &[IpNet],
) -> IpAddr {
    let mut client = peer.to_canonical();

    if !is_trusted(client, trusted) {
        return client;
    }

    let values: Vec<&str> = forwarded.collect();

    for entry in values.iter().rev().flat_map(|value| value.rsplit(',')) {
        if !is_trusted(client, trusted) {
            break;
        }

        match entry.trim().parse::<IpAddr>() {
            Ok(ip) => client = ip.to_canonical(),
            Err(_) => break,
        }
    }

    return client;
}

#[cfg(test)]
mod tests {
    use super::resolve_client;
    use crate::net::IpNet;
    use std::net::IpAddr;

    fn nets(list: &[&str]) -> Vec<IpNet> {
        return list
            .iter()
            .map(|text| IpNet::parse(text).unwrap())
            .collect();
    }

    fn client(peer: &str, forwarded: &[&str], trusted: &[&str]) -> String {
        let peer = peer.parse::<IpAddr>().unwrap();
        return resolve_client(peer, forwarded.iter().copied(), &nets(trusted)).to_string();
    }

    #[test]
    fn forwarded_needs_a_trusted_proxy() {
        assert_eq!(client("127.0.0.1", &["9.9.9.9"], &["127.0.0.1"]), "9.9.9.9");
        assert_eq!(
            client("127.0.0.1", &["2606:4700:4700::1111"], &["127.0.0.1"]),
            "2606:4700:4700::1111"
        );
        assert_eq!(client("1.2.3.4", &["9.9.9.9"], &["127.0.0.1"]), "1.2.3.4");
        assert_eq!(client("1.2.3.4", &["9.9.9.9"], &[]), "1.2.3.4");
        assert_eq!(client("127.0.0.1", &["9.9.9.9"], &[]), "127.0.0.1");
    }

    #[test]
    fn bad_forwarded_stops_at_the_last_trusted() {
        assert_eq!(client("127.0.0.1", &[], &["127.0.0.1"]), "127.0.0.1");
        assert_eq!(client("127.0.0.1", &[""], &["127.0.0.1"]), "127.0.0.1");
        assert_eq!(
            client("127.0.0.1", &["<script>"], &["127.0.0.1"]),
            "127.0.0.1"
        );
        assert_eq!(
            client("127.0.0.1", &["1.2.3.4:80"], &["127.0.0.1"]),
            "127.0.0.1"
        );
        assert_eq!(
            client("127.0.0.1", &["fe80::1%eth0"], &["127.0.0.1"]),
            "127.0.0.1"
        );
        assert_eq!(
            client("127.0.0.1", &["9.9.9.9, "], &["127.0.0.1"]),
            "127.0.0.1"
        );
    }

    #[test]
    fn forwarded_is_read_from_the_right() {
        assert_eq!(
            client("127.0.0.1", &["1.1.1.1, 2.2.2.2"], &["127.0.0.1"]),
            "2.2.2.2"
        );
        assert_eq!(
            client("127.0.0.1", &["<script>, 2.2.2.2"], &["127.0.0.1"]),
            "2.2.2.2"
        );
        assert_eq!(
            client("127.0.0.1", &["1.1.1.1,2.2.2.2"], &["127.0.0.1"]),
            "2.2.2.2"
        );
    }

    #[test]
    fn chain_of_trusted_proxies() {
        let trusted = ["127.0.0.1", "10.0.0.0/8"];

        assert_eq!(
            client("127.0.0.1", &["1.1.1.1, 9.9.9.9, 10.1.2.3"], &trusted),
            "9.9.9.9"
        );
        assert_eq!(
            client("127.0.0.1", &["10.0.0.2, 10.1.2.3"], &trusted),
            "10.0.0.2"
        );
        assert_eq!(
            client("127.0.0.1", &["1.1.1.1", "9.9.9.9, 10.1.2.3"], &trusted),
            "9.9.9.9"
        );
        assert_eq!(
            client("127.0.0.1", &["9.9.9.9", "10.1.2.3"], &trusted),
            "9.9.9.9"
        );
    }

    #[test]
    fn subnets() {
        assert_eq!(
            client("10.20.30.40", &["9.9.9.9"], &["10.0.0.0/8"]),
            "9.9.9.9"
        );
        assert_eq!(
            client("11.0.0.1", &["9.9.9.9"], &["10.0.0.0/8"]),
            "11.0.0.1"
        );
        assert_eq!(client("fd00::5", &["9.9.9.9"], &["fd00::/8"]), "9.9.9.9");
        assert_eq!(client("fe00::5", &["9.9.9.9"], &["fd00::/8"]), "fe00::5");
        assert_eq!(client("5.6.7.8", &["9.9.9.9"], &["0.0.0.0/0"]), "9.9.9.9");
        assert_eq!(client("::1", &["9.9.9.9"], &["0.0.0.0/0"]), "::1");
        assert_eq!(client("::1", &["9.9.9.9"], &["::/0"]), "9.9.9.9");
    }

    #[test]
    fn mapped_addresses() {
        assert_eq!(
            client("::ffff:127.0.0.1", &["9.9.9.9"], &["127.0.0.1"]),
            "9.9.9.9"
        );
        assert_eq!(client("::ffff:1.2.3.4", &[], &[]), "1.2.3.4");
        assert_eq!(
            client("127.0.0.1", &["::ffff:9.9.9.9"], &["127.0.0.1"]),
            "9.9.9.9"
        );
        assert_eq!(
            client("127.0.0.1", &["9.9.9.9"], &["::ffff:127.0.0.1"]),
            "9.9.9.9"
        );
    }
}
