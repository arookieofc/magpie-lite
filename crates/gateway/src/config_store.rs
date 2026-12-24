//! Serialized, persistent configuration updates shared by request handlers.
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use fs2::FileExt;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::config::{Config, ConfigSnapshot};
#[cfg(feature = "external")]
use crate::session::{IssuedSession, SessionStore};

pub use magpie_router::auth::{Permission, Role};

/// The identity a request carries, derived from the token it presented.
#[derive(Debug, Clone)]
pub struct Principal {
    /// A stable, secret-free name for the caller.
    pub name: String,
    /// The configured key name. Empty for account sessions.
    pub api_key_name: String,
    /// What the caller may do.
    pub role: Role,
    /// The user group whose sell-price multiplier applies; empty means none.
    pub group: String,
}

/// A caller resolved from either a static token or an account session.
#[derive(Debug, Clone)]
pub struct Authenticated {
    pub principal: Principal,
    /// The session token, when the caller signed in with an account.
    #[cfg(feature = "external")]
    pub session: Option<String>,
}

impl Principal {
    /// Whether this caller carries `permission`.
    pub fn allows(&self, permission: Permission) -> bool {
        self.role.allows(permission)
    }

    /// Whether the admin cost layer may be shown to this caller.
    pub fn sees_upstream_cost(&self) -> bool {
        self.allows(Permission::SeeUpstreamCost)
    }
}

#[derive(Clone)]
pub struct ConfigStore(Arc<Inner>);

struct Inner {
    current: RwLock<Arc<Config>>,
    revision: AtomicU64,
    updates: Mutex<()>,
    path: Option<PathBuf>,
    next_key_generation: AtomicU64,
    #[cfg(feature = "external")]
    sessions: SessionStore,
}

pub type ConfigError = (StatusCode, String);

/// A caller-scoped idempotency request for a persistent configuration mutation.
#[derive(Debug, Clone)]
pub struct IdempotencyRequest {
    pub scope: String,
    pub key: String,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IdempotencyEntry {
    scope: String,
    key: String,
    digest: String,
    snapshot: Option<ConfigSnapshot>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct IdempotencyLedger {
    entries: Vec<IdempotencyEntry>,
}

const IDEMPOTENCY_RETENTION: usize = 256;

fn idempotency_path(path: &Path) -> PathBuf {
    let mut result = path.as_os_str().to_os_string();
    result.push(".idempotency.json");
    PathBuf::from(result)
}

fn load_idempotency(path: &Path) -> Result<IdempotencyLedger, ConfigError> {
    let path = idempotency_path(path);
    if !path.exists() {
        return Ok(IdempotencyLedger::default());
    }
    let bytes = std::fs::read(&path).map_err(|error| {
        tracing::error!(%error, path = %path.display(), "could not read idempotency ledger");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not read idempotency ledger; no changes applied".to_owned(),
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        tracing::error!(%error, path = %path.display(), "could not parse idempotency ledger");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not parse idempotency ledger; no changes applied".to_owned(),
        )
    })
}

fn save_idempotency(path: &Path, ledger: &IdempotencyLedger) -> Result<(), ConfigError> {
    let path = idempotency_path(path);
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| {
        tracing::error!(%error, path = %parent.display(), "could not prepare idempotency ledger");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not prepare idempotency ledger; no changes applied".to_owned(),
        )
    })?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|error| {
        tracing::error!(%error, path = %path.display(), "could not create idempotency ledger");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not create idempotency ledger; no changes applied".to_owned(),
        )
    })?;
    serde_json::to_writer_pretty(file.as_file_mut(), ledger).map_err(|error| {
        tracing::error!(%error, path = %path.display(), "could not serialize idempotency ledger");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not serialize idempotency ledger; no changes applied".to_owned(),
        )
    })?;
    file.as_file().sync_all().map_err(|error| {
        tracing::error!(%error, path = %path.display(), "could not flush idempotency ledger");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not flush idempotency ledger; no changes applied".to_owned(),
        )
    })?;
    file.persist(&path).map_err(|error| {
        tracing::error!(%error.error, path = %path.display(), "could not replace idempotency ledger");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not save idempotency ledger; no changes applied".to_owned(),
        )
    })?;
    restrict_secret_file(&path);
    Ok(())
}

/// Owner-only hardening for the secret-adjacent idempotency ledger on Unix.
/// The ledger is secret-free (digests only), but it sits beside credentials,
/// so it inherits the same file-mode policy. Windows ACL work waits for an
/// OS-native secret store.
fn restrict_secret_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!(%error, path = %path.display(), "could not restrict ledger permissions");
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}
fn lock_is_contended(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || cfg!(windows) && error.raw_os_error() == Some(33)
}

const CONFIG_LOCK_TIMEOUT: Duration = Duration::from_millis(500);
const CONFIG_LOCK_RETRY: Duration = Duration::from_millis(10);

fn config_lock_path(path: &Path) -> PathBuf {
    let mut lock_path = path.as_os_str().to_os_string();
    lock_path.push(".lock");
    PathBuf::from(lock_path)
}

pub fn lock_config_file(path: &Path) -> anyhow::Result<File> {
    acquire_config_lock(path).map_err(|(_, message)| anyhow::anyhow!(message))
}

