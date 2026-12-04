use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const WINDOW: Duration = Duration::from_secs(60);
const MAX_BUCKETS: usize = 16_384;

pub struct Ingress {
    login_ip: Mutex<Windows<IpAddr>>,
    login_global: Mutex<Windows<()>>,
    callers: Mutex<Windows<String>>,
    accounts: Mutex<Windows<String>>,
    key_ops: Mutex<Windows<String>>,
    stats_callers: Mutex<Windows<String>>,
    trace_callers: Mutex<Windows<String>>,
    pub passwords: Arc<Semaphore>,
    pub reports: Arc<Semaphore>,
}

impl Default for Ingress {
    fn default() -> Self {
        Self {
            login_ip: Mutex::new(Windows::new()),
            login_global: Mutex::new(Windows::new()),
            callers: Mutex::new(Windows::new()),
            accounts: Mutex::new(Windows::new()),
            key_ops: Mutex::new(Windows::new()),
            stats_callers: Mutex::new(Windows::new()),
            trace_callers: Mutex::new(Windows::new()),
            passwords: Arc::new(Semaphore::new(4)),
            reports: Arc::new(Semaphore::new(2)),
        }
    }
}

impl Ingress {
    pub fn login(&self, address: IpAddr, limit: u32) -> Result<(), u64> {
        drop(self.login_ip.lock().unwrap_or_else(|error| error.into_inner())
            .enter(address, limit, 1)?);
        drop(self.login_global.lock().unwrap_or_else(|error| error.into_inner())
            .enter((), 600, 1)?);
        Ok(())
    }

    #[cfg(test)]
    pub fn inference(&self, caller: String, rpm: u32, concurrency: u32) -> Result<OwnedSemaphorePermit, u64> {
        self.callers.lock().unwrap_or_else(|error| error.into_inner())
            .enter(caller, rpm, concurrency)
    }

    pub fn inference_for_account(
        &self,
        caller: String,
        account: String,
        rpm: u32,
        concurrency: u32,
    ) -> Result<(OwnedSemaphorePermit, OwnedSemaphorePermit), u64> {
        let acct_rpm = rpm.saturating_mul(4).max(rpm);
        let acct_concurrency = concurrency.saturating_mul(4).max(concurrency);
        let key_permit = self
            .callers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .enter(caller, rpm, concurrency)?;
        let acct_permit = self
            .accounts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .enter(account, acct_rpm, acct_concurrency)?;
        Ok((key_permit, acct_permit))
    }

    pub fn key_op(&self, account: String) -> Result<OwnedSemaphorePermit, u64> {
        self.key_ops
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .enter(account, 20, 2)
    }

    pub fn stats_query(&self, caller: String) -> Result<OwnedSemaphorePermit, u64> {
        self.stats_callers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .enter(caller, 30, 1)
    }

    pub fn trace_poll(&self, caller: String) -> Result<OwnedSemaphorePermit, u64> {
        self.trace_callers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .enter(caller, 120, 4)
    }
}

struct Windows<Key> {
    buckets: HashMap<Key, Bucket>,
    cleanup: Instant,
}

struct Bucket {
    starts: VecDeque<Instant>,
    active: Arc<Semaphore>,
    capacity: u32,
}

impl<Key: Eq + Hash> Windows<Key> {
    fn new() -> Self {
        Self { buckets: HashMap::new(), cleanup: Instant::now() }
    }

