//! Adaptive per-host concurrency learning and active connection coordination.
//!
//! Inspired by Mister Download Manager's `hosts.rs`:
//! - Tracks the maximum simultaneously receiving connections per host (`working`) and refusals
//!   (`refused` on 429/503/403/connect errors while other connections to the same host are
//!   succeeding). After 2 refusals within `DECAY`, learns the host's concurrency cap so excess
//!   workers retire cleanly instead of failing the download or risking bans, and subsequent
//!   downloads to the same host start at the learned cap.
//! - Tracks active receiving connections per `(host, port)` (`OwnConnection`) so throttled
//!   workers (429/503) can wake up immediately when one of our own connections finishes.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::Notify;
use url::Url;

/// How long a learned host connection cap remains valid without fresh observations.
pub const DECAY: Duration = Duration::from_secs(10 * 60);
/// Consecutive refusal observations required before enforcing a cap (avoids reacting to a single blip).
const NEEDED: u32 = 2;

#[derive(Debug, Clone, Copy)]
struct Learned {
    cap: u32,
    seen: u32,
    at: Instant,
    /// Peak simultaneously receiving connections ever seen for this host (acts as cap floor).
    most: u32,
}

impl Learned {
    fn fresh() -> Self {
        Self {
            cap: 0,
            seen: 0,
            at: Instant::now(),
            most: 0,
        }
    }
}

#[derive(Debug, Default)]
struct OwnServer {
    open: AtomicU32,
    ended: Notify,
}

/// Shared per-host concurrency learner and own-connection tracker.
#[derive(Debug, Default)]
pub struct HostLimits {
    hosts: Mutex<HashMap<String, Learned>>,
    own: Mutex<HashMap<String, Arc<OwnServer>>>,
}

impl HostLimits {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the learned connection cap for `host`, if enforced and not decayed.
    pub fn cap(&self, host: &str) -> Option<u32> {
        let key = host.to_ascii_lowercase();
        let mut hosts = self.hosts.lock();
        match hosts.get(&key) {
            Some(l) if l.at.elapsed() >= DECAY => {
                hosts.remove(&key);
                None
            }
            Some(l) if l.seen >= NEEDED => Some(l.cap),
            _ => None,
        }
    }

    /// Record that an extra connection to `host` was refused while `working` other connections
    /// were actively receiving data. Returns `Some(cap)` once the cap is active.
    pub fn refused(&self, host: &str, working: u32) -> Option<u32> {
        let key = host.to_ascii_lowercase();
        let mut hosts = self.hosts.lock();
        let l = hosts.entry(key).or_insert_with(Learned::fresh);
        if l.at.elapsed() >= DECAY {
            *l = Learned::fresh();
        }
        l.cap = l.cap.max(working.max(1)).max(l.most);
        l.seen += 1;
        l.at = Instant::now();
        (l.seen >= NEEDED).then_some(l.cap)
    }

    /// Record that `working` connections to `host` are simultaneously receiving data.
    /// Kept before any refusal as the floor of future caps, and raises an overly low learned cap.
    pub fn working(&self, host: &str, working: u32) {
        if working == 0 || host.is_empty() {
            return;
        }
        let key = host.to_ascii_lowercase();
        let mut hosts = self.hosts.lock();
        let l = hosts.entry(key).or_insert_with(Learned::fresh);
        if l.at.elapsed() >= DECAY {
            *l = Learned::fresh();
        }
        if working > l.most {
            l.most = working;
            l.at = Instant::now();
        }
        l.cap = l.cap.max(working);
    }

    fn own_entry(&self, server: &str) -> Arc<OwnServer> {
        let mut map = self.own.lock();
        if map.len() > 256 {
            map.retain(|_, v| v.open.load(Ordering::Acquire) > 0);
        }
        map.entry(server.to_owned()).or_default().clone()
    }

    /// Register one active receiving connection to `server` (`host:port`) until dropped.
    pub fn open_connection(&self, server: &str) -> OwnConnection {
        let entry = self.own_entry(server);
        entry.open.fetch_add(1, Ordering::SeqCst);
        OwnConnection { entry }
    }

    /// Number of our own active receiving connections currently open to `server`.
    pub fn own_open(&self, server: &str) -> u32 {
        self.own
            .lock()
            .get(server)
            .map_or(0, |o| o.open.load(Ordering::SeqCst))
    }

    /// Wait up to `max_wait`, returning `true` early if one of our connections to `server` ends.
    pub async fn wait_connection_end(&self, server: &str, max_wait: Duration) -> bool {
        let entry = self.own_entry(server);
        let notified = entry.ended.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        tokio::time::timeout(max_wait, notified).await.is_ok()
    }
}

/// RAII guard for one active receiving connection to a server.
#[derive(Debug)]
pub struct OwnConnection {
    entry: Arc<OwnServer>,
}

impl Drop for OwnConnection {
    fn drop(&mut self) {
        self.entry.open.fetch_sub(1, Ordering::SeqCst);
        self.entry.ended.notify_one();
    }
}

/// Canonical `host:port` key for `OwnConnection` tracking.
pub fn server_key(url: &Url) -> String {
    format!(
        "{}:{}",
        url.host_str().unwrap_or("").to_ascii_lowercase(),
        url.port_or_known_default().unwrap_or(0)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learns_host_cap_with_working_floor() {
        let limits = HostLimits::new();
        limits.working("cdn.example.com", 2);
        assert_eq!(limits.cap("cdn.example.com"), None);

        // First refusal does not enforce cap yet.
        assert_eq!(limits.refused("cdn.example.com", 1), None);
        assert_eq!(limits.cap("cdn.example.com"), None);

        // Second refusal enforces cap using working floor (2, not 1).
        assert_eq!(limits.refused("cdn.example.com", 1), Some(2));
        assert_eq!(limits.cap("CDN.EXAMPLE.COM"), Some(2));

        // Seeing more working connections raises the learned cap.
        limits.working("cdn.example.com", 4);
        assert_eq!(limits.cap("cdn.example.com"), Some(4));
    }

    #[tokio::test]
    async fn own_connection_drop_wakes_waiter() {
        let limits = Arc::new(HostLimits::new());
        let guard = limits.open_connection("example.com:443");
        assert_eq!(limits.own_open("example.com:443"), 1);

        let l2 = limits.clone();
        let waiter = tokio::spawn(async move {
            l2.wait_connection_end("example.com:443", Duration::from_secs(5))
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(guard);
        assert!(waiter.await.unwrap());
        assert_eq!(limits.own_open("example.com:443"), 0);
    }
}
