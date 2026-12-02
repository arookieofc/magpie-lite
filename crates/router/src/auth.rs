//! Token roles, shared by the configuration file and the gateway.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};

/// Generate the secret for a named token: 32 random bytes, base64url, no padding.
///
/// The console asks the admin to type one; the CLI uses this so a fresh
/// secret is never reused across tokens.
pub fn generate_secret() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| anyhow::anyhow!("cannot sample a token secret: {error}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// One action a token may be allowed to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// Call the inference endpoints (`/v1/*`, `/v1beta/*`, Ollama compatibility).
    Chat,
    /// Read `/stats`, `/api/trace`, and `/auth/me`.
    ReadUsage,
    /// Read the secret-free `/config` snapshot and provider presets.
    ReadConfig,
    /// Write configuration: providers, groups, pricing, icons, vision.
    ManageConfig,
    /// See the admin layer: upstream list cost, margin, and route audit.
    SeeUpstreamCost,
}

impl Permission {
    /// The wire spelling used by `/auth/me` and the console.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::ReadUsage => "read_usage",
            Self::ReadConfig => "read_config",
            Self::ManageConfig => "manage_config",
            Self::SeeUpstreamCost => "see_upstream_cost",
        }
    }
}

/// What a token's holder may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Full management: configuration, pricing, and the audit layer.
    Admin,
    /// Inference plus read-only views; no configuration changes.
    User,
}

impl Default for Role {
    fn default() -> Self {
        Self::User
    }
}

impl Role {
    /// The wire spelling used by the configuration and `/auth/me`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::User => "user",
        }
    }

    /// Whether this role carries `permission`.
    pub fn allows(self, permission: Permission) -> bool {
        match self {
            Self::Admin => true,
            Self::User => matches!(
                permission,
                Permission::Chat | Permission::ReadUsage | Permission::ReadConfig
            ),
        }
    }

    /// Every permission this role carries, for `/auth/me`.
    pub fn permissions(self) -> Vec<Permission> {
        [
            Permission::Chat,
            Permission::ReadUsage,
            Permission::ReadConfig,
            Permission::ManageConfig,
            Permission::SeeUpstreamCost,
        ]
        .into_iter()
        .filter(|permission| self.allows(*permission))
        .collect()
    }
}

/// A named token in `config.toml`; its secret is never shown in snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenConfig {
    /// Stable, secret-free identity used by usage records and the console.
    pub name: String,
    /// The secret the holder sends as a Bearer token.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token: String,
    /// What the holder may do; defaults to `user`.
    #[serde(default)]
    pub role: Role,
    /// The user group whose sell-price multiplier applies to this caller.
    /// Empty (the default) means no group and no discount.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account: String,
}

/// A password account in `config.toml`.
///
/// The password itself is never stored: this record carries an Argon2id PHC
/// hash, which lives in the encrypted secrets blob beside the config. The
/// secret-free snapshot exposes only the name and role.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AccountConfig {
    /// Stable identity used by sessions and usage records.
    pub name: String,
    /// Argon2id PHC string; empty in plaintext TOML once secrets are split.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password_hash: String,
    /// Plaintext password from a hand-edited TOML. It is hashed on load and
    /// never written back: the hash moves into `secrets.enc` and this field
    /// is dropped from the file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
    /// What the signed-in account may do; defaults to `user`.
    #[serde(default)]
    pub role: Role,
    /// The user group whose sell-price multiplier applies to this account.
    /// Empty (the default) means no group and no discount.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
}