    fn enter(&mut self, key: Key, rpm: u32, concurrency: u32) -> Result<OwnedSemaphorePermit, u64> {
        let now = Instant::now();
        let at_cap = self.buckets.len() >= MAX_BUCKETS && !self.buckets.contains_key(&key);
        if at_cap || now.duration_since(self.cleanup) >= WINDOW {
            self.buckets.retain(|_, bucket| {
                bucket.active.available_permits() < bucket.capacity as usize
                    || bucket.starts.back().is_some_and(|start| now.duration_since(*start) < WINDOW)
            });
            self.cleanup = now;
        }
        if self.buckets.len() >= MAX_BUCKETS && !self.buckets.contains_key(&key) {
            return Err(WINDOW.as_secs());
        }
        let bucket = self.buckets.entry(key).or_insert_with(|| Bucket {
            starts: VecDeque::new(),
            active: Arc::new(Semaphore::new(concurrency as usize)),
            capacity: concurrency,
        });
        if bucket.capacity != concurrency && bucket.active.available_permits() == bucket.capacity as usize {
            bucket.active = Arc::new(Semaphore::new(concurrency as usize));
            bucket.capacity = concurrency;
        }
        while bucket.starts.front().is_some_and(|start| now.duration_since(*start) >= WINDOW) {
            bucket.starts.pop_front();
        }
        if bucket.starts.len() >= rpm as usize {
            let remaining = WINDOW.saturating_sub(now.duration_since(*bucket.starts.front().expect("positive RPM")));
            return Err(remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0));
        }
        if bucket.capacity.saturating_sub(bucket.active.available_permits() as u32) >= concurrency {
            return Err(1);
        }
        let permit = Arc::clone(&bucket.active).try_acquire_owned().map_err(|_| 1u64)?;
        bucket.starts.push_back(now);
        Ok(permit)
    }
}

pub fn client_ip<Body>(request: &Request<Body>, trusted_proxy: Option<IpAddr>) -> IpAddr {
    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip().to_canonical());
    if let Some(peer) = peer {
        if trusted_proxy.map(|address| address.to_canonical()) == Some(peer)
            && let Some(forwarded) = real_ip(request.headers())
        {
            return forwarded;
        }
        return peer;
    }
    IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
}

fn real_ip(headers: &HeaderMap) -> Option<IpAddr> {
    let mut values = headers.get_all("x-real-ip").iter();
    let value = values.next()?.to_str().ok()?.parse::<IpAddr>().ok()?;
    values.next().is_none().then(|| value.to_canonical())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_headers_are_used_only_for_the_configured_peer() {
        let mut request = Request::builder().header("X-Real-IP", "203.0.113.9").body(()).unwrap();
        let peer: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        assert_eq!(client_ip(&request, None), peer.ip());
        assert_eq!(client_ip(&request, Some(peer.ip())), "203.0.113.9".parse::<IpAddr>().unwrap());
        request.headers_mut().append("X-Real-IP", "203.0.113.10".parse().unwrap());
        assert_eq!(client_ip(&request, Some(peer.ip())), peer.ip());
    }

    #[test]
    fn concurrency_and_rpm_have_separate_limits_per_key() {
        let ingress = Ingress::default();
        let slot = ingress.inference("alice/key".into(), 2, 1).unwrap();
        assert_eq!(ingress.inference("alice/key".into(), 2, 1).unwrap_err(), 1);
        assert!(ingress.inference("bob/key".into(), 2, 1).is_ok());
        drop(slot);
        drop(ingress.inference("alice/key".into(), 2, 1).unwrap());
        assert!(ingress.inference("alice/key".into(), 2, 1).unwrap_err() > 1);
    }

    #[test]
    fn account_inference_limit_caps_requests_across_multiple_keys() {
        let ingress = Ingress::default();
        // Per-key rpm=1, concurrency=1 => account cap is rpm=4, concurrency=4.
        let mut held = Vec::new();
        for idx in 0..4 {
            held.push(
                ingress
                    .inference_for_account(format!("alice/key-{idx}"), "alice".into(), 1, 1)
                    .unwrap(),
            );
        }
        // Fifth distinct key for the same account hits account-level concurrency limit.
        assert!(
            ingress
                .inference_for_account("alice/key-4".into(), "alice".into(), 1, 1)
                .is_err()
        );
        // Another account is unaffected.
        assert!(
            ingress
                .inference_for_account("bob/key-0".into(), "bob".into(), 1, 1)
                .is_ok()
        );
        drop(held);
    }
}
