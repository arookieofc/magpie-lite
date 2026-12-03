//! magpie-store: the gateway's embedded SQLite database.
//!
//! One file (`magpie.db` next to the config) holds what used to be split
//! across ad-hoc sidecars: sanitized request history for `/stats` and a
//! small key-value table for future process state. Conversation content
//! and credentials are never written here — records carry the same
//! metadata-only shape as the JSONL history file.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
#[cfg(feature = "balances")]
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use rusqlite::{Connection, params};

/// How many request rows are kept on disk: headroom above the recent
/// window the console serves, so restarts still show a full page.
const KEEP_REQUESTS: u64 = 5_000;
/// Current `magpie.db` schema version, stored in `kv.schema_version`.
/// Bump alongside a new `migrate_step`, never in place: `open` refuses
/// a newer version instead of guessing, and migrates older ones forward.
const CURRENT_SCHEMA_VERSION: i64 = 3;
const BUILD_SCHEMA_VERSION: i64 = if cfg!(feature = "balances") { 3 } else { 2 };
const AUDIT_SCHEMA_VERSION: i64 = 4;

/// The database file for a resolved config location: `magpie.db` in the
/// same directory as the config, so config, affinity and history travel
/// together (`%APPDATA%\magpie-lite` on Windows).
pub fn default_db_path(config_path: &Path) -> PathBuf {
    match config_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("magpie.db"),
        _ => PathBuf::from("magpie.db"),
    }
}

/// Restrict a secret-adjacent file to owner-only access on Unix.
/// The history DB carries metadata only, but it sits beside the config
/// and affinity state, so it gets the same hardening. Windows ACL work
/// waits for an OS-native secret store.
fn restrict_secret_file(path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// An open `magpie.db`. Cheap to share behind the request log's lock:
/// every method takes `&self` and serializes on the connection.
pub struct Store {
    conn: Mutex<Connection>,
    audit_path: Option<PathBuf>,
}

/// Read the stored schema version. Missing or damaged means pre-versioned
/// (`0`): the base tables above already exist, so migration just stamps
/// the current version without touching rows.
fn stored_schema_version(conn: &Connection) -> anyhow::Result<i64> {
    let mut stmt = conn.prepare("SELECT v FROM kv WHERE k = 'schema_version'")?;
    let mut rows = stmt.query([])?;
    match rows.next()? {
        None => Ok(0),
        Some(row) => {
            let raw: String = row.get(0)?;
            Ok(raw.parse::<i64>().unwrap_or(0))
        }
    }
}

/// Bring `conn` to [`CURRENT_SCHEMA_VERSION`]. New steps plug in as
/// `version == N` arms; a newer on-disk version is a hard error so an
/// old binary never misreads a new schema.
fn migrate_schema(conn: &mut Connection, audit: bool) -> anyhow::Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let version = stored_schema_version(&tx)?;
    let supported = if audit { AUDIT_SCHEMA_VERSION } else { CURRENT_SCHEMA_VERSION };
    if version > supported {
        anyhow::bail!(
            "unsupported magpie.db schema version {version} (this mode knows {supported})"
        );
    }
    #[cfg(feature = "balances")]
    if version < 3 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS balances(
                name TEXT PRIMARY KEY,
                amount REAL NOT NULL,
                updated_ms INTEGER NOT NULL
            );
            ALTER TABLE balances ADD COLUMN wallet_id TEXT NOT NULL DEFAULT '';
            UPDATE balances SET wallet_id = lower(hex(randomblob(16)));",
        )?;
    }
    if audit && version < AUDIT_SCHEMA_VERSION {
        tx.execute_batch(
            "ALTER TABLE requests ADD COLUMN principal TEXT NOT NULL DEFAULT '';
             ALTER TABLE requests ADD COLUMN api_key TEXT NOT NULL DEFAULT '';
             UPDATE requests SET
                 principal = coalesce(json_extract(body, '$.principal'), ''),
                 api_key = coalesce(json_extract(body, '$.api_key_name'), '')
             WHERE json_valid(body);
             CREATE INDEX idx_requests_principal_started ON requests(principal, started_ms);
             CREATE INDEX idx_requests_key_started ON requests(principal, api_key, started_ms);",
        )?;
    }
    let target = if audit { AUDIT_SCHEMA_VERSION } else { BUILD_SCHEMA_VERSION };
    tx.execute(
        "INSERT INTO kv(k, v) VALUES ('schema_version', ?1)
         ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![version.max(target).to_string()],
    )?;
    tx.commit()?;
    Ok(())
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

