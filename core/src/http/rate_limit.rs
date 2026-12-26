use std::{
    collections::{hash_map::RandomState, HashMap},
    hash::BuildHasher,
    net::IpAddr,
    sync::{LazyLock, Mutex},
    time::Instant,
};

const MAX_WINDOWS: usize = 65536;
const SWEEP_INTERVAL_MS: u64 = 1000;

pub static LIMITER: LazyLock<RateLimiter> = LazyLock::new(|| RateLimiter::new(MAX_WINDOWS));

#[derive(Debug, Clone, Copy)]
pub struct RateLimit {
    pub max: u32,
    pub window_secs: u32,
}

/// What is counted together
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Index of the rule from `router_limit`
    Rule(usize),
    /// Route whose handler has asked for the limit
    Route(usize),
}

/// IPv6 clients are counted per /64: a single customer usually owns the whole prefix
#[derive(PartialEq, Eq, Hash)]
enum Client {
    V4([u8; 4]),
    V6([u8; 8]),
}

impl From<IpAddr> for Client {
    fn from(ip: IpAddr) -> Self {
        return match ip.to_canonical() {
            IpAddr::V4(ip) => Client::V4(ip.octets()),
            IpAddr::V6(ip) => {
                let mut prefix = [0; 8];
                prefix.copy_from_slice(&ip.octets()[..8]);
                Client::V6(prefix)
            }
        };
    }
}

#[derive(PartialEq, Eq, Hash)]
struct WindowKey {
    scope: Scope,
    client: Client,
    key: [u64; 2],
}

struct Window {
    ends_at: u64,
    count: u32,
}

struct Table {
    windows: HashMap<WindowKey, Window>,
    next_sweep: u64,
}

/// A fixed window per key. Expired windows are swept only when the table is full, so its size
/// stays bounded and a quiet server does not spend time on it.
pub struct RateLimiter {
    started_at: Instant,
    max_windows: usize,
    /// Random, so a client can not find two keys with the same hash
    hashers: [RandomState; 2],
    table: Mutex<Table>,
}

impl RateLimiter {
    fn new(max_windows: usize) -> Self {
        return RateLimiter {
            started_at: Instant::now(),
            max_windows,
            hashers: [RandomState::new(), RandomState::new()],
            table: Mutex::new(Table {
                windows: HashMap::new(),
                next_sweep: 0,
            }),
        };
    }

    /// `None` if allowed, otherwise the seconds until the window ends
    pub fn check(&self, scope: Scope, ip: IpAddr, key: &[u8], limit: RateLimit) -> Option<u32> {
        let now = self.started_at.elapsed().as_millis() as u64;
        return self.check_at(now, scope, ip, key, limit);
    }

    fn check_at(
        &self,
        now: u64,
        scope: Scope,
        ip: IpAddr,
        key: &[u8],
        limit: RateLimit,
    ) -> Option<u32> {
        let key = WindowKey {
            scope,
            client: ip.into(),
            key: [self.hashers[0].hash_one(key), self.hashers[1].hash_one(key)],
        };

        let mut table = self.table.lock().unwrap();
        if table.windows.len() >= self.max_windows && !table.windows.contains_key(&key) {
            table.sweep(now);

            // Otherwise one client with many addresses would close the server for everyone else
            if table.windows.len() >= self.max_windows {
                return None;
            }
        }

        let ends_at = now + u64::from(limit.window_secs) * 1000;
        let window = table
            .windows
            .entry(key)
            .or_insert(Window { ends_at, count: 0 });

        if now >= window.ends_at {
            *window = Window { ends_at, count: 0 };
        }

        if window.count >= limit.max {
            return Some((window.ends_at - now).div_ceil(1000) as u32);
        }

        window.count += 1;
        return None;
    }
}

