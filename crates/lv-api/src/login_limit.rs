//! Slows down password guessing.
//!
//! Wrong passwords are counted for 15 minutes from the first one:
//! - per account and address, to stop someone guessing at one account, without
//!   letting them lock its owner out from elsewhere;
//! - per address, to stop them trying a common password on many accounts;
//! - per account, to stop them using many addresses.
//!
//! Counts are kept in memory, so restarting the server clears them.

use std::collections::HashMap;
use std::convert::Infallible;
use std::hash::Hash;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::{request::Parts, HeaderMap};
use ipnet::IpNet;

use crate::state::AppState;

const WINDOW: Duration = Duration::from_secs(15 * 60);
const MAX_PER_ACCOUNT_AND_ADDRESS: u32 = 10;
const MAX_PER_ADDRESS: u32 = 100;
const MAX_PER_ACCOUNT: u32 = 100;
/// Long enough for any username or email. Keeps memory use bounded.
const MAX_ACCOUNT_CHARS: usize = 254;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    AccountAndAddress(String, IpAddr),
    Address(IpAddr),
    Account(String),
}

impl Key {
    fn max(&self) -> u32 {
        match self {
            Key::AccountAndAddress(..) => MAX_PER_ACCOUNT_AND_ADDRESS,
            Key::Address(_) => MAX_PER_ADDRESS,
            Key::Account(_) => MAX_PER_ACCOUNT,
        }
    }
}

struct Count {
    attempts: u32,
    ends: Instant,
}

#[derive(Default)]
struct Counts {
    by_key: HashMap<Key, Count>,
    /// Drop finished counts once there are this many.
    prune_at: usize,
}

#[derive(Default)]
pub struct LoginLimiter {
    counts: Mutex<Counts>,
}

/// An attempt that's been counted as a failure until it's known to be otherwise,
/// so that sending many at once doesn't get around the limits.
#[must_use]
pub struct Attempt<'a> {
    limiter: &'a LoginLimiter,
    keys: [Key; 3],
}

impl LoginLimiter {
    /// Counts an attempt at `account`, or returns how long to wait first.
    pub fn start(&self, address: IpAddr, account: &str) -> Result<Attempt<'_>, Duration> {
        self.start_at(address, account, Instant::now())
    }

    fn start_at(
        &self,
        address: IpAddr,
        account: &str,
        now: Instant,
    ) -> Result<Attempt<'_>, Duration> {
        let address = network(address);
        let account: String = account
            .trim()
            .chars()
            .take(MAX_ACCOUNT_CHARS)
            .flat_map(char::to_lowercase)
            .collect();
        let keys = [
            Key::AccountAndAddress(account.clone(), address),
            Key::Address(address),
            Key::Account(account),
        ];

        let mut counts = self.lock();
        let wait = keys
            .iter()
            .filter_map(|key| counts.by_key.get(key).map(|count| (key, count)))
            .filter(|(key, count)| count.ends > now && count.attempts >= key.max())
            .map(|(_, count)| count.ends - now)
            .max();
        if let Some(wait) = wait {
            return Err(wait);
        }

        if counts.by_key.len() >= counts.prune_at {
            counts.by_key.retain(|_, count| count.ends > now);
            counts.prune_at = (counts.by_key.len() * 2).max(1000);
        }
        for key in &keys {
            let count = counts.by_key.entry(key.clone()).or_insert(Count {
                attempts: 0,
                ends: now + WINDOW,
            });
            if count.ends <= now {
                count.attempts = 0;
                count.ends = now + WINDOW;
            }
            count.attempts += 1;
        }
        Ok(Attempt {
            limiter: self,
            keys,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Attempt<'_> {
    /// The password was right, so forget earlier mistakes from this address. The
    /// other counts stay: an attacker may have an account of their own.
    pub fn succeeded(self) {
        let mut counts = self.limiter.lock();
        self.uncount(&mut counts);
        counts.by_key.remove(&self.keys[0]);
    }

    /// The attempt failed for some other reason than a wrong password.
    pub fn cancel(self) {
        self.uncount(&mut self.limiter.lock());
    }

    fn uncount(&self, counts: &mut Counts) {
        for key in &self.keys {
            if let Some(count) = counts.by_key.get_mut(key) {
                count.attempts = count.attempts.saturating_sub(1);
            }
        }
    }
}

/// One IPv6 customer usually has a whole /64 to pick addresses from.
fn network(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) => {
            let [a, b, c, d, ..] = v6.segments();
            Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0).into()
        }
        v4 => v4,
    }
}

/// The proxies whose `X-Forwarded-For` header is believed.
#[derive(Clone, Default)]
pub struct TrustedProxies(Vec<IpNet>);

impl TrustedProxies {
    /// Parses comma-separated addresses and CIDR ranges.
    pub fn parse(list: &str) -> anyhow::Result<Self> {
        list.split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| {
                entry
                    .parse::<IpNet>()
                    .or_else(|_| entry.parse::<IpAddr>().map(IpNet::from))
                    .with_context(|| {
                        format!("trusted_proxies: '{entry}' isn't an address or range")
                    })
            })
            .collect::<anyhow::Result<_>>()
            .map(Self)
    }

    fn contains(&self, address: IpAddr) -> bool {
        self.0.iter().any(|net| net.contains(&address))
    }

    /// Where a request really came from. Each proxy adds the address it was
    /// called from to the end of the header, so this reads backwards and stops
    /// at the first address that isn't a proxy: anything before that could have
    /// been made up by the client.
    fn client(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let mut client = peer.to_canonical();
        let forwarded: Vec<&str> = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .collect();
        for entry in forwarded.iter().rev() {
            if !self.contains(client) {
                break;
            }
            let Ok(address) = entry.trim().parse::<IpAddr>() else {
                break;
            };
            client = address.to_canonical();
        }
        client
    }
}