fn acquire_config_lock(path: &Path) -> Result<File, ConfigError> {
    let lock_path = config_lock_path(path);
    let parent = lock_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| {
        tracing::error!(%error, path = %lock_path.display(), "could not prepare configuration lock");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not prepare configuration lock; no changes applied".to_owned(),
        )
    })?;
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|error| {
            tracing::error!(%error, path = %lock_path.display(), "could not open configuration lock");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not open configuration lock; no changes applied".to_owned(),
            )
        })?;

    let deadline = Instant::now() + CONFIG_LOCK_TIMEOUT;
    loop {
        match lock_file.try_lock_exclusive() {
            Ok(()) => return Ok(lock_file),
            Err(error) if lock_is_contended(&error) => {
                if Instant::now() >= deadline {
                    return Err((
                        StatusCode::CONFLICT,
                        "configuration is locked by another gateway process; retry".to_owned(),
                    ));
                }
                thread::sleep(CONFIG_LOCK_RETRY);
            }
            Err(error) => {
                tracing::error!(%error, path = %lock_path.display(), "could not lock configuration");
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not lock configuration; no changes applied".to_owned(),
                ));
            }
        }
    }
}

impl ConfigStore {
    pub fn new(mut config: Config, path: Option<PathBuf>) -> Self {
        for (index, provider) in config.provider.iter_mut().enumerate() {
            provider.key_generation = index as u64 + 1;
        }
        let next_key_generation = AtomicU64::new(config.provider.len() as u64 + 1);
        let revision = path
            .as_deref()
            .and_then(|path| Config::persisted_revision(path).ok())
            .unwrap_or(1);
        Self(Arc::new(Inner {
            current: RwLock::new(Arc::new(config)),
            revision: AtomicU64::new(revision),
            updates: Mutex::new(()),
            path,
            next_key_generation,
            #[cfg(feature = "external")]
            sessions: SessionStore::default(),
        }))
    }

    /// Cheap O(1) snapshot handle for request paths without deep-cloning Config.
    pub fn load(&self) -> Arc<Config> {
        Arc::clone(&self.0.current.read().unwrap_or_else(|p| p.into_inner()))
    }

    /// Constant-time token comparison without cloning Config or its token string.
    pub fn check_token(&self, supplied: &str) -> bool {
        use subtle::ConstantTimeEq;
        let guard = self.0.current.read().unwrap_or_else(|p| p.into_inner());
        supplied.as_bytes().ct_eq(guard.token.as_bytes()).into()
    }

    /// The caller `supplied` names, `None` when it is no configured token.
    /// With no admin token set, the gateway token keeps the admin role as
    /// it always did. Named tokens carry their configured name and role.
    pub fn principal_of(&self, supplied: &str) -> Option<Principal> {
        use subtle::ConstantTimeEq;
        if supplied.is_empty() {
            return None;
        }
        let guard = self.0.current.read().unwrap_or_else(|p| p.into_inner());
        let admin_configured = !guard.admin_token.is_empty();
        let admin =
            admin_configured && bool::from(supplied.as_bytes().ct_eq(guard.admin_token.as_bytes()));
        if admin {
            return Some(Principal {
                name: "admin".to_owned(),
                api_key_name: "admin".to_owned(),
                role: Role::Admin,
                group: String::new(),
            });
        }
        for token in &guard.tokens {
            if token.token.is_empty() {
                continue;
            }
            if bool::from(supplied.as_bytes().ct_eq(token.token.as_bytes())) {
                #[cfg(feature = "external")]
                if !token.account.is_empty() {
                    return guard
                        .accounts
                        .iter()
                        .find(|account| account.name == token.account)
                        .map(|account| Principal {
                            name: account.name.clone(),
                            api_key_name: token.name.clone(),
                            role: Role::User,
                            group: account.group.clone(),
                        });
                }
                #[cfg(not(feature = "external"))]
                if !token.account.is_empty() {
                    return None;
                }
                return Some(Principal {
                    name: token.name.clone(),
                    api_key_name: token.name.clone(),
                    role: token.role,
                    group: token.group.clone(),
                });
            }
        }
        let gateway = bool::from(supplied.as_bytes().ct_eq(guard.token.as_bytes()));
        if !gateway {
            return None;
        }
        Some(if admin_configured {
            Principal {
                name: "gateway".to_owned(),
                api_key_name: "gateway".to_owned(),
                role: Role::User,
                group: String::new(),
            }
        } else {
            Principal {
                name: "admin".to_owned(),
                api_key_name: "admin".to_owned(),
                role: Role::Admin,
                group: String::new(),
            }
        })
    }

    /// Resolve a static token first, then an account session. Account roles
    /// are read from the current configuration on every request, so a role
    /// change applies without waiting for the session to expire.
    pub fn authenticate(&self, supplied: &str) -> Option<Authenticated> {
        if let Some(principal) = self.principal_of(supplied) {
            return Some(Authenticated {
                principal,
                #[cfg(feature = "external")]
                session: None,
            });
        }
        #[cfg(feature = "external")]
        {
            let name = self.0.sessions.lookup(supplied)?;
            let principal = self.account_principal(&name)?;
            Some(Authenticated {
                principal,
                session: Some(supplied.to_owned()),
            })
        }
        #[cfg(not(feature = "external"))]
        None
    }

    /// The current identity of a configured password account.
    #[cfg(feature = "external")]
    pub fn account_principal(&self, name: &str) -> Option<Principal> {
        let guard = self.0.current.read().unwrap_or_else(|p| p.into_inner());
        guard
            .accounts
            .iter()
            .find(|account| account.name == name)
            .map(|account| Principal {
                name: account.name.clone(),
                api_key_name: String::new(),
                role: account.role,
                group: account.group.clone(),
            })
    }

    /// Issue a browser session for a successfully authenticated account.
    #[cfg(feature = "external")]
    pub fn issue_session(&self, name: &str) -> anyhow::Result<IssuedSession> {
        self.0.sessions.issue(name)
    }

    /// Revoke one session token.
    #[cfg(feature = "external")]
    pub fn revoke_session(&self, token: &str) -> bool {
        self.0.sessions.revoke(token)
    }

