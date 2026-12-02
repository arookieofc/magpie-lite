//! magpie-gateway: the local server agents talk to.

pub mod balance;
pub mod config_store;
pub mod icons;
pub mod password;
pub mod provider_tools;
pub mod providers;
pub mod retrieval;
pub mod server;
pub mod session;
pub mod upstream;
pub mod usage;

pub use config_store::{ConfigStore, Permission, Principal};
pub use server::{AppState, build_router, serve, serve_on, serve_with_config_path};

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
