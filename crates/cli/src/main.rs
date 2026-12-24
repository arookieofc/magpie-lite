//! magpie-lite: one local gateway for every coding agent.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
#[cfg(feature = "external")]
use magpie_gateway::AccountConfig;
use magpie_gateway::{
    Affinity, Config, GroupConfig, Protocol, ProviderConfig, Role, RoutingPolicy, Rule,
    TokenConfig, deployment_config_path, presets,
};
use std::io::Read;

#[derive(Parser)]
#[command(
    name = env!("CARGO_PKG_NAME"),
    version,
    about = "One gateway for every agent's model"
)]
struct Cli {
    /// Use this config file instead of the platform default.
    #[arg(long, global = true)]
    config: Option<std::path::PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the gateway.
    Serve {
        /// Host address to listen on.
        #[arg(long, default_value = "127.0.0.1")]
        host: std::net::IpAddr,
        /// Port to listen on (overrides the config).
        #[arg(long)]
        port: Option<u16>,
        /// Optional JSONL file for sanitized request history (overrides the config).
        #[arg(long)]
        history_file: Option<std::path::PathBuf>,
    },
    /// Manage upstream providers.
    Provider {
        #[command(subcommand)]
        command: ProviderCommand,
    },
    /// Manage named route chains.
    Group {
        #[command(subcommand)]
        command: GroupCommand,
    },
    /// Show request and usage statistics from the running gateway.
    Stats {
        /// Port the running gateway listens on.
        #[arg(long)]
        port: Option<u16>,
        /// Console account used by the external gateway.
        #[cfg(feature = "external")]
        #[arg(long, default_value = "BaiZhi")]
        account: String,
    },
    /// List the models the configured providers serve.
    Models,
    /// Name the Image recognition model, or turn describing off: a
    /// `provider/model` describes the images a text-only model is asked
    /// about, in their place; `off` keeps refusing a current user image
    /// and omitting the rest. Blank just says.
    Vision {
        /// `provider/model` or `off`; blank just says.
        state: Option<String>,
    },
    /// Inspect, migrate, or recover the machine-bound encrypted secrets
    /// (`secrets.enc` beside the config file).
    Secrets {
        #[command(subcommand)]
        command: SecretsCommand,
    },
    /// Manage the console's password accounts from the config file.
    #[cfg(feature = "external")]
    Account {
        #[command(subcommand)]
        command: AccountCommand,
    },
    /// Set the rate used for customer usage costs.
    #[cfg(feature = "external")]
    Price {
        #[command(subcommand)]
        command: PriceCommand,
    },
    /// Manage named gateway tokens.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
}

#[derive(Subcommand)]
#[cfg(feature = "external")]
enum PriceCommand {
    /// Set or update the sell price for one `provider/model`.
    Set {
        /// `provider/model`, for example `deepseek/deepseek-chat`.
        model: String,
        /// USD per million input (prompt) tokens.
        #[arg(long, allow_hyphen_values = true)]
        input: Option<f64>,
        /// USD per million output (completion) tokens.
        #[arg(long, allow_hyphen_values = true)]
        output: Option<f64>,
        /// USD per million prompt-cache read tokens.
        #[arg(long = "cache-read", allow_hyphen_values = true)]
        cache_read: Option<f64>,
        /// USD per million prompt-cache write tokens.
        #[arg(long = "cache-write", allow_hyphen_values = true)]
        cache_write: Option<f64>,
    },
    /// Drop our price, so the model bills at the upstream list price again.
    Rm {
        /// `provider/model`.
        model: String,
    },
    /// List our prices next to the upstream list prices we know.
    List,
    /// Manage per-user-group sell-price multipliers.
    Group {
        #[command(subcommand)]
        command: PriceGroupCommand,
    },
}

#[derive(Subcommand)]
#[cfg(feature = "external")]
enum PriceGroupCommand {
    /// Set a group's multiplier, for example 0.9 for 10% off.
    Set {
        group: String,
        /// Fraction of the normal sell price this group pays.
        #[arg(long)]
        multiplier: f64,
    },
    /// Drop a group's multiplier, so it pays the full price again.
    Rm { group: String },
    /// List the configured group multipliers.
    List,
}

#[derive(Subcommand)]
enum TokenCommand {
    /// Create a named token and print its secret once.
    Add {
        /// 1-40 ASCII letters, digits, '-', or '_'; reserved names stay unavailable.
        name: String,
        /// What the holder may do: admin (everything) or user (chat and read).
        #[arg(long, default_value = "user", value_parser = ["admin", "user"])]
        role: String,
        /// User group whose `pricing.group_multipliers` discount applies.
        #[cfg(feature = "external")]
        #[arg(long)]
        group: Option<String>,
        /// Use this secret instead of sampling one (it stays in shell history).
        #[arg(long)]
        secret: Option<String>,
        /// Read the secret from stdin instead of sampling one.
        #[arg(long)]
        secret_stdin: bool,
    },
    /// Replace a token's secret, keeping its role, and print the new secret once.
    Rotate {
        name: String,
        /// Use this secret instead of sampling one (it stays in shell history).
        #[arg(long)]
        secret: Option<String>,
        /// Read the secret from stdin instead of sampling one.
        #[arg(long)]
        secret_stdin: bool,
    },
    /// List named tokens (names and roles only, never secrets).
    List,
    /// Revoke a named token.
    Rm { name: String },
}