    /// Revoke every session belonging to one account.
    #[cfg(feature = "external")]
    pub fn revoke_account_sessions(&self, name: &str) {
        self.0.sessions.revoke_account(name);
    }

    /// Requests own a snapshot and never hold locks during upstream I/O.
    pub fn current(&self) -> Config {
        (*self.load()).clone()
    }

    /// The current secret-free management snapshot, including its opaque revision.
    pub fn snapshot(&self) -> ConfigSnapshot {
        let config = self.0.current.read().unwrap_or_else(|p| p.into_inner());
        let revision = self.0.revision.load(Ordering::Acquire);
        config.snapshot_with_revision(revision)
    }

    /// Publish an edit made to the config file outside the console.
    /// Returns true when the disk copy differs from the running one and was
    /// published. The same update lock serializes this with management
    /// writes, so a save and a reload cannot interleave, and unchanged
    /// files are a no-op even when the writer was this gateway.
    pub fn reload_from_disk(&self) -> Result<bool, ConfigError> {
        let Some(path) = self.0.path.clone() else {
            return Ok(false);
        };
        let _guard = self.0.updates.lock().unwrap_or_else(|p| p.into_inner());
        let _config_lock = acquire_config_lock(&path)?;
        let disk = Config::load_merged(&path).map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("could not reload {}: {error}", path.display()),
            )
        })?;
        crate::validate_deployment(&disk)
            .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))?;
        let current = self.current();
        let (disk_metadata, disk_secrets) = disk.split_secrets();
        let (current_metadata, current_secrets) = current.split_secrets();
        if toml::to_string(&disk_metadata).ok() == toml::to_string(&current_metadata).ok()
            && disk_secrets == current_secrets
        {
            return Ok(false);
        }
        let mut next = disk;
        let current_revision = self.0.revision.load(Ordering::Acquire);
        // A hand edit keeps the file's revision; bump past the running one so
        // console editors holding an old revision get a conflict, not a
        // silent overwrite. A CLI save already advanced it.
        let disk_revision = Config::persisted_revision(&path).unwrap_or(0);
        let revision = disk_revision.max(current_revision.saturating_add(1));
        // Keep cooldowns for endpoints and credentials the edit left alone;
        // a changed base URL or key pool starts a fresh schedule.
        for provider in &mut next.provider {
            provider.key_generation = match current.provider(&provider.id) {
                Some(old) if old.same_endpoint_and_keys(provider) => old.key_generation,
                _ => self.0.next_key_generation.fetch_add(1, Ordering::Relaxed),
            };
        }
        #[cfg(feature = "external")]
        let revoked_accounts = accounts_to_revoke(&current, &next);
        {
            let mut published = self.0.current.write().unwrap_or_else(|p| p.into_inner());
            self.0.revision.store(revision, Ordering::Release);
            *published = Arc::new(next);
        }
        #[cfg(feature = "external")]
        for name in revoked_accounts {
            self.revoke_account_sessions(&name);
        }
        Ok(true)
    }

    /// Saving and publishing happen together even if the HTTP caller disconnects.
    pub async fn update<F>(&self, change: F) -> Result<ConfigSnapshot, ConfigError>
    where
        F: FnOnce(&mut Config) -> Result<(), ConfigError> + Send + 'static,
    {
        self.update_if_revision(None, change).await
    }

    /// Update configuration only if the client still owns the supplied revision.
    /// Missing revisions remain supported for CLI/backwards-compatible callers.
    pub async fn update_if_revision<F>(
        &self,
        expected_revision: Option<u64>,
        change: F,
    ) -> Result<ConfigSnapshot, ConfigError>
    where
        F: FnOnce(&mut Config) -> Result<(), ConfigError> + Send + 'static,
    {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = store.0.updates.lock().unwrap_or_else(|p| p.into_inner());
            let path = store.0.path.as_ref().ok_or_else(|| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "configuration editing requires a config file path".to_owned(),
                )
            })?;
            // Serialize writers across gateway processes as well as within this
            // process. Keep the lock until disk persistence and publication are
            // complete so another process cannot observe a partial update.
            let _config_lock = acquire_config_lock(path)?;
            let current = store.current();
            let current_revision = store.0.revision.load(Ordering::Acquire);
            if let Some(expected) = expected_revision
                && expected != current_revision
            {
                return Err((
                    StatusCode::CONFLICT,
                    "configuration revision is stale; refresh before editing".to_owned(),
                ));
            }
            let mut next = current.clone();
            change(&mut next)?;
            // Avoid overwriting edits made by the CLI or another gateway instance.
            let disk = Config::load_merged(path).map_err(|_| {
                (
                    StatusCode::CONFLICT,
                    "configuration file cannot be read; restart the gateway after fixing it"
                        .to_owned(),
                )
            })?;
            let disk_revision = Config::persisted_revision(path).map_err(|_| {
                (
                    StatusCode::CONFLICT,
                    "configuration revision cannot be read; restart the gateway after fixing it"
                        .to_owned(),
                )
            })?;
            // Compare canonicalized shapes: on-disk secrets live in the
            // sibling blob (legacy `api_key` canonicalized into `api_keys`)
            // while the in-memory copy may still carry the TOML field
            // placement, so a raw string comparison would false-positive on
            // every edit after the first migration.
            let (disk_metadata, disk_secrets) = disk.split_secrets();
            let (current_metadata, current_secrets) = current.split_secrets();
            if disk_revision != current_revision
                || toml::to_string(&disk_metadata).ok() != toml::to_string(&current_metadata).ok()
                || disk_secrets != current_secrets
            {
                return Err((
                    StatusCode::CONFLICT,
                    "configuration changed on disk; restart the gateway before editing".to_owned(),
                ));
            }
            let revision = current_revision.saturating_add(1);
            next.save_merged(path, revision).map_err(|error| {
                tracing::error!(%error, "could not persist configuration");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not save configuration; no changes applied".to_owned(),
                )
            })?;
            // Only changes to the endpoint or effective credential pool start
            // a new schedule. Metadata/group edits preserve active cooldowns.
            for provider in &mut next.provider {
                provider.key_generation = match current.provider(&provider.id) {
                    Some(old) if old.same_endpoint_and_keys(provider) => old.key_generation,
                    _ => store.0.next_key_generation.fetch_add(1, Ordering::Relaxed),
                };
            }
            // Publish configuration and revision under the same lock so readers
            // cannot pair old configuration with a new revision (or vice versa).
            #[cfg(feature = "external")]
            let revoked_accounts = accounts_to_revoke(&current, &next);
            let snapshot = {
                let mut published = store.0.current.write().unwrap_or_else(|p| p.into_inner());
                store.0.revision.store(revision, Ordering::Release);
                let snapshot = next.snapshot_with_revision(revision);
                *published = Arc::new(next);
                snapshot
            };
            #[cfg(feature = "external")]
            for name in revoked_accounts {
                store.revoke_account_sessions(&name);
            }
            Ok(snapshot)
        })
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "configuration update failed".to_owned(),
            )
        })?
    }
    /// Derive a keyed request digest without persisting the credential.
    pub fn idempotency_digest(&self, scope: &str, payload: &[u8]) -> String {
        let config = self.load();
        let mut key_hasher = <Sha256 as sha2::Digest>::new();
        sha2::Digest::update(&mut key_hasher, b"magpie-idempotency-v1\0");
        sha2::Digest::update(&mut key_hasher, config.token.as_bytes());
        sha2::Digest::update(&mut key_hasher, b"\0");
        if let Ok(machine) = magpie_router::secrets::machine_id() {
            sha2::Digest::update(&mut key_hasher, machine.as_bytes());
        }
        let key = sha2::Digest::finalize(key_hasher);
        let mut mac = Hmac::<Sha256>::new_from_slice(&key)
            .expect("HMAC-SHA256 accepts keys of any length");
        mac.update(scope.as_bytes());
        mac.update(&[0]);
        mac.update(payload);
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Apply a mutation once for an idempotency key and replay its secret-free
    /// result on an identical retry. Pending entries intentionally fail closed
    /// after a crash instead of risking a second side effect.
    pub async fn update_idempotent<F>(
        &self,
        expected_revision: Option<u64>,
        request: IdempotencyRequest,
        change: F,
    ) -> Result<(ConfigSnapshot, bool), ConfigError>
    where
        F: FnOnce(&mut Config) -> Result<(), ConfigError> + Send + 'static,
    {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = store.0.updates.lock().unwrap_or_else(|p| p.into_inner());
            let path = store.0.path.as_ref().ok_or_else(|| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "configuration editing requires a config file path".to_owned(),
                )
            })?;
            let _config_lock = acquire_config_lock(path)?;
            let mut ledger = load_idempotency(path)?;
            if let Some(entry) = ledger
                .entries
                .iter()
                .find(|entry| entry.scope == request.scope && entry.key == request.key)
            {
                if entry.digest != request.digest {
                    return Err((
                        StatusCode::CONFLICT,
                        "idempotency key was already used for a different request".to_owned(),
                    ));
                }
                return match &entry.snapshot {
                    Some(snapshot) => Ok((snapshot.clone(), true)),
                    None => Err((
                        StatusCode::CONFLICT,
                        "idempotent operation is incomplete; inspect the configuration before retrying"
                            .to_owned(),
                    )),
                };
            }

            let current = store.current();
            let current_revision = store.0.revision.load(Ordering::Acquire);
            if let Some(expected) = expected_revision
                && expected != current_revision
            {
                return Err((
                    StatusCode::CONFLICT,
                    "configuration revision is stale; refresh before editing".to_owned(),
                ));
            }
            let mut next = current.clone();
            change(&mut next)?;
            let disk = Config::load_merged(path).map_err(|_| {
                (
                    StatusCode::CONFLICT,
                    "configuration file cannot be read; restart the gateway after fixing it"
                        .to_owned(),
                )
            })?;
            let disk_revision = Config::persisted_revision(path).map_err(|_| {
                (
                    StatusCode::CONFLICT,
                    "configuration revision cannot be read; restart the gateway after fixing it"
                        .to_owned(),
                )
            })?;
            // Compare canonicalized shapes: on-disk secrets live in the
            // sibling blob (see above), so compare the split metadata and
            // secrets instead of the raw TOML strings.
            let (disk_metadata, disk_secrets) = disk.split_secrets();
            let (current_metadata, current_secrets) = current.split_secrets();
            if disk_revision != current_revision
                || toml::to_string(&disk_metadata).ok()
                    != toml::to_string(&current_metadata).ok()
                || disk_secrets != current_secrets
            {
                return Err((
                    StatusCode::CONFLICT,
                    "configuration changed on disk; restart the gateway before editing".to_owned(),
                ));
            }

            let entry_index = ledger.entries.len();
            ledger.entries.push(IdempotencyEntry {
                scope: request.scope,
                key: request.key,
                digest: request.digest,
                snapshot: None,
            });
            save_idempotency(path, &ledger)?;

            let revision = current_revision.saturating_add(1);
            if let Err(error) = next.save_merged(path, revision) {
                tracing::error!(%error, "could not persist configuration");
                ledger.entries.pop();
                if let Err(cleanup_error) = save_idempotency(path, &ledger) {
                    tracing::error!(
                        error = %cleanup_error.1,
                        "could not remove failed idempotency operation from ledger"
                    );
                    return Err((
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "could not save configuration; idempotency recovery is required"
                            .to_owned(),
                    ));
                }
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not save configuration; no changes applied".to_owned(),
                ));
            }
            for provider in &mut next.provider {
                provider.key_generation = match current.provider(&provider.id) {
                    Some(old) if old.same_endpoint_and_keys(provider) => old.key_generation,
                    _ => store.0.next_key_generation.fetch_add(1, Ordering::Relaxed),
                };
            }

            #[cfg(feature = "external")]
            let revoked_accounts = accounts_to_revoke(&current, &next);
            let snapshot = next.snapshot_with_revision(revision);
            ledger.entries[entry_index].snapshot = Some(snapshot.clone());
            if ledger.entries.len() > IDEMPOTENCY_RETENTION {
                let remove = ledger.entries.len() - IDEMPOTENCY_RETENTION;
                ledger.entries.drain(..remove);
            }
            if let Err(error) = save_idempotency(path, &ledger) {
                tracing::error!(
                    error = %error.1,
                    "configuration saved but idempotency result could not be committed"
                );
                {
                    let mut published = store.0.current.write().unwrap_or_else(|p| p.into_inner());
                    store.0.revision.store(revision, Ordering::Release);
                    *published = Arc::new(next);
                }
                #[cfg(feature = "external")]
                for name in revoked_accounts {
                    store.revoke_account_sessions(&name);
                }
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "configuration was saved but idempotency recovery is required before retrying"
                        .to_owned(),
                ));
            }

            {
                let mut published = store.0.current.write().unwrap_or_else(|p| p.into_inner());
                store.0.revision.store(revision, Ordering::Release);
                *published = Arc::new(next);
            }
            #[cfg(feature = "external")]
            for name in revoked_accounts {
                store.revoke_account_sessions(&name);
            }
            Ok((snapshot, false))
        })
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "configuration update failed".to_owned(),
            )
        })?
    }
}

