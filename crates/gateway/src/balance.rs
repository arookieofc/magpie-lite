//! User balances on top of the SQLite store.
//!
//! A row for a caller means the caller is metered: a request holds an
//! estimated upper bound before it is sent, and settlement refunds the hold
//! and takes the real cost when it finishes. No row means the caller is not
//! metered, which keeps existing installs working until an admin sets a
//! balance.

use std::sync::Arc;

use magpie_store::Store;

/// What a pre-request hold decided.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HoldDecision {
    /// The caller is not metered.
    Unmetered,
    /// This much USD was taken up front.
    Held(f64),
    /// The caller is metered and cannot cover the hold.
    Insufficient { available: f64 },
}

/// One metered caller, as the console sees it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BalanceSnapshot {
    pub name: String,
    pub amount: f64,
    pub updated_ms: i64,
}

/// The gateway's view of the balance table. Without a store every caller is
/// unmetered, so a database failure never blocks a request.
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

    /// A caller's amount; `None` means unmetered (or no store).
    pub fn balance(&self, name: &str) -> Option<f64> {
        let store = self.store.as_ref()?;
        match store.balance_of(name) {
            Ok(amount) => amount,
            Err(error) => {
                tracing::warn!(%error, %name, "could not read balance; treating as unmetered");
                None
            }
        }
    }

    /// Take an estimated upper bound before sending a request.
    pub fn hold(&self, name: &str, amount: f64) -> HoldDecision {
        let Some(store) = self.store.as_ref() else {
            return HoldDecision::Unmetered;
        };
        match store.hold_balance(name, amount) {
            Ok(magpie_store::Hold::Unmetered) => HoldDecision::Unmetered,
            Ok(magpie_store::Hold::Held(amount)) => HoldDecision::Held(amount),
            Ok(magpie_store::Hold::Insufficient { available }) => {
                HoldDecision::Insufficient { available }
            }
            Err(error) => {
                // A broken ledger must not block inference; it will not
                // bill this caller either, which is the safer failure.
                tracing::warn!(%error, %name, "could not hold balance; not metering this call");
                HoldDecision::Unmetered
            }
        }
    }

    /// Refund the hold and charge the real cost.
    pub fn settle(&self, name: &str, held: f64, actual: f64) {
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
