//! User balances on top of the SQLite store.
//!
//! A customer needs a wallet before sending paid traffic. Each request holds
//! an estimate before dispatch and settles against measured usage afterward.

use std::sync::Arc;

use magpie_store::{BalanceHold, Hold, Store};

/// One metered caller, as the console sees it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BalanceSnapshot {
    pub name: String,
    pub amount: f64,
    pub updated_ms: i64,
}

/// Access to the balance table for the external gateway.
#[derive(Debug, Clone, Default)]
pub struct BalanceLedger {
    store: Option<Arc<Store>>,
}

impl BalanceLedger {
    pub fn new(store: Option<Arc<Store>>) -> Self {
        Self { store }
    }

    /// Whether balances can be read and written at all.
    pub fn enabled(&self) -> bool {
        self.store.is_some()
    }

    /// A caller's amount, when the wallet is available.
    pub fn balance(&self, name: &str) -> anyhow::Result<Option<f64>> {
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("balance database unavailable"))?;
        store.balance_of(name)
    }

    /// Take an estimated upper bound before sending a request.
    pub fn hold(&self, name: &str, amount: f64) -> anyhow::Result<Hold> {
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("balance database unavailable"))?;
        store.hold_balance(name, amount)
    }

    /// Refund the hold and charge the real cost.
    pub fn settle(&self, name: &str, held: BalanceHold, actual: f64) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        if let Err(error) = store.settle_balance(name, held, actual) {
            tracing::warn!(%error, %name, "could not settle balance");
        }
    }

    pub fn set(&self, name: &str, amount: f64) -> anyhow::Result<f64> {
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no database is available to hold balances"))?;
        store.set_balance(name, amount)
    }

    pub fn add(&self, name: &str, delta: f64) -> anyhow::Result<f64> {
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no database is available to hold balances"))?;
        store.add_balance(name, delta)
    }

    pub fn remove(&self, name: &str) -> anyhow::Result<bool> {
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no database is available to hold balances"))?;
        store.remove_balance(name)
    }

    pub fn list(&self) -> anyhow::Result<Vec<BalanceSnapshot>> {
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no database is available to hold balances"))?;
        Ok(store
            .list_balances()?
            .into_iter()
            .map(|row| BalanceSnapshot {
                name: row.name,
                amount: row.amount,
                updated_ms: row.updated_ms,
            })
            .collect())
    }
}
