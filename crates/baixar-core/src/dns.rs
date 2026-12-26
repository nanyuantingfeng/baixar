//! Happy-Eyeballs staggered TCP address racing DNS resolver for `reqwest`.
//!
//! Hyper tries addresses of a host sequentially with equal slices of `connect_timeout`, so a dead
//! first IPv6/IPv4 record stalls every new connection. When a host resolves to multiple IPs, this
//! resolver interleaves address families (RFC 8305), races staggered TCP connects (250 ms apart),
//! promotes the fastest reachable IP to the front, and caches the winner for 5 minutes so subsequent
//! connections connect immediately without re-racing.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::task::JoinSet;

/// Head start each address gets before starting the next connect attempt (RFC 8305).
const STAGGER: Duration = Duration::from_millis(250);
/// Maximum time spent racing addresses before falling back to resolver order.
const RACE_BUDGET: Duration = Duration::from_secs(3);
/// How long a winning IP is preferred without racing again.
const REMEMBER: Duration = Duration::from_secs(300);
/// Upper bound on cached host entries to keep memory bounded in long-running desktop sessions.
const MAX_CACHED_HOSTS: usize = 512;

#[derive(Debug)]
pub struct RacingDnsResolver {
    probe_port: u16,
    lookup_timeout: Duration,
    winners: Arc<Mutex<HashMap<String, (IpAddr, Instant)>>>,
}

impl RacingDnsResolver {
    pub fn new(probe_port: u16, connect_timeout: Duration) -> Self {
        Self {
            probe_port,
            // Bound DNS lookup to 90% of connect_timeout so a hung system resolver fails cleanly
            // as a DNS lookup error rather than consuming the entire connect budget.
            lookup_timeout: connect_timeout.mul_f64(0.9).max(Duration::from_secs(2)),
            winners: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl Resolve for RacingDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_ascii_lowercase();
        let port = self.probe_port;
        let lookup_timeout = self.lookup_timeout;
        let winners = self.winners.clone();

        Box::pin(async move {
            let lookup = tokio::net::lookup_host((host.as_str(), port));
            let resolved = tokio::time::timeout(lookup_timeout, lookup)
                .await
                .map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("DNS lookup timed out for {host}"),
                    )
                })??;

            let mut ips = Vec::new();
            for addr in resolved {
                let ip = addr.ip();
                if !ips.contains(&ip) {
                    ips.push(ip);
                }
            }

            let ordered = if ips.len() >= 2
                && !is_local_host(&host)
                && !ips.iter().all(IpAddr::is_loopback)
            {
                let interleaved = interleave_families(ips);
                reachable_first(&host, interleaved, port, &winners).await
            } else {
                ips
            };

            // Port 0 tells reqwest/hyper to use the URL's actual port.
            let addrs: Addrs = Box::new(ordered.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(addrs)
        })
    }
}

fn is_local_host(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    !host.contains('.')
        || ["localhost", "local", "lan", "home.arpa", "internal"]
            .iter()
            .any(|tld| host == *tld || host.ends_with(&format!(".{tld}")))
}

/// Interleave IPv6 and IPv4 addresses (RFC 8305 style) so a host returning multiple broken IPv6
/// records still tries IPv4 after a single `STAGGER` interval.
fn interleave_families(ips: Vec<IpAddr>) -> Vec<IpAddr> {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    let prefer_v4 = ips.first().is_some_and(IpAddr::is_ipv4);
    for ip in ips {
        if ip.is_ipv4() {
            v4.push(ip);
        } else {
            v6.push(ip);
        }
    }
    let (first, second) = if prefer_v4 { (v4, v6) } else { (v6, v4) };
    let mut out = Vec::with_capacity(first.len() + second.len());
    let mut i = 0;
    while i < first.len() || i < second.len() {
        if i < first.len() {
            out.push(first[i]);
        }
        if i < second.len() {
            out.push(second[i]);
        }
        i += 1;
    }
    out
}