#[derive(Subcommand)]
#[cfg(feature = "external")]
enum AccountCommand {
    /// Create the initial BaiZhi administrator if it does not already exist.
    InitAdmin {
        /// Read the initial password from stdin instead of prompting twice.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Create a password account, or update an existing one's role and password.
    Add {
        /// 1-40 ASCII letters, digits, '-', or '_'; the console's reserved
        /// names (`admin`, `gateway`, `unknown`, `magpie`) stay unavailable.
        name: String,
        /// What the account may do: admin (everything) or user (chat and read).
        #[arg(long, default_value = "user", value_parser = ["admin", "user"])]
        role: String,
        /// User group whose `pricing.group_multipliers` discount applies.
        #[arg(long)]
        group: Option<String>,
        /// Read the password from stdin instead of prompting twice.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Reset an existing account's password, keeping its role.
    Passwd {
        name: String,
        /// Read the password from stdin instead of prompting twice.
        #[arg(long)]
        password_stdin: bool,
    },
    /// List password accounts (names and roles only, never secrets).
    List,
    /// Remove a password account and its stored hash.
    Rm { name: String },
}

#[derive(Subcommand)]
enum SecretsCommand {
    /// Show whether secrets migrated out of the TOML, without printing values.
    Status,
    /// Move plaintext TOML secrets into the encrypted blob now.
    Migrate,
    /// Restore the TOML from its `.pre-secrets.bak` backup and quarantine
    /// the unreadable blob (recovers from a damaged or foreign-machine file).
    Recover,
}

#[derive(Subcommand)]
enum GroupCommand {
    /// Add or update a named route chain.
    Add {
        /// Group id; agents pick the chain as `group/<id>`.
        id: String,
        /// Display name.
        #[arg(long)]
        name: Option<String>,
        /// Ordered routes: the first available model serves the request. A
        /// route ending in `:level` (low, medium, high, ...) fixes that
        /// effort on the member: `mock/model:high` asks for high.
        #[arg(long = "route")]
        routes: Vec<String>,
        /// Route policy: order, rotate, usage, weight, or manual (which
        /// sends every request to `--pick`, defaulting to the first route).
        #[arg(long, default_value = "order")]
        routing: RoutingPolicy,
        /// Per-route weight for `--routing weight`, in route order; repeat for each route.
        #[arg(long = "route-weight", num_args = 1)]
        route_weights: Vec<u32>,
        /// First-content budget (ms) for streaming non-final routes; 0 disables.
        #[arg(long, default_value_t = 0)]
        first_token_timeout_ms: u64,
        /// How strongly a conversation stays with the key that answered it: auto, session, turn, or off.
        #[arg(long, default_value = "auto")]
        affinity: Affinity,
        /// Seconds a busy group keeps re-asking its members as slots free;
        /// a negative disables re-asking, above 240 takes 240, unset takes 60.
        #[arg(long)]
        patience: Option<i64>,
        /// A routing rule as JSON, e.g. `{"use":"deepseek/deepseek-chat","images":true}`;
        /// repeat for each rule. Rules put their member first for the requests
        /// they match; a `"pause":true` rule leaves its member out instead. A
        /// `"useEffort":"low"` asks the member for that reasoning when the
        /// rule matches.
        #[arg(long = "rule", num_args = 1)]
        rules: Vec<String>,
        /// The model judging the rules' intents (`provider/model`); a rule
        /// with an intent needs it.
        #[arg(long, default_value = "")]
        classifier: String,
        /// How the turn's reasoning is picked: blank leaves what the agent
        /// asked for, `auto` has the group's classifier judge how hard the
        /// turn is as it begins.
        #[arg(long, default_value = "")]
        effort: String,
        /// Reasoning levels the group offers its members (`low`, `medium`,
        /// `high`, `xhigh`, `max`); every reasoning ask for a member is
        /// sent at the nearest offered, except off, which stays off.
        /// Repeat for each level; empty offers everything.
        #[arg(long = "level", num_args = 1)]
        levels: Vec<String>,
        /// The member a `manual` group sends every request to
        /// (`provider/model`); the others, and the rules, wait until
        /// another member is picked. A bare model id one member has
        /// names it too; setting a pick makes the group manual.
        #[arg(long, default_value = "")]
        pick: String,
    },
    /// List configured groups.
    List,
    /// Remove a group.
    Rm {
        /// Group id.
        id: String,
    },
    /// Point a group at another member: every request goes to it, so the
    /// group is manual from then on (the console re-picks the same way,
    /// on the group's card).
    Pick {
        /// Group id.
        id: String,
        /// The member: its route, or a bare model id one member has.
        member: String,
    },
    /// Say whether magpie finds groups on its own, or turn that on or
    /// off: off, none is listed or served, while the groups made or
    /// changed stay — and a request for a found one goes to its model
    /// from one provider.
    Auto {
        /// `on` or `off`; blank just says.
        state: Option<String>,
    },
}

#[derive(Subcommand)]
// One-shot CLI arg enum: the Add variant legitimately dwarfs the rest,
// and boxing it would churn the arg plumbing for a value built once per
// invocation.
#[allow(clippy::large_enum_variant)]
enum ProviderCommand {
    /// Add or update a provider.
    Add {
        /// Short id models route by: `deepseek/deepseek-chat`.
        id: String,
        /// Wire protocol the upstream speaks.
        #[arg(long, default_value = "chat")]
        protocol: Protocol,
        /// Base URL: chat/responses bases end in `/v1`; Anthropic bases are the root; Gemini bases end in `/v1beta`.
        #[arg(long)]
        base_url: String,
        /// API keys; repeat --api-key to build a rotating pool (or pass --api-key-stdin to avoid shell history and process list exposure).
        #[arg(long = "api-key", num_args = 1)]
        api_keys: Vec<String>,
        /// Read API keys from stdin (one per line), avoiding shell history and process list exposure.
        #[arg(long)]
        api_key_stdin: bool,
        /// Display name.
        #[arg(long)]
        name: Option<String>,
        /// Known model ids, for bare-name routing and `models`.
        #[arg(long, num_args = 1..)]
        models: Vec<String>,
        /// Embedding model ids served at `/v1/embeddings`, kept out of
        /// chat pickers.
        #[arg(long, num_args = 1..)]
        embeddings: Vec<String>,
        /// Rerank model ids served at `/v1/rerank`, kept out of chat
        /// pickers.
        #[arg(long, num_args = 1..)]
        rerankers: Vec<String>,
        /// OCR model ids served at `/v1/ocr`, kept out of chat pickers.
        #[arg(long, num_args = 1..)]
        ocrs: Vec<String>,
        /// Image generation model ids served at `/v1/images/generations`, kept
        /// out of chat pickers.
        #[arg(long, num_args = 1..)]
        images: Vec<String>,
        /// Optional upstream path template appended to `--base-url`, e.g.
        /// `/{model}/v1/chat/completions` or `/{model}/v1/{endpoint}`.
        #[arg(long)]
        path_template: Option<String>,
        /// Optional custom HTTP header carrying the API key (e.g. `X-API-Key`).
        #[arg(long)]
        auth_header: Option<String>,
        /// Optional prefix prepended to the API key in the auth header (e.g.
        /// `"Bearer "` or `""` for a raw token).
        #[arg(long)]
        auth_prefix: Option<String>,
        /// Static extra HTTP header sent with every upstream request, as
        /// `Name=Value` (or `Name: Value`); repeat for each header.
        #[arg(long = "header", value_parser = parse_header)]
        extra_headers: Vec<(String, String)>,
        /// Custom CA certificate for HTTPS upstreams (PEM file path or inline PEM).
        #[arg(long)]
        tls_ca_cert: Option<String>,
        /// Skip TLS certificate verification for self-signed upstreams.
        #[arg(long)]
        tls_insecure_skip_verify: bool,
        /// Explicit TLS SNI server name (e.g. when `--base-url` targets an IP).
        #[arg(long)]
        tls_server_name: Option<String>,
        /// Explicit HTTP `Host` header override for upstream requests.
        #[arg(long)]
        host_header: Option<String>,
        /// Known context window in tokens, as model=window; repeat for each
        /// model. A group member whose window cannot hold a request is not
        /// asked it.
        #[arg(long = "context", value_parser = parse_context)]
        contexts: Vec<(String, u64)>,
        /// Max reply tokens, as model=limit; repeat for each model. A
        /// request naming more is lowered to it on any route, and an
        /// unnamed limit headed for Anthropic's API is filled with it.
        #[arg(long = "output", value_parser = parse_output)]
        outputs: Vec<(String, u64)>,
        /// A model this provider serves at no cost to its allowance or
        /// credits, as you declare it; repeat for each. `free_first`
        /// routing spends these before the paid models.
        #[arg(long = "free-model", num_args = 1..)]
        free_models: Vec<String>,
        /// Cooldown in milliseconds after a key is quota-limited or rate limited.
        #[arg(long)]
        key_cooldown_ms: Option<u64>,
        /// How requests spread over the key pool: rotate (the default), order, usage, or weight.
        #[arg(long, default_value = "rotate")]
        routing: RoutingPolicy,
        /// Per-key weight for `--routing weight`, in pool order; repeat for each key.
        #[arg(long = "key-weight", num_args = 1)]
        key_weights: Vec<u32>,
        /// Per-key concurrency override in pool order (`--max-concurrency`
        /// when absent); repeat for each key, 0 for no limit on that key.
        #[arg(long = "key-limit", num_args = 1)]
        key_limits: Vec<u32>,
        /// How strongly a conversation stays with the key that answered it: auto, session, turn, or off.
        #[arg(long, default_value = "auto")]
        affinity: Affinity,
        /// Requests out at the vendor at once on each key; one more queues in turn.
        #[arg(long)]
        max_concurrency: Option<u32>,
        /// Requests one key may send in a rolling minute.
        #[arg(long)]
        max_rpm: Option<u32>,
        /// How many requests may wait in one key's queue; one more is a 429.
        #[arg(long)]
        queue_limit: Option<u32>,
        /// Seconds a request may wait in a key's queue or for room in its minute.
        #[arg(long)]
        queue_wait_s: Option<u32>,
        /// Pin DeepSeek and GLM models to their maker's own API on a Cline host
        /// (`providerOptions.gateway.only` on the Chat body: DeepSeek's, Z.ai's).
        #[arg(long)]
        pin_upstream: bool,
        /// Make this the provider for models that name none.
        #[arg(long)]
        default: bool,
    },
    /// List configured providers.
    List,
    /// Remove a provider.
    Rm {
        /// Provider id.
        id: String,
    },
}

fn load_config(path: &Option<std::path::PathBuf>) -> Result<Config> {
    let path = provider_path(path)?;
    Config::load_merged(&path).with_context(|| format!("loading {}", path.display()))
}

fn update_config<T>(
    path: &std::path::Path,
    change: impl FnOnce(&mut Config) -> Result<T>,
) -> Result<T> {
    let _lock = magpie_gateway::config_store::lock_config_file(path)?;
    let mut cfg =
        Config::load_merged(path).with_context(|| format!("loading {}", path.display()))?;
    let outcome = change(&mut cfg)?;
    let revision = if path.exists() {
        Config::persisted_revision(path)?
            .checked_add(1)
            .context("configuration revision exhausted")?
    } else {
        1
    };
    cfg.save_merged(path, revision)?;
    Ok(outcome)
}

/// Read a new account password, hashing it the same way the console does.
///
/// Interactive input is hidden and confirmed by a second entry; `--password-stdin`
/// takes the whole stream minus its trailing newline, for password managers.
#[cfg(feature = "external")]
fn read_new_password(from_stdin: bool) -> Result<String> {
    let password = if from_stdin {
        let mut buffer = String::new();
        std::io::stdin()
            .read_to_string(&mut buffer)
            .context("reading the password from stdin")?;
        buffer.trim_end_matches(['\r', '\n']).to_owned()
    } else {
        let first = rpassword::prompt_password("password: ")?;
        let again = rpassword::prompt_password("confirm password: ")?;
        if first != again {
            anyhow::bail!("the passwords do not match");
        }
        first
    };
    magpie_gateway::password::validate(&password).map_err(|error| anyhow::anyhow!(error))?;
    Ok(password)
}

fn parse_role(value: &str) -> Result<Role> {
    match value {
        "admin" => Ok(Role::Admin),
        "user" => Ok(Role::User),
        other => anyhow::bail!("--role takes `admin` or `user`, not `{other}`"),
    }
}

/// A token secret from `--secret` or stdin; `None` asks the caller to sample one.
fn read_secret(flag: Option<String>, from_stdin: bool) -> Result<Option<String>> {
    if let Some(secret) = flag {
        if from_stdin {
            anyhow::bail!("give either --secret or --secret-stdin, not both");
        }
        check_secret(&secret)?;
        return Ok(Some(secret));
    }
    if !from_stdin {
        return Ok(None);
    }
    let mut buffer = String::new();
    std::io::stdin()
        .read_to_string(&mut buffer)
        .context("reading the token secret from stdin")?;
    let secret = buffer.trim_end_matches(['\r', '\n']).to_owned();
    check_secret(&secret)?;
    Ok(Some(secret))
}

fn check_secret(secret: &str) -> Result<()> {
    if secret.is_empty() {
        anyhow::bail!("a token secret cannot be empty");
    }
    if secret.chars().any(|c| c.is_whitespace() || c.is_control()) {
        anyhow::bail!("a token secret cannot contain whitespace or control characters");
    }
    Ok(())
}

fn provider_path(cli: &Option<std::path::PathBuf>) -> Result<std::path::PathBuf> {
    match cli {
        Some(p) => Ok(p.clone()),
        None => deployment_config_path(),
    }
}

/// Parse `model=window`, the shape `provider add --context` takes.
fn parse_context(value: &str) -> Result<(String, u64)> {
    let (model, window) = value
        .rsplit_once('=')
        .context("--context takes model=window, for example deepseek-chat=131072")?;
    let window: u64 = window
        .parse()
        .context("--context window must be a whole number of tokens")?;
    if model.is_empty() || model.chars().any(char::is_whitespace) || window == 0 {
        anyhow::bail!(
            "--context needs a non-empty model id with no whitespace and a window above zero"
        );
    }
    Ok((model.to_owned(), window))
}

/// Parse `model=limit`, the shape `provider add --output` takes.
fn parse_output(value: &str) -> Result<(String, u64)> {
    let (model, limit) = value
        .rsplit_once('=')
        .context("--output takes model=limit, for example claude-sonnet-4-5=32000")?;
    let limit: u64 = limit
        .parse()
        .context("--output limit must be a whole number of tokens")?;
    if model.is_empty() || model.chars().any(char::is_whitespace) || limit == 0 {
        anyhow::bail!(
            "--output needs a non-empty model id with no whitespace and a limit above zero"
        );
    }
    Ok((model.to_owned(), limit))
}

fn parse_header(value: &str) -> Result<(String, String)> {
    let (name, val) = value
        .split_once('=')
        .or_else(|| value.split_once(':'))
        .context("--header takes Name=Value (or Name: Value)")?;
    let name = name.trim();
    let val = val.trim();
    if name.is_empty() {
        anyhow::bail!("--header requires a non-empty header name");
    }
    Ok((name.to_owned(), val.to_owned()))
}

#[tokio::main]
pub async fn main() -> Result<()> {
    if magpie_gateway::EXTERNAL_BUILD != cfg!(feature = "external") {
        anyhow::bail!(
            "build each gateway package separately: cargo build -p {}",
            env!("CARGO_PKG_NAME")
        );
    }
    let cli = Cli::parse();
    match cli.command {
        Command::Serve {
            host,
            port,
            history_file,
        } => {
            let path = provider_path(&cli.config)?;
            let cfg = Config::load_merged(&path)?;
            magpie_gateway::serve_on(cfg, host, port, Some(path), history_file).await?;
        }
        Command::Provider { command } => match command {
            ProviderCommand::Add {
                id,
                protocol,
                base_url,
                mut api_keys,
                api_key_stdin,
                name,
                models,
                embeddings,
                rerankers,
                ocrs,
                images,
                path_template,
                auth_header,
                auth_prefix,
                extra_headers,
                tls_ca_cert,
                tls_insecure_skip_verify,
                tls_server_name,
                host_header,
                contexts,
                outputs,
                free_models,
                key_cooldown_ms,
                routing,
                key_weights,
                key_limits,
                affinity,
                max_concurrency,
                max_rpm,
                queue_limit,
                queue_wait_s,
                pin_upstream,
                default,
            } => {
                if id == "group" {
                    anyhow::bail!("provider id `group` is reserved for `group/<id>` routes");
                }
                if api_key_stdin {
                    let mut buffer = String::new();
                    std::io::stdin()
                        .read_to_string(&mut buffer)
                        .context("reading API keys from stdin")?;
                    let stdin_keys: Vec<String> = buffer
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(ToOwned::to_owned)
                        .collect();
                    if stdin_keys.is_empty() && api_keys.is_empty() {
                        anyhow::bail!("--api-key-stdin read no API keys from stdin");
                    }
                    api_keys.extend(stdin_keys);
                }
                let tls_ca_cert = tls_ca_cert.unwrap_or_default();
                if !tls_ca_cert.is_empty() {
                    magpie_gateway::upstream::validate_tls_ca_cert(&tls_ca_cert)?;
                }
                let path = provider_path(&cli.config)?;
                let contexts: std::collections::BTreeMap<_, _> = contexts.into_iter().collect();
                let outputs: std::collections::BTreeMap<_, _> = outputs.into_iter().collect();
                let extra_headers: std::collections::BTreeMap<_, _> =
                    extra_headers.into_iter().collect();
                update_config(&path, |cfg| {
                    let provider = ProviderConfig {
                        id: id.clone(),
                        name: name.unwrap_or_default(),
                        protocol,
                        base_url: base_url.clone(),
                        api_key: String::new(),
                        api_keys,
                        models,
                        embeddings,
                        rerankers,
                        ocrs,
                        images,
                        path_template: path_template.unwrap_or_default(),
                        auth_header: auth_header.unwrap_or_default(),
                        auth_prefix,
                        extra_headers,
                        tls_ca_cert,
                        tls_insecure_skip_verify,
                        tls_server_name: tls_server_name.unwrap_or_default(),
                        host_header: host_header.unwrap_or_default(),
                        contexts,
                        outputs,
                        free_models,
                        key_cooldown_ms,
                        routing,
                        weights: key_weights,
                        key_limits,
                        // A known vendor's host prefills capability metadata;
                        // a stored provider's customized metadata is kept.
                        capabilities: presets::capabilities_for_add(
                            cfg.provider(&id).map(|p| &p.capabilities),
                            &base_url,
                            protocol,
                        ),
                        affinity,
                        max_concurrency,
                        max_rpm,
                        queue_limit,
                        queue_wait_s,
                        pin_upstream,
                        key_generation: 0,
                        icon: String::new(),
                    };
                    cfg.set_provider(provider, default)?;
                    Ok(())
                })?;
                println!("saved provider `{}` to {}", id, path.display());
            }
            ProviderCommand::List => {
                let cfg = load_config(&cli.config)?;
                if cfg.provider.is_empty() {
                    println!(
                        "no providers; add one: magpie-lite provider add <id> --base-url ... --api-key ..."
                    );
                    return Ok(());
                }
                for p in &cfg.provider {
                    let marker = if p.id == cfg.default_provider {
                        " (default)"
                    } else {
                        ""
                    };
                    let key_count = p.api_key_pool().len();
                    let cooldown = cfg.key_cooldown_for(p);
                    println!(
                        "{:<14} {:<10} {}{} [{} key{}, cooldown {}s, routing {}, affinity {}]",
                        p.id,
                        p.protocol.as_str(),
                        p.base_url,
                        marker,
                        key_count,
                        if key_count == 1 { "" } else { "s" },
                        cooldown.as_secs_f32(),
                        p.routing.as_str(),
                        p.affinity.as_str()
                    );
                    if let Some(summary) =
                        presets::describe_capabilities(&p.capabilities, p.protocol)
                    {
                        println!("               ↳ {summary}");
                    }
                    for m in &p.models {
                        println!("               {}/{}", p.id, m);
                        if let Some(window) = p.contexts.get(m) {
                            println!("               ↳ window {window} tokens");
                        }
                        if let Some(limit) = p.outputs.get(m) {
                            println!("               ↳ max output {limit} tokens");
                        }
                        if p.free_model(m) {
                            println!("               ↳ free");
                        }
                    }
                    if !p.path_template.is_empty() {
                        println!("               ↳ path template {}", p.path_template);
                    }
                    if !p.auth_header.is_empty() || p.auth_prefix.is_some() {
                        println!(
                            "               ↳ auth header {}{}",
                            if p.auth_header.is_empty() {
                                "(default)"
                            } else {
                                p.auth_header.as_str()
                            },
                            match &p.auth_prefix {
                                Some(prefix) => format!(" (prefix {:?})", prefix),
                                None => String::new(),
                            }
                        );
                    }
                    if p.tls_insecure_skip_verify
                        || !p.tls_ca_cert.is_empty()
                        || !p.tls_server_name.is_empty()
                        || !p.host_header.is_empty()
                    {
                        let mut parts = Vec::new();
                        if !p.tls_server_name.is_empty() {
                            parts.push(format!("sni={}", p.tls_server_name));
                        }
                        if !p.host_header.is_empty() {
                            parts.push(format!("host={}", p.host_header));
                        }
                        if !p.tls_ca_cert.is_empty() {
                            parts.push("custom-ca".to_owned());
                        }
                        if p.tls_insecure_skip_verify {
                            parts.push("insecure-skip-verify".to_owned());
                        }
                        println!("               ↳ transport {}", parts.join(", "));
                    }
                    if !p.images.is_empty() {
                        println!("               ↳ images {}", p.images.join(", "));
                    }
                    if p.pin_upstream {
                        println!("               ↳ pin DeepSeek and GLM models to their own API");
                    }
                }
            }
            ProviderCommand::Rm { id } => {
                let path = provider_path(&cli.config)?;
                update_config(&path, |cfg| {
                    cfg.remove_provider(&id)?;
                    Ok(())
                })?;
                println!("removed provider `{id}`");
            }
        },
        Command::Group { command } => {
            match command {
                GroupCommand::Add {
                    id,
                    name,
                    routes,
                    routing,
                    route_weights,
                    first_token_timeout_ms,
                    affinity,
                    patience,
                    rules,
                    classifier,
                    effort,
                    levels,
                    pick,
                } => {
                    let path = provider_path(&cli.config)?;
                    let mut parsed = Vec::with_capacity(rules.len());
                    for (index, raw) in rules.iter().enumerate() {
                        let rule: Rule = serde_json::from_str(raw).with_context(|| {
                        format!("rule {} is not a JSON object like {{\"use\":\"provider/model\",...}}", index + 1)
                    })?;
                        parsed.push(rule);
                    }
                    let mut group = GroupConfig {
                        id: id.clone(),
                        name: name.unwrap_or_default(),
                        routes,
                        rules: parsed,
                        classifier: classifier.trim().to_owned(),
                        effort: effort.trim().to_owned(),
                        levels,
                        pick: pick.trim().to_owned(),
                        auto: false,
                        weights: route_weights,
                        routing,
                        first_token_timeout_ms,
                        affinity,
                        patience_s: patience,
                    };
                    if !group.pick.is_empty() {
                        // A pick names its member, and makes the group
                        // manual (the reference's `pick` field, #317).
                        group.pick = group.pick_member(&group.pick.clone())?;
                        group.routing = RoutingPolicy::Manual;
                    }
                    update_config(&path, |cfg| {
                        cfg.clean_member_efforts(&mut group);
                        group.validate()?;
                        group.check_classifier(cfg)?;
                        for route in &group.routes {
                            let provider = route.split_once('/').unwrap().0;
                            if cfg.provider(provider).is_none() {
                                anyhow::bail!("unknown provider `{provider}`");
                            }
                        }
                        match cfg.group.iter().position(|g| g.id == id) {
                            Some(i) => cfg.group[i] = group,
                            None => cfg.group.push(group),
                        }
                        cfg.hidden_auto_groups.retain(|hidden| hidden != &id);
                        Ok(())
                    })?;
                    println!("saved group `group/{id}` to {}", path.display());
                }
                GroupCommand::List => {
                    let cfg = load_config(&cli.config)?;
                    if cfg.no_auto_groups {
                        println!(
                            "found groups are off · only the groups you made or changed; `magpie-lite group auto on` brings the others back"
                        );
                    }
                    if cfg.group.is_empty() {
                        println!(
                            "no groups; add one: magpie-lite group add <id> --route provider/model"
                        );
                        return Ok(());
                    }
                    let auto = cfg.auto_groups();
                    for g in cfg.group.iter().chain(auto.iter()) {
                        let label = if g.name.is_empty() {
                            g.id.as_str()
                        } else {
                            g.name.as_str()
                        };
                        let patience = match g.patience_s {
                            Some(n) if n < 0 => "off".to_owned(),
                            _ => format!("{}s", g.patience().as_secs()),
                        };
                        println!(
                            "{:<24} {} [routing: {}, weights: {:?}, affinity: {}, first-token: {} ms, patience: {}]",
                            cfg.group_public_ref(g),
                            label,
                            g.routing.as_str(),
                            g.route_weights(),
                            g.affinity.as_str(),
                            g.first_token_timeout_ms,
                            patience
                        );
                        if g.auto && g.name.is_empty() {
                            let field = match g.id.as_str() {
                                "llm" => "models",
                                "embedding" => "embeddings",
                                "rerank" => "rerankers",
                                "ocr" => "ocrs",
                                _ => "images",
                            };
                            println!(
                                "{:<26} default: each provider's {field} in order; `group rm {}` hides it",
                                "",
                                cfg.group_public_ref(g),
                            );
                        } else if g.auto {
                            println!(
                                "{:<26} found: one model on {} providers; `group rm {}` hides it",
                                "",
                                g.routes.len(),
                                cfg.group_public_ref(g),
                            );
                        }
                        for (i, route) in g.routes.iter().enumerate() {
                            let marker = if g.routing == RoutingPolicy::Manual {
                                if route == &g.pick { "pick" } else { "waiting" }
                            } else if i == 0 {
                                "route"
                            } else {
                                "fallback"
                            };
                            let weight = g.weights.get(i).copied().unwrap_or(1);
                            println!("{:<26} {marker} {route} (weight: {weight})", "");
                        }
                        if !g.classifier.is_empty() {
                            println!("{:<26} classifier {}", "", g.classifier);
                        }
                        if !g.pick.is_empty() {
                            println!("{:<26} pick {}", "", g.pick);
                        }
                        if !g.effort.is_empty() {
                            println!("{:<26} effort {}", "", g.effort);
                        }
                        for (i, rule) in g.rules.iter().enumerate() {
                            let kind = if rule.pause { "rule (pause)" } else { "rule" };
                            println!("{:<26} {kind} {}: {}", "", i + 1, rule.summary());
                        }
                    }
                    for g in cfg.hidden_found_groups() {
                        let bring = g
                            .routes
                            .iter()
                            .map(|route| format!("--route {route}"))
                            .collect::<Vec<_>>()
                            .join(" ");
                        println!(
                            "{:<24} {} [found, hidden]",
                            cfg.group_public_ref(&g),
                            g.label()
                        );
                        println!(
                            "{:<26} bring back with: magpie-lite group add {} {bring}",
                            "", g.id
                        );
                    }
                }
                GroupCommand::Rm { id } => {
                    let path = provider_path(&cli.config)?;
                    let (id, hid) = update_config(&path, |cfg| {
                        // A found group is addressed by its public ref too.
                        let id = cfg.group_by_ref(&id).map(|g| g.id).unwrap_or(id);
                        let before = cfg.group.len();
                        cfg.group.retain(|g| g.id != id);
                        if cfg.group.len() != before {
                            Ok((id, false))
                        } else if cfg.group(&id).is_some() {
                            // Found, never changed: hide it rather than deleting
                            // what the providers still derive.
                            if !cfg.hidden_auto_groups.iter().any(|hidden| hidden == &id) {
                                cfg.hidden_auto_groups.push(id.clone());
                            }
                            Ok((id, true))
                        } else {
                            anyhow::bail!("no group `{id}`");
                        }
                    })?;
                    if hid {
                        println!("hid found group `{id}`; `group list` brings it back");
                    } else {
                        println!("removed group `{id}`");
                    }
                }
                GroupCommand::Pick { id, member } => {
                    let path = provider_path(&cli.config)?;
                    let (id, pick) = update_config(&path, |cfg| {
                        // A found group is addressed by its public ref too.
                        let id = cfg.group_by_ref(&id).map(|g| g.id).unwrap_or(id);
                        let Some(index) = cfg.group.iter().position(|g| g.id == id) else {
                            anyhow::bail!("no group `{id}`");
                        };
                        // Refused when the member is not in the group; a bare
                        // model id one member has names it (the reference's
                        // `pickMember`, #317).
                        let pick = cfg.group[index].pick_member(&member)?;
                        cfg.group[index].pick = pick.clone();
                        cfg.group[index].routing = RoutingPolicy::Manual;
                        cfg.group[index].validate()?;
                        Ok((id, pick))
                    })?;
                    println!("group `group/{id}` now sends every request to `{pick}`");
                }
                GroupCommand::Auto { state } => {
                    let path = provider_path(&cli.config)?;
                    let Some(state) = state else {
                        let cfg = Config::load_merged(&path)?;
                        // Lite classifiers name models, never groups, and
                        // routes name providers directly, so no user group
                        // can hold a found one: turning them off orphans
                        // nothing but agents set to one, whose requests
                        // still go to its model from one provider.
                        if cfg.no_auto_groups {
                            println!(
                                "found groups are off · only the groups you made or changed; `magpie-lite group auto on` brings the others back"
                            );
                        } else {
                            println!(
                                "found groups are on · a model two or more providers serve is a group of them (auto-<model>); `magpie-lite group auto off` turns them off"
                            );
                        }
                        return Ok(());
                    };
                    let on = match state.to_ascii_lowercase().as_str() {
                        "on" | "true" | "yes" | "1" => true,
                        "off" | "false" | "no" | "0" => false,
                        _ => anyhow::bail!("magpie-lite group auto [on|off]"),
                    };
                    update_config(&path, |cfg| {
                        cfg.no_auto_groups = !on;
                        Ok(())
                    })?;
                    if on {
                        println!(
                            "found groups are on · a model two or more providers serve is a group of them again"
                        );
                    } else {
                        println!(
                            "found groups are off · the groups you made or changed stay; a request for a found one goes to its model from one provider"
                        );
                    }
                }
            }
        }
        Command::Stats {
            port,
            #[cfg(feature = "external")]
            account,
        } => {
            let cfg = load_config(&cli.config)?;
            let env_port = std::env::var("MAGPIE_PORT")
                .ok()
                .and_then(|value| value.parse::<u16>().ok());
            let base = format!("http://127.0.0.1:{}", port.or(env_port).unwrap_or(cfg.port));
            let url = format!("{base}/stats");
            let client = magpie_gateway::upstream::loopback_http_client()?;
            #[cfg(feature = "external")]
            let token = {
                let password = rpassword::prompt_password("password: ")?;
                let login = client
                    .post(format!("{base}/auth/login"))
                    .json(&serde_json::json!({"name": account, "password": password}))
                    .send()
                    .await
                    .context("signing in to the external gateway")?;
                anyhow::ensure!(
                    login.status().is_success(),
                    "gateway sign-in returned {}",
                    login.status()
                );
                let session: serde_json::Value = login.json().await?;
                session["token"]
                    .as_str()
                    .context("gateway did not return a session")?
                    .to_owned()
            };
            #[cfg(not(feature = "external"))]
            let token = if cfg.admin_token.is_empty() {
                &cfg.token
            } else {
                &cfg.admin_token
            };
            let response = client.get(&url).bearer_auth(&token).send().await;
            #[cfg(feature = "external")]
            let _ = client
                .post(format!("{base}/auth/logout"))
                .bearer_auth(&token)
                .send()
                .await;
            let response =
                response.with_context(|| format!("requesting {url}; is the gateway running?"))?;
            if !response.status().is_success() {
                anyhow::bail!("gateway returned {}", response.status());
            }
            let stats: serde_json::Value = response
                .json()
                .await
                .with_context(|| format!("reading response from {url}"))?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
        }
        Command::Models => {
            let cfg = load_config(&cli.config)?;
            let catalog = cfg.catalog();
            if catalog.is_empty() {
                println!(
                    "no models configured; add providers with --models, or name provider/model directly"
                );
                return Ok(());
            }
            for (id, owner) in catalog {
                println!("{:<40} {}", id, owner);
            }
        }
        Command::Vision { state } => {
            let path = provider_path(&cli.config)?;
            let Some(state) = state else {
                let cfg = Config::load_merged(&path)?;
                match cfg.vision.as_deref() {
                    None | Some("") | Some("off") => println!(
                        "image recognition is off · a text-only model refuses a current user image and omits the rest; `magpie-lite vision provider/model` describes them instead"
                    ),
                    Some(want) => println!(
                        "image recognition is {want} · a text-only model is answered from its descriptions"
                    ),
                }
                return Ok(());
            };
            let vision = if state.eq_ignore_ascii_case("off") {
                Some("off".to_owned())
            } else {
                Some(state.clone())
            };
            update_config(&path, |cfg| {
                magpie_gateway::config::check_vision(vision.as_deref(), cfg)?;
                cfg.vision = vision.clone();
                Ok(())
            })?;
            match vision.as_deref() {
                Some("off") => println!("image recognition is off"),
                Some(want) => println!("image recognition is {want}"),
                _ => println!("image recognition is off"),
            }
        }
        Command::Secrets { command } => {
            let path = provider_path(&cli.config)?;
            match command {
                SecretsCommand::Status => {
                    let raw = Config::load(&path)
                        .with_context(|| format!("loading {}", path.display()))?;
                    let blob = magpie_gateway::secrets::secrets_path_for(&path);
                    println!("config: {}", path.display());
                    println!(
                        "encryption key source: {}",
                        magpie_gateway::secrets::key_source()
                    );
                    println!(
                        "secrets blob: {} ({})",
                        blob.display(),
                        if blob.exists() { "present" } else { "absent" }
                    );
                    println!(
                        "plaintext secrets in TOML: {}",
                        if raw.has_secrets() { "yes" } else { "no" }
                    );
                    if blob.exists() {
                        let merged = Config::load_merged(&path)
                            .with_context(|| format!("unlocking {}", blob.display()))?;
                        let slots: usize = merged
                            .provider
                            .iter()
                            .map(|provider| provider.api_key_pool().len())
                            .sum();
                        println!(
                            "blob unlocks: yes ({} providers, {} key slots; values never printed)",
                            merged.provider.len(),
                            slots
                        );
                    }
                }
                SecretsCommand::Migrate => {
                    let _lock = magpie_gateway::config_store::lock_config_file(&path)?;
                    let before = Config::load(&path)
                        .with_context(|| format!("loading {}", path.display()))?;
                    if !before.has_secrets() {
                        println!(
                            "nothing to migrate: no plaintext secrets in {}",
                            path.display()
                        );
                        return Ok(());
                    }
                    Config::load_merged(&path)
                        .with_context(|| format!("migrating {}", path.display()))?;
                    println!(
                        "migrated secrets out of {} into {}; backup at {}",
                        path.display(),
                        magpie_gateway::secrets::secrets_path_for(&path).display(),
                        Config::secrets_backup_path_for(&path).display()
                    );
                }
                SecretsCommand::Recover => {
                    let _lock = magpie_gateway::config_store::lock_config_file(&path)?;
                    Config::recover_secrets(&path)
                        .with_context(|| format!("recovering {}", path.display()))?;
                    println!(
                        "restored {} from its backup; the bad blob was quarantined aside",
                        path.display()
                    );
                }
            }
        }
        #[cfg(feature = "external")]
        Command::Account { command } => {
            let path = provider_path(&cli.config)?;
            match command {
                AccountCommand::InitAdmin { password_stdin } => {
                    let name = "BaiZhi";
                    let cfg = Config::load_merged(&path)?;
                    if let Some(account) = cfg.accounts.iter().find(|account| account.name == name) {
                        anyhow::ensure!(
                            account.role == Role::Admin,
                            "account `{name}` already exists without the admin role"
                        );
                        println!("administrator account `{name}` already exists");
                        return Ok(());
                    }
                    let password = read_new_password(password_stdin)?;
                    let account = AccountConfig {
                        name: name.to_owned(),
                        password_hash: magpie_gateway::password::hash(&password)?,
                        role: Role::Admin,
                        ..Default::default()
                    };
                    let created = update_config(&path, |config| {
                        if let Some(existing) = config.accounts.iter().find(|a| a.name == name) {
                            anyhow::ensure!(
                                existing.role == Role::Admin,
                                "account `{name}` already exists without the admin role"
                            );
                            return Ok(false);
                        }
                        config.accounts.push(account);
                        config.validate_accounts_complete()?;
                        Ok(true)
                    })?;
                    if created {
                        println!("created administrator account `{name}`");
                    } else {
                        println!("administrator account `{name}` already exists");
                    }
                }
                AccountCommand::Add {
                    name,
                    role,
                    group,
                    password_stdin,
                } => {
                    let role = parse_role(&role)?;
                    let password = read_new_password(password_stdin)?;
                    let hash = magpie_gateway::password::hash(&password)?;
                    let created = update_config(&path, |cfg| {
                        let created = !cfg.accounts.iter().any(|account| account.name == name);
                        match cfg.accounts.iter_mut().find(|account| account.name == name) {
                            Some(account) => {
                                account.role = role;
                                if let Some(group) = group.clone() {
                                    account.group = group;
                                }
                                account.password_hash = hash;
                                account.password.clear();
                            }
                            None => cfg.accounts.push(AccountConfig {
                                name: name.clone(),
                                password_hash: hash,
                                password: String::new(),
                                role,
                                group: group.clone().unwrap_or_default(),
                            }),
                        }
                        cfg.validate_accounts_complete()?;
                        Ok(created)
                    })?;
                    println!(
                        "{} password account `{name}` ({}) in {}",
                        if created { "created" } else { "updated" },
                        role.as_str(),
                        path.display()
                    );
                }
                AccountCommand::Passwd {
                    name,
                    password_stdin,
                } => {
                    let password = read_new_password(password_stdin)?;
                    let hash = magpie_gateway::password::hash(&password)?;
                    update_config(&path, |cfg| {
                        let Some(account) =
                            cfg.accounts.iter_mut().find(|account| account.name == name)
                        else {
                            anyhow::bail!("no password account `{name}` in {}", path.display());
                        };
                        account.password_hash = hash;
                        account.password.clear();
                        Ok(())
                    })?;
                    println!("reset the password for `{name}`");
                }
                AccountCommand::List => {
                    let cfg = Config::load_merged(&path)?;
                    if cfg.accounts.is_empty() {
                        println!(
                            "no password accounts; initialize BaiZhi: magpie-external account init-admin"
                        );
                        return Ok(());
                    }
                    for account in &cfg.accounts {
                        println!(
                            "{:<20} {:<6} {}",
                            account.name,
                            account.role.as_str(),
                            account.group
                        );
                    }
                }
                AccountCommand::Rm { name } => {
                    update_config(&path, |cfg| {
                        let before = cfg.accounts.len();
                        cfg.accounts.retain(|account| account.name != name);
                        if cfg.accounts.len() == before {
                            anyhow::bail!("no password account `{name}` in {}", path.display());
                        }
                        cfg.tokens.retain(|token| token.account != name);
                        Ok(())
                    })?;
                    println!(
                        "removed password account `{name}`; sign-ins already open stay until the gateway restarts"
                    );
                }
            }
        }
        #[cfg(feature = "external")]
        Command::Price { command } => {
            let path = provider_path(&cli.config)?;
            match command {
                PriceCommand::Set {
                    model,
                    input,
                    output,
                    cache_read,
                    cache_write,
                } => {
                    if input.is_none()
                        && output.is_none()
                        && cache_read.is_none()
                        && cache_write.is_none()
                    {
                        anyhow::bail!(
                            "give at least one of --input, --output, --cache-read, --cache-write"
                        );
                    }
                    let price = update_config(&path, |cfg| {
                        let price = cfg.pricing.models.entry(model.clone()).or_default();
                        if let Some(value) = input {
                            price.input = value;
                        }
                        if let Some(value) = output {
                            price.output = value;
                        }
                        if let Some(value) = cache_read {
                            price.cache_read = value;
                        }
                        if let Some(value) = cache_write {
                            price.cache_write = value;
                        }
                        cfg.pricing
                            .validate()
                            .map_err(|error| anyhow::anyhow!("{error}"))?;
                        Ok(cfg.pricing.models.get(&model).copied().unwrap_or_default())
                    })?;
                    println!(
                        "price for `{model}`: input {} / output {} / cache read {} / cache write {} USD per million tokens",
                        price.input, price.output, price.cache_read, price.cache_write
                    );
                }
                PriceCommand::Rm { model } => {
                    update_config(&path, |cfg| {
                        if cfg.pricing.models.remove(&model).is_none() {
                            anyhow::bail!("no sell price for `{model}` in {}", path.display());
                        }
                        Ok(())
                    })?;
                    println!(
                        "removed our price for `{model}`; it bills at the upstream list price"
                    );
                }
                PriceCommand::List => {
                    let cfg = Config::load_merged(&path)?;
                    if cfg.pricing.models.is_empty() {
                        println!(
                            "no sell prices set; every model bills at the upstream list price"
                        );
                        return Ok(());
                    }
                    for (key, price) in &cfg.pricing.models {
                        let upstream = key
                            .split_once('/')
                            .and_then(|(provider, model)| {
                                cfg.provider(provider).and_then(|provider| {
                                    magpie_gateway::prices::price_of(&provider.base_url, model)
                                })
                            })
                            .map(|upstream| {
                                format!("upstream {}/{}", upstream.input, upstream.output)
                            })
                            .unwrap_or_else(|| "upstream unpriced".to_owned());
                        println!(
                            "{key}  input {}  output {}  cache r/w {}/{}  ({upstream})",
                            price.input, price.output, price.cache_read, price.cache_write
                        );
                    }
                }
                PriceCommand::Group { command } => match command {
                    PriceGroupCommand::Set { group, multiplier } => {
                        update_config(&path, |cfg| {
                            cfg.pricing
                                .group_multipliers
                                .insert(group.clone(), multiplier);
                            cfg.pricing.validate()?;
                            Ok(())
                        })?;
                        println!("group `{group}` pays {multiplier} of the normal sell price");
                    }
                    PriceGroupCommand::Rm { group } => {
                        update_config(&path, |cfg| {
                            if cfg.pricing.group_multipliers.remove(&group).is_none() {
                                anyhow::bail!(
                                    "no multiplier for group `{group}` in {}",
                                    path.display()
                                );
                            }
                            Ok(())
                        })?;
                        println!("group `{group}` pays the full price again");
                    }
                    PriceGroupCommand::List => {
                        let cfg = Config::load_merged(&path)?;
                        if cfg.pricing.group_multipliers.is_empty() {
                            println!("no group multipliers; every caller pays the full sell price");
                            return Ok(());
                        }
                        for (group, multiplier) in &cfg.pricing.group_multipliers {
                            println!("{group:<20} x{multiplier}");
                        }
                    }
                },
            }
        }
        Command::Token { command } => {
            let path = provider_path(&cli.config)?;
            match command {
                TokenCommand::Add {
                    name,
                    role,
                    #[cfg(feature = "external")]
                    group,
                    secret,
                    secret_stdin,
                } => {
                    let role = parse_role(&role)?;
                    let secret = match read_secret(secret, secret_stdin)? {
                        Some(secret) => secret,
                        None => magpie_gateway::auth::generate_secret()?,
                    };
                    update_config(&path, |cfg| {
                        if cfg.tokens.iter().any(|token| token.name == name) {
                            anyhow::bail!(
                                "token `{name}` already exists; use `magpie-lite token rotate {name}`"
                            );
                        }
                        cfg.tokens.push(TokenConfig {
                            name: name.clone(),
                            token: secret.clone(),
                            role,
                            #[cfg(feature = "external")]
                            group: group.clone().unwrap_or_default(),
                            ..TokenConfig::default()
                        });
                        cfg.validate_tokens_complete()?;
                        Ok(())
                    })?;
                    println!(
                        "created token `{name}` ({})\nsecret: {secret}\nstore it now; it is not shown again",
                        role.as_str()
                    );
                }
                TokenCommand::Rotate {
                    name,
                    secret,
                    secret_stdin,
                } => {
                    let secret = match read_secret(secret, secret_stdin)? {
                        Some(secret) => secret,
                        None => magpie_gateway::auth::generate_secret()?,
                    };
                    update_config(&path, |cfg| {
                        let Some(token) = cfg.tokens.iter_mut().find(|token| token.name == name)
                        else {
                            anyhow::bail!("no token `{name}` in {}", path.display());
                        };
                        token.token = secret.clone();
                        cfg.validate_tokens_complete()?;
                        Ok(())
                    })?;
                    println!(
                        "rotated token `{name}`\nsecret: {secret}\nthe old secret stops working now"
                    );
                }
                TokenCommand::List => {
                    let cfg = Config::load_merged(&path)?;
                    if cfg.tokens.is_empty() {
                        println!(
                            "no named tokens; create one: magpie-lite token add <name> --role user"
                        );
                        return Ok(());
                    }
                    for token in &cfg.tokens {
                        println!(
                            "{:<20} {:<6} {}",
                            token.name,
                            token.role.as_str(),
                            token.group
                        );
                    }
                }
                TokenCommand::Rm { name } => {
                    update_config(&path, |cfg| {
                        let before = cfg.tokens.len();
                        cfg.tokens.retain(|token| token.name != name);
                        if cfg.tokens.len() == before {
                            anyhow::bail!("no token `{name}` in {}", path.display());
                        }
                        Ok(())
                    })?;
                    println!("revoked token `{name}`");
                }
            }
        }
    }
    Ok(())
}