#[cfg(feature = "external")]
fn accounts_to_revoke(old: &Config, next: &Config) -> Vec<String> {
    old.accounts
        .iter()
        .filter(|prev| {
            next.accounts
                .iter()
                .find(|candidate| candidate.name == prev.name)
                .is_none_or(|candidate| candidate.password_hash != prev.password_hash)
        })
        .map(|account| account.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TokenConfig;
    use crate::config::{GroupConfig, RoutingPolicy};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn legacy_tokens_map_to_roles() {
        let mut config = Config::default();
        config.token = "gateway-token".into();
        let store = ConfigStore::new(config, None);
        let admin = store.principal_of("gateway-token").expect("gateway token");
        assert_eq!(admin.role, Role::Admin);
        assert!(admin.sees_upstream_cost());
        assert!(store.principal_of("wrong").is_none());

        let mut config = Config::default();
        config.token = "gateway-token".into();
        config.admin_token = "admin-token".into();
        let store = ConfigStore::new(config, None);
        let admin = store.principal_of("admin-token").expect("admin token");
        assert_eq!(admin.role, Role::Admin);
        assert_eq!(admin.name, "admin");
        let user = store.principal_of("gateway-token").expect("gateway token");
        assert_eq!(user.role, Role::User);
        assert_eq!(user.name, "gateway");
        assert!(user.allows(Permission::Chat));
        assert!(user.allows(Permission::ReadUsage));
        assert!(user.allows(Permission::ReadConfig));
        assert!(!user.allows(Permission::ManageConfig));
        assert!(!user.allows(Permission::SeeUpstreamCost));
        assert!(!user.sees_upstream_cost());
    }

    #[test]
    fn named_tokens_map_to_principals() {
        let mut config = Config::default();
        config.token = "gateway-token".into();
        config.admin_token = "admin-token".into();
        config.tokens = vec![
            TokenConfig {
                name: "laptop".into(),
                token: "laptop-secret".into(),
                role: Role::User,
                group: String::new(),
                ..TokenConfig::default()
            },
            TokenConfig {
                name: "ops".into(),
                token: "ops-secret".into(),
                role: Role::Admin,
                group: String::new(),
                ..TokenConfig::default()
            },
            TokenConfig {
                name: "blank".into(),
                token: String::new(),
                role: Role::Admin,
                group: String::new(),
                ..TokenConfig::default()
            },
        ];
        let store = ConfigStore::new(config, None);

        let laptop = store
            .principal_of("laptop-secret")
            .expect("named user token");
        assert_eq!(laptop.name, "laptop");
        assert_eq!(laptop.role, Role::User);
        assert!(!laptop.sees_upstream_cost());

        let ops = store.principal_of("ops-secret").expect("named admin token");
        assert_eq!(ops.name, "ops");
        assert_eq!(ops.role, Role::Admin);
        assert!(ops.sees_upstream_cost());

        // An empty secret never matches, not even the empty bearer value.
        assert!(store.principal_of("").is_none());
        assert!(store.principal_of("blank").is_none());

        // The built-in tokens keep their precedence and names.
        assert_eq!(store.principal_of("admin-token").unwrap().name, "admin");
        assert_eq!(store.principal_of("gateway-token").unwrap().name, "gateway");
    }

    #[tokio::test]
    async fn stale_revision_never_changes_memory_or_disk() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let config = Config::default();
        config.save(&path).unwrap();
        let store = ConfigStore::new(config, Some(path.clone()));
        assert_eq!(store.snapshot().revision, 1);
        let updated = store
            .update_if_revision(Some(1), |config| {
                config.key_cooldown_ms = 123;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(updated.revision, 2);
        let before = std::fs::read(&path).unwrap();
        let error = store
            .update_if_revision(Some(1), |_| {
                panic!("stale edits must not run their mutation");
            })
            .await
            .unwrap_err();
        assert_eq!(error.0, StatusCode::CONFLICT);
        assert_eq!(store.current().key_cooldown_ms, 123);
        assert_eq!(store.snapshot().revision, 2);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(store.update(|_| Ok(())).await.unwrap().revision, 3);
    }

    #[tokio::test]
    async fn revision_survives_gateway_restart_and_advances_from_disk() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        Config::default().save(&path).unwrap();

        let first = ConfigStore::new(Config::load(&path).unwrap(), Some(path.clone()));
        assert_eq!(first.snapshot().revision, 1);
        let committed = first
            .update(|config| {
                config.key_cooldown_ms = 123;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(committed.revision, 2);
        drop(first);

        let second = ConfigStore::new(Config::load(&path).unwrap(), Some(path.clone()));
        assert_eq!(second.snapshot().revision, 2);
        let committed = second
            .update_if_revision(Some(2), |config| {
                config.key_cooldown_ms = 456;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(committed.revision, 3);
        assert_eq!(Config::persisted_revision(&path).unwrap(), 3);
    }

    #[tokio::test]
    async fn external_revision_change_is_not_overwritten() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        Config::default().save(&path).unwrap();
        let store = ConfigStore::new(Config::load(&path).unwrap(), Some(path.clone()));

        let disk = Config::load(&path).unwrap();
        disk.save_with_revision(&path, 9).unwrap();
        let error = store
            .update(|config| {
                config.key_cooldown_ms = 999;
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(error.0, StatusCode::CONFLICT);
        assert_eq!(Config::persisted_revision(&path).unwrap(), 9);
        assert_eq!(store.snapshot().revision, 1);
    }
    #[tokio::test]
    async fn save_failure_does_not_publish_a_new_config() {
        let directory = tempfile::tempdir().unwrap();
        let blocked = directory.path().join("blocked");
        std::fs::write(&blocked, "this is a file, not a directory").unwrap();
        let store = ConfigStore::new(Config::default(), Some(blocked.join("config.toml")));
        let before = store.current();
        let result = store
            .update(|config| {
                config.group.push(GroupConfig {
                    id: "daily".into(),
                    name: String::new(),
                    routes: vec!["mock/model".into()],
                    rules: Vec::new(),
                    classifier: String::new(),
                    effort: String::new(),
                    levels: Vec::new(),
                    pick: String::new(),
                    auto: false,
                    weights: Vec::new(),
                    routing: RoutingPolicy::default(),
                    first_token_timeout_ms: 0,
                    affinity: Default::default(),
                    patience_s: None,
                });
                Ok(())
            })
            .await;
        assert_eq!(result.unwrap_err().0, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(store.current().group.is_empty());
        assert!(before.group.is_empty());
        assert_eq!(
            std::fs::read_to_string(blocked).unwrap(),
            "this is a file, not a directory"
        );
    }

    #[tokio::test]
    async fn provider_save_failure_does_not_publish_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let blocked = directory.path().join("blocked");
        std::fs::write(&blocked, "file").unwrap();
        let store = ConfigStore::new(Config::default(), Some(blocked.join("config.toml")));
        let result = store
            .update(|config| {
                let provider = crate::config::ProviderConfig {
                    id: "local".into(),
                    name: "After".into(),
                    protocol: crate::config::Protocol::Chat,
                    base_url: "http://localhost/v1".into(),
                    api_key: "new-secret".into(),
                    api_keys: vec![],
                    models: vec![],
                    embeddings: Vec::new(),
                    rerankers: Vec::new(),
                    ocrs: Vec::new(),
                    images: Vec::new(),
                    path_template: String::new(),
                    auth_header: String::new(),
                    auth_prefix: None,
                    extra_headers: Default::default(),
                    tls_ca_cert: String::new(),
                    tls_insecure_skip_verify: false,
                    tls_server_name: String::new(),
                    host_header: String::new(),
                    contexts: Default::default(),
                    outputs: Default::default(),
                    free_models: Default::default(),
                    key_cooldown_ms: None,
                    capabilities: Default::default(),
                    routing: RoutingPolicy::Rotate,
                    weights: Vec::new(),
                    affinity: Default::default(),
                    max_concurrency: None,
                    max_rpm: None,
                    queue_limit: None,
                    queue_wait_s: None,
                    icon: String::new(),
                    key_generation: 0,
                    pin_upstream: false,
                    key_limits: Vec::new(),
                };
                config.set_provider(provider, true).unwrap();
                Ok(())
            })
            .await;
        assert_eq!(result.unwrap_err().0, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(store.current().provider.is_empty());
        assert!(store.current().default_provider.is_empty());
    }

    #[tokio::test]
    async fn editing_without_a_path_is_disabled() {
        let store = ConfigStore::new(Config::default(), None);
        let error = store.update(|_| Ok(())).await.unwrap_err();
        assert_eq!(error.0, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn a_held_config_lock_rejects_updates_without_running_the_change() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        Config::default().save(&path).unwrap();
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(config_lock_path(&path))
            .unwrap();
        lock.lock_exclusive().unwrap();

        let store = ConfigStore::new(Config::default(), Some(path.clone()));
        let ran = Arc::new(AtomicBool::new(false));
        let marker = Arc::clone(&ran);
        let result = store
            .update(move |config| {
                marker.store(true, Ordering::Release);
                config.key_cooldown_ms = 123;
                Ok(())
            })
            .await;

        assert_eq!(result.unwrap_err().0, StatusCode::CONFLICT);
        assert!(!ran.load(Ordering::Acquire));
        assert_eq!(
            store.current().key_cooldown_ms,
            Config::default().key_cooldown_ms
        );
        assert_eq!(
            Config::load(&path).unwrap().key_cooldown_ms,
            Config::default().key_cooldown_ms
        );
        lock.unlock().unwrap();
    }

    #[tokio::test]
    async fn another_store_cannot_overwrite_a_change_after_the_lock_is_released() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        Config::default().save(&path).unwrap();
        let first = ConfigStore::new(Config::load(&path).unwrap(), Some(path.clone()));
        let second = ConfigStore::new(Config::load(&path).unwrap(), Some(path.clone()));

        first
            .update(|config| {
                config.key_cooldown_ms = 123;
                Ok(())
            })
            .await
            .unwrap();
        let result = second
            .update(|config| {
                config.key_cooldown_ms = 456;
                Ok(())
            })
            .await;

        assert_eq!(result.unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(
            second.current().key_cooldown_ms,
            Config::default().key_cooldown_ms
        );
        assert_eq!(Config::load(&path).unwrap().key_cooldown_ms, 123);
    }
    #[tokio::test]
    async fn idempotent_updates_replay_once_and_survive_restart_without_secrets() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let config = Config {
            token: "gateway-secret".into(),
            admin_token: String::new(),
            ..Config::default()
        };
        config.save(&path).unwrap();
        let store = ConfigStore::new(config, Some(path.clone()));
        let request = IdempotencyRequest {
            scope: "provider.create".into(),
            key: "request-1".into(),
            digest: store.idempotency_digest("provider.create", br#"{"id":"local"}"#),
        };
        let runs = Arc::new(AtomicU64::new(0));
        let marker = Arc::clone(&runs);
        let first = store
            .update_idempotent(Some(1), request.clone(), move |config| {
                marker.fetch_add(1, Ordering::Relaxed);
                config
                    .set_provider(
                        crate::config::ProviderConfig {
                            id: "local".into(),
                            name: "Local".into(),
                            protocol: crate::config::Protocol::Chat,
                            base_url: "http://localhost/v1".into(),
                            api_key: "upstream-secret".into(),
                            api_keys: vec![],
                            models: vec!["model".into()],
                            embeddings: Vec::new(),
                            rerankers: Vec::new(),
                            ocrs: Vec::new(),
                            images: Vec::new(),
                            path_template: String::new(),
                            auth_header: String::new(),
                            auth_prefix: None,
                            extra_headers: Default::default(),
                            tls_ca_cert: String::new(),
                            tls_insecure_skip_verify: false,
                            tls_server_name: String::new(),
                            host_header: String::new(),
                            contexts: Default::default(),
                            outputs: Default::default(),
                            free_models: Default::default(),
                            key_cooldown_ms: None,
                            capabilities: Default::default(),
                            routing: RoutingPolicy::Rotate,
                            weights: Vec::new(),
                            affinity: Default::default(),
                            max_concurrency: None,
                            max_rpm: None,
                            queue_limit: None,
                            queue_wait_s: None,
                            icon: String::new(),
                            key_generation: 0,
                            pin_upstream: false,
                            key_limits: Vec::new(),
                        },
                        true,
                    )
                    .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))
            })
            .await
            .unwrap();
        assert!(!first.1);
        assert_eq!(first.0.revision, 2);

        let replay = store
            .update_idempotent(Some(999), request.clone(), |_| {
                panic!("replayed idempotent mutation must not execute");
            })
            .await
            .unwrap();
        assert!(replay.1);
        assert_eq!(replay.0.revision, first.0.revision);
        assert_eq!(runs.load(Ordering::Relaxed), 1);

        let ledger = std::fs::read_to_string(idempotency_path(&path)).unwrap();
        assert!(!ledger.contains("gateway-secret"));
        assert!(!ledger.contains("upstream-secret"));

        drop(store);
        let restarted = ConfigStore::new(Config::load(&path).unwrap(), Some(path));
        let replay = restarted
            .update_idempotent(None, request, |_| {
                panic!("durable replay must not execute after restart");
            })
            .await
            .unwrap();
        assert!(replay.1);
        assert_eq!(replay.0.revision, 2);
    }

    #[tokio::test]
    async fn idempotency_digest_conflicts_without_running_a_second_mutation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        Config::default().save(&path).unwrap();
        let store = ConfigStore::new(Config::default(), Some(path));
        let request = IdempotencyRequest {
            scope: "group.create".into(),
            key: "same-key".into(),
            digest: "digest-a".into(),
        };
        store
            .update_idempotent(None, request.clone(), |config| {
                config.key_cooldown_ms = 123;
                Ok(())
            })
            .await
            .unwrap();
        let mut different = request;
        different.digest = "digest-b".into();
        let error = store
            .update_idempotent(None, different, |_| {
                panic!("digest conflicts must not run a mutation");
            })
            .await
            .unwrap_err();
        assert_eq!(error.0, StatusCode::CONFLICT);
        assert_eq!(store.snapshot().revision, 2);
        assert_eq!(store.current().key_cooldown_ms, 123);
    }

    #[tokio::test]
    async fn pending_idempotency_entries_fail_closed() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        Config::default().save(&path).unwrap();
        let store = ConfigStore::new(Config::default(), Some(path.clone()));
        let request = IdempotencyRequest {
            scope: "group.create".into(),
            key: "pending".into(),
            digest: "digest".into(),
        };
        save_idempotency(
            &path,
            &IdempotencyLedger {
                entries: vec![IdempotencyEntry {
                    scope: request.scope.clone(),
                    key: request.key.clone(),
                    digest: request.digest.clone(),
                    snapshot: None,
                }],
            },
        )
        .unwrap();
        let error = store
            .update_idempotent(None, request, |_| {
                panic!("pending entries must fail closed");
            })
            .await
            .unwrap_err();
        assert_eq!(error.0, StatusCode::CONFLICT);
        assert_eq!(store.snapshot().revision, 1);
    }

    fn reload_provider(id: &str) -> crate::config::ProviderConfig {
        crate::config::ProviderConfig {
            id: id.into(),
            name: id.into(),
            protocol: crate::config::Protocol::Chat,
            base_url: format!("http://{id}.example/v1"),
            api_key: String::new(),
            api_keys: Vec::new(),
            models: vec!["model".into()],
            embeddings: Vec::new(),
            rerankers: Vec::new(),
            ocrs: Vec::new(),
            images: Vec::new(),
            path_template: String::new(),
            auth_header: String::new(),
            auth_prefix: None,
            extra_headers: Default::default(),
            tls_ca_cert: String::new(),
            tls_insecure_skip_verify: false,
            tls_server_name: String::new(),
            host_header: String::new(),
            contexts: Default::default(),
            outputs: Default::default(),
            free_models: Default::default(),
            key_cooldown_ms: None,
            capabilities: Default::default(),
            routing: RoutingPolicy::Rotate,
            weights: Vec::new(),
            affinity: Default::default(),
            max_concurrency: None,
            max_rpm: None,
            queue_limit: None,
            queue_wait_s: None,
            icon: String::new(),
            key_generation: 0,
            pin_upstream: false,
            key_limits: Vec::new(),
        }
    }

    #[test]
    fn reload_publishes_a_hand_edit_and_keeps_unchanged_key_generations() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let mut initial = Config {
            token: "test-gateway-token-for-config-reloading".into(),
            admin_token: "test-administrator-token-for-config-reloading".into(),
            ..Config::default()
        };
        initial.provider.push(reload_provider("a"));
        initial.save_merged(&path, 1).unwrap();
        let store = ConfigStore::new(initial, Some(path.clone()));
        let generation = store.current().provider[0].key_generation;
        assert_eq!(store.snapshot().revision, 1);

        let mut edited = store.current();
        edited.provider[0].name = "renamed".into();
        edited.provider.push(reload_provider("b"));
        // An editor keeps the revision it found.
        edited.save_merged(&path, 1).unwrap();

        assert!(store.reload_from_disk().unwrap());
        assert_eq!(store.current().provider.len(), 2);
        assert_eq!(store.current().provider[0].name, "renamed");
        assert_eq!(
            store.current().provider[0].key_generation,
            generation,
            "an unchanged endpoint keeps its cooldown schedule"
        );
        assert_eq!(
            store.snapshot().revision,
            2,
            "a hand edit moves past the running revision"
        );
        assert!(
            !store.reload_from_disk().unwrap(),
            "re-reading unchanged files publishes nothing"
        );
    }

    #[cfg(feature = "external")]
    #[test]
    fn reload_revokes_sessions_when_account_password_changes_or_account_is_removed() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let initial = Config {
            token: String::new(),
            admin_token: String::new(),
            accounts: vec![
                magpie_router::auth::AccountConfig {
                    name: "alice".into(),
                    password_hash: crate::password::hash("first valid password").unwrap(),
                    role: magpie_router::auth::Role::Admin,
                    ..Default::default()
                },
                magpie_router::auth::AccountConfig {
                    name: "bob".into(),
                    password_hash: crate::password::hash("bob valid password").unwrap(),
                    role: magpie_router::auth::Role::User,
                    ..Default::default()
                },
            ],
            ..Config::default()
        };
        initial.save_merged(&path, 1).unwrap();
        let store = ConfigStore::new(initial, Some(path.clone()));
        let alice_session = store.issue_session("alice").unwrap();
        let bob_session = store.issue_session("bob").unwrap();

        let mut edited = store.current();
        edited.accounts[0].password_hash = crate::password::hash("second valid password").unwrap();
        edited.accounts.retain(|account| account.name != "bob");
        edited.save_merged(&path, 2).unwrap();

        assert!(store.reload_from_disk().unwrap());
        assert!(store.authenticate(&alice_session.token).is_none());
        assert!(store.authenticate(&bob_session.token).is_none());
    }

    #[cfg(feature = "external")]
    #[tokio::test]
    async fn atomic_updates_revoke_sessions_once_and_replay_preserves_new_session() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let initial = Config {
            token: "gw".into(),
            accounts: vec![magpie_router::auth::AccountConfig {
                name: "alice".into(),
                password_hash: crate::password::hash("first valid password").unwrap(),
                role: magpie_router::auth::Role::User,
                ..Default::default()
            }],
            ..Config::default()
        };
        initial.save_merged(&path, 1).unwrap();
        let store = ConfigStore::new(initial, Some(path));
        let old_session = store.issue_session("alice").unwrap();
        let req = IdempotencyRequest {
            key: "reset-alice-1".into(),
            scope: "account.update:alice".into(),
            digest: store.idempotency_digest("account.update:alice", b"pw2"),
        };
        let (_, replayed) = store
            .update_idempotent(Some(1), req.clone(), |cfg| {
                cfg.accounts[0].password_hash =
                    crate::password::hash("second valid password").unwrap();
                Ok(())
            })
            .await
            .unwrap();
        assert!(!replayed);
        assert!(store.authenticate(&old_session.token).is_none());

        let new_session = store.issue_session("alice").unwrap();
        let (_, replayed) = store
            .update_idempotent(Some(1), req, |_| Ok(()))
            .await
            .unwrap();
        assert!(replayed);
        assert!(store.authenticate(&new_session.token).is_some());
    }

    #[test]
    fn a_broken_edit_keeps_the_running_configuration() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let mut initial = Config::default();
        initial.provider.push(reload_provider("a"));
        initial.save_merged(&path, 1).unwrap();
        let store = ConfigStore::new(initial, Some(path.clone()));

        std::fs::write(&path, "[[provider]\nbroken").unwrap();
        assert!(store.reload_from_disk().is_err());
        assert_eq!(store.current().provider.len(), 1);
        assert_eq!(store.current().provider[0].id, "a");
    }
}
