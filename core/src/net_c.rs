use crate::net::{self, Family, IpNet, Resolution, ResolveOptions};
use bindings::c::Slice;
use std::{mem, net::IpAddr};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CIpAddress {
    /// 4 or 6
    pub family: u8,
    /// IPv4 takes the first 4 bytes
    pub bytes: [u8; 16],
}

impl From<IpAddr> for CIpAddress {
    fn from(ip: IpAddr) -> Self {
        let mut bytes = [0u8; 16];

        return match ip {
            IpAddr::V4(v4) => {
                bytes[..4].copy_from_slice(&v4.octets());
                CIpAddress { family: 4, bytes }
            }
            IpAddr::V6(v6) => CIpAddress {
                family: 6,
                bytes: v6.octets(),
            },
        };
    }
}

impl From<&CIpAddress> for IpAddr {
    fn from(ip: &CIpAddress) -> Self {
        if ip.family == 4 {
            let [a, b, c, d, ..] = ip.bytes;
            return IpAddr::from([a, b, c, d]);
        }

        return IpAddr::from(ip.bytes);
    }
}

#[repr(C)]
pub struct CNetwork {
    pub address: CIpAddress,
    pub prefix: u8,
}

impl CNetwork {
    /// `None` if the module has filled it with an impossible prefix
    fn read(&self) -> Option<IpNet> {
        return IpNet::new((&self.address).into(), self.prefix);
    }
}

unsafe fn text(value: &Slice<u8>) -> &str {
    return str::from_utf8(value.as_slice()).unwrap_or("");
}

#[no_mangle]
pub unsafe extern "C" fn net_parse_ip(value: Slice<u8>, out: &mut CIpAddress) -> bool {
    let Some(ip) = net::parse_ip(text(&value)) else {
        return false;
    };

    *out = ip.into();
    return true;
}

#[no_mangle]
pub unsafe extern "C" fn net_parse_network(value: Slice<u8>, out: &mut CNetwork) -> bool {
    let Some(network) = IpNet::parse(text(&value)) else {
        return false;
    };

    *out = CNetwork {
        address: network.addr().into(),
        prefix: network.prefix(),
    };
    return true;
}

#[no_mangle]
pub extern "C" fn net_contains(network: &CNetwork, ip: &CIpAddress) -> bool {
    return network
        .read()
        .is_some_and(|network| network.contains(ip.into()));
}

/// A public address or an address from `networks`
#[no_mangle]
pub unsafe extern "C" fn net_is_allowed(ip: &CIpAddress, networks: Slice<CNetwork>) -> bool {
    return net::is_public(ip.into())
        || networks
            .as_slice()
            .iter()
            .any(|network| net_contains(network, ip));
}

#[repr(u8)]
pub enum CResolutionStatus {
    /// `addresses` are allowed
    Allowed,
    /// `addresses` has only the first forbidden one
    Forbidden,
    NotFound,
}

#[repr(C)]
pub struct CResolution {
    pub status: CResolutionStatus,
    pub addresses: Slice<CIpAddress>,
}

/// `family` is 4, 6 or 0 for both. Free the result with `net_resolution_deinit`.
#[no_mangle]
pub unsafe extern "C" fn net_resolve(
    host: Slice<u8>,
    family: u8,
    allow: Slice<CNetwork>,
    skip_forbidden: bool,
) -> CResolution {
    let options = ResolveOptions {
        family: match family {
            4 => Some(Family::V4),
            6 => Some(Family::V6),
            _ => None,
        },
        allow: allow.as_slice().iter().filter_map(CNetwork::read).collect(),
        skip_forbidden,
    };

    let (status, addresses) = match net::resolve(text(&host), &options) {
        Resolution::Addresses(list) => (CResolutionStatus::Allowed, list),
        Resolution::Forbidden(ip) => (CResolutionStatus::Forbidden, vec![ip]),
        Resolution::NotFound => (CResolutionStatus::NotFound, Vec::new()),
    };

    // Without spare capacity the length is enough to free the list
    let list: Box<[CIpAddress]> = addresses.into_iter().map(CIpAddress::from).collect();
    let list = list.into_vec();
    let addresses = Slice::for_vec(&list);
    mem::forget(list);

    return CResolution { status, addresses };
}

#[no_mangle]
pub unsafe extern "C" fn net_resolution_deinit(resolution: CResolution) {
    let list = resolution.addresses.as_slice();
    if !list.is_empty() {
        drop(Box::from_raw(
            list as *const [CIpAddress] as *mut [CIpAddress],
        ));
    }
}
