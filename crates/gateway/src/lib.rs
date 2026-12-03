//! magpie-gateway: the local server agents talk to.

pub mod config_store;
pub mod icons;
#[cfg(feature = "external")]
mod ingress;
#[cfg(feature = "external")]
pub mod password;
pub mod provider_tools;
pub mod providers;
#[cfg(not(feature = "external"))]
pub mod retrieval;
pub mod server;
#[cfg(feature = "external")]
pub mod session;
pub mod upstream;
pub mod usage;

pub use config_store::{ConfigStore, Permission, Principal};
pub use server::{AppState, build_router, serve, serve_on, serve_with_config_path};

pub const EXTERNAL_BUILD: bool = cfg!(feature = "external");

pub const EDITION: &str = if EXTERNAL_BUILD {
    "external"
} else {
    "internal"
};
pub const BIN_NAME: &str = if EXTERNAL_BUILD {
    "magpie-external"
} else {
    "magpie-lite"
};

pub fn deployment_config_path() -> anyhow::Result<std::path::PathBuf> {
    let dir = dirs::config_dir()
        .ok_or_else(|| anyhow::anyhow!("cannot find the user config directory"))?;
    Ok(dir.join(BIN_NAME).join("config.toml"))
}

pub(crate) fn validate_deployment(config: &Config) -> anyhow::Result<()> {
    #[cfg(feature = "external")]
    {
        if !config.token.is_empty() || !config.admin_token.is_empty() {
            anyhow::ensure!(
                !config.token_is_public_default()
                    && config.token.len() >= 32
                    && config.admin_token.len() >= 32
                    && config.admin_token != config.token,
                "legacy external API tokens must be distinct private values of at least 32 bytes; leave both empty to use account credentials"
            );
        }
        anyhow::ensure!(
            (1..=120).contains(&config.ingress.login_rpm_per_ip)
                && (1..=10_000).contains(&config.ingress.inference_rpm_per_key)
                && (1..=256).contains(&config.ingress.inference_concurrency_per_key)
                && config.ingress.trusted_proxy.is_none_or(|ip| ip.to_canonical().is_loopback()),
            "invalid external ingress limits or non-loopback trusted_proxy"
        );
    }
    #[cfg(not(feature = "external"))]
    if !config.accounts.is_empty()
        || !config.pricing.is_default()
        || config
            .tokens
            .iter()
            .any(|token| !token.group.is_empty() || !token.account.is_empty())
    {
        anyhow::bail!(
            "this configuration has account or sell-price settings; serve it with magpie-external"
        );
    }
    Ok(())
}

// The routing core now lives in magpie-router; re-export what the CLI and
// downstream users need so `magpie_gateway::Config` etc. still work.
pub use magpie_router::{
    AccountConfig, Affinity, AffinityStore, Config, GroupConfig, KeyRotator, Protocol,
    ProviderCapabilities, ProviderConfig, Role, RoutingPolicy, Rule, TokenConfig, affinity, auth,
    billing, classify, cline, config, config_path, continuation, cooldown, deepseek_schema,
    describe, edge_block, gemini_schema, grok_integral, grok_schema, init_retired_store,
    kimi_schema, lanes, maxoutput, model_gone, model_is_retired, model_rest, object_root,
    oneof_schema, optional_fields, presets, prices, reply_room, retired, roomy, rules, secrets,
    stream_empty, stream_keepalive, stream_loop, stream_refusal, stream_status, stream_timeout,
    text_only, tool_loop, tool_schema, unfit_fields, wrong_endpoint,
};
