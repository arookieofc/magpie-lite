//! In-memory browser sessions issued by account/password login.
//!
//! Session tokens are random, opaque, and never written to disk. Restarting
//! the gateway therefore signs everyone out; accounts and password hashes
//! remain in the configuration and encrypted secrets blob.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

/// How long a login session stays valid.
pub const SESSION_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_SESSIONS_PER_ACCOUNT: usize = 32;
const MAX_SESSIONS_GLOBAL: usize = 4096;

#[derive(Debug, Clone)]
struct Session {
    name: String,
    expires_at: Instant,
}

/// A freshly issued session token.
#[derive(Debug, Clone)]
pub struct IssuedSession {
    /// Opaque bearer token the browser stores.
    pub token: String,
    /// Unix-millisecond expiry returned to the client.
    pub expires_unix_ms: u64,
}

/// Thread-safe session token -> account name map.
#[derive(Debug, Clone, Default)]
pub struct SessionStore {
    inner: Arc<Mutex<HashMap<String, Session>>>,
}

impl SessionStore {
    /// Issue a new session for `name`, purging expired sessions first.
    pub fn issue(&self, name: &str) -> anyhow::Result<IssuedSession> {
        self.issue_with_ttl(name, SESSION_TTL)
    }

    /// Resolve a live session token to its account name.
    pub fn lookup(&self, token: &str) -> Option<String> {
        if token.is_empty() {
            return None;
        }
        let now = Instant::now();
        let mut sessions = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        match sessions.get(token) {
            Some(session) if session.expires_at > now => Some(session.name.clone()),
            Some(_) => {
                sessions.remove(token);
                None
            }
            None => None,
        }
    }

    /// Revoke one session token.
    pub fn revoke(&self, token: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(token)
            .is_some()
    }

    /// Revoke every session belonging to one account.
    pub fn revoke_account(&self, name: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|_, session| session.name != name);
    }

    fn issue_with_ttl(&self, name: &str, ttl: Duration) -> anyhow::Result<IssuedSession> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes)
            .map_err(|error| anyhow::anyhow!("cannot sample a session token: {error}"))?;
        let token = format!("mps_{}", URL_SAFE_NO_PAD.encode(bytes));
        let expires_unix_ms = unix_ms().saturating_add(ttl.as_millis() as u64);
        let now = Instant::now();
        let expires_at = now.checked_add(ttl).unwrap_or(now);
        let mut sessions = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        sessions.retain(|_, session| session.expires_at > now);
        while sessions.values().filter(|s| s.name == name).count() >= MAX_SESSIONS_PER_ACCOUNT {
            let Some(oldest) = sessions
                .iter()
                .filter(|(_, s)| s.name == name)
                .min_by_key(|(_, s)| s.expires_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            sessions.remove(&oldest);
        }
        while sessions.len() >= MAX_SESSIONS_GLOBAL {
            let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, s)| s.expires_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            sessions.remove(&oldest);
        }
        sessions.insert(
            token.clone(),
            Session {
                name: name.to_owned(),
                expires_at,
            },
        );
        Ok(IssuedSession {
            token,
            expires_unix_ms,
        })
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issues_resolves_and_revokes_sessions() {
        let store = SessionStore::default();
        let session = store.issue("alice").unwrap();
        assert!(session.token.starts_with("mps_"));
        assert_eq!(store.lookup(&session.token).as_deref(), Some("alice"));
        assert!(store.revoke(&session.token));
        assert!(store.lookup(&session.token).is_none());
    }

    #[test]
    fn revokes_every_session_for_one_account() {
        let store = SessionStore::default();
        let first = store.issue("alice").unwrap();
        let second = store.issue("alice").unwrap();
        store.revoke_account("alice");
        assert!(store.lookup(&first.token).is_none());
        assert!(store.lookup(&second.token).is_none());
    }

    #[test]
    fn expires_stale_sessions() {
        let store = SessionStore::default();
        let session = store
            .issue_with_ttl("alice", Duration::from_millis(1))
            .unwrap();
        std::thread::sleep(Duration::from_millis(5));
        assert!(store.lookup(&session.token).is_none());
    }

    #[test]
    fn caps_sessions_per_account_evicting_oldest() {
        let store = SessionStore::default();
        let mut tokens = Vec::new();
        for _ in 0..=MAX_SESSIONS_PER_ACCOUNT {
            tokens.push(store.issue("alice").unwrap().token);
        }
        assert!(store.lookup(&tokens[0]).is_none());
        assert_eq!(
            store.lookup(tokens.last().unwrap()).as_deref(),
            Some("alice")
        );
    }
}