impl Table {
    fn sweep(&mut self, now: u64) {
        // A table of live windows would be walked on every request
        if now < self.next_sweep {
            return;
        }

        self.next_sweep = now + SWEEP_INTERVAL_MS;
        self.windows.retain(|_, window| now < window.ends_at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::atomic::*, thread};

    const RULE: Scope = Scope::Rule(0);

    fn check(limiter: &RateLimiter, now: u64, ip: &str, key: &str, max: u32) -> Option<u32> {
        let limit = RateLimit {
            max,
            window_secs: 60,
        };
        return limiter.check_at(now, RULE, ip.parse().unwrap(), key.as_bytes(), limit);
    }

    #[test]
    fn reports_the_remaining_time() {
        let limiter = RateLimiter::new(10);
        for _ in 0..3 {
            assert_eq!(check(&limiter, 1000, "1.1.1.1", "", 3), None);
        }

        assert_eq!(check(&limiter, 1000, "1.1.1.1", "", 3), Some(60));
        assert_eq!(check(&limiter, 45_001, "1.1.1.1", "", 3), Some(16));
        assert_eq!(check(&limiter, 60_999, "1.1.1.1", "", 3), Some(1));
    }

    #[test]
    fn new_window_starts_when_the_old_one_ends() {
        let limiter = RateLimiter::new(10);
        assert_eq!(check(&limiter, 1000, "1.1.1.1", "", 1), None);
        assert_eq!(check(&limiter, 60_999, "1.1.1.1", "", 1), Some(1));
        assert_eq!(check(&limiter, 61_000, "1.1.1.1", "", 1), None);
        assert_eq!(check(&limiter, 61_000, "1.1.1.1", "", 1), Some(60));
    }

    #[test]
    fn rejected_requests_do_not_extend_the_window() {
        let limiter = RateLimiter::new(10);
        assert_eq!(check(&limiter, 0, "1.1.1.1", "", 1), None);
        for second in 1..60 {
            assert!(check(&limiter, second * 1000, "1.1.1.1", "", 1).is_some());
        }

        assert_eq!(check(&limiter, 60_000, "1.1.1.1", "", 1), None);
    }

    #[test]
    fn addresses_keys_and_scopes_are_counted_separately() {
        let limiter = RateLimiter::new(10);
        assert_eq!(check(&limiter, 0, "1.1.1.1", "ping", 1), None);
        assert_eq!(check(&limiter, 0, "1.1.1.2", "ping", 1), None);
        assert_eq!(check(&limiter, 0, "1.1.1.1", "mtr", 1), None);

        let ip = "1.1.1.1".parse().unwrap();
        let limit = RateLimit {
            max: 1,
            window_secs: 60,
        };
        for scope in [Scope::Rule(1), Scope::Route(0), Scope::Route(1)] {
            assert_eq!(limiter.check_at(0, scope, ip, b"ping", limit), None);
            assert_eq!(limiter.check_at(0, scope, ip, b"ping", limit), Some(60));
        }

        assert_eq!(check(&limiter, 0, "1.1.1.1", "ping", 1), Some(60));
    }

    #[test]
    fn ipv6_network_shares_one_counter() {
        let limiter = RateLimiter::new(10);
        assert_eq!(check(&limiter, 0, "2001:db8:1:2::1", "", 1), None);
        assert!(check(&limiter, 0, "2001:db8:1:2:ffff::9", "", 1).is_some());
        assert_eq!(check(&limiter, 0, "2001:db8:1:3::1", "", 1), None);
    }

    #[test]
    fn ipv4_and_ipv6_do_not_collide() {
        let limiter = RateLimiter::new(10);
        assert_eq!(check(&limiter, 0, "32.1.13.184", "", 1), None);
        assert_eq!(check(&limiter, 0, "2001:db8::", "", 1), None);
        assert!(check(&limiter, 0, "::ffff:32.1.13.184", "", 1).is_some());
    }

    #[test]
    fn full_table_drops_expired_windows_and_stays_bounded() {
        let limiter = RateLimiter::new(2);
        let len = || limiter.table.lock().unwrap().windows.len();
        check(&limiter, 0, "1.1.1.1", "", 1);
        check(&limiter, 0, "1.1.1.2", "", 1);

        for _ in 0..3 {
            assert_eq!(check(&limiter, 10_000, "1.1.1.3", "", 1), None);
        }
        assert_eq!(len(), 2);
        assert!(check(&limiter, 10_000, "1.1.1.1", "", 1).is_some());

        assert_eq!(check(&limiter, 100_000, "1.1.1.3", "", 1), None);
        assert_eq!(len(), 1);
        assert!(check(&limiter, 100_000, "1.1.1.3", "", 1).is_some());
    }

    #[test]
    fn threads_do_not_exceed_the_limit() {
        let limiter = RateLimiter::new(10);
        let allowed = AtomicU32::new(0);
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..1000 {
                        if check(&limiter, 0, "1.1.1.1", "", 500).is_none() {
                            allowed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });

        assert_eq!(allowed.into_inner(), 500);
    }
}