/// One finished request row ready to insert into `requests`.
#[derive(Debug, Clone)]
pub struct RequestRow {
    pub started_ms: i64,
    pub provider: String,
    pub status: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub body_json: String,
}

/// One metered caller's balance.
#[derive(Debug, Clone, PartialEq)]
#[cfg(feature = "balances")]
pub struct BalanceRow {
    pub name: String,
    pub amount: f64,
    pub updated_ms: i64,
}

/// What a pre-request balance hold did.
#[derive(Debug, PartialEq)]
#[cfg(feature = "balances")]
pub enum Hold {
    MissingWallet,
    Held(BalanceHold),
    /// The caller is metered and has less than the hold.
    Insufficient {
        available: f64,
    },
}

#[derive(Debug, PartialEq)]
#[cfg(feature = "balances")]
pub struct BalanceHold {
    amount: f64,
    wallet_id: String,
}

#[cfg(feature = "balances")]
fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis()
        .min(i64::MAX as u128) as i64
}

impl Store {
    pub fn has_balance_rows(&self) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let has_table: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'balances')",
            [],
            |row| row.get(0),
        )?;
        if !has_table {
            return Ok(false);
        }
        conn.query_row("SELECT EXISTS(SELECT 1 FROM balances)", [], |row| {
            row.get(0)
        })
        .context("checking existing balance rows")
    }

    /// Open (and create when needed) the database, bringing the schema
    /// up to date and trimming rows past [`KEEP_REQUESTS`].
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Self::open_mode(path, false)
    }

    pub fn open_audit(path: &Path) -> anyhow::Result<Self> {
        Self::open_mode(path, true)
    }

    fn open_mode(path: &Path, audit: bool) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        let mut conn =
            Connection::open(path).with_context(|| format!("could not open {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        restrict_secret_file(path)?;
        // WAL keeps readers (the console's /stats poll) from blocking on
        // the write that lands when each request finishes.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        for suffix in ["-wal", "-shm"] {
            let mut companion = path.as_os_str().to_os_string();
            companion.push(suffix);
            let companion_path = Path::new(&companion);
            if companion_path.exists() {
                let _ = restrict_secret_file(companion_path);
            }
        }
        conn.pragma_update(None, "synchronous", if audit { "FULL" } else { "NORMAL" })?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS requests(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                started_ms INTEGER NOT NULL,
                provider TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT '',
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                body TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_requests_started ON requests(started_ms);
            CREATE TABLE IF NOT EXISTS kv(
                k TEXT PRIMARY KEY,
                v TEXT NOT NULL
            );",
        )?;
        migrate_schema(&mut conn, audit)?;
        let store = Self {
            conn: Mutex::new(conn),
            audit_path: audit.then(|| path.to_owned()),
        };
        if !audit {
            store.prune(KEEP_REQUESTS)?;
        }
        Ok(store)
    }

    pub fn reserve_audit(&self, row: &RequestRow, principal: &str, key: &str) -> anyhow::Result<i64> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        conn.execute(
            "INSERT INTO requests(started_ms, provider, status, input_tokens, output_tokens, body, principal, api_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![row.started_ms, row.provider, row.status, row.input_tokens, row.output_tokens,
                row.body_json, principal, key],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn complete_audit(&self, id: i64, row: &RequestRow) -> anyhow::Result<()> {
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let updated = conn.execute(
            "UPDATE requests SET provider = ?2, status = ?3, input_tokens = ?4,
                 output_tokens = ?5, body = ?6 WHERE id = ?1 AND status = 'incomplete'",
            params![id, row.provider, row.status, row.input_tokens, row.output_tokens, row.body_json],
        )?;
        anyhow::ensure!(updated == 1, "could not finalize audit row {id}");
        Ok(())
    }

    pub fn import_audit(
        &self,
        source: &Path,
        rows: impl Iterator<Item = anyhow::Result<(RequestRow, String, String)>>,
    ) -> anyhow::Result<()> {
        let marker = format!("audit_import:{}", source.display());
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM kv WHERE k = ?1)", [&marker], |row| row.get::<_, bool>(0))? {
            return Ok(());
        }
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO requests(started_ms, provider, status, input_tokens, output_tokens, body, principal, api_key)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for row in rows {
                let (row, principal, key) = row?;
                stmt.execute(params![row.started_ms, row.provider, row.status, row.input_tokens,
                    row.output_tokens, row.body_json, principal, key])?;
            }
        }
        tx.execute("INSERT INTO kv(k, v) VALUES (?1, '1')", [&marker])?;
        tx.commit()?;
        Ok(())
    }

    pub fn scan_audit(
        &self,
        from: Option<u64>,
        to: Option<u64>,
        scope: Option<(&str, &str)>,
        mut visit: impl FnMut(String) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let path = self.audit_path.as_ref().context("audit history is not enabled")?;
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let mut sql = String::from("SELECT body FROM requests WHERE started_ms >= ?1");
        let mut values: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(from.unwrap_or(0).min(i64::MAX as u64) as i64)];
        if let Some(to) = to {
            sql.push_str(" AND started_ms < ?");
            values.push(Box::new(to.min(i64::MAX as u64) as i64));
        }
        if let Some((principal, key)) = scope {
            sql.push_str(" AND principal = ?");
            values.push(Box::new(principal));
            if !key.is_empty() {
                sql.push_str(" AND (api_key = ? OR (api_key = '' AND principal = ?))");
                values.push(Box::new(key));
                values.push(Box::new(key));
            }
        }
        sql.push_str(" ORDER BY started_ms DESC, id DESC");
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            visit(row.get(0)?)?;
        }
        Ok(())
    }

    /// Append one finished request. The indexed columns exist for future
    /// filtered queries; the console reads the full `body` back.
    pub fn append_request(
        &self,
        started_ms: i64,
        provider: &str,
        status: &str,
        input_tokens: i64,
        output_tokens: i64,
        body: &serde_json::Value,
    ) -> anyhow::Result<()> {
        let body = serde_json::to_string(body)?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let mut stmt = conn.prepare_cached(
            "INSERT INTO requests(started_ms, provider, status, input_tokens, output_tokens, body)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        stmt.execute(params![
            started_ms,
            provider,
            status,
            input_tokens,
            output_tokens,
            body
        ])?;
        Ok(())
    }

    /// Append a batch of finished requests in a single SQLite transaction.
    pub fn append_requests(&self, rows: &[RequestRow]) -> anyhow::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO requests(started_ms, provider, status, input_tokens, output_tokens, body)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for row in rows {
                stmt.execute(params![
                    row.started_ms,
                    row.provider,
                    row.status,
                    row.input_tokens,
                    row.output_tokens,
                    row.body_json
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The newest `limit` records, oldest first. Damaged rows are skipped
    /// so one bad write cannot break startup — same tolerance as the
    /// JSONL history file.
    pub fn load_recent(&self, limit: usize) -> anyhow::Result<Vec<serde_json::Value>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let mut stmt = conn.prepare("SELECT body FROM requests ORDER BY id DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit as i64], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for body in rows {
            let Ok(body) = body else { continue };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) else {
                continue;
            };
            out.push(value);
        }
        out.reverse();
        Ok(out)
    }

    /// Drop everything but the newest `keep` rows, returning how many
    /// were removed.
    pub fn prune(&self, keep: u64) -> anyhow::Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let removed = conn.execute(
            "DELETE FROM requests WHERE id NOT IN (SELECT id FROM requests ORDER BY id DESC LIMIT ?1)",
            params![keep as i64],
        )?;
        Ok(removed)
    }

    /// Read a small piece of process state (affinity entries and similar
    /// move here next).
    pub fn kv_get(&self, key: &str) -> anyhow::Result<Option<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let mut stmt = conn.prepare("SELECT v FROM kv WHERE k = ?1")?;
        let mut rows = stmt.query(params![key])?;
        match rows.next()? {
            Some(row) => Ok(Some(row.get(0)?)),
            None => Ok(None),
        }
    }

    /// Write a small piece of process state.
    pub fn kv_set(&self, key: &str, value: &str) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        conn.execute(
            "INSERT INTO kv(k, v) VALUES (?1, ?2)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            params![key, value],
        )?;
        Ok(())
    }

    /// A named caller's remaining balance in USD, if they have a wallet.
    #[cfg(feature = "balances")]
    pub fn balance_of(&self, name: &str) -> anyhow::Result<Option<f64>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let mut stmt = conn.prepare("SELECT amount FROM balances WHERE name = ?1")?;
        let mut rows = stmt.query(params![name])?;
        match rows.next()? {
            Some(row) => Ok(Some(row.get(0)?)),
            None => Ok(None),
        }
    }

    /// Set a caller's balance to `amount`, creating the row (and therefore
    /// metering the caller) when absent. Returns the stored amount.
    #[cfg(feature = "balances")]
    pub fn set_balance(&self, name: &str, amount: f64) -> anyhow::Result<f64> {
        if !amount.is_finite() {
            anyhow::bail!("balance must be finite");
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        conn.execute(
            "INSERT INTO balances(name, amount, updated_ms, wallet_id)
             VALUES (?1, ?2, ?3, lower(hex(randomblob(16))))
             ON CONFLICT(name) DO UPDATE SET amount = excluded.amount, updated_ms = excluded.updated_ms",
            params![name, amount, unix_ms()],
        )?;
        Ok(amount)
    }

    /// Add `delta` to a caller's balance (creating the row when absent) and
    /// return the new amount.
    #[cfg(feature = "balances")]
    pub fn add_balance(&self, name: &str, delta: f64) -> anyhow::Result<f64> {
        if !delta.is_finite() {
            anyhow::bail!("balance change must be finite");
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        conn.execute(
            "INSERT INTO balances(name, amount, updated_ms, wallet_id)
             VALUES (?1, ?2, ?3, lower(hex(randomblob(16))))
             ON CONFLICT(name) DO UPDATE SET amount = amount + excluded.amount, updated_ms = excluded.updated_ms",
            params![name, delta, unix_ms()],
        )?;
        let amount: f64 = conn.query_row(
            "SELECT amount FROM balances WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )?;
        Ok(amount)
    }

    /// Remove a caller's wallet and its remaining balance.
    /// Returns whether a row existed.
    #[cfg(feature = "balances")]
    pub fn remove_balance(&self, name: &str) -> anyhow::Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        Ok(conn.execute("DELETE FROM balances WHERE name = ?1", params![name])? > 0)
    }

    /// Take `amount` from a caller's balance before a request runs, in one
    /// transaction so two concurrent requests cannot both pass the check.
    #[cfg(feature = "balances")]
    pub fn hold_balance(&self, name: &str, amount: f64) -> anyhow::Result<Hold> {
        if !amount.is_finite() || amount < 0.0 {
            anyhow::bail!("balance hold must be finite and at least 0");
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let wallet: Option<(f64, String)> = {
            let mut stmt = tx.prepare("SELECT amount, wallet_id FROM balances WHERE name = ?1")?;
            let mut rows = stmt.query(params![name])?;
            match rows.next()? {
                Some(row) => Some((row.get(0)?, row.get(1)?)),
                None => None,
            }
        };
        let Some((available, wallet_id)) = wallet else {
            tx.rollback()?;
            return Ok(Hold::MissingWallet);
        };
        if available < amount {
            tx.rollback()?;
            return Ok(Hold::Insufficient { available });
        }
        tx.execute(
            "UPDATE balances SET amount = amount - ?2, updated_ms = ?3 WHERE name = ?1",
            params![name, amount, unix_ms()],
        )?;
        tx.commit()?;
        Ok(Hold::Held(BalanceHold { amount, wallet_id }))
    }

    /// Finish a held request: add back the hold and take the actual cost.
    /// The result may go negative when actual usage exceeded the hold.
    /// Returns the new amount, or `None` if the row disappeared.
    #[cfg(feature = "balances")]
    pub fn settle_balance(
        &self,
        name: &str,
        hold: BalanceHold,
        actual: f64,
    ) -> anyhow::Result<Option<f64>> {
        if !actual.is_finite() {
            anyhow::bail!("balance settlement must be finite");
        }
        let delta = hold.amount - actual;
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        use rusqlite::OptionalExtension;
        Ok(conn
            .query_row(
                "UPDATE balances SET amount = amount + ?2, updated_ms = ?3
                 WHERE name = ?1 AND wallet_id = ?4 RETURNING amount",
                params![name, delta, unix_ms(), hold.wallet_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Every metered caller, by name.
    #[cfg(feature = "balances")]
    pub fn list_balances(&self) -> anyhow::Result<Vec<BalanceRow>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let mut stmt =
            conn.prepare("SELECT name, amount, updated_ms FROM balances ORDER BY name")?;
        let rows = stmt.query_map([], |row| {
            Ok(BalanceRow {
                name: row.get(0)?,
                amount: row.get(1)?,
                updated_ms: row.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Read the conversation-affinity snapshot: when it was written and the
    /// sticks as JSON. Absent or damaged means no snapshot — the caller
    /// carries on with memory only, like a missing `affinity.json`.
    pub fn get_affinity_snapshot(&self) -> anyhow::Result<Option<(i64, serde_json::Value)>> {
        let (updated, body) = match (
            self.kv_get("affinity_updated_ms")?,
            self.kv_get("affinity")?,
        ) {
            (Some(updated), Some(body)) => (updated, body),
            _ => return Ok(None),
        };
        let Ok(updated) = updated.parse::<i64>() else {
            return Ok(None);
        };
        let Ok(body) = serde_json::from_str::<serde_json::Value>(&body) else {
            return Ok(None);
        };
        Ok(Some((updated, body)))
    }

    /// Replace the conversation-affinity snapshot atomically: the sticks
    /// and their write time land in one transaction, so another process
    /// never reads a new time with an old snapshot or the reverse.
    pub fn set_affinity_snapshot(
        &self,
        updated_ms: i64,
        body: &serde_json::Value,
    ) -> anyhow::Result<()> {
        let body = serde_json::to_string(body)?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("store lock poisoned"))?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO kv(k, v) VALUES ('affinity', ?1)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            params![body],
        )?;
        tx.execute(
            "INSERT INTO kv(k, v) VALUES ('affinity_updated_ms', ?1)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            params![updated_ms.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "magpie-store-test-{}-{name}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn requests_round_trip_in_order() {
        let path = temp_db("round-trip");
        let store = Store::open(&path).unwrap();
        for i in 0..3 {
            store
                .append_request(
                    1_700_000_000_000 + i,
                    "acme",
                    "ok",
                    i,
                    i * 10,
                    &serde_json::json!({ "seq": i, "provider": "acme" }),
                )
                .unwrap();
        }
        let recent = store.load_recent(10).unwrap();
        assert_eq!(recent.len(), 3);
        assert_eq!(recent[0]["seq"], 0);
        assert_eq!(recent[2]["seq"], 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn prune_keeps_the_newest_rows() {
        let path = temp_db("prune");
        let store = Store::open(&path).unwrap();
        for i in 0..5 {
            store
                .append_request(i, "acme", "ok", 0, 0, &serde_json::json!({ "seq": i }))
                .unwrap();
        }
        assert_eq!(store.prune(2).unwrap(), 3);
        let recent = store.load_recent(10).unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[1]["seq"], 4);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn kv_round_trip() {
        let path = temp_db("kv");
        let store = Store::open(&path).unwrap();
        assert_eq!(store.kv_get("a").unwrap(), None);
        store.kv_set("a", "1").unwrap();
        store.kv_set("a", "2").unwrap();
        assert_eq!(store.kv_get("a").unwrap().as_deref(), Some("2"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn default_db_path_sits_beside_the_config() {
        assert_eq!(
            default_db_path(Path::new("/tmp/magpie-lite/config.toml")),
            PathBuf::from("/tmp/magpie-lite/magpie.db")
        );
    }

    #[test]
    fn affinity_snapshot_round_trip() {
        let path = temp_db("affinity");
        let store = Store::open(&path).unwrap();
        assert_eq!(store.get_affinity_snapshot().unwrap(), None);
        let blob = serde_json::json!({"scope|conv": {"who": "acme#1", "at": 42}});
        store.set_affinity_snapshot(4242, &blob).unwrap();
        let (updated, back) = store.get_affinity_snapshot().unwrap().unwrap();
        assert_eq!(updated, 4242);
        assert_eq!(back, blob);
        // A damaged time or body reads as no snapshot, never an error.
        store.kv_set("affinity_updated_ms", "not-a-number").unwrap();
        assert_eq!(store.get_affinity_snapshot().unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    #[cfg(feature = "balances")]
    fn balances_hold_and_settle() {
        let path = temp_db("balances");
        let store = Store::open(&path).unwrap();
        assert_eq!(store.balance_of("alice").unwrap(), None);
        assert_eq!(
            store.hold_balance("alice", 1.0).unwrap(),
            Hold::MissingWallet
        );

        assert_eq!(store.set_balance("alice", 5.0).unwrap(), 5.0);
        let Hold::Held(hold) = store.hold_balance("alice", 1.0).unwrap() else {
            panic!("expected a balance hold");
        };
        assert_eq!(store.balance_of("alice").unwrap(), Some(4.0));
        // Settlement refunds the hold and takes the real cost.
        assert_eq!(
            store.settle_balance("alice", hold, 0.25).unwrap(),
            Some(4.75)
        );
        assert_eq!(store.balance_of("alice").unwrap(), Some(4.75));

        // A hold larger than the balance is refused and changes nothing.
        assert_eq!(
            store.hold_balance("alice", 10.0).unwrap(),
            Hold::Insufficient { available: 4.75 }
        );
        assert_eq!(store.balance_of("alice").unwrap(), Some(4.75));

        assert_eq!(store.add_balance("alice", 0.25).unwrap(), 5.0);
        let listed = store.list_balances().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "alice");
        assert_eq!(listed[0].amount, 5.0);

        let Hold::Held(hold) = store.hold_balance("alice", 1.0).unwrap() else {
            panic!("expected a balance hold");
        };
        let admin = Store::open(&path).unwrap();
        assert!(admin.remove_balance("alice").unwrap());
        assert_eq!(
            store.hold_balance("alice", 100.0).unwrap(),
            Hold::MissingWallet
        );
        assert_eq!(admin.set_balance("alice", 10.0).unwrap(), 10.0);
        assert_eq!(store.settle_balance("alice", hold, 0.25).unwrap(), None);
        assert_eq!(store.balance_of("alice").unwrap(), Some(10.0));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    #[cfg(feature = "balances")]
    fn balances_survive_a_reopen() {
        let path = temp_db("balances-reopen");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT NOT NULL);
                 INSERT INTO kv VALUES ('schema_version', '2');
                 CREATE TABLE balances(name TEXT PRIMARY KEY, amount REAL NOT NULL, updated_ms INTEGER NOT NULL);
                 INSERT INTO balances VALUES ('bob', 2.5, 1);",
            )
            .unwrap();
            let store = Store::open(&path).unwrap();
            assert_eq!(store.balance_of("bob").unwrap(), Some(2.5));
            let Hold::Held(hold) = store.hold_balance("bob", 0.5).unwrap() else {
                panic!("expected a balance hold after migrating an existing wallet");
            };
            assert_eq!(store.settle_balance("bob", hold, 0.1).unwrap(), Some(2.4));
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.balance_of("bob").unwrap(), Some(2.4));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fresh_db_stamps_current_schema_version() {
        let path = temp_db("schema-fresh");
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.kv_get("schema_version").unwrap().as_deref(),
            Some(BUILD_SCHEMA_VERSION.to_string().as_str())
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn legacy_db_without_version_migrates_without_losing_rows() {
        let path = temp_db("schema-legacy");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE requests(id INTEGER PRIMARY KEY AUTOINCREMENT,
                    started_ms INTEGER NOT NULL, provider TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '', input_tokens INTEGER NOT NULL DEFAULT 0,
                    output_tokens INTEGER NOT NULL DEFAULT 0, body TEXT NOT NULL);
                 CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT NOT NULL);
                 INSERT INTO requests(started_ms, provider, status, input_tokens, output_tokens, body)
                 VALUES (42, 'acme', 'ok', 1, 2, '{\"seq\":0}');",
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.kv_get("schema_version").unwrap().as_deref(),
            Some(BUILD_SCHEMA_VERSION.to_string().as_str())
        );
        assert_eq!(store.load_recent(10).unwrap().len(), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn damaged_schema_version_migrates_forward() {
        let path = temp_db("schema-damaged");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE requests(id INTEGER PRIMARY KEY AUTOINCREMENT,
                    started_ms INTEGER NOT NULL, provider TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '', input_tokens INTEGER NOT NULL DEFAULT 0,
                    output_tokens INTEGER NOT NULL DEFAULT 0, body TEXT NOT NULL);
                 CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT NOT NULL);
                 INSERT INTO kv(k, v) VALUES ('schema_version', 'not-a-number');",
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(
            store.kv_get("schema_version").unwrap().as_deref(),
            Some(BUILD_SCHEMA_VERSION.to_string().as_str())
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn newer_schema_version_refuses_to_open() {
        let path = temp_db("schema-newer");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE requests(id INTEGER PRIMARY KEY AUTOINCREMENT,
                    started_ms INTEGER NOT NULL, provider TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '', input_tokens INTEGER NOT NULL DEFAULT 0,
                    output_tokens INTEGER NOT NULL DEFAULT 0, body TEXT NOT NULL);
                 CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT NOT NULL);
                 INSERT INTO kv(k, v) VALUES ('schema_version', '999');",
            )
            .unwrap();
        }
        assert!(Store::open(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    #[cfg(unix)]
    fn db_file_is_owner_only_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_db("schema-perms");
        let _store = Store::open(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "magpie.db should be owner-only, got {mode:o}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn wal_and_normal_sync_pragmas_are_set() {
        let path = temp_db("pragmas");
        let store = Store::open(&path).unwrap();
        let conn = store.conn.lock().unwrap();
        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        let sync: i64 = conn
            .query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap();
        assert_eq!(journal.to_ascii_lowercase(), "wal");
        assert_eq!(sync, 1);
        drop(conn);
        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(sidecar));
        }
    }

    #[test]
    fn append_requests_batches_rows_in_order() {
        let path = temp_db("batch-insert");
        let store = Store::open(&path).unwrap();
        store.append_requests(&[]).unwrap();
        let rows: Vec<RequestRow> = (0..5)
            .map(|i| RequestRow {
                started_ms: 1_700_000_000_000 + i,
                provider: "acme".into(),
                status: "ok".into(),
                input_tokens: i,
                output_tokens: i * 10,
                body_json: format!("{{\"seq\":{i},\"provider\":\"acme\"}}"),
            })
            .collect();
        store.append_requests(&rows).unwrap();
        let recent = store.load_recent(10).unwrap();
        assert_eq!(recent.len(), 5);
        for i in 0..5 {
            assert_eq!(recent[i]["seq"], i);
        }
        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(sidecar));
        }
    }
}