/// The address a request came from.
pub struct ClientAddress(pub IpAddr);

impl FromRequestParts<AppState> for ClientAddress {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        // Only missing if the router isn't served with connect info. Everyone
        // then shares one address, so the limits still apply.
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or(Ipv4Addr::UNSPECIFIED.into(), |info| info.0.ip());
        Ok(Self(state.trusted_proxies.client(peer, &parts.headers)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// Makes `n` wrong guesses, and returns how many were let through.
    fn guess(limiter: &LoginLimiter, address: &str, account: &str, n: u32, now: Instant) -> u32 {
        (0..n)
            .filter(|_| limiter.start_at(ip(address), account, now).is_ok())
            .count() as u32
    }

    #[test]
    fn stops_guessing_at_one_account_without_locking_out_its_owner() {
        let limiter = LoginLimiter::default();
        let now = Instant::now();
        assert_eq!(guess(&limiter, "192.0.2.1", "alice", 50, now), 10);
        assert_eq!(guess(&limiter, "192.0.2.1", " ALICE", 1, now), 0);
        assert_eq!(guess(&limiter, "192.0.2.1", "bob", 1, now), 1);
        assert_eq!(guess(&limiter, "192.0.2.2", "alice", 1, now), 1);

        let wait = limiter.start_at(ip("192.0.2.1"), "alice", now).err();
        assert_eq!(wait, Some(WINDOW));
        assert_eq!(guess(&limiter, "192.0.2.1", "alice", 50, now + WINDOW), 10);
    }

    #[test]
    fn limits_one_address_and_one_account_overall() {
        let limiter = LoginLimiter::default();
        let now = Instant::now();
        let many_accounts: u32 = (0..200)
            .map(|i| guess(&limiter, "192.0.2.1", &format!("user{i}"), 1, now))
            .sum();
        assert_eq!(many_accounts, 100);
        let many_addresses: u32 = (0..200)
            .map(|i| guess(&limiter, &format!("198.51.100.{i}"), "alice", 1, now))
            .sum();
        assert_eq!(many_addresses, 100);
        // Addresses in one IPv6 /64 count as one.
        let one_v6: u32 = (0..50)
            .map(|i| guess(&limiter, &format!("2001:db8::{i}"), "carol", 1, now))
            .sum();
        assert_eq!(one_v6, 10);
    }

    #[test]
    fn only_wrong_passwords_count() {
        let limiter = LoginLimiter::default();
        let now = Instant::now();
        let start = || limiter.start_at(ip("192.0.2.1"), "alice", now);
        for _ in 0..200 {
            start().unwrap().cancel();
            start().unwrap().succeeded();
        }
        guess(&limiter, "192.0.2.1", "alice", 9, now);
        start().unwrap().succeeded();
        assert_eq!(guess(&limiter, "192.0.2.1", "alice", 50, now), 10);
        // Signing in to your own account doesn't clear the count for the address.
        assert_eq!(
            limiter.lock().by_key[&Key::Address(ip("192.0.2.1"))].attempts,
            19
        );
    }

    #[test]
    fn finished_counts_are_dropped() {
        let limiter = LoginLimiter::default();
        let now = Instant::now();
        for i in 0..5000u32 {
            let address = Ipv4Addr::from(0x0a00_0000 + i).to_string();
            guess(&limiter, &address, &format!("user{i}"), 1, now);
        }
        guess(&limiter, "192.0.2.1", "alice", 1, now + WINDOW);
        for i in 0..2000 {
            guess(&limiter, "192.0.2.1", &format!("x{i}"), 1, now + WINDOW);
        }
        let mut counts = limiter.lock();
        counts.prune_at = 0;
        drop(counts);
        guess(&limiter, "192.0.2.2", "alice", 1, now + WINDOW);
        assert!(limiter.lock().by_key.len() < 1000);
    }

    #[test]
    fn only_trusted_proxies_can_say_where_a_request_came_from() {
        let mut headers = HeaderMap::new();
        headers.append("x-forwarded-for", "1.1.1.1, 203.0.113.9".parse().unwrap());
        headers.append("x-forwarded-for", "10.0.0.2".parse().unwrap());
        let client = |proxies: &str, peer: &str| {
            let proxies = TrustedProxies::parse(proxies).unwrap();
            proxies.client(ip(peer), &headers)
        };
        assert_eq!(client("", "10.0.0.1"), ip("10.0.0.1"));
        assert_eq!(client("10.0.0.1", "10.0.0.1"), ip("10.0.0.2"));
        // 1.1.1.1 came from the client, who could have made it up.
        assert_eq!(
            client("127.0.0.1, 10.0.0.0/8", "10.0.0.1"),
            ip("203.0.113.9")
        );
        assert_eq!(client("10.0.0.0/8", "::ffff:10.0.0.1"), ip("203.0.113.9"));
        assert_eq!(client("10.0.0.0/8", "192.0.2.1"), ip("192.0.2.1"));
        assert!(TrustedProxies::parse("nginx").is_err());
    }
}