async fn reachable_first(
    host: &str,
    mut ips: Vec<IpAddr>,
    port: u16,
    winners: &Mutex<HashMap<String, (IpAddr, Instant)>>,
) -> Vec<IpAddr> {
    if ips.len() < 2 {
        return ips;
    }

    let remembered = {
        let cache = winners.lock();
        cache
            .get(host)
            .filter(|(_, at)| at.elapsed() < REMEMBER)
            .map(|(ip, _)| *ip)
    };

    let winner_idx = match remembered.and_then(|ip| ips.iter().position(|x| *x == ip)) {
        Some(i) => Some(i),
        None => race_tcp(&ips, port).await,
    };

    if let Some(i) = winner_idx {
        {
            let mut cache = winners.lock();
            if cache.len() >= MAX_CACHED_HOSTS {
                cache.retain(|_, (_, at)| at.elapsed() < REMEMBER);
                if cache.len() >= MAX_CACHED_HOSTS {
                    cache.clear();
                }
            }
            cache.insert(host.to_owned(), (ips[i], Instant::now()));
        }
        let ip = ips.remove(i);
        ips.insert(0, ip);
    }
    ips
}

async fn race_tcp(ips: &[IpAddr], port: u16) -> Option<usize> {
    let deadline = tokio::time::Instant::now() + RACE_BUDGET;
    let mut attempts = JoinSet::new();
    let mut next = 0usize;
    let mut first_refused: Option<usize> = None;

    loop {
        if next < ips.len() {
            let addr = SocketAddr::new(ips[next], port);
            let idx = next;
            attempts.spawn(async move {
                match tokio::net::TcpStream::connect(addr).await {
                    Ok(_) => (idx, true, false),
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                        (idx, false, true)
                    }
                    Err(_) => (idx, false, false),
                }
            });
            next += 1;
        } else if attempts.is_empty() {
            return first_refused;
        }

        let wait = if next < ips.len() {
            STAGGER
        } else if first_refused.is_some() {
            STAGGER.min(deadline.saturating_duration_since(tokio::time::Instant::now()))
        } else {
            deadline.saturating_duration_since(tokio::time::Instant::now())
        };

        match tokio::time::timeout(wait, attempts.join_next()).await {
            Ok(Some(Ok((i, true, _)))) => return Some(i),
            Ok(Some(Ok((i, false, true)))) => {
                first_refused.get_or_insert(i);
            }
            Ok(_) => {}
            Err(_) if next < ips.len() => {}
            Err(_) => return first_refused,
        }

        if tokio::time::Instant::now() >= deadline {
            return first_refused;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaves_address_families() {
        let ips: Vec<IpAddr> = vec![
            "2001:db8::1".parse().unwrap(),
            "2001:db8::2".parse().unwrap(),
            "192.0.2.1".parse().unwrap(),
            "192.0.2.2".parse().unwrap(),
        ];
        let out = interleave_families(ips);
        assert_eq!(
            out,
            vec![
                "2001:db8::1".parse::<IpAddr>().unwrap(),
                "192.0.2.1".parse::<IpAddr>().unwrap(),
                "2001:db8::2".parse::<IpAddr>().unwrap(),
                "192.0.2.2".parse::<IpAddr>().unwrap(),
            ]
        );
    }

    #[test]
    fn recognizes_local_names() {
        assert!(is_local_host("localhost"));
        assert!(is_local_host("printer.local"));
        assert!(is_local_host("nas"));
        assert!(!is_local_host("github.com"));
        assert!(!is_local_host("cdn.jsdelivr.net"));
    }

    #[tokio::test]
    async fn single_ip_does_not_race() {
        let winners = Mutex::new(HashMap::new());
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let started = Instant::now();
        let res = reachable_first("single.example", vec![ip], 443, &winners).await;
        assert_eq!(res, vec![ip]);
        assert!(started.elapsed() < Duration::from_millis(50));
    }
}
