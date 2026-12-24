//! Provider and gateway configuration, one TOML file.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::auth::{AccountConfig, Role, TokenConfig};
use crate::secrets::SecretsFile;

impl std::str::FromStr for Protocol {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "chat" => Ok(Protocol::Chat),
            "anthropic" => Ok(Protocol::Anthropic),
            "gemini" => Ok(Protocol::Gemini),
            "responses" => Ok(Protocol::Responses),
            _ => Err(format!(
                "unknown protocol `{s}`; expected chat, anthropic, responses or gemini"
            )),
        }
    }
}

/// The wire protocol an upstream speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// OpenAI Chat Completions (most vendors).
    Chat,
    /// Anthropic Messages.
    Anthropic,
    /// OpenAI Responses (the newer endpoint Codex speaks).
    Responses,
    /// Google Gemini generateContent.
    Gemini,
}

impl Protocol {
    /// The spelling used in the config file.
    pub fn as_str(self) -> &'static str {
        match self {
            Protocol::Chat => "chat",
            Protocol::Anthropic => "anthropic",
            Protocol::Responses => "responses",
            Protocol::Gemini => "gemini",
        }
    }
}

/// Optional, user-supplied capability metadata for an upstream provider.
///
/// A missing boolean means that the capability is unknown; it is deliberately
/// not inferred from the wire protocol. This keeps old configuration files
/// honest while still allowing a UI or routing policy to distinguish an
/// explicitly unsupported feature from one that has not been checked yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    /// Protocols the provider is known to accept. An empty list means only
    /// the configured `ProviderConfig::protocol` is known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_protocols: Vec<Protocol>,
    /// Whether the provider can return streamed responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming: Option<bool>,
    /// Whether the provider accepts tool/function definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<bool>,
    /// Whether the provider accepts image or other multimodal input.
    /// An explicit `false` is enforced per attempt: a current user image
    /// is refused before any upstream call, older and tool-returned
    /// images go on as an omission note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
}

impl ProviderCapabilities {
    /// Return the protocols that are safe to display as supported.
    pub fn effective_protocols(&self, current: Protocol) -> Vec<Protocol> {
        if self.supported_protocols.is_empty() {
            vec![current]
        } else {
            self.supported_protocols.clone()
        }
    }

    fn validate(&self, current: Protocol) -> anyhow::Result<()> {
        if !self.supported_protocols.is_empty() && !self.supported_protocols.contains(&current) {
            anyhow::bail!("capabilities.supported_protocols must include the configured protocol");
        }
        for (index, protocol) in self.supported_protocols.iter().enumerate() {
            if self.supported_protocols[..index].contains(protocol) {
                anyhow::bail!("capabilities.supported_protocols cannot contain duplicates");
            }
        }
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.supported_protocols.is_empty()
            && self.streaming.is_none()
            && self.tools.is_none()
            && self.vision.is_none()
    }
}

/// One configured upstream vendor. Providers do not fall back to one
/// another; failover lives on a group's route list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Short id models are routed by: `deepseek/deepseek-chat`.
    pub id: String,
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// Wire protocol.
    pub protocol: Protocol,
    /// Optional provider feature metadata. It does not change request
    /// translation; it describes what the configured upstream is known to
    /// support for management clients and future routing policies.
    #[serde(default, skip_serializing_if = "ProviderCapabilities::is_empty")]
    pub capabilities: ProviderCapabilities,
    /// Base URL: chat/responses bases end in `/v1`, Anthropic bases are the root, Gemini bases end in `/v1beta`.
    pub base_url: String,
    /// Compatibility key for configs written before key pools existed.
    /// It is used only when `api_keys` is empty.
    #[serde(default)]
    pub api_key: String,
    /// API key pool. Requests start at a rotating key and retry another key
    /// when this one is rejected, out of quota, or rate limited.
    #[serde(default)]
    pub api_keys: Vec<String>,
    /// Known model ids, for bare-name routing and the catalog.
    #[serde(default)]
    pub models: Vec<String>,
    /// Embedding model ids served at `/v1/embeddings`: non-chat models,
    /// kept out of agents' chat pickers like the reference's
    /// `provider.Embeddings`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embeddings: Vec<String>,
    /// Rerank model ids served at `/v1/rerank`: non-chat models, kept out
    /// of agents' chat pickers like the reference's `provider.Rerankers`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rerankers: Vec<String>,
    /// OCR model ids served at `/v1/ocr`: non-chat models, kept out
    /// of agents' chat pickers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ocrs: Vec<String>,
    /// Image generation model ids served at `/v1/images/generations`:
    /// non-chat models, kept out of agents' chat pickers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    /// Optional upstream path template appended to `base_url` instead of the
    /// protocol/endpoint default (for example `/{model}/v1/chat/completions`
    /// or `/{model}/v1/{endpoint}`). Supports `{model}` and `{endpoint}`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path_template: String,
    /// Optional custom HTTP header name carrying the provider API key
    /// (for example `X-API-Key` or `Authorization`). Empty uses the
    /// protocol default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub auth_header: String,
    /// Optional prefix prepended to the API key in the auth header (for
    /// example `"Bearer "` or `""` for a raw token). When omitted, defaults
    /// to `"Bearer "` for `Authorization` and `""` for other headers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_prefix: Option<String>,
    /// Optional static extra HTTP headers sent with every upstream request.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_headers: BTreeMap<String, String>,
    /// Optional custom CA certificate for HTTPS upstreams: either a file path
    /// to a PEM bundle or inline PEM text starting with `-----BEGIN`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tls_ca_cert: String,
    /// Skip TLS certificate verification for self-signed enterprise upstreams.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tls_insecure_skip_verify: bool,
    /// Explicit TLS SNI server name (for example when connecting to an IP
    /// endpoint such as `https://100.67.8.211:31666` behind SNI routing).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tls_server_name: String,
    /// Explicit HTTP `Host` header override for upstream requests.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host_header: String,
    /// Known context windows by model id, in tokens, for room-aware group
    /// selection: a member whose model cannot hold the request is not asked it.
    /// A model absent here has no known window.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contexts: BTreeMap<String, u64>,
    /// Max reply tokens by model id, as the user set them: a request
    /// naming more is lowered to it on any route, and an unnamed limit
    /// translated to Anthropic's Messages API is filled with it (the
    /// reference's `userOutput`/`askedOutput`, #1792). A model absent
    /// here has no user-set limit.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, u64>,
    /// Models this provider serves at no cost to its allowance or credits,
    /// as the user declares them. Lite keeps no vendor catalog to read a
    /// `Free` word or a price from, so this stands in for the reference's
    /// `catalog.Model.Free` and $0 `ListPrice`; the `free_first` routing
    /// spends these seats first. A model absent here is not free.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub free_models: Vec<String>,
    /// Override the gateway-wide cooldown applied after this provider marks
    /// a key out of quota or rate limited.
    #[serde(default)]
    pub key_cooldown_ms: Option<u64>,
    /// How requests spread over this provider's key pool. `rotate`, the
    /// default, is the round-robin the pool has always used.
    #[serde(default = "default_provider_routing")]
    pub routing: RoutingPolicy,
    /// Per-key weights for the `weight` policy, parallel to
    /// `api_key_pool()`: the slot at index `i` weighs `weights[i]`. A
    /// missing or zero entry weighs 1.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weights: Vec<u32>,
    /// How much this provider keeps one conversation on the account that
    /// already answered it. `auto` follows the routing policy.
    #[serde(default)]
    pub affinity: Affinity,
    /// How many requests may be out at the vendor at once on each of its
    /// keys — the key, else the provider (`who_of`). One more waits in an
    /// unbounded queue in the order it came, and is sent when one out is
    /// done. 0 (the default) is no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
    /// How many requests each of its keys may send the vendor in any
    /// rolling 60 seconds. One more waits until the oldest request of the
    /// minute is a minute old, in the order they came. 0 is no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rpm: Option<u32>,
    /// How many requests may wait in one key's queue at once; a further
    /// request is turned away at once with a 429. 0 (the default) is no
    /// bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_limit: Option<u32>,
    /// How many seconds a request may wait in the queue or for room in the
    /// minute before it is turned away with a 429. 0 (the default) waits
    /// unboundedly in the queue (and up to 2 minutes for the minute).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_wait_s: Option<u32>,
    /// Per-key overrides for `max_concurrency`, parallel to
    /// `api_key_pool()`: the entry at index `i` caps the key at pool
    /// slot `i`, 0 for no limit on that key. A slot with no entry takes
    /// the provider's `max_concurrency` (the reference's per-key
    /// `AccountConcurrency`, #892).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_limits: Vec<u32>,
    /// Ask a Cline API to serve DeepSeek models from DeepSeek's own API:
    /// a DeepSeek-model Chat request on a Cline host carries
    /// `providerOptions.gateway.only: ["deepseek"]` (the reference's
    /// `PinUpstream`/`clinePin`, `cline_pin.go`). Off unless set.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pin_upstream: bool,
    /// Console icon: a vendored file under `ui/public/icons`
    /// (`deepseek-color.svg`), an `https:` image URL, or a `data:` URL
    /// from the Add sheet's file picker. Empty means the console falls
    /// back to the vendor catalog match, then an initial avatar.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon: String,
    /// Process-local credential/endpoint version; never saved or disclosed.
    #[serde(skip)]
    pub key_generation: u64,
}

/// The largest weight a key may carry; zero is taken as the default 1.
pub const MAX_KEY_WEIGHT: u32 = 1000;

/// The largest per-key concurrency override; 0 is no limit on that key.
pub const MAX_KEY_LIMIT: u32 = 1000;

/// A provider rotates its key pool unless it says otherwise.
pub fn default_provider_routing() -> RoutingPolicy {
    RoutingPolicy::Rotate
}

fn validate_custom_header_name(name: &str, field: &str) -> anyhow::Result<()> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        anyhow::bail!("{field} must contain only ASCII letters, digits, '-' or '_'");
    }
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "host" | "content-length" | "transfer-encoding" | "connection" | "content-type"
    ) {
        anyhow::bail!("{field} cannot override `{name}` (use host_header for Host)");
    }
    Ok(())
}

fn validate_sni_hostname(host: &str) -> anyhow::Result<()> {
    if host.len() > 253
        || host.contains("://")
        || host.contains('/')
        || host.contains(':')
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
        || host.parse::<std::net::IpAddr>().is_ok()
    {
        anyhow::bail!("tls_server_name must be a DNS hostname (no scheme, port, or IP address)");
    }
    if !host
        .split('.')
        .all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
    {
        anyhow::bail!("tls_server_name must be a valid DNS hostname");
    }
    Ok(())
}

fn validate_host_header(host: &str) -> anyhow::Result<()> {
    if host.len() > 255
        || host.contains("://")
        || host.contains('/')
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        anyhow::bail!("host_header must be a hostname or host:port without scheme or path");
    }
    if let Some((h, port)) = host.rsplit_once(':') {
        if !host.starts_with('[') && !h.contains(':') {
            if port.is_empty() || port.parse::<u16>().is_err() {
                anyhow::bail!("host_header port must be a valid TCP port");
            }
            if h.is_empty() {
                anyhow::bail!("host_header cannot have an empty host");
            }
        }
    }
    Ok(())
}

impl ProviderConfig {
    /// Shared validation for console and CLI writes. Errors never quote secrets.
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.id.is_empty()
            || self.id == "group"
            || self
                .id
                .chars()
                .any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        {
            anyhow::bail!(
                "provider id must contain only ASCII letters, digits, '-', or '_'; 'group' is reserved"
            );
        }
        if self.base_url.chars().any(char::is_whitespace) {
            anyhow::bail!("base URL cannot contain whitespace");
        }
        self.capabilities.validate(self.protocol)?;
        let url = Self::parse_base_url(&self.base_url)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            anyhow::bail!(
                "base URL must use HTTP or HTTPS without credentials, query, or fragment"
            );
        }
        if let Some(host) = url.host_str() {
            let stripped = host
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .unwrap_or(host);
            if let Ok(ip) = stripped.parse::<std::net::IpAddr>() {
                let forbidden = match ip.to_canonical() {
                    std::net::IpAddr::V4(v4) => v4.is_unspecified() || v4.is_link_local(),
                    std::net::IpAddr::V6(v6) => {
                        v6.is_unspecified() || (v6.segments()[0] & 0xffc0) == 0xfe80
                    }
                };
                if forbidden {
                    anyhow::bail!(
                        "base URL cannot target link-local or unspecified IP addresses"
                    );
                }
            }
        }
        if !self.path_template.is_empty() {
            if !self.path_template.starts_with('/')
                || self.path_template.contains("://")
                || self.path_template.contains('#')
                || self
                    .path_template
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control())
                || self
                    .path_template
                    .split('?')
                    .next()
                    .unwrap_or("")
                    .split('/')
                    .any(|seg| seg == "..")
            {
                anyhow::bail!(
                    "path_template must start with '/', contain no whitespace, control characters, fragment, or '..' segments"
                );
            }
        }
        if !self.auth_header.is_empty() {
            validate_custom_header_name(&self.auth_header, "auth_header")?;
        }
        if let Some(prefix) = &self.auth_prefix {
            if prefix.len() > 128
                || prefix
                    .bytes()
                    .any(|b| b.is_ascii_control() || b == 0x7f)
            {
                anyhow::bail!("auth_prefix cannot contain control characters or exceed 128 bytes");
            }
        }
        for (name, value) in &self.extra_headers {
            validate_custom_header_name(name, "extra_headers key")?;
            if value.len() > 4096
                || value
                    .bytes()
                    .any(|b| (b.is_ascii_control() && b != b'\t') || b == 0x7f)
            {
                anyhow::bail!(
                    "extra_headers value for `{name}` cannot contain control characters or exceed 4096 bytes"
                );
            }
        }
        if !self.tls_ca_cert.is_empty() {
            let trimmed = self.tls_ca_cert.trim();
            if trimmed.is_empty() || self.tls_ca_cert.contains('\0') {
                anyhow::bail!("tls_ca_cert cannot be blank or contain NUL bytes");
            }
            if trimmed.starts_with("-----BEGIN") {
                if !trimmed.contains("-----END CERTIFICATE-----") {
                    anyhow::bail!("inline tls_ca_cert must contain a PEM certificate block");
                }
            } else if self.tls_ca_cert.contains('\r') || self.tls_ca_cert.contains('\n') {
                anyhow::bail!("tls_ca_cert file path cannot contain newlines");
            }
        }
        if !self.tls_server_name.is_empty() {
            validate_sni_hostname(&self.tls_server_name)?;
        }
        if !self.host_header.is_empty() {
            validate_host_header(&self.host_header)?;
        }
        let keys = if self.api_keys.is_empty() {
            vec![&self.api_key]
        } else {
            self.api_keys.iter().collect()
        };
        if keys
            .iter()
            .any(|key| key.bytes().any(|c| c.is_ascii_control() || c == b' '))
        {
            anyhow::bail!("API keys cannot contain whitespace or control characters");
        }
        if self
            .models
            .iter()
            .any(|m| m.is_empty() || m.chars().any(char::is_whitespace))
        {
            anyhow::bail!("model ids must be non-empty and contain no whitespace");
        }
        for (field, list) in [
            ("embedding models", &self.embeddings),
            ("rerank models", &self.rerankers),
            ("ocr models", &self.ocrs),
            ("image models", &self.images),
        ] {
            if list
                .iter()
                .any(|m| m.is_empty() || m.chars().any(char::is_whitespace))
            {
                anyhow::bail!("{field} need non-empty model ids with no whitespace");
            }
        }
        if self.contexts.iter().any(|(model, window)| {
            model.is_empty() || model.chars().any(char::is_whitespace) || *window == 0
        }) {
            anyhow::bail!(
                "context windows need a non-empty model id with no whitespace and a window above zero"
            );
        }
        if self.outputs.iter().any(|(model, limit)| {
            model.is_empty() || model.chars().any(char::is_whitespace) || *limit == 0
        }) {
            anyhow::bail!(
                "max outputs need a non-empty model id with no whitespace and a limit above zero"
            );
        }
        if self
            .free_models
            .iter()
            .any(|model| model.is_empty() || model.chars().any(char::is_whitespace))
        {
            anyhow::bail!("free models need non-empty model ids with no whitespace");
        }
        if self.weights.iter().any(|weight| *weight > MAX_KEY_WEIGHT) {
            anyhow::bail!("key weights cannot be above {MAX_KEY_WEIGHT}");
        }
        if self.weights.len() > self.api_key_pool().len() {
            anyhow::bail!("there are more key weights than keys in the pool");
        }
        if self.key_limits.iter().any(|limit| *limit > MAX_KEY_LIMIT) {
            anyhow::bail!("per-key concurrency limits cannot be above {MAX_KEY_LIMIT}");
        }
        if self.key_limits.len() > self.api_key_pool().len() {
            anyhow::bail!("there are more per-key concurrency limits than keys in the pool");
        }
        Ok(())
    }
    /// Display name: the given one, or the id.
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }

    /// The effective key pool, in configured order. The legacy singular key
    /// keeps old TOML files working; an explicit pool wins.
    pub fn api_key_pool(&self) -> Vec<String> {
        let configured = if self.api_keys.is_empty() {
            vec![self.api_key.clone()]
        } else {
            self.api_keys.clone()
        };
        let mut keys = Vec::<String>::new();
        for key in configured {
            if !keys.iter().any(|k| k.as_str() == key) {
                keys.push(key.clone());
            }
        }
        if keys.is_empty() {
            keys.push(String::new());
        }
        keys
    }

    /// One weight per effective key slot, in pool order. Absent and zero
    /// entries weigh 1 so an unweighted pool keeps the rotation it had.
    pub fn key_weights(&self) -> Vec<u32> {
        let slots = self.api_key_pool().len();
        (0..slots)
            .map(|slot| self.weights.get(slot).copied().unwrap_or(0))
            .collect()
    }

    /// The context window known for `model`, in tokens; zero when none is
    /// known. A window may be keyed by the upstream model id or a listed alias.
    pub fn window_of(&self, model: &str) -> u64 {
        self.contexts.get(model).copied().unwrap_or(0)
    }

    /// The Max output the user set for `model`, in tokens; zero when they
    /// set none. A limit may be keyed by the upstream model id or a listed
    /// alias.
    pub fn output_of(&self, model: &str) -> u64 {
        self.outputs.get(model).copied().unwrap_or(0)
    }

    /// Whether the user declared `model` free on this provider: its vendor
    /// serves it at no cost to the allowance or credits. Absent means not
    /// free — the reference's `FreeModel` needs a `Free` word or a $0 list
    /// price, and lite's declared list stands in for both.
    pub fn free_model(&self, model: &str) -> bool {
        self.free_models
            .iter()
            .any(|free| free.eq_ignore_ascii_case(model))
    }

    /// Parse `base_url`, allowing `{model}` template placeholders only inside
    /// the URL path segment(s).
    pub fn parse_base_url(base_url: &str) -> anyhow::Result<url::Url> {
        if let Some(scheme_end) = base_url.find("://") {
            let after_scheme = &base_url[scheme_end + 3..];
            let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
            if authority.contains('{') || authority.contains('}') {
                anyhow::bail!("base URL template placeholders are only allowed in the path");
            }
        }
        let substituted = base_url.replace("{model}", "model");
        if substituted.contains('{') || substituted.contains('}') {
            anyhow::bail!("base URL only supports the {{model}} template placeholder");
        }
        url::Url::parse(&substituted)
            .map_err(|_| anyhow::anyhow!("base URL must be an absolute HTTP or HTTPS URL"))
    }

    /// Whether two providers share the same upstream endpoint and credential
    /// configuration (used to preserve key cooldowns across metadata edits).
    pub fn same_endpoint_and_keys(&self, other: &Self) -> bool {
        self.protocol == other.protocol
            && self.base_url == other.base_url
            && self.path_template == other.path_template
            && self.auth_header == other.auth_header
            && self.auth_prefix == other.auth_prefix
            && self.extra_headers == other.extra_headers
            && self.tls_ca_cert == other.tls_ca_cert
            && self.tls_insecure_skip_verify == other.tls_insecure_skip_verify
            && self.tls_server_name == other.tls_server_name
            && self.host_header == other.host_header
            && self.api_key_pool() == other.api_key_pool()
    }

    /// Whether any of the provider's listed models — chat, embedding, rerank,
    /// ocr or image — is `model`: a route is spelled as written when it names
    /// one, so a fixed-effort suffix is not mistaken for part of the id
    /// (`member_effort`).
    pub fn serves(&self, model: &str) -> bool {
        self.models.iter().any(|m| m == model)
            || self.embeddings.iter().any(|m| m == model)
            || self.rerankers.iter().any(|m| m == model)
            || self.ocrs.iter().any(|m| m == model)
            || self.images.iter().any(|m| m == model)
    }

    /// The models this provider lists for one retrieval API, `None` for
    /// an API it never serves.
    pub fn retrieval_models(&self, kind: crate::serves::Serves) -> Option<&[String]> {
        match kind {
            crate::serves::Serves::Embedding => Some(&self.embeddings),
            crate::serves::Serves::Rerank => Some(&self.rerankers),
            crate::serves::Serves::Ocr => Some(&self.ocrs),
            crate::serves::Serves::Image => Some(&self.images),
            _ => None,
        }
    }

    /// Whether this provider lists `model` for the retrieval API `kind`.
    pub fn lists_retrieval(&self, model: &str, kind: crate::serves::Serves) -> bool {
        self.retrieval_models(kind)
            .is_some_and(|listed| listed.iter().any(|m| m == model))
    }

    /// How many requests may be out at once on one of its keys, 0 for no
    /// limit (`max_concurrency`, the reference's `LaneLimit`).
    pub fn lane_limit(&self) -> u32 {
        self.max_concurrency.unwrap_or(0)
    }

    /// How many requests may be out at once on `key`: its own entry in
    /// `key_limits` when the key holds a pool slot with one, else the
    /// provider's `max_concurrency` (the reference's `LaneLimit`, #892).
    /// An entry of 0 lifts the provider's limit off that key.
    pub fn lane_limit_for_key(&self, key: &str) -> u32 {
        let pool = self.api_key_pool();
        if let Some(slot) = pool.iter().position(|k| k == key)
            && let Some(limit) = self.key_limits.get(slot)
        {
            return *limit;
        }
        self.lane_limit()
    }

    /// The effective per-slot concurrency limit, in pool order: each
    /// slot's own `key_limits` entry, else the provider's
    /// `max_concurrency`.
    pub fn key_lane_limits(&self) -> Vec<u32> {
        let pool = self.api_key_pool();
        (0..pool.len())
            .map(|slot| {
                self.key_limits
                    .get(slot)
                    .copied()
                    .unwrap_or_else(|| self.lane_limit())
            })
            .collect()
    }

    /// How many requests one of its keys may send in a rolling minute, 0
    /// for no limit (`max_rpm`, the reference's `RPMLimit`).
    pub fn rpm_limit(&self) -> u32 {
        self.max_rpm.unwrap_or(0)
    }

    /// How many requests may wait in one key's queue, 0 for no bound
    /// (`queue_limit`).
    pub fn queue_bound(&self) -> u32 {
        self.queue_limit.unwrap_or(0)
    }

    /// How long a request may wait in the queue, in seconds, 0 for as long
    /// as it takes (`queue_wait`).
    pub fn queue_wait(&self) -> Duration {
        Duration::from_secs(self.queue_wait_s.unwrap_or(0) as u64)
    }
}

/// Round-robin and cooldown selection for one gateway process.
///
/// The cursor is provider-local and never persisted. Rotation spreads normal
/// load across a pool; a quota/rate-limit rejection makes the next key serve
/// that request and cools the rejected key for later requests.
#[derive(Debug, Default)]
struct KeyRotationState {
    generation: u64,
    cursor: usize,
    cooldowns: BTreeMap<usize, Instant>,
    /// Smooth weighted round robin: each key slot's current weight, and the
    /// total the last pick charged. Kept between requests so the ratio holds
    /// over every few requests rather than only on average.
    current: BTreeMap<usize, i64>,
    /// What each key slot answered lately, for the `usage` policy.
    served: BTreeMap<usize, TokenUse>,
}

/// Tokens a key served, decaying so a key that has rested catches up.
#[derive(Debug, Clone, Copy)]
struct TokenUse {
    tokens: f64,
    at: Instant,
}

/// How fast served tokens stop counting against a key: half of them after an
/// hour, as the reference `usageHalfLife` does.
const USAGE_HALF_LIFE: Duration = Duration::from_secs(60 * 60);

impl TokenUse {
    /// The tokens still counted against the key now.
    fn now(&self, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens * 2f64.powf(-elapsed / USAGE_HALF_LIFE.as_secs_f64())
    }
}

#[derive(Debug)]
struct GroupRoutingState {
    policy: RoutingPolicy,
    routes: Vec<String>,
    weights: Vec<u32>,
    cursor: usize,
    attempts: Vec<u64>,
    current: Vec<i64>,
}

/// One active key cooldown. It names only the key's stable slot and when the
/// slot becomes available again — never the configured key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct KeyCooldownSnapshot {
    /// Unix time in milliseconds when the cooldown ends.
    pub until_unix_ms: u64,
    /// Milliseconds left when the snapshot was taken.
    pub remaining_ms: u64,
}

/// Active cooldowns by provider id and zero-based key slot.
pub type KeyCooldownSnapshotMap = BTreeMap<String, BTreeMap<String, KeyCooldownSnapshot>>;

/// Thread-safe key pool scheduler used by the gateway state.
#[derive(Debug, Default)]
pub struct KeyRotator {
    states: Mutex<BTreeMap<String, KeyRotationState>>,
    group_states: Mutex<BTreeMap<String, GroupRoutingState>>,
}

impl KeyRotator {
    /// Return `(configured slot, key)` pairs, starting at the next key that is
    /// not cooling. If every key is cooling, all are returned as a best effort
    /// rather than leaving the provider with no route.
    pub fn rotate(
        &self,
        provider_id: &str,
        generation: u64,
        keys: &[String],
    ) -> Vec<(usize, String)> {
        self.rotate_routed(provider_id, generation, RoutingPolicy::Rotate, keys, &[])
    }

    /// Return `(configured slot, key)` pairs in the order the provider's
    /// routing policy picks, so the first pair is tried first and the rest are
    /// its failover. `weights` is parallel to `keys`; a missing or zero entry
    /// weighs 1. A cooling key is left out while another key is healthy, and
    /// kept as a last resort when every key is cooling.
    ///
    /// Slots always stay the configured ones: a policy only decides the order,
    /// so a request can still re-ask the exact key that answered it.
    pub fn rotate_routed(
        &self,
        provider_id: &str,
        generation: u64,
        routing: RoutingPolicy,
        keys: &[String],
        weights: &[u32],
    ) -> Vec<(usize, String)> {
        if keys.is_empty() {
            return Vec::new();
        }
        let now = Instant::now();
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = states.entry(provider_id.to_owned()).or_default();
        // A request pinned before an edit must never reset a newer schedule.
        if generation < state.generation {
            return keys.iter().cloned().enumerate().collect();
        }
        if generation > state.generation {
            *state = KeyRotationState {
                generation,
                ..Default::default()
            };
        }
        state.cooldowns.retain(|_, until| *until > now);
        // A pool that shrank inside one generation must not keep the weights
        // and usage counts of the slots it no longer has.
        state.current.retain(|slot, _| *slot < keys.len());
        state.served.retain(|slot, _| *slot < keys.len());

        let ordered = match routing {
            // Every key of one provider serves the same model, so a free
            // model is free on all of them or none: free-first has no
            // distinction to make inside a pool and stays in order.
            RoutingPolicy::Order | RoutingPolicy::FreeFirst => (0..keys.len()).collect::<Vec<_>>(),
            // Manual picks a whole group member, never a key: a provider
            // read as manual still tries its keys in order.
            RoutingPolicy::Manual => (0..keys.len()).collect::<Vec<_>>(),
            RoutingPolicy::Rotate => {
                let start = state.cursor % keys.len();
                state.cursor = (start + 1) % keys.len();
                (0..keys.len())
                    .map(|offset| (start + offset) % keys.len())
                    .collect()
            }
            RoutingPolicy::Usage => {
                // Least used first, by the tokens still counted against each
                // key after an hour's half-life; ties keep their slot order.
                let served = |slot: &usize| {
                    state
                        .served
                        .get(slot)
                        .map(|use_| use_.now(now))
                        .unwrap_or(0.0)
                };
                let mut slots = (0..keys.len()).collect::<Vec<_>>();
                slots.sort_by(|a, b| {
                    served(a)
                        .partial_cmp(&served(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(a.cmp(b))
                });
                slots
            }
            RoutingPolicy::Weighted => {
                // Smooth weighted round robin: every key that isn't cooling
                // gains its weight, and the heaviest takes the request and is
                // charged the total, which holds the ratio over every few
                // requests. A cooling key neither gains nor is charged, so it
                // takes up its share where it left off once it is back.
                let mut best: Option<usize> = None;
                let mut total: i64 = 0;
                for slot in 0..keys.len() {
                    if state.cooldowns.contains_key(&slot) {
                        continue;
                    }
                    let weight = i64::from(weights.get(slot).copied().unwrap_or(0).max(1));
                    *state.current.entry(slot).or_insert(0) += weight;
                    total += weight;
                    let current = *state.current.get(&slot).unwrap_or(&0);
                    if best.is_none_or(|best| current > *state.current.get(&best).unwrap_or(&0)) {
                        best = Some(slot);
                    }
                }
                match best {
                    Some(best) => {
                        *state.current.entry(best).or_insert(0) -= total;
                        let mut slots = Vec::with_capacity(keys.len());
                        slots.push(best);
                        slots.extend((0..keys.len()).filter(|slot| *slot != best));
                        slots
                    }
                    // Every key is cooling: leave them in their order, as the
                    // reference's weighted round does.
                    None => (0..keys.len()).collect(),
                }
            }
        };

        let available = ordered
            .iter()
            .copied()
            .filter(|slot| !state.cooldowns.contains_key(slot))
            .collect::<Vec<_>>();
        let ordered = if available.is_empty() {
            ordered
        } else {
            available
        };
        ordered
            .into_iter()
            .map(|slot| (slot, keys[slot].clone()))
            .collect()
    }

    /// Count what a key just answered against it for the `usage` policy, and
    /// wake it: a key that answers is not resting any more. `tokens` of zero
    /// still counts as one request served.
    pub fn record_served(&self, provider_id: &str, generation: u64, key_slot: usize, tokens: u64) {
        let now = Instant::now();
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = states.entry(provider_id.to_owned()).or_default();
        if generation < state.generation {
            return;
        }
        if generation > state.generation {
            *state = KeyRotationState {
                generation,
                ..Default::default()
            };
        }
        let served = state.served.get(&key_slot).copied().unwrap_or(TokenUse {
            tokens: 0.0,
            at: now,
        });
        state.served.insert(
            key_slot,
            TokenUse {
                tokens: served.now(now) + tokens.max(1) as f64,
                at: now,
            },
        );
        state.cooldowns.remove(&key_slot);
    }

    /// Return a group route order and reset its process-local schedule when its
    /// policy or configured routes change.
    pub fn group_order(
        &self,
        group_id: &str,
        policy: RoutingPolicy,
        routes: &[String],
        weights: &[u32],
        pick: &str,
        free: &[bool],
    ) -> Vec<(usize, String)> {
        if routes.is_empty() {
            return Vec::new();
        }
        if policy == RoutingPolicy::FreeFirst {
            // The reference's `FreeFirst`: declared-free routes go first,
            // then the rest, each tier in listed order. It weighs one tier
            // only, so it takes no scheduling state, and a pool with
            // nothing declared free comes back in listed order.
            return (0..routes.len())
                .filter(|index| free.get(*index).copied().unwrap_or(false))
                .chain(
                    (0..routes.len()).filter(|index| !free.get(*index).copied().unwrap_or(false)),
                )
                .map(|index| (index, routes[index].clone()))
                .collect();
        }
        if policy == RoutingPolicy::Manual {
            // A manual group sends every request to its picked member
            // alone; the others wait. A pick naming nothing in the group
            // is its first route, as `validate` keeps it (the reference's
            // `routes` for a manual group, through `Picked`).
            let index = routes.iter().position(|route| route == pick).unwrap_or(0);
            return vec![(index, routes[index].clone())];
        }
        let mut states = self
            .group_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = states
            .entry(group_id.to_owned())
            .or_insert_with(|| GroupRoutingState {
                policy,
                routes: routes.to_vec(),
                weights: weights.to_vec(),
                cursor: 0,
                attempts: vec![0; routes.len()],
                current: vec![0; routes.len()],
            });
        if state.policy != policy || state.routes != routes || state.weights != weights {
            *state = GroupRoutingState {
                policy,
                routes: routes.to_vec(),
                weights: weights.to_vec(),
                cursor: 0,
                attempts: vec![0; routes.len()],
                current: vec![0; routes.len()],
            };
        }

        let indices = match state.policy {
            // Free-first returned above without touching scheduling state.
            RoutingPolicy::Order => (0..routes.len()).collect::<Vec<_>>(),
            RoutingPolicy::FreeFirst => unreachable!("free-first groups return before scheduling"),
            RoutingPolicy::Rotate => {
                let start = state.cursor % routes.len();
                state.cursor = (start + 1) % routes.len();
                (0..routes.len())
                    .map(|offset| (start + offset) % routes.len())
                    .collect()
            }
            RoutingPolicy::Weighted => {
                let mut total = 0i64;
                let mut best: Option<usize> = None;
                for index in 0..routes.len() {
                    let weight = i64::from(weights.get(index).copied().unwrap_or(1));
                    if weight == 0 {
                        continue;
                    }
                    state.current[index] += weight;
                    total += weight;
                    if best.is_none_or(|best| state.current[index] > state.current[best]) {
                        best = Some(index);
                    }
                }
                let Some(best) = best else {
                    return routes.iter().cloned().enumerate().collect::<Vec<_>>();
                };
                state.current[best] -= total;
                let mut indices = Vec::with_capacity(routes.len());
                indices.push(best);
                indices.extend((0..routes.len()).filter(|index| *index != best));
                indices
            }
            RoutingPolicy::Usage => {
                let mut indices = (0..routes.len()).collect::<Vec<_>>();
                indices.sort_by_key(|&index| (state.attempts[index], index));
                indices
            }
            // Handled before any scheduling state: a manual group sends to
            // its pick alone, so this never runs.
            RoutingPolicy::Manual => unreachable!("manual groups return before scheduling"),
        };
        indices
            .into_iter()
            .map(|index| (index, routes[index].clone()))
            .collect()
    }

    /// Record one request attempt against a group route. Counts are process-local
    /// and intentionally reset when the group route configuration changes.
    pub fn record_group_attempt(
        &self,
        group_id: &str,
        policy: RoutingPolicy,
        routes: &[String],
        weights: &[u32],
        route_index: usize,
    ) {
        if route_index >= routes.len() {
            return;
        }
        let mut states = self
            .group_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = states
            .entry(group_id.to_owned())
            .or_insert_with(|| GroupRoutingState {
                policy,
                routes: routes.to_vec(),
                weights: weights.to_vec(),
                cursor: 0,
                attempts: vec![0; routes.len()],
                current: vec![0; routes.len()],
            });
        if state.policy != policy || state.routes != routes || state.weights != weights {
            *state = GroupRoutingState {
                policy,
                routes: routes.to_vec(),
                weights: weights.to_vec(),
                cursor: 0,
                attempts: vec![0; routes.len()],
                current: vec![0; routes.len()],
            };
        }
        if let Some(attempts) = state.attempts.get_mut(route_index) {
            *attempts = attempts.saturating_add(1);
        }
    }

    /// Copy the currently active cooldowns, dropping expired entries.
    pub fn cooldown_snapshot(&self, config: &Config) -> KeyCooldownSnapshotMap {
        let now = Instant::now();
        let wall_now = SystemTime::now();
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let mut out = KeyCooldownSnapshotMap::new();
        states.retain(|provider_id, _| config.provider(provider_id).is_some());
        for (provider_id, state) in states.iter_mut() {
            if config
                .provider(provider_id)
                .is_none_or(|p| p.key_generation != state.generation)
            {
                continue;
            }
            state.cooldowns.retain(|_, until| *until > now);
            for (slot, until) in &state.cooldowns {
                let remaining = until.duration_since(now);
                let Some(unix) = wall_now
                    .checked_add(remaining)
                    .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                else {
                    continue;
                };
                let slots = out.entry(provider_id.clone()).or_default();
                slots.insert(
                    slot.to_string(),
                    KeyCooldownSnapshot {
                        until_unix_ms: unix.as_millis().min(u64::MAX as u128) as u64,
                        remaining_ms: remaining.as_millis().min(u64::MAX as u128) as u64,
                    },
                );
            }
        }
        out
    }

    /// Avoid a quota-limited or rate-limited key when another key is healthy.
    pub fn cool_down(
        &self,
        provider_id: &str,
        generation: u64,
        key_slot: usize,
        cooldown: Duration,
    ) {
        if cooldown.is_zero() {
            return;
        }
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = states.entry(provider_id.to_owned()).or_default();
        if generation < state.generation {
            return;
        }
        if generation > state.generation {
            *state = KeyRotationState {
                generation,
                ..Default::default()
            };
        }
        if let Some(until) = Instant::now().checked_add(cooldown) {
            state.cooldowns.insert(key_slot, until);
        }
    }

    /// Whether a provider's key slot is resting right now: quota- or
    /// rate-limited, and not yet woken by an answer or by time.
    pub fn cooling(&self, provider_id: &str, generation: u64, key_slot: usize) -> bool {
        let now = Instant::now();
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = states.entry(provider_id.to_owned()).or_default();
        if generation < state.generation {
            return false;
        }
        if generation > state.generation {
            *state = KeyRotationState {
                generation,
                ..Default::default()
            };
        }
        state.cooldowns.retain(|_, until| *until > now);
        state.cooldowns.contains_key(&key_slot)
    }
}

/// How a routing group chooses its next route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RoutingPolicy {
    /// Try routes in their configured order for every request.
    #[default]
    Order,
    /// Start each request at the next route, then fall back through the rest.
    Rotate,
    /// Prefer routes with fewer attempts in this gateway process.
    Usage,
    /// Spend routes whose model the user declared free before the ones that
    /// cost allowance or credits, each tier in listed order (the
    /// reference's `FreeFirst`). A pool with no declared free model behaves
    /// as `order`.
    #[serde(rename = "free_first")]
    FreeFirst,
    /// Spread a provider's requests over its keys by each key's weight,
    /// smoothly, as NGINX's smooth weighted round robin does: keys weighing
    /// 3 and 1 take three requests to one, holding the ratio over every few
    /// requests rather than only on average. A routing group has no weights,
    /// so it takes this for `order`.
    #[serde(rename = "weight")]
    Weighted,
    /// Send every request to the group's picked member; the others, and the
    /// rules, wait until another member is picked (the reference's `Manual`).
    Manual,
}

impl RoutingPolicy {
    /// The canonical spelling used by config files, APIs, and the CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Order => "order",
            Self::Rotate => "rotate",
            Self::Usage => "usage",
            Self::FreeFirst => "free_first",
            Self::Weighted => "weight",
            Self::Manual => "manual",
        }
    }
}

impl std::str::FromStr for RoutingPolicy {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "order" => Ok(Self::Order),
            "rotate" | "round_robin" => Ok(Self::Rotate),
            "usage" | "least_used" => Ok(Self::Usage),
            "free_first" | "free" | "free-first" => Ok(Self::FreeFirst),
            "weight" | "weighted" => Ok(Self::Weighted),
            "manual" => Ok(Self::Manual),
            _ => Err(format!(
                "unknown routing policy `{value}`; expected order, rotate, usage, free_first, weight or manual"
            )),
        }
    }
}

/// How strongly a route keeps one conversation on the account that already
/// answered it, so a vendor's prompt cache keeps hitting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Affinity {
    /// Follow the routing policy: `rotate` spreads load, everything else
    /// sticks by conversation.
    #[default]
    Auto,
    /// Keep every turn of a conversation on its first answering account.
    Session,
    /// Re-pick each turn, but only among accounts that already answered this
    /// conversation before.
    Turn,
    /// Ignore conversation history and pick fresh every request.
    Off,
}

impl Affinity {
    /// The canonical spelling used by config files, APIs, and the CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Session => "session",
            Self::Turn => "turn",
            Self::Off => "off",
        }
    }
}

impl std::str::FromStr for Affinity {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "" | "auto" => Ok(Self::Auto),
            "session" => Ok(Self::Session),
            "turn" => Ok(Self::Turn),
            "off" => Ok(Self::Off),
            _ => Err(format!(
                "unknown affinity `{}`; expected auto, session, turn or off",
                value
            )),
        }
    }
}

/// A named route chain agents can pick as one model id: `group/daily-coding`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupConfig {
    /// Short id used after the reserved `group/` prefix.
    pub id: String,
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// Ordered model routes. The first available one serves the request;
    /// the rest are fallbacks tried before any reply bytes are streamed.
    pub routes: Vec<String>,
    /// Per-route weights for the `weight` policy, parallel to `routes`.
    /// A missing entry weighs 1. An explicit zero disables the route for
    /// weighted selection while leaving it as a fallback candidate.
    #[serde(default)]
    pub weights: Vec<u32>,
    /// Rules sending the requests they match to one route first, in order:
    /// the first that matches decides as a user's turn begins, and the
    /// request's rest within that turn stays with it (the reference's
    /// `Rule`). A `pause` rule instead leaves the route it names out of the
    /// group while it holds.
    #[serde(default)]
    pub rules: Vec<crate::rules::Rule>,
    /// The model asked which of the rules' intents a turn's message is
    /// (`provider/model`); a rule with an intent needs it, and it cannot
    /// be the group itself. Cleared when no rule waits on an intent.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub classifier: String,
    /// How the turn's reasoning is picked: `""` leaves what the agent asked
    /// for, `auto` has the group's classifier judge how hard the turn is
    /// as it begins (the reference's `Group.Effort`), and the turn's
    /// requests ask their model for it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effort: String,
    /// Reasoning levels the group offers its members: every ask for one —
    /// the agent's, a fixed effort, a rule's, or the turn's pick — is sent
    /// at the nearest offered, except off, which stays off (the
    /// reference's `Group.Levels`). Empty offers everything.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<String>,
    /// The member a `manual` group sends every request to
    /// (`provider/model`); the others, and the rules, wait until another
    /// member is picked (the reference's `Group.Pick`). Kept while the
    /// group is routed otherwise, and defaults to its first route.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pick: String,
    /// Set on a group magpie found — one model served by several
    /// providers — never on one the user wrote (the reference's
    /// `Group.Auto`). Found groups are derived, not saved; writing one
    /// with this id makes it the user's own.
    #[serde(default, skip_serializing_if = "is_found")]
    pub auto: bool,
    /// Process-local route selection policy.
    #[serde(default)]
    pub routing: RoutingPolicy,
    /// Per-attempt first-content budget for non-final streaming group routes.
    /// Zero disables this group limit; gateway-wide stream limits still apply.
    #[serde(default)]
    pub first_token_timeout_ms: u64,
    /// How much this group keeps one conversation on the account that already
    /// answered it. `auto` follows the routing policy.
    #[serde(default)]
    pub affinity: Affinity,
    /// Seconds a request to the group may be kept while all its members
    /// are busy, asking them again as slots free instead of ending the
    /// turn on the first round's refusals (the reference's `Patience`,
    /// #1418): none takes 60, a negative takes none, above 240 takes 240.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patience_s: Option<i64>,
}

/// A group's patience when none is set, in seconds (the reference's
/// `PatienceDefault`); the most one may set (`PatienceLongest`).
pub const DEFAULT_GROUP_PATIENCE_S: i64 = 60;
pub const MAX_GROUP_PATIENCE_S: i64 = 240;

impl GroupConfig {
    /// How long a request to the group may be kept while all its members
    /// are busy (the reference's `Waits`): none set takes 60s, a
    /// negative takes none, above 240s takes 240s.
    pub fn patience(&self) -> std::time::Duration {
        match self.patience_s {
            None => std::time::Duration::from_secs(DEFAULT_GROUP_PATIENCE_S as u64),
            Some(n) if n < 0 => std::time::Duration::ZERO,
            Some(n) => std::time::Duration::from_secs(n.min(MAX_GROUP_PATIENCE_S) as u64),
        }
    }

    /// The member the user named: its route, or a bare model id one
    /// member has (the reference's `pickMember`, #317).
    pub fn pick_member(&self, want: &str) -> anyhow::Result<String> {
        let want = want.trim();
        if let Some(member) = self
            .routes
            .iter()
            .find(|route| route.eq_ignore_ascii_case(want))
        {
            return Ok(member.clone());
        }
        let hits: Vec<&String> = self
            .routes
            .iter()
            .filter(|route| {
                route
                    .split_once('/')
                    .map(|(_, model)| model.eq_ignore_ascii_case(want))
                    .unwrap_or(false)
            })
            .collect();
        match hits.as_slice() {
            [one] => Ok((*one).clone()),
            [] => anyhow::bail!(
                "{want} is not in the group (its routes: {})",
                self.routes.join(", ")
            ),
            _ => anyhow::bail!(
                "{want} is {} of the group's routes; name one: {}",
                hits.len(),
                hits.iter()
                    .map(|hit| hit.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// The same rules the CLI and console API enforce.
    /// The group's rules are normalized in place (`cleanRules`): times and
    /// days put the one way, folders checked, unknown members refused.
    pub fn validate(&mut self) -> anyhow::Result<()> {
        // Found-ness is derived, never written: a group saved with a
        // found id is the user's own from then on.
        self.auto = false;
        if self.id.is_empty()
            || self
                .id
                .chars()
                .any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        {
            anyhow::bail!("group id must contain only ASCII letters, digits, `-`, or `_`");
        }
        if self.routes.is_empty() {
            anyhow::bail!("a group needs at least one route");
        }
        if self.routes.iter().any(|route| route.starts_with("group/")) {
            anyhow::bail!("group routes must name providers directly, not other groups");
        }
        if self.weights.iter().any(|weight| *weight > MAX_KEY_WEIGHT) {
            anyhow::bail!("route weights cannot be above {MAX_KEY_WEIGHT}");
        }
        if self.weights.len() > self.routes.len() {
            anyhow::bail!("there are more route weights than routes in the group");
        }
        for route in &self.routes {
            let Some((provider, model)) = route.split_once('/') else {
                anyhow::bail!("group routes must use provider/model");
            };
            if provider.is_empty() || model.is_empty() || route.chars().any(char::is_whitespace) {
                anyhow::bail!("group routes must use non-empty provider/model without whitespace");
            }
        }
        // A pick names its member, or a bare model id one member has; a
        // pick naming nothing is no pick, and a manual group without one
        // sends to its first route (the reference's `pickMember`/`Picked`,
        // lenient here as stored groups are read, #317).
        self.pick = self.pick.trim().to_owned();
        if !self.pick.is_empty() {
            self.pick = self.pick_member(&self.pick.clone()).unwrap_or_default();
        }
        if self.routing == RoutingPolicy::Manual && self.pick.is_empty() {
            self.pick = self.routes[0].clone();
        }
        for (index, rule) in self.rules.iter_mut().enumerate() {
            rule.clean(&self.routes, index + 1)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        self.effort = self.effort.trim().to_ascii_lowercase();
        if !self.effort.is_empty() && self.effort != "auto" {
            anyhow::bail!("effort is \"auto\" or blank, not {:?}", self.effort);
        }
        // The levels the group offers, cased down and de-duplicated: every
        // reasoning ask for its members is sent at the nearest of these.
        let mut levels = Vec::with_capacity(self.levels.len());
        for level in &self.levels {
            let level = level.trim().to_ascii_lowercase();
            if level.is_empty() {
                continue;
            }
            if !crate::rules::EFFORTS.contains(&level.as_str()) {
                anyhow::bail!(
                    "levels offer one of {}, not {:?}",
                    crate::rules::EFFORTS.join(", "),
                    level
                );
            }
            if !levels.contains(&level) {
                levels.push(level);
            }
        }
        self.levels = levels;
        self.classifier = self.classifier.trim().to_owned();
        let intents = self.rules.iter().any(|r| !r.intent.is_empty());
        if self.classifier == format!("group/{}", self.id) {
            anyhow::bail!(
                "group/{} can't be its own classifier: asking it would ask it again",
                self.id
            );
        }
        if intents && self.classifier.is_empty() {
            anyhow::bail!(
                "a rule with an intent needs the group's classifier: the model that tells which intent a message is"
            );
        }
        if self.effort == "auto" && self.classifier.is_empty() {
            anyhow::bail!(
                "effort auto needs the group's classifier: the model that tells how hard a turn is"
            );
        }
        if !intents && self.effort != "auto" {
            self.classifier.clear(); // nothing to ask it
        }
        Ok(())
    }

    /// The classifier names a model lite can ask through itself
    /// (`provider/model`); a group would ask forever, and an unknown
    /// provider answers nothing. The reference also allows decision groups
    /// and decision providers there; lite has neither.
    pub fn check_classifier(&self, config: &Config) -> anyhow::Result<()> {
        if self.classifier.is_empty() {
            return Ok(());
        }
        if self.classifier.starts_with("group/") {
            anyhow::bail!(
                "lite asks a model to classify, not a group: {}",
                self.classifier
            );
        }
        let Some((provider, model)) = self.classifier.split_once('/') else {
            anyhow::bail!(
                "the classifier must be provider/model, not {:?}",
                self.classifier
            );
        };
        if provider.is_empty() || model.is_empty() {
            anyhow::bail!(
                "the classifier must be provider/model, not {:?}",
                self.classifier
            );
        }
        if config.provider(provider).is_none() {
            anyhow::bail!(
                "magpie knows no model {:?} to classify with",
                self.classifier
            );
        }
        Ok(())
    }

    /// Display name: the given one, or the id.
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }

    /// One weight per route, in configured order. A missing entry weighs 1;
    /// explicit zeroes are preserved so a route can be fallback-only.
    pub fn route_weights(&self) -> Vec<u32> {
        (0..self.routes.len())
            .map(|slot| self.weights.get(slot).copied().unwrap_or(1))
            .collect()
    }
}

/// The Image recognition model names a model lite asks through itself
/// (`provider/model`); `off` and unset describe nothing. A group would
/// ask forever, and an unknown provider answers nothing. A missing or
/// text-only provider is refused here — but one removed later only
/// stops describing (the request names it as missing).
pub fn check_vision(vision: Option<&str>, config: &Config) -> anyhow::Result<()> {
    let Some(want) = vision else {
        return Ok(());
    };
    if want.is_empty() || want == "off" {
        return Ok(());
    }
    if want.starts_with("group/") {
        anyhow::bail!("lite asks a model to describe images, not a group: {want}");
    }
    let Some((provider, model)) = want.split_once('/') else {
        anyhow::bail!("image recognition must be provider/model or off, not {want:?}");
    };
    if provider.is_empty() || model.is_empty() {
        anyhow::bail!("image recognition must be provider/model or off, not {want:?}");
    }
    let Some(found) = config.provider(provider) else {
        anyhow::bail!("magpie knows no model {want:?} to describe images with");
    };
    if found.capabilities.vision == Some(false) {
        anyhow::bail!("{want:?} cannot describe images: its provider takes text only");
    }
    Ok(())
}

/// One provider as the console may show it: routing metadata only, never an
/// upstream API key or the gateway token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfigSnapshot {
    /// Short id models route by.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Upstream wire protocol.
    pub protocol: Protocol,
    /// Capability metadata; null feature values mean unknown.
    pub capabilities: ProviderCapabilitiesSnapshot,
    /// Upstream base URL.
    pub base_url: String,
    /// Models explicitly listed for bare-name routing and `/v1/models`.
    pub models: Vec<String>,
    /// Embedding model ids served at `/v1/embeddings`, kept out of agents'
    /// chat pickers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embeddings: Vec<String>,
    /// Rerank model ids served at `/v1/rerank`, kept out of agents' chat
    /// pickers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rerankers: Vec<String>,
    /// OCR model ids served at `/v1/ocr`, kept out of agents' chat pickers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ocrs: Vec<String>,
    /// Image generation model ids served at `/v1/images/generations`, kept out
    /// of agents' chat pickers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    /// Optional upstream path template (`/{model}/v1/chat/completions`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path_template: String,
    /// Optional custom auth header carrying the API key.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub auth_header: String,
    /// Optional auth header value prefix (`"Bearer "` or `""`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_prefix: Option<String>,
    /// Optional static extra HTTP headers sent with every upstream request.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_headers: BTreeMap<String, String>,
    /// Optional custom CA certificate path or PEM text.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tls_ca_cert: String,
    /// Whether TLS certificate verification is skipped for this provider.
    #[serde(default, skip_serializing_if = "is_false")]
    pub tls_insecure_skip_verify: bool,
    /// Optional explicit TLS SNI server name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tls_server_name: String,
    /// Optional explicit HTTP `Host` header override.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host_header: String,
    /// Known context windows by model id, in tokens. A model absent here has
    /// no known window.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contexts: BTreeMap<String, u64>,
    /// Max reply tokens by model id, as the user set them. A model absent
    /// here has no user-set limit.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, u64>,
    /// Models the user declared free on this provider, for the `free_first`
    /// routing. A model absent here is not free.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub free_models: Vec<String>,
    /// Number of effective key slots, not the keys themselves.
    pub key_count: usize,
    /// Number of configured credentials (zero means no upstream authentication).
    pub credential_count: usize,
    /// Explicit override; null means inherit the gateway default.
    pub key_cooldown_override_ms: Option<u64>,
    /// Effective cooldown after quota or rate-limit rejection.
    pub key_cooldown_ms: u64,
    /// How requests spread over this provider's key pool.
    pub routing: RoutingPolicy,
    /// Per-key weights, parallel to the key pool, for the `weight` policy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weights: Vec<u32>,
    /// How much this provider keeps one conversation on the same account.
    pub affinity: Affinity,
    /// Requests allowed out at once per key; null for no limit.
    pub max_concurrency: Option<u32>,
    /// Effective per-key concurrency limits, parallel to the key pool:
    /// each slot's configured override; a missing entry takes
    /// `max_concurrency` when routing (see `lane_limit_for_key`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_limits: Vec<u32>,
    /// Whether a DeepSeek-model Chat request on a Cline host pins to
    /// DeepSeek's own API.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pin_upstream: bool,
    /// Requests allowed per rolling minute per key; null for no limit.
    pub max_rpm: Option<u32>,
    /// Requests allowed to wait in a key's queue; null for no bound.
    pub queue_limit: Option<u32>,
    /// Seconds a request may wait in the queue; null for as long as it takes.
    pub queue_wait_s: Option<u32>,
    /// Console icon, as stored on the provider. Empty means fall back
    /// to the vendor catalog match, then an initial avatar.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub icon: String,
}

/// Capability metadata exposed by the secret-free configuration snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderCapabilitiesSnapshot {
    /// Protocols the provider is known to accept, including the configured
    /// protocol when no broader list was supplied.
    pub supported_protocols: Vec<Protocol>,
    /// Whether streamed responses are supported, or null when unknown.
    pub streaming: Option<bool>,
    /// Whether tools/functions are supported, or null when unknown.
    pub tools: Option<bool>,
    /// Whether multimodal input is supported, or null when unknown.
    pub vision: Option<bool>,
}

/// One routing group as the console may show it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupConfigSnapshot {
    /// Short id; agents use `group/<id>`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Ordered route chain.
    pub routes: Vec<String>,
    /// The group's routing rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<crate::rules::Rule>,
    /// The model judging the rules' intents, when one waits on them.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub classifier: String,
    /// How the turn's reasoning is picked: `auto` or blank.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effort: String,
    /// Reasoning levels the group offers its members: every ask for one —
    /// the agent's, a fixed effort, a rule's, or the turn's pick — is sent
    /// at the nearest offered, except off, which stays off. Empty offers
    /// everything.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<String>,
    /// The member a `manual` group sends every request to.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pick: String,
    /// Per-route weights, parallel to the route chain, for the `weight` policy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weights: Vec<u32>,
    /// Per-route free flags, parallel to the route chain, for `free_first`:
    /// whether the user declared that route's model free on its provider.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub free: Vec<bool>,
    /// Route selection policy.
    pub routing: RoutingPolicy,
    /// Set when magpie found the group rather than the user writing it.
    #[serde(default, skip_serializing_if = "is_found")]
    pub auto: bool,
    /// Set on a found group the user removed; bringing it back is one
    /// click on its card.
    #[serde(default, skip_serializing_if = "is_found")]
    pub hidden: bool,
    /// First-content budget for non-final streaming group routes (0 disables).
    #[serde(default)]
    pub first_token_timeout_ms: u64,
    /// How much this group keeps one conversation on the same account.
    pub affinity: Affinity,
    /// Seconds a request to the group may be kept while all its members
    /// are busy; none when unset in the file, a negative when off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patience_s: Option<i64>,
}

/// Secret-free routing configuration for the token-protected console.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    /// Durable opaque revision used for optimistic management updates.
    /// It is opaque to clients and never contains configuration or secret data.
    pub revision: u64,
    /// Loopback port the gateway listens on.
    pub port: u16,
    /// Provider used when a model names none.
    pub default_provider: String,
    /// Gateway-wide cooldown default, in milliseconds.
    pub key_cooldown_ms: u64,
    /// Per-attempt streaming first-content timeout; zero disables it.
    pub stream_first_content_timeout_ms: u64,
    /// Streaming upstream read-idle timeout; zero disables it.
    pub stream_idle_timeout_ms: u64,
    /// Streaming post-content progress timeout; zero disables it.
    pub stream_progress_timeout_ms: u64,
    /// Downstream SSE comment interval; zero disables keepalive.
    pub stream_keepalive_interval_ms: u64,
    /// Stop comments after this much upstream silence; zero disables keepalive.
    pub stream_keepalive_max_silence_ms: u64,
    /// Responses opening-event hold budget across all attempts; zero disables it.
    pub stream_responses_hold_timeout_ms: u64,
    /// Whether long text/reasoning repetition loops are terminated and
    /// repeated cross-turn tool exchanges are answered locally.
    #[serde(default = "default_stream_loop_guard")]
    pub stream_loop_guard: bool,
    /// Upstream routing metadata.
    pub providers: Vec<ProviderConfigSnapshot>,
    /// Named route chains.
    pub groups: Vec<GroupConfigSnapshot>,
    /// The user turned off the groups magpie finds on its own: none is
    /// listed or served, while the groups made or changed stay.
    pub no_auto_groups: bool,
    /// The Image recognition model (`provider/model`), `off`, or unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<String>,
    /// Our sell prices over the upstream list prices.
    #[serde(default)]
    pub pricing: PricingConfig,
    /// Named tokens without their secrets, so the console can manage them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tokens: Vec<TokenSnapshot>,
    /// Password accounts without their password hashes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<AccountSnapshot>,
}

/// One named token as the console sees it: identity and role, no secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenSnapshot {
    /// Stable, secret-free identity used by usage records.
    pub name: String,
    /// What the holder may do.
    pub role: Role,
    /// The user group whose sell-price multiplier applies; empty means none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account: String,
}

/// One password account as the console sees it: identity and role, no hash.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountSnapshot {
    /// Stable, secret-free identity used by sessions and usage records.
    pub name: String,
    /// What the signed-in account may do.
    pub role: Role,
    /// The user group whose sell-price multiplier applies; empty means none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
}

/// Whether a switch is off, for fields the file omits when unset.
fn is_false(value: &bool) -> bool {
    !value
}

/// Our sell prices, layered over the upstream list prices in [`crate::prices`].
///
/// `models` sets the base sell prices, in USD per million tokens, keyed by
/// `provider/model`. The upstream list price is the default base rate.
/// The gateway records both layers: `cost` is what we bill,
/// `upstream_cost` is the vendor's listed rate for the admin.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct PricingConfig {
    /// Explicit sell prices by `provider/model`, USD per million tokens,
    /// compared case-insensitively. An entry overrides the upstream price.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, crate::prices::ModelPrice>,
    /// Sell-price multipliers by user group, applied after the provider
    /// price is resolved. `pro = 0.9` charges a `pro` caller 90% of what
    /// one without a group pays. A caller with no group, or a group with
    /// no entry, pays the full price (multiplier `1.0`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub group_multipliers: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_of_use: Option<TimeOfUsePricing>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TimeOfUsePricing {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    utc_offset: Option<String>,
    #[serde(default)]
    pub models: BTreeMap<String, Vec<PricePeriod>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PricePeriod {
    pub start: String,
    pub end: String,
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
}

impl PricePeriod {
    pub fn price(&self) -> crate::prices::ModelPrice {
        crate::prices::ModelPrice {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
        }
    }
}

fn clock_minutes(value: &str) -> Option<i32> {
    let (hours, minutes) = value.split_once(':')?;
    if hours.len() != 2
        || minutes.len() != 2
        || !hours
            .bytes()
            .chain(minutes.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let hours: i32 = hours.parse().ok()?;
    let minutes: i32 = minutes.parse().ok()?;
    (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
}

fn period_contains(start: i32, end: i32, minute: i32) -> bool {
    if start < end {
        (start..end).contains(&minute)
    } else {
        minute >= start || minute < end
    }
}

impl TimeOfUsePricing {
    fn validate(&self) -> anyhow::Result<()> {
        if self
            .utc_offset
            .as_deref()
            .is_some_and(|offset| offset != "+08:00")
        {
            anyhow::bail!(
                "pricing time_of_use uses Beijing time (UTC+8); convert the periods and remove utc_offset"
            );
        }
        let mut keys = std::collections::BTreeSet::new();
        for (key, periods) in &self.models {
            validate_pricing_key(key)?;
            if !keys.insert(key.to_ascii_lowercase()) {
                anyhow::bail!("duplicate time-of-use pricing key `{key}`");
            }
            let mut bounds = Vec::new();
            for period in periods {
                let (Some(start), Some(end)) =
                    (clock_minutes(&period.start), clock_minutes(&period.end))
                else {
                    anyhow::bail!("pricing periods for `{key}` must use HH:MM");
                };
                if start == end {
                    anyhow::bail!(
                        "pricing periods for `{key}` must have different start and end times"
                    );
                }
                for (field, value) in [
                    ("input", period.input),
                    ("output", period.output),
                    ("cache_read", period.cache_read),
                    ("cache_write", period.cache_write),
                ] {
                    if !value.is_finite() || value < 0.0 {
                        anyhow::bail!(
                            "pricing period {field} for `{key}` must be finite and at least 0"
                        );
                    }
                }
                if bounds.iter().any(|&(previous_start, previous_end)| {
                    period_contains(previous_start, previous_end, start)
                        || period_contains(start, end, previous_start)
                }) {
                    anyhow::bail!("pricing periods for `{key}` overlap");
                }
                bounds.push((start, end));
            }
        }
        Ok(())
    }

    #[cfg(feature = "time-pricing")]
    fn price_at(
        &self,
        provider: &str,
        model: &str,
        unix_ms: u64,
    ) -> Option<crate::prices::ModelPrice> {
        const BEIJING_OFFSET_MINUTES: i32 = 8 * 60;
        let key = format!("{provider}/{model}");
        let periods = self.models.get(&key).or_else(|| {
            self.models
                .iter()
                .find(|(id, _)| id.eq_ignore_ascii_case(&key))
                .map(|(_, periods)| periods)
        })?;
        let utc_minute = (unix_ms / 60_000 % 1440) as i32;
        let minute = (utc_minute + BEIJING_OFFSET_MINUTES) % 1440;
        periods.iter().find_map(|period| {
            let start = clock_minutes(&period.start)?;
            let end = clock_minutes(&period.end)?;
            period_contains(start, end, minute).then(|| period.price())
        })
    }
}

fn validate_pricing_key(key: &str) -> anyhow::Result<()> {
    let Some((provider, model)) = key.split_once('/') else {
        anyhow::bail!("pricing keys must be `provider/model`, got `{key}`");
    };
    if provider.is_empty() || model.trim().is_empty() {
        anyhow::bail!("pricing keys must name both a provider and a model, got `{key}`");
    }
    if key.chars().any(char::is_whitespace) {
        anyhow::bail!("pricing keys must contain no whitespace, got `{key}`");
    }
    Ok(())
}

impl PricingConfig {
    /// Whether the layer changes nothing from the upstream list price.
    pub fn is_default(&self) -> bool {
        self.models.is_empty() && self.group_multipliers.is_empty() && self.time_of_use.is_none()
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        for (key, price) in &self.models {
            validate_pricing_key(key)?;
            for (field, value) in [
                ("input", price.input),
                ("output", price.output),
                ("cache_read", price.cache_read),
                ("cache_write", price.cache_write),
            ] {
                if !value.is_finite() || value < 0.0 {
                    anyhow::bail!("pricing {field} for `{key}` must be finite and at least 0");
                }
            }
        }
        for (group, multiplier) in &self.group_multipliers {
            if group.trim().is_empty() {
                anyhow::bail!("pricing group names must not be empty");
            }
            if group.chars().any(char::is_whitespace) {
                anyhow::bail!("pricing group names must contain no whitespace, got `{group}`");
            }
            if !multiplier.is_finite() || *multiplier < 0.0 {
                anyhow::bail!(
                    "pricing multiplier for group `{group}` must be finite and at least 0"
                );
            }
        }
        if let Some(schedule) = &self.time_of_use {
            schedule.validate()?;
        }
        Ok(())
    }

    /// The sell-price multiplier for `group`; `1.0` (no discount) when the
    /// caller has no group or the group has no entry. Matching is exact,
    /// then case-insensitive.
    pub fn multiplier_for(&self, group: &str) -> f64 {
        if group.is_empty() {
            return 1.0;
        }
        self.group_multipliers
            .get(group)
            .or_else(|| {
                self.group_multipliers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(group))
                    .map(|(_, multiplier)| multiplier)
            })
            .copied()
            .filter(|multiplier| multiplier.is_finite() && *multiplier >= 0.0)
            .unwrap_or(1.0)
    }

    /// The explicit sell price for `provider/model`, exact first then
    /// case-insensitive. The model side may itself contain `/`.
    fn explicit(&self, provider: &str, model: &str) -> Option<&crate::prices::ModelPrice> {
        let key = format!("{provider}/{model}");
        if let Some(price) = self.models.get(&key) {
            return Some(price);
        }
        self.models
            .iter()
            .find(|(id, _)| {
                let Some((id_provider, id_model)) = id.split_once('/') else {
                    return false;
                };
                id_provider.eq_ignore_ascii_case(provider) && id_model.eq_ignore_ascii_case(model)
            })
            .map(|(_, price)| price)
    }

    /// The usage cost for one call: an explicit `provider/model` price when
    /// configured, otherwise the upstream list price as-is. `None` when
    /// neither layer can price the call.
    pub fn sell_cost(
        &self,
        provider: &str,
        requested_model: &str,
        upstream_model: &str,
        tokens: (u64, u64, u64, u64),
        upstream_cost: Option<f64>,
    ) -> Option<f64> {
        self.sell_quote(
            provider,
            requested_model,
            upstream_model,
            tokens,
            upstream_cost,
        )
        .map(|(cost, _)| cost)
    }

    /// [`sell_cost`](Self::sell_cost) with provenance: the cost and whether
    /// our explicit price produced it. False means the call fell back to the
    /// upstream list price (itself possibly a vendor estimate).
    pub fn sell_quote(
        &self,
        provider: &str,
        requested_model: &str,
        upstream_model: &str,
        tokens: (u64, u64, u64, u64),
        upstream_cost: Option<f64>,
    ) -> Option<(f64, bool)> {
        self.sell_quote_with(
            provider,
            requested_model,
            upstream_model,
            tokens,
            upstream_cost,
            1.0,
        )
    }

    /// [`sell_quote`](Self::sell_quote) with a user-group multiplier over
    /// whichever layer set the price. A multiplier of `1.0` is the plain
    /// quote.
    pub fn sell_quote_with(
        &self,
        provider: &str,
        requested_model: &str,
        upstream_model: &str,
        tokens: (u64, u64, u64, u64),
        upstream_cost: Option<f64>,
        multiplier: f64,
    ) -> Option<(f64, bool)> {
        let multiplier = if multiplier.is_finite() && multiplier >= 0.0 {
            multiplier
        } else {
            1.0
        };
        if let Some(price) = self
            .explicit(provider, upstream_model)
            .or_else(|| self.explicit(provider, requested_model))
        {
            let (input, output, cache_read, cache_write) = tokens;
            return Some((
                price.cost(input, output, cache_read, cache_write) * multiplier,
                true,
            ));
        }
        upstream_cost.map(|cost| (cost.max(0.0) * multiplier, false))
    }

    #[cfg(feature = "time-pricing")]
    #[allow(clippy::too_many_arguments)]
    pub fn sell_quote_at(
        &self,
        provider: &str,
        requested_model: &str,
        upstream_model: &str,
        tokens: (u64, u64, u64, u64),
        upstream_cost: Option<f64>,
        group: &str,
        started_unix_ms: u64,
    ) -> Option<(f64, bool)> {
        let group_multiplier = self.multiplier_for(group);
        if let Some(period_price) = self.time_of_use.as_ref().and_then(|schedule| {
            schedule
                .price_at(provider, upstream_model, started_unix_ms)
                .or_else(|| schedule.price_at(provider, requested_model, started_unix_ms))
        }) {
            let (input, output, cache_read, cache_write) = tokens;
            let cost = period_price.cost(input, output, cache_read, cache_write) * group_multiplier;
            return (cost.is_finite() && cost >= 0.0).then_some((cost, true));
        }
        self.sell_quote_with(
            provider,
            requested_model,
            upstream_model,
            tokens,
            upstream_cost,
            group_multiplier,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IngressConfig {
    pub trusted_proxy: Option<std::net::IpAddr>,
    pub login_rpm_per_ip: u32,
    pub inference_rpm_per_key: u32,
    pub inference_concurrency_per_key: u32,
}

impl Default for IngressConfig {
    fn default() -> Self {
        Self {
            trusted_proxy: None,
            login_rpm_per_ip: 10,
            inference_rpm_per_key: 60,
            inference_concurrency_per_key: 4,
        }
    }
}

impl IngressConfig {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// Everything the gateway needs to run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Port to listen on, loopback only.
    #[serde(default = "default_port")]
    pub port: u16,
    /// The exact token agents must send as Bearer, `x-api-key`, or `x-goog-api-key`.
    #[serde(default = "default_token")]
    pub token: String,
    /// The token that unlocks the admin-only cost layer (upstream price and
    /// margin on `/stats`). Empty keeps today's behaviour: every gateway
    /// token sees both layers.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub admin_token: String,
    #[serde(default, skip_serializing_if = "IngressConfig::is_default")]
    pub ingress: IngressConfig,
    /// Named tokens. Each carries a role and a secret-free name used by
    /// usage records; the secret itself never reaches a snapshot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tokens: Vec<TokenConfig>,
    /// Password accounts. The Argon2id hash moves into the encrypted
    /// secrets blob and never reaches a snapshot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<AccountConfig>,
    /// Provider id used when a model names none.
    #[serde(default)]
    pub default_provider: String,
    /// Default time to avoid a provider key after quota or rate-limit rejection.
    #[serde(default = "default_key_cooldown_ms")]
    pub key_cooldown_ms: u64,
    /// Per-attempt streaming first-content timeout, including response headers.
    /// Zero disables it. Metadata, comments and empty deltas do not satisfy it.
    #[serde(default = "default_stream_first_content_timeout_ms")]
    pub stream_first_content_timeout_ms: u64,
    /// Maximum wait for the next upstream body chunk while streaming.
    /// Zero disables it; downstream backpressure is not upstream read-idle time.
    #[serde(default = "default_stream_idle_timeout_ms")]
    pub stream_idle_timeout_ms: u64,
    /// Maximum time waiting for new decoded stream content after the first
    /// real content event. Zero disables it. Transport comments, metadata and
    /// empty deltas do not reset it; downstream backpressure is not counted.
    #[serde(default = "default_stream_progress_timeout_ms")]
    pub stream_progress_timeout_ms: u64,
    /// Interval between downstream SSE comments (except Gemini/nonstream).
    /// Zero disables keepalive without changing upstream timeout policies.
    #[serde(default = "default_stream_keepalive_interval_ms")]
    pub stream_keepalive_interval_ms: u64,
    /// Maximum upstream silence during which to send downstream comments.
    /// Zero disables keepalive; transport activity or a new attempt restarts it.
    #[serde(default = "default_stream_keepalive_max_silence_ms")]
    pub stream_keepalive_max_silence_ms: u64,
    /// Request-wide hold budget for Responses opening events, across attempts.
    /// Zero disables it. Releasing actual metadata commits the current attempt.
    #[serde(default = "default_stream_responses_hold_timeout_ms")]
    pub stream_responses_hold_timeout_ms: u64,
    /// Stop streamed text/reasoning stuck in a long repetition loop, and
    /// answer a conversation whose newest tool exchanges repeat the same call
    /// and result without sending it to a provider. Enabled by default; the
    /// stream guard excludes tool arguments and nonstreaming replies.
    #[serde(default = "default_stream_loop_guard")]
    pub stream_loop_guard: bool,
    /// The Image recognition model: `provider/model` describes the images
    /// a text-only model is asked about, in their place. `off` or unset
    /// keeps refusing a current user image and omitting the rest (the
    /// reference's Settings Vision, without its auto-pick: lite has no
    /// catalog vision metadata to pick from).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<String>,
    /// Optional JSONL file for sanitized request-history metadata. Setting this
    /// makes recent `/stats` records survive gateway restarts. When unset,
    /// the gateway keeps them in the embedded SQLite database (`magpie.db`
    /// beside the config) instead; both carry the same metadata-only rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_path: Option<std::path::PathBuf>,
    /// Our sell prices over the upstream list prices.
    #[serde(default, skip_serializing_if = "PricingConfig::is_default")]
    pub pricing: PricingConfig,
    /// The upstreams.
    #[serde(default)]
    pub provider: Vec<ProviderConfig>,
    /// Named route chains.
    #[serde(default)]
    pub group: Vec<GroupConfig>,
    /// Ids of found (`auto-…`) groups the user removed: derived again but
    /// kept out of the catalog, routing and snapshots until brought back
    /// (the reference's `Group.Hidden`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_auto_groups: Vec<String>,
    /// The user turned off the groups magpie finds on its own: none is
    /// listed or served, while the groups made or changed stay, and so do
    /// the records of those removed, so that turning it back on brings
    /// the found groups back as they were (the reference's
    /// `NoAutoGroups`, `magpie group auto off`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_auto_groups: bool,
}

fn default_port() -> u16 {
    3426
}

fn default_key_cooldown_ms() -> u64 {
    60_000
}

/// Default groups that collect retrieval models rather than chat ones;
/// they stay out of `/v1/models` and agents' chat pickers.
fn is_retrieval_group(id: &str) -> bool {
    matches!(id, "embedding" | "rerank" | "ocr" | "image")
}

/// The tail of a found group's id: the model id lowercase, every run of
/// other characters one `-`, none at either end (`Claude Opus 5.5` serves
/// as `group/auto-claude-opus-5-5`).
fn auto_slug(model: &str) -> String {
    let mut slug = String::with_capacity(model.len());
    let mut dash = false;
    for c in model.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
            dash = false;
        } else if !dash && !slug.is_empty() {
            slug.push('-');
            dash = true;
        }
    }
    slug.trim_end_matches('-').to_owned()
}

/// A model id as vendors agree on it: lowercase, without any vendor
/// prefix, a version's dot as `-` (`claude-opus-5.5` is `claude-opus-5-5`,
/// and so is Fireworks' `p` for the dot), a run of spaces, `_` and `-`
/// as one `-`, and without the snapshot date some append (`-20260801`,
/// `@20260801`, Ark's six digits). Anything else stays: a variant after
/// `:` (`:batch`), `-flash`/`-thinking`, a four-digit release, OpenAI's
/// dashed dates. Found groups merge on this (the reference's
/// `sameModel`); the vendor is always asked for the id it lists.
fn same_model(id: &str) -> String {
    let mut k = id.to_lowercase();
    k = k.trim().to_owned();
    if let Some(i) = k.rfind('/') {
        k = k[i + 1..].to_owned();
    }
    let mut merged = String::with_capacity(k.len());
    let mut dash = false;
    for c in k.chars() {
        if c == '_' || c == '-' || c.is_whitespace() {
            if !dash && !merged.is_empty() {
                merged.push('-');
                dash = true;
            }
        } else {
            merged.push(c);
            dash = false;
        }
    }
    // `.`/`p` are ASCII, so byte surgery never splits a character.
    let mut b = merged.into_bytes();
    for i in 1..b.len().saturating_sub(1) {
        if (b[i] == b'.' || b[i] == b'p') && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit()
        {
            b[i] = b'-';
        }
    }
    let mut k = String::from_utf8(b).expect("same_model keeps UTF-8");
    let cut = match (k.rfind('-'), k.rfind('@')) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    if let Some(i) = cut
        && i > 0
        && snapshot_date(&k[i + 1..])
    {
        k.truncate(i);
    }
    k
}

/// Whether `s` is the date a vendor dates a snapshot by: `YYYYMMDD`
/// from 2000 on, or Ark's `YYMMDD` from 2023 on with a month and a day
/// that are one (the reference's `snapshotDate`).
fn snapshot_date(s: &str) -> bool {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match s.len() {
        8 => s.starts_with("20"),
        6 => {
            let d = s.as_bytes();
            let (yy, mm, dd) = (
                (d[0] - b'0') * 10 + (d[1] - b'0'),
                (d[2] - b'0') * 10 + (d[3] - b'0'),
                (d[4] - b'0') * 10 + (d[5] - b'0'),
            );
            (23..=39).contains(&yy) && (1..=12).contains(&mm) && (1..=31).contains(&dd)
        }
        _ => false,
    }
}

/// `skip_serializing_if` for found-group markers: files stay quiet unless
/// magpie found the group.
fn is_found(found: &bool) -> bool {
    !found
}

fn default_stream_first_content_timeout_ms() -> u64 {
    600_000
}

fn default_stream_idle_timeout_ms() -> u64 {
    300_000
}

fn default_stream_progress_timeout_ms() -> u64 {
    0
}

fn default_stream_keepalive_interval_ms() -> u64 {
    15_000
}

fn default_stream_keepalive_max_silence_ms() -> u64 {
    300_000
}

fn default_stream_responses_hold_timeout_ms() -> u64 {
    240_000
}

fn default_stream_loop_guard() -> bool {
    true
}

fn default_token() -> String {
    "magpie-lite".to_owned()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            port: default_port(),
            token: default_token(),
            admin_token: String::new(),
            ingress: IngressConfig::default(),
            tokens: Vec::new(),
            accounts: Vec::new(),
            default_provider: String::new(),
            key_cooldown_ms: default_key_cooldown_ms(),
            stream_first_content_timeout_ms: default_stream_first_content_timeout_ms(),
            stream_idle_timeout_ms: default_stream_idle_timeout_ms(),
            stream_progress_timeout_ms: default_stream_progress_timeout_ms(),
            stream_keepalive_interval_ms: default_stream_keepalive_interval_ms(),
            stream_keepalive_max_silence_ms: default_stream_keepalive_max_silence_ms(),
            stream_responses_hold_timeout_ms: default_stream_responses_hold_timeout_ms(),
            stream_loop_guard: default_stream_loop_guard(),
            vision: None,
            history_path: None,
            pricing: PricingConfig::default(),
            provider: Vec::new(),
            group: Vec::new(),
            hidden_auto_groups: Vec::new(),
            no_auto_groups: false,
        }
    }
}

impl Config {
    /// Add or replace a provider after checking routes against the next config.
    pub fn set_provider(
        &mut self,
        provider: ProviderConfig,
        make_default: bool,
    ) -> anyhow::Result<()> {
        provider.validate()?;
        let mut next = self.clone();
        let id = provider.id.clone();
        match next.provider.iter().position(|p| p.id == id) {
            Some(index) => next.provider[index] = provider,
            None => next.provider.push(provider),
        }
        if make_default || next.default_provider.is_empty() {
            next.default_provider = id;
        }
        *self = next;
        Ok(())
    }

    /// Remove a provider only if no other provider or group still uses it.
    pub fn remove_provider(&mut self, id: &str) -> anyhow::Result<()> {
        let index = self
            .provider
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| anyhow::anyhow!("provider not found"))?;
        if self.group.iter().any(|g| {
            g.routes
                .iter()
                .any(|r| r.split_once('/').is_some_and(|(p, _)| p == id))
        }) {
            anyhow::bail!("provider is referenced by a routing group");
        }
        self.provider.remove(index);
        if self.default_provider == id {
            self.default_provider = self
                .provider
                .first()
                .map(|p| p.id.clone())
                .unwrap_or_default();
        }
        Ok(())
    }

    /// Load from a path; a missing file is a fresh config, not an error.
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(path)?;
        let cfg: Config = toml::from_str(&text)?;
        cfg.pricing.validate()?;
        cfg.validate_tokens()?;
        cfg.validate_accounts()?;
        Ok(cfg)
    }

    /// The gateway token, the admin token, and every named token must stay
    /// distinct and well-formed.
    pub fn validate_tokens(&self) -> anyhow::Result<()> {
        if !self.admin_token.is_empty() {
            if self.admin_token == self.token {
                anyhow::bail!("admin_token must differ from the gateway token");
            }
            if self
                .admin_token
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
            {
                anyhow::bail!("admin_token cannot contain whitespace or control characters");
            }
        }
        let account_names: std::collections::HashSet<&str> = self
            .accounts
            .iter()
            .map(|account| account.name.as_str())
            .collect();
        let mut names = std::collections::HashSet::new();
        let mut secrets = std::collections::HashSet::new();
        for token in &self.tokens {
            let reserved = matches!(
                token.name.as_str(),
                "admin" | "gateway" | "unknown" | "magpie"
            );
            if token.name.is_empty()
                || reserved
                || token.name.len() > 40
                || token
                    .name
                    .chars()
                    .any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            {
                anyhow::bail!(
                    "token names must be 1-40 ASCII letters, digits, '-', or '_'; \
                     `admin`, `gateway`, `unknown`, and `magpie` are reserved"
                );
            }
            if !names.insert(token.name.as_str()) {
                anyhow::bail!("duplicate token name `{}`", token.name);
            }
            if account_names.contains(token.name.as_str()) {
                anyhow::bail!(
                    "token name `{}` is already used by a password account",
                    token.name
                );
            }
            if !token.account.is_empty()
                && (!account_names.contains(token.account.as_str()) || token.role != Role::User)
            {
                anyhow::bail!(
                    "account API key `{}` needs an existing owner and the user role",
                    token.name
                );
            }
            if token.token.is_empty() {
                // Secrets move to the encrypted sibling file, so a stripped
                // TOML legitimately carries a token without its secret.
                continue;
            }
            if token
                .token
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
            {
                anyhow::bail!(
                    "token `{}` needs a secret without whitespace or control characters",
                    token.name
                );
            }
            if token.token == self.token
                || (!self.admin_token.is_empty() && token.token == self.admin_token)
            {
                anyhow::bail!(
                    "token `{}` must not reuse the gateway or admin token",
                    token.name
                );
            }
            if !secrets.insert(token.token.as_str()) {
                anyhow::bail!("two tokens share the same secret");
            }
        }
        Ok(())
    }

    /// Replace a hand-edited plaintext `password` with its Argon2id hash.
    ///
    /// A TOML `password` is how accounts are configured without the console:
    /// it is hashed here and dropped, so saving the configuration writes the
    /// hash to `secrets.enc` and leaves only `name` and `role` in the TOML.
    /// A `password` wins over a `password_hash` on the same account.
    /// Returns whether anything changed, so the caller knows it must save.
    #[cfg(feature = "accounts")]
    pub fn absorb_plaintext_account_passwords(&mut self) -> anyhow::Result<bool> {
        let mut changed = false;
        for account in &mut self.accounts {
            if account.password.is_empty() {
                continue;
            }
            crate::password::validate(&account.password)
                .map_err(|error| anyhow::anyhow!("account `{}`: {error}", account.name))?;
            account.password_hash = crate::password::hash(&account.password)?;
            account.password.clear();
            changed = true;
        }
        Ok(changed)
    }

    /// Password account names and hashes must be well-formed, unique, and
    /// distinct from named tokens. Empty hashes are allowed in the plaintext
    /// TOML because the real value lives in the encrypted sibling blob.
    pub fn validate_accounts(&self) -> anyhow::Result<()> {
        let token_names: std::collections::HashSet<&str> = self
            .tokens
            .iter()
            .map(|token| token.name.as_str())
            .collect();
        let mut names = std::collections::HashSet::new();
        for account in &self.accounts {
            let reserved = matches!(
                account.name.as_str(),
                "admin" | "gateway" | "unknown" | "magpie"
            );
            if account.name.is_empty()
                || reserved
                || account.name.len() > 40
                || account
                    .name
                    .chars()
                    .any(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            {
                anyhow::bail!(
                    "account names must be 1-40 ASCII letters, digits, '-', or '_'; \
                     `admin`, `gateway`, `unknown`, and `magpie` are reserved"
                );
            }
            if !names.insert(account.name.as_str()) {
                anyhow::bail!("duplicate account name `{}`", account.name);
            }
            if token_names.contains(account.name.as_str()) {
                anyhow::bail!(
                    "account name `{}` is already used by a named token",
                    account.name
                );
            }
            if !account.password_hash.is_empty()
                && account
                    .password_hash
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control())
            {
                anyhow::bail!("account `{}` has a malformed password hash", account.name);
            }
        }
        Ok(())
    }

    /// Whether every password account has its hash after secrets overlay.
    pub fn validate_accounts_complete(&self) -> anyhow::Result<()> {
        self.validate_accounts()?;
        for account in &self.accounts {
            if account.password_hash.is_empty() {
                anyhow::bail!(
                    "account `{}` has no password hash; reset its password in the console",
                    account.name
                );
            }
        }
        Ok(())
    }

    /// Whether every named token has its secret after secrets overlay.
    pub fn validate_tokens_complete(&self) -> anyhow::Result<()> {
        self.validate_tokens()?;
        for token in &self.tokens {
            if token.token.is_empty() {
                anyhow::bail!(
                    "token `{}` has no secret; re-enter it in config.toml or the console",
                    token.name
                );
            }
        }
        Ok(())
    }

    const PERSISTENCE_METADATA_KEY: &str = "__magpie_lite";

    /// Read the durable optimistic-concurrency revision embedded in the TOML.
    ///
    /// The metadata table is intentionally ignored by `Config` deserialization,
    /// so older configuration files and hand-edited files remain compatible.
    pub fn persisted_revision(path: &std::path::Path) -> anyhow::Result<u64> {
        if !path.exists() {
            return Ok(1);
        }
        let text = fs::read_to_string(path)?;
        let document: toml::Value = toml::from_str(&text)?;
        let revision = document
            .get(Self::PERSISTENCE_METADATA_KEY)
            .and_then(|value| value.get("revision"))
            .and_then(toml::Value::as_integer)
            .map(|value| value.max(1) as u64)
            .unwrap_or(1);
        Ok(revision)
    }

    /// Save back to the same path, preserving the durable revision if present.
    pub fn save(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let revision = Self::persisted_revision(path).unwrap_or(1);
        self.save_with_revision(path, revision)
    }

    /// Save an atomically replaced configuration and its durable revision.
    ///
    /// Keeping the revision in the same TOML document avoids the two-file
    /// failure window that a sidecar would introduce during a crash.
    pub fn save_with_revision(&self, path: &std::path::Path, revision: u64) -> anyhow::Result<()> {
        use std::io::Write;

        self.pricing.validate()?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        fs::create_dir_all(parent)?;
        let mut text = toml::to_string_pretty(self)?;
        text.push_str("\n[");
        text.push_str(Self::PERSISTENCE_METADATA_KEY);
        text.push_str("]\nrevision = ");
        text.push_str(&revision.max(1).to_string());
        text.push('\n');
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        Self::restrict_secret_file(file.path())?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    /// Split the secret half (gateway token + provider API keys) out of
    /// this configuration. The returned metadata keeps every routing
    /// field; the returned [`SecretsFile`] keeps only non-empty secrets.
    /// The default gateway token is public knowledge, so it stays in the
    /// TOML instead of moving into the blob. Indirect `env:VAR_NAME`
    /// references are also non-secret pointers and stay in the TOML so
    /// read-only container configs never need to be rewritten.
    pub fn split_secrets(&self) -> (Self, SecretsFile) {
        let mut metadata = self.clone();
        let mut secrets = SecretsFile::default();
        if metadata.token != default_token()
            && crate::secrets::env_secret_ref(&metadata.token).is_none()
        {
            secrets.token = metadata.token.clone();
            metadata.token.clear();
        }
        // The admin token is never a public default: it always moves into
        // the blob unless it is an `env:VAR_NAME` pointer.
        if !metadata.admin_token.is_empty()
            && crate::secrets::env_secret_ref(&metadata.admin_token).is_none()
        {
            secrets.admin_token = metadata.admin_token.clone();
            metadata.admin_token.clear();
        }
        for token in &mut metadata.tokens {
            if token.token.is_empty() || crate::secrets::env_secret_ref(&token.token).is_some() {
                continue;
            }
            secrets
                .named_tokens
                .insert(token.name.clone(), token.token.clone());
            token.token.clear();
        }
        for account in &mut metadata.accounts {
            if account.password_hash.is_empty() {
                continue;
            }
            secrets
                .password_hashes
                .insert(account.name.clone(), account.password_hash.clone());
            account.password_hash.clear();
        }
        for (stripped, full) in metadata.provider.iter_mut().zip(self.provider.iter()) {
            let keys: Vec<String> = if full.api_keys.is_empty() {
                vec![full.api_key.clone()]
            } else {
                full.api_keys.clone()
            }
            .into_iter()
            .filter(|key| !key.is_empty())
            .collect();
            let has_raw = keys
                .iter()
                .any(|key| crate::secrets::env_secret_ref(key).is_none());
            if has_raw {
                secrets.api_keys.insert(full.id.clone(), keys);
                stripped.api_key.clear();
                stripped.api_keys.clear();
            }
        }
        (metadata, secrets)
    }

    /// Resolve `env:VAR_NAME` references and optional `MAGPIE_TOKEN` /
    /// `MAGPIE_ADMIN_TOKEN` overrides in memory without mutating disk files.
    pub fn resolve_env_secrets(&mut self) -> anyhow::Result<()> {
        self.token = crate::secrets::resolve_env_secret(&self.token)?;
        self.admin_token = crate::secrets::resolve_env_secret(&self.admin_token)?;
        if let Ok(token) = std::env::var("MAGPIE_TOKEN") {
            let token = token.trim();
            if !token.is_empty() {
                self.token = token.to_owned();
            }
        }
        if let Ok(admin_token) = std::env::var("MAGPIE_ADMIN_TOKEN") {
            let admin_token = admin_token.trim();
            if !admin_token.is_empty() {
                self.admin_token = admin_token.to_owned();
            }
        }
        for token in &mut self.tokens {
            token.token = crate::secrets::resolve_env_secret(&token.token)?;
        }
        for provider in &mut self.provider {
            if !provider.api_key.is_empty() {
                provider.api_key = crate::secrets::resolve_env_secret(&provider.api_key)?;
            }
            for key in &mut provider.api_keys {
                if !key.is_empty() {
                    *key = crate::secrets::resolve_env_secret(key)?;
                }
            }
            provider.validate()?;
        }
        Ok(())
    }

    /// Merge a decrypted [`SecretsFile`] into this configuration. An empty
    /// blob token leaves the configured token alone; a provider entry
    /// replaces that provider's pool (canonicalized into `api_keys`) and
    /// clears the legacy singular field without changing the effective pool.
    pub fn overlay_secrets(&mut self, secrets: &SecretsFile) {
        if !secrets.token.is_empty() {
            self.token = secrets.token.clone();
        }
        if !secrets.admin_token.is_empty() {
            self.admin_token = secrets.admin_token.clone();
        }
        for token in &mut self.tokens {
            if let Some(secret) = secrets.named_tokens.get(&token.name) {
                token.token = secret.clone();
            }
        }
        for account in &mut self.accounts {
            if let Some(hash) = secrets.password_hashes.get(&account.name) {
                account.password_hash = hash.clone();
            }
        }
        for provider in &mut self.provider {
            if let Some(keys) = secrets.api_keys.get(&provider.id) {
                provider.api_keys = keys.clone();
                provider.api_key.clear();
            }
        }
    }

    /// Whether this configuration carries migrate-worthy plaintext secrets:
    /// a non-default gateway token or any non-empty provider key that is not
    /// an `env:VAR_NAME` pointer.
    pub fn has_secrets(&self) -> bool {
        let is_raw = |v: &str| !v.is_empty() && crate::secrets::env_secret_ref(v).is_none();
        if is_raw(&self.token) && self.token != default_token() {
            return true;
        }
        if is_raw(&self.admin_token) {
            return true;
        }
        if self.tokens.iter().any(|token| is_raw(&token.token)) {
            return true;
        }
        if self
            .accounts
            .iter()
            .any(|account| !account.password_hash.is_empty() || !account.password.is_empty())
        {
            return true;
        }
        self.provider.iter().any(|provider| {
            is_raw(&provider.api_key) || provider.api_keys.iter().any(|key| is_raw(key))
        })
    }

    /// Whether the gateway token is the public default (or empty), which
    /// guards nothing beyond loopback use.
    pub fn token_is_public_default(&self) -> bool {
        self.token.is_empty() || self.token == default_token()
    }

    /// Plaintext backup of the TOML written when secrets first migrate out
    /// of it. Recovery restores this file, so a damaged or foreign-machine
    /// `secrets.enc` never locks the configured credentials away.
    pub fn secrets_backup_path_for(path: &std::path::Path) -> PathBuf {
        let mut backup = path.as_os_str().to_os_string();
        backup.push(".pre-secrets.bak");
        PathBuf::from(backup)
    }

    /// Load a configuration with secrets merged in from its sibling
    /// `secrets.enc`:
    ///
    /// - Blob present: decrypt with the machine id and overlay. A damaged,
    ///   foreign-machine or otherwise unreadable blob is a hard error naming
    ///   `secrets recover`; the gateway never silently runs on half its
    ///   credentials.
    /// - Blob absent but the TOML holds secrets: migrate — write the blob,
    ///   back the plaintext TOML up to `.pre-secrets.bak` (owner-only),
    ///   then re-save the TOML stripped, keeping its revision. The returned
    ///   configuration still carries the full credentials in memory.
    /// - Neither: plain load, same as [`Config::load`].
    pub fn load_merged(path: &std::path::Path) -> anyhow::Result<Self> {
        let config = Self::load(path)?;
        #[cfg(not(feature = "accounts"))]
        if !config.accounts.is_empty() {
            anyhow::bail!("this configuration has password accounts; use magpie-external");
        }
        let secrets_path = crate::secrets::secrets_path_for(path);
        if secrets_path.exists() {
            let machine = crate::secrets::machine_id().map_err(|error| {
                anyhow::anyhow!("cannot unlock {}: {error:#}; restore the plaintext backup with `magpie-lite secrets recover --config {}`",
                    secrets_path.display(), path.display())
            })?;
            let mut merged = match crate::secrets::load_secrets(&secrets_path, &machine).map_err(|error| {
                anyhow::anyhow!("cannot unlock {}: {error:#}; restore the plaintext backup with `magpie-lite secrets recover --config {}`",
                    secrets_path.display(), path.display())
            })? {
                Some(secrets) => {
                    let mut merged = config;
                    merged.overlay_secrets(&secrets);
                    merged
                }
                None => config,
            };
            // A hand-edited `password` wins over the stored hash, and must
            // reach the blob before the plaintext leaves the TOML.
            #[cfg(feature = "accounts")]
            let absorbed = merged.absorb_plaintext_account_passwords()?;
            // Save absorbed passwords before resolving env overrides so env
            // pointers remain untouched on disk.
            #[cfg(feature = "accounts")]
            if absorbed {
                let revision = Self::persisted_revision(path).unwrap_or(1);
                merged.save_merged(path, revision)?;
            }
            merged.resolve_env_secrets()?;
            // The admin token lives in the blob, so the TOML check cannot
            // see it; the merged pair is what runs.
            merged.validate_tokens_complete()?;
            merged.validate_accounts_complete()?;
            return Ok(merged);
        }
        if !path.exists() || !config.has_secrets() {
            let mut config = config;
            config.resolve_env_secrets()?;
            config.validate_tokens_complete()?;
            config.validate_accounts_complete()?;
            return Ok(config);
        }
        let machine = crate::secrets::machine_id().map_err(|error| {
            anyhow::anyhow!(
                "cannot migrate secrets out of {}: {error:#}; fix the machine id, then retry",
                path.display()
            )
        })?;
        let mut config = config;
        #[cfg(feature = "accounts")]
        config.absorb_plaintext_account_passwords()?;
        let (stripped, secrets) = config.split_secrets();
        crate::secrets::save_secrets(&secrets_path, &machine, &secrets).map_err(|error| {
            anyhow::anyhow!(
                "cannot write {}: {error:#}; configuration left unchanged",
                secrets_path.display()
            )
        })?;
        let revision = Self::persisted_revision(path).unwrap_or(1);
        let backup = Self::secrets_backup_path_for(path);
        config.save_with_revision(&backup, revision).map_err(|error| {
            anyhow::anyhow!(
                "cannot back {} up to {}: {error:#}; configuration left unchanged",
                path.display(),
                backup.display()
            )
        })?;
        stripped.save_with_revision(path, revision)?;
        config.resolve_env_secrets()?;
        config.validate_tokens_complete()?;
        config.validate_accounts_complete()?;
        Ok(config)
    }

    /// Save a configuration split at rest: routing metadata goes to the
    /// TOML (with `revision`), secrets go to the sibling `secrets.enc`.
    /// The blob is written first so a crash between the two writes leaves
    /// the newest credentials live; a second save heals stale metadata.
    pub fn save_merged(&self, path: &std::path::Path, revision: u64) -> anyhow::Result<()> {
        let (stripped, secrets) = self.split_secrets();
        let secrets_path = crate::secrets::secrets_path_for(path);
        if secrets.token.is_empty()
            && secrets.admin_token.is_empty()
            && secrets.api_keys.is_empty()
            && secrets.named_tokens.is_empty()
            && secrets.password_hashes.is_empty()
        {
            stripped.save_with_revision(path, revision)?;
            match std::fs::remove_file(&secrets_path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            return Ok(());
        }
        let machine = crate::secrets::machine_id().map_err(|error| {
            anyhow::anyhow!(
                "cannot persist secrets beside {}: {error:#}; nothing was saved",
                path.display()
            )
        })?;
        crate::secrets::save_secrets(&secrets_path, &machine, &secrets).map_err(|error| {
            anyhow::anyhow!(
                "cannot write {}: {error:#}; nothing was saved",
                secrets_path.display()
            )
        })?;
        stripped.save_with_revision(path, revision)?;
        Ok(())
    }

    /// Recovery path for an unreadable `secrets.enc` (damaged file or a
    /// blob moved from another machine): restore the plaintext TOML from
    /// its `.pre-secrets.bak` backup and quarantine the bad blob aside.
    /// The next load re-migrates from the restored TOML. Errors when no
    /// backup exists; the caller must then re-enter keys (for example via
    /// `provider add --api-key`, which re-creates the blob on save).
    pub fn recover_secrets(path: &std::path::Path) -> anyhow::Result<()> {
        let backup = Self::secrets_backup_path_for(path);
        if !backup.exists() {
            anyhow::bail!(
                "no secrets backup at {}; re-enter keys with `provider add --api-key` (saving re-creates the encrypted blob)",
                backup.display()
            );
        }
        let secrets_path = crate::secrets::secrets_path_for(path);
        if secrets_path.exists() {
            let mut quarantined = secrets_path.as_os_str().to_os_string();
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis())
                .unwrap_or(0);
            quarantined.push(format!(".corrupt-{stamp}"));
            std::fs::rename(&secrets_path, PathBuf::from(quarantined)).map_err(|error| {
                anyhow::anyhow!("cannot quarantine {}: {error:#}", secrets_path.display())
            })?;
        }
        use std::io::Write;

        let bytes = std::fs::read(&backup).map_err(|error| {
            anyhow::anyhow!(
                "cannot read backup {}: {error:#}",
                backup.display()
            )
        })?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        Self::restrict_secret_file(file.path())?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| {
            anyhow::anyhow!(
                "cannot restore {} from {}: {error:#}",
                path.display(),
                backup.display()
            )
        })?;
        Ok(())
    }

    /// Restrict a secret-bearing file to owner-only access on Unix.
    /// Windows ACL hardening is out of scope: the default inherited ACL
    /// applies there until an OS-native secret store lands.
    fn restrict_secret_file(path: &std::path::Path) -> anyhow::Result<()> {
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

    /// A secret-free view for `/config` and the console.
    pub fn snapshot(&self) -> ConfigSnapshot {
        self.snapshot_with_revision(0)
    }

    /// Build a secret-free view with the store-owned optimistic-concurrency revision.
    pub fn snapshot_with_revision(&self, revision: u64) -> ConfigSnapshot {
        ConfigSnapshot {
            revision,
            port: self.port,
            default_provider: self.default_provider.clone(),
            key_cooldown_ms: self.key_cooldown_ms,
            stream_first_content_timeout_ms: self.stream_first_content_timeout_ms,
            stream_idle_timeout_ms: self.stream_idle_timeout_ms,
            stream_progress_timeout_ms: self.stream_progress_timeout_ms,
            stream_keepalive_interval_ms: self.stream_keepalive_interval_ms,
            stream_keepalive_max_silence_ms: self.stream_keepalive_max_silence_ms,
            stream_responses_hold_timeout_ms: self.stream_responses_hold_timeout_ms,
            stream_loop_guard: self.stream_loop_guard,
            no_auto_groups: self.no_auto_groups,
            vision: self.vision.clone(),
            pricing: self.pricing.clone(),
            tokens: self
                .tokens
                .iter()
                .map(|token| TokenSnapshot {
                    name: token.name.clone(),
                    role: token.role,
                    group: token.group.clone(),
                    account: token.account.clone(),
                })
                .collect(),
            accounts: self
                .accounts
                .iter()
                .map(|account| AccountSnapshot {
                    name: account.name.clone(),
                    role: account.role,
                    group: account.group.clone(),
                })
                .collect(),
            providers: self
                .provider
                .iter()
                .map(|p| ProviderConfigSnapshot {
                    id: p.id.clone(),
                    name: p.label().to_owned(),
                    protocol: p.protocol,
                    capabilities: ProviderCapabilitiesSnapshot {
                        supported_protocols: p.capabilities.effective_protocols(p.protocol),
                        streaming: p.capabilities.streaming,
                        tools: p.capabilities.tools,
                        vision: p.capabilities.vision,
                    },
                    base_url: p.base_url.clone(),
                    models: p.models.clone(),
                    embeddings: p.embeddings.clone(),
                    rerankers: p.rerankers.clone(),
                    ocrs: p.ocrs.clone(),
                    images: p.images.clone(),
                    path_template: p.path_template.clone(),
                    auth_header: p.auth_header.clone(),
                    auth_prefix: p.auth_prefix.clone(),
                    extra_headers: p.extra_headers.clone(),
                    tls_ca_cert: p.tls_ca_cert.clone(),
                    tls_insecure_skip_verify: p.tls_insecure_skip_verify,
                    tls_server_name: p.tls_server_name.clone(),
                    host_header: p.host_header.clone(),
                    contexts: p.contexts.clone(),
                    outputs: p.outputs.clone(),
                    free_models: p.free_models.clone(),
                    key_count: p.api_key_pool().len(),
                    credential_count: p
                        .api_key_pool()
                        .iter()
                        .filter(|key| !key.is_empty())
                        .count(),
                    key_cooldown_override_ms: p.key_cooldown_ms,
                    key_cooldown_ms: self.key_cooldown_for(p).as_millis().min(u64::MAX as u128)
                        as u64,
                    routing: p.routing,
                    weights: p.key_weights(),
                    affinity: p.affinity,
                    max_concurrency: p.max_concurrency,
                    key_limits: p.key_limits.clone(),
                    pin_upstream: p.pin_upstream,
                    max_rpm: p.max_rpm,
                    queue_limit: p.queue_limit,
                    queue_wait_s: p.queue_wait_s,
                    icon: p.icon.clone(),
                })
                .collect(),
            groups: self
                .group
                .iter()
                .map(|g| GroupConfigSnapshot {
                    id: g.id.clone(),
                    name: g.label().to_owned(),
                    routes: g.routes.clone(),
                    rules: g.rules.clone(),
                    classifier: g.classifier.clone(),
                    effort: g.effort.clone(),
                    levels: g.levels.clone(),
                    pick: g.pick.clone(),
                    auto: g.auto,
                    hidden: false,
                    weights: g.route_weights(),
                    free: self.member_frees(g),
                    routing: g.routing,
                    first_token_timeout_ms: g.first_token_timeout_ms,
                    affinity: g.affinity,
                    patience_s: g.patience_s,
                })
                .chain(self.auto_groups().iter().map(|g| GroupConfigSnapshot {
                    id: g.id.clone(),
                    name: g.label().to_owned(),
                    routes: g.routes.clone(),
                    rules: g.rules.clone(),
                    classifier: g.classifier.clone(),
                    effort: g.effort.clone(),
                    levels: g.levels.clone(),
                    pick: g.pick.clone(),
                    auto: true,
                    hidden: false,
                    weights: g.route_weights(),
                    free: self.member_frees(g),
                    routing: g.routing,
                    first_token_timeout_ms: g.first_token_timeout_ms,
                    affinity: g.affinity,
                    patience_s: g.patience_s,
                }))
                .chain(
                    self.hidden_found_groups()
                        .iter()
                        .map(|g| GroupConfigSnapshot {
                            id: g.id.clone(),
                            name: g.label().to_owned(),
                            routes: g.routes.clone(),
                            rules: g.rules.clone(),
                            classifier: g.classifier.clone(),
                            effort: g.effort.clone(),
                            levels: g.levels.clone(),
                            pick: g.pick.clone(),
                            auto: true,
                            hidden: true,
                            weights: g.route_weights(),
                            free: self.member_frees(g),
                            routing: g.routing,
                            first_token_timeout_ms: g.first_token_timeout_ms,
                            affinity: g.affinity,
                            patience_s: g.patience_s,
                        }),
                )
                .collect(),
        }
    }

    /// Find a provider by id.
    pub fn provider(&self, id: &str) -> Option<&ProviderConfig> {
        self.provider.iter().find(|p| p.id == id)
    }

    /// Find a routing group by id.
    pub fn group(&self, id: &str) -> Option<GroupConfig> {
        // A found group the user never changed serves as itself; one they
        // wrote with its id is theirs (the reference keeps found groups
        // out of the file, user edits becoming their own).
        self.group
            .iter()
            .find(|g| g.id == id)
            .cloned()
            .or_else(|| self.auto_groups().into_iter().find(|g| g.id == id))
    }

    /// Whether found groups are listed by their public ref: while a
    /// provider is id'd `auto`, `auto/<x>` is that provider's model, so
    /// found groups keep their old `group/auto-<slug>` (the reference's
    /// `AutoRefsOn`).
    pub fn auto_refs_on(&self) -> bool {
        !self.provider.iter().any(|p| p.id == "auto")
    }

    /// The ref agents use for a group: a found one is `auto/<model as its
    /// vendors spell it>`, a hand-made or default one `group/<id>`.
    pub fn group_public_ref(&self, group: &GroupConfig) -> String {
        if group.auto && !group.name.is_empty() && self.auto_refs_on() {
            format!("auto/{}", group.name)
        } else {
            format!("group/{}", group.id)
        }
    }

    /// The found group for a model id, however any vendor spells it.
    pub fn found_group(&self, model: &str) -> Option<GroupConfig> {
        if !self.auto_refs_on() {
            return None;
        }
        let key = same_model(model);
        self.auto_groups()
            .into_iter()
            .find(|g| same_model(&g.name) == key)
    }

    /// Find a routing group by the ref an agent uses: `group/<id>` for a
    /// hand-made group or a found group's old id, `auto/<model>` for a
    /// found one. The internal id stays what it was, so both spellings
    /// route to the same group and count as one. A bare model id without
    /// a provider in it names its found group too, when two or more
    /// providers serve it (the reference's `GroupFor`); anything else
    /// resolves as a provider's model below.
    pub fn group_by_ref(&self, reference: &str) -> Option<GroupConfig> {
        if let Some(id) = reference.strip_prefix("group/") {
            return self.group(id);
        }
        if let Some(model) = reference.strip_prefix("auto/") {
            return self.found_group(model);
        }
        if !reference.contains('/') {
            return self.found_group(reference);
        }
        None
    }

    /// The groups magpie found: one model id served by several providers,
    /// in the order the providers were added (the reference's
    /// `autoGroups`): vendors spelling one model apart merge on the id
    /// they agree on, and the vendor is asked for the id it lists. A
    /// group the user wrote with the same id is theirs, and one they
    /// removed stays hidden until brought back. Retired models leave
    /// their provider's seat only. The fixed default groups (`llm`,
    /// `embedding`, `rerank`, `ocr`) are always listed, each built from the
    /// providers' matching model lists and empty until one fills them,
    /// even while finding is off.
    pub fn auto_groups(&self) -> Vec<GroupConfig> {
        self.derived_groups(false)
    }

    /// Found groups the user removed but could bring back: still served
    /// by several providers, not theirs, shown last for restoration.
    pub fn hidden_found_groups(&self) -> Vec<GroupConfig> {
        self.derived_groups(true)
    }

    /// The first provider and model behind a found-group ref, while found
    /// groups are off: a request for one goes to its model from the
    /// first provider serving it, so an agent set to the group keeps
    /// working, on one provider (the reference's `AutoStandIn`).
    pub fn auto_stand_in(&self, reference: &str) -> Option<(String, String)> {
        if !self.no_auto_groups {
            return None;
        }
        let key = if let Some(id) = reference.strip_prefix("group/") {
            // A group the user wrote with the id serves as itself, never
            // as a stand-in.
            if self.group.iter().any(|g| g.id == id) {
                return None;
            }
            self.found_seats()
                .into_iter()
                .find(|(k, _)| format!("auto-{}", auto_slug(k)) == id)
                .map(|(k, _)| k)?
        } else if self.auto_refs_on() {
            reference.strip_prefix("auto/").map(same_model)?
        } else {
            return None;
        };
        self.found_seats()
            .into_iter()
            .find(|(k, _)| k == &key)
            .and_then(|(_, seats)| seats.into_iter().next())
    }

    /// Every model the providers serve, in provider order, keyed by the
    /// id vendors agree on, with its seats: one per provider naming it
    /// however it spells it, retired models skipped. The display name is
    /// the first seat's spelling.
    fn found_seats(&self) -> Vec<(String, Vec<(String, String)>)> {
        let now = std::time::SystemTime::now();
        let mut order: Vec<String> = Vec::new();
        let mut by: std::collections::BTreeMap<String, Vec<(String, String)>> =
            std::collections::BTreeMap::new();
        for p in &self.provider {
            for m in &p.models {
                if m.is_empty() || crate::retired::is_retired(&p.id, m, now) {
                    continue;
                }
                let key = same_model(m);
                let seats = by.entry(key.clone()).or_default();
                if !seats.iter().any(|(pid, _)| pid == &p.id) {
                    if seats.is_empty() {
                        order.push(key.clone());
                    }
                    seats.push((p.id.clone(), m.clone()));
                }
            }
        }
        order
            .into_iter()
            .map(|m| {
                let seats = by.remove(&m).unwrap_or_default();
                (m, seats)
            })
            .collect()
    }

    /// Every group magpie composed, before hiding: the found ones plus the
    /// fixed category groups (`llm`, `embedding`, `rerank`, `ocr`) whose
    /// routes come from each provider's matching model list. `hidden_only`
    /// keeps just the removed ones.
    fn derived_groups(&self, hidden_only: bool) -> Vec<GroupConfig> {
        let mut out = Vec::new();
        if !self.no_auto_groups {
            for (key, seats) in self.found_seats() {
                if seats.len() < 2 {
                    continue;
                }
                let id = format!("auto-{}", auto_slug(&key));
                if self.group.iter().any(|g| g.id == id) {
                    continue;
                }
                let hidden = self.hidden_auto_groups.iter().any(|h| h == &id);
                if hidden != hidden_only {
                    continue;
                }
                out.push(GroupConfig {
                    id,
                    name: seats[0].1.clone(),
                    routes: seats
                        .iter()
                        .map(|(pid, model)| format!("{pid}/{model}"))
                        .collect(),
                    rules: Vec::new(),
                    classifier: String::new(),
                    effort: String::new(),
                    levels: Vec::new(),
                    pick: String::new(),
                    auto: true,
                    weights: Vec::new(),
                    routing: RoutingPolicy::default(),
                    first_token_timeout_ms: 0,
                    affinity: Affinity::default(),
                    patience_s: None,
                });
            }
        }
        let now = std::time::SystemTime::now();
        for id in ["llm", "embedding", "rerank", "ocr", "image"] {
            if self.group.iter().any(|g| g.id == id) {
                continue;
            }
            let hidden = self.hidden_auto_groups.iter().any(|h| h == id);
            if hidden != hidden_only {
                continue;
            }
            let mut routes = Vec::new();
            for p in &self.provider {
                let listed: &[String] = match id {
                    "llm" => &p.models,
                    "embedding" => &p.embeddings,
                    "rerank" => &p.rerankers,
                    "ocr" => &p.ocrs,
                    _ => &p.images,
                };
                for model in listed {
                    if model.is_empty() {
                        continue;
                    }
                    if id == "llm" && crate::retired::is_retired(&p.id, model, now) {
                        continue;
                    }
                    let route = format!("{}/{}", p.id, model);
                    if !routes.iter().any(|seen| seen == &route) {
                        routes.push(route);
                    }
                }
            }
            out.push(GroupConfig {
                id: id.to_owned(),
                name: String::new(),
                routes,
                rules: Vec::new(),
                classifier: String::new(),
                effort: String::new(),
                levels: Vec::new(),
                pick: String::new(),
                auto: true,
                weights: Vec::new(),
                routing: RoutingPolicy::default(),
                first_token_timeout_ms: 0,
                affinity: Affinity::default(),
                patience_s: None,
            });
        }
        out
    }

    /// The cooldown to apply after a provider key is quota-limited or rate
    /// limited. A provider override wins over the gateway-wide default.
    pub fn key_cooldown_for(&self, provider: &ProviderConfig) -> Duration {
        Duration::from_millis(provider.key_cooldown_ms.unwrap_or(self.key_cooldown_ms))
    }

    /// Resolve a model name to (upstream, upstream model name).
    ///
    /// `group/<id>` resolves the first usable route in that group.
    /// `deepseek/deepseek-chat` routes by provider id; a bare name matches
    /// a provider's `models` list, else the default provider, else the
    /// first provider there is.
    pub fn resolve(&self, model: &str) -> Option<(&ProviderConfig, String)> {
        if let Some(id) = model.strip_prefix("group/") {
            if let Some(group) = self.group(id) {
                return group
                    .routes
                    .iter()
                    .find_map(|route| self.resolve_provider(&self.member_effort(route).0));
            }
            // While found groups are off, a request for one goes to its
            // model from the first provider serving it (the reference's
            // `AutoStandIn`).
            let (pid, m) = self.auto_stand_in(model)?;
            return self.resolve_provider(&format!("{pid}/{m}"));
        }
        if let Some(rest) = model.strip_prefix("auto/")
            && self.auto_refs_on()
        {
            // A found ref names a found group or nothing: hidden and
            // single-seat models don't route under it.
            if let Some(group) = self.found_group(rest) {
                return group
                    .routes
                    .iter()
                    .find_map(|route| self.resolve_provider(&self.member_effort(route).0));
            }
            let (pid, m) = self.auto_stand_in(model)?;
            return self.resolve_provider(&format!("{pid}/{m}"));
            // Otherwise a provider id'd `auto` may serve it as its own
            // model: resolve below as provider/model.
        }
        self.resolve_provider(model)
    }

    /// Split a group route into the model it names and the effort fixed on
    /// it (`""` for none): `mock/m:high` is mock/m at high. Only a last
    /// part that is a level's name counts, and only when the whole route
    /// isn't a model the provider lists — a model's own id may carry a
    /// colon (`openrouter/…:free`, `qwen:7b`). The effort is the tail
    /// lowercased (the reference's `MemberEffort`, through the levels lite
    /// asks for).
    pub fn member_effort(&self, route: &str) -> (String, String) {
        let Some(colon) = route.rfind(':') else {
            return (route.to_owned(), String::new());
        };
        if colon == 0 {
            return (route.to_owned(), String::new());
        }
        let level = route[colon + 1..].to_ascii_lowercase();
        if magpie_core::effort::Effort::parse(&level).is_none() {
            return (route.to_owned(), String::new());
        }
        if let Some((pid, rest)) = route.split_once('/')
            && self.provider(pid).is_some_and(|p| p.serves(rest))
        {
            return (route.to_owned(), String::new());
        }
        (route[..colon].to_owned(), level)
    }

    /// Resolve a group route to (upstream, upstream model name, fixed
    /// effort): the vendor is asked for the model's own id, while the
    /// effort rides the route for the send.
    pub fn resolve_member(&self, route: &str) -> Option<(&ProviderConfig, String, String)> {
        let (base, effort) = self.member_effort(route);
        self.resolve_provider(&base).map(|(p, m)| (p, m, effort))
    }

    /// The per-route free flags of a group, parallel to its routes, as the
    /// `free_first` routing and the console read them.
    pub fn member_frees(&self, group: &GroupConfig) -> Vec<bool> {
        group
            .routes
            .iter()
            .map(|route| self.member_is_free(route))
            .collect()
    }

    /// Whether the member a group route names serves its model free, as the
    /// user declared it: the `free_first` routing spends those seats first.
    /// A route naming no known provider is not free, which keeps it with
    /// the paid tier exactly as the reference does for an unknown model.
    pub fn member_is_free(&self, route: &str) -> bool {
        let (base, _) = self.member_effort(route);
        self.resolve_provider(&base)
            .is_some_and(|(provider, model)| provider.free_model(&model))
    }

    /// Spell a group's members the way sending parses them, before
    /// validation: each route trimmed, a fixed effort lowercased
    /// (`mock/m:HIGH` is `mock/m:high`). Rules name their member as
    /// written, effort and all, so rules stay exact.
    pub fn clean_member_efforts(&self, group: &mut GroupConfig) {
        for route in &mut group.routes {
            let trimmed = route.trim().to_owned();
            let (base, effort) = self.member_effort(&trimmed);
            *route = if effort.is_empty() {
                base
            } else {
                format!("{base}:{effort}")
            };
        }
        let trimmed = group.pick.trim().to_owned();
        let (base, effort) = self.member_effort(&trimmed);
        group.pick = if effort.is_empty() {
            base
        } else {
            format!("{base}:{effort}")
        };
    }

    /// Resolve an ordinary provider/model or bare model reference.
    fn resolve_provider(&self, model: &str) -> Option<(&ProviderConfig, String)> {
        if let Some((pid, rest)) = model.split_once('/') {
            return self.provider(pid).map(|p| (p, rest.to_owned()));
        }
        for p in &self.provider {
            if p.serves(model) {
                return Some((p, model.to_owned()));
            }
        }
        if let Some(p) = self.provider(&self.default_provider) {
            return Some((p, model.to_owned()));
        }
        self.provider.first().map(|p| (p, model.to_owned()))
    }

    /// Resolve a retrieval or image-generation model reference for
    /// `/v1/embeddings`, `/v1/rerank`, `/v1/ocr` or `/v1/images/generations`.
    /// Unlike a chat ask, a bare id only names a listed model — embeddings,
    /// rerankers, ocrs or images per `kind` — and never falls back to the
    /// default provider. `group/<id>` returns all matching routes in order
    /// so the gateway can failover across providers; `provider/model` names
    /// the provider's model as written.
    pub fn resolve_retrieval_candidates(
        &self,
        model: &str,
        kind: crate::serves::Serves,
    ) -> Vec<(&ProviderConfig, String)> {
        if let Some(id) = model.strip_prefix("group/")
            && let Some(group) = self.group(id)
        {
            if group.routing == RoutingPolicy::Manual {
                let picked = if !group.pick.is_empty() {
                    group.pick.as_str()
                } else {
                    group.routes.first().map(String::as_str).unwrap_or("")
                };
                let member = self.member_effort(picked).0;
                if let Some((pid, rest)) = member.split_once('/')
                    && let Some(provider) = self.provider(pid)
                    && provider.lists_retrieval(rest, kind)
                {
                    return vec![(provider, rest.to_owned())];
                }
                return Vec::new();
            }
            return group
                .routes
                .iter()
                .filter_map(|route| {
                    let member = self.member_effort(route).0;
                    let (pid, rest) = member.split_once('/')?;
                    let provider = self.provider(pid)?;
                    provider
                        .lists_retrieval(rest, kind)
                        .then(|| (provider, rest.to_owned()))
                })
                .collect();
        }
        if let Some((pid, rest)) = model.split_once('/') {
            let Some(provider) = self.provider(pid) else {
                return Vec::new();
            };
            return provider
                .lists_retrieval(rest, kind)
                .then(|| vec![(provider, rest.to_owned())])
                .unwrap_or_default();
        }
        let mut out = Vec::new();
        for p in &self.provider {
            if p.lists_retrieval(model, kind) {
                out.push((p, model.to_owned()));
            }
        }
        out
    }

    /// Resolve the primary retrieval/image model reference.
    pub fn resolve_retrieval(
        &self,
        model: &str,
        kind: crate::serves::Serves,
    ) -> Option<(&ProviderConfig, String)> {
        self.resolve_retrieval_candidates(model, kind)
            .into_iter()
            .next()
    }

    /// Every model the catalog lists, as agents pick them (`provider/model`
    /// or `group/<id>`).
    pub fn catalog(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let auto = self.auto_groups();
        for g in self.group.iter().chain(
            auto.iter()
                .filter(|g| !is_retrieval_group(&g.id) && !g.routes.is_empty()),
        ) {
            out.push((self.group_public_ref(g), g.label().to_owned()));
        }
        for p in &self.provider {
            for m in &p.models {
                // A model its vendor answered with a retirement leaves the
                // lists for that provider only, until it answers again or
                // the retirement week passes (crates/gateway/src/retired.rs).
                if crate::retired::is_retired(&p.id, m, std::time::SystemTime::now()) {
                    continue;
                }
                out.push((format!("{}/{}", p.id, m), p.label().to_owned()));
            }
        }
        out
    }
}

/// The config file's platform path (`%APPDATA%\magpie-lite\config.toml` on
/// Windows, `~/.config/magpie-lite/config.toml` elsewhere).
pub fn config_path() -> anyhow::Result<PathBuf> {
    let dir = dirs::config_dir()
        .ok_or_else(|| anyhow::anyhow!("cannot find the user config directory"))?
        .join("magpie-lite");
    Ok(dir.join("config.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_deadlines_default_round_trip_and_appear_in_secret_free_snapshot() {
        let mut config: Config = toml::from_str("port = 3426").unwrap();
        assert_eq!(config.stream_first_content_timeout_ms, 600_000);
        assert_eq!(config.stream_idle_timeout_ms, 300_000);
        assert_eq!(config.stream_progress_timeout_ms, 0);
        assert_eq!(config.stream_keepalive_interval_ms, 15_000);
        assert_eq!(config.stream_keepalive_max_silence_ms, 300_000);
        assert_eq!(config.stream_responses_hold_timeout_ms, 240_000);
        config.stream_first_content_timeout_ms = 0;
        config.stream_idle_timeout_ms = 1234;
        config.stream_progress_timeout_ms = 2345;
        config.stream_keepalive_interval_ms = 0;
        config.stream_keepalive_max_silence_ms = 5678;
        config.stream_responses_hold_timeout_ms = 890;
        let encoded = toml::to_string(&config).unwrap();
        let restored: Config = toml::from_str(&encoded).unwrap();
        let snapshot = restored.snapshot();
        assert_eq!(snapshot.stream_first_content_timeout_ms, 0);
        assert_eq!(snapshot.stream_idle_timeout_ms, 1234);
        assert_eq!(snapshot.stream_progress_timeout_ms, 2345);
        assert_eq!(snapshot.stream_keepalive_interval_ms, 0);
        assert_eq!(snapshot.stream_keepalive_max_silence_ms, 5678);
        assert_eq!(snapshot.stream_responses_hold_timeout_ms, 890);
    }

    #[test]
    fn context_windows_round_trip_are_exposed_and_absent_by_default() {
        let legacy: ProviderConfig = toml::from_str(
            r#"id = "legacy"
protocol = "chat"
base_url = "http://127.0.0.1:1/v1"
"#,
        )
        .unwrap();
        assert!(legacy.contexts.is_empty());
        assert_eq!(legacy.window_of("unknown"), 0);

        let mut provider = legacy;
        provider.contexts.insert("small".into(), 200_000);
        provider.contexts.insert("large".into(), 1_000_000);
        assert_eq!(provider.window_of("small"), 200_000);

        let encoded = toml::to_string(&provider).unwrap();
        assert!(encoded.contains("small = 200000"), "{encoded}");
        let restored: ProviderConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(restored.contexts, provider.contexts);

        let config = Config {
            provider: vec![restored],
            ..Config::default()
        };
        let snapshot = config.snapshot();
        assert_eq!(
            snapshot.providers[0].contexts.get("large"),
            Some(&1_000_000)
        );
    }

    #[test]
    fn context_windows_refuse_a_zero_an_empty_id_and_whitespace() {
        let mut provider = ProviderConfig {
            id: "mock".into(),
            name: String::new(),
            protocol: Protocol::Chat,
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: "key".into(),
            api_keys: Vec::new(),
            models: vec!["mock".into()],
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
        assert!(provider.validate().is_ok());

        for (model, window) in [("", 1000), ("has space", 1000), ("mock", 0)] {
            provider.contexts.clear();
            provider.contexts.insert(model.into(), window);
            assert!(
                provider.validate().is_err(),
                "{model:?}={window} should be refused"
            );
        }
    }

    #[test]
    fn max_outputs_round_trip_and_refuse_a_zero_an_empty_id_and_whitespace() {
        let mut provider = ProviderConfig {
            id: "mock".into(),
            name: String::new(),
            protocol: Protocol::Chat,
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: "key".into(),
            api_keys: Vec::new(),
            models: vec!["mock".into()],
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
        assert_eq!(provider.output_of("unknown"), 0);
        provider.outputs.insert("small".into(), 8192);
        assert_eq!(provider.output_of("small"), 8192);
        assert!(provider.validate().is_ok());

        let encoded = toml::to_string(&provider).unwrap();
        assert!(encoded.contains("small = 8192"), "{encoded}");
        let restored: ProviderConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(restored.outputs, provider.outputs);

        for (model, limit) in [("", 1000), ("has space", 1000), ("mock", 0)] {
            provider.outputs.clear();
            provider.outputs.insert(model.into(), limit);
            assert!(
                provider.validate().is_err(),
                "{model:?}={limit} should be refused"
            );
        }
    }

    #[test]
    fn api_key_pool_keeps_the_legacy_singular_key() {
        let provider = ProviderConfig {
            id: "mock".into(),
            name: String::new(),
            protocol: Protocol::Chat,
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: "legacy-key".into(),
            api_keys: Vec::new(),
            models: Vec::new(),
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

        assert_eq!(provider.api_key_pool(), vec!["legacy-key".to_owned()]);
    }

    #[test]
    fn provider_capabilities_are_backward_compatible_and_round_trip() {
        let legacy: ProviderConfig = toml::from_str(
            r#"id = "legacy"
protocol = "chat"
base_url = "http://127.0.0.1:1/v1"
"#,
        )
        .unwrap();
        assert_eq!(legacy.capabilities, ProviderCapabilities::default());

        let configured = ProviderCapabilities {
            supported_protocols: vec![Protocol::Chat, Protocol::Responses],
            streaming: Some(true),
            tools: Some(false),
            vision: Some(true),
        };
        let provider = ProviderConfig {
            id: "multi".into(),
            name: String::new(),
            protocol: Protocol::Chat,
            capabilities: configured.clone(),
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: String::new(),
            api_keys: Vec::new(),
            models: Vec::new(),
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
        let encoded = toml::to_string(&provider).unwrap();
        assert!(encoded.contains("supported_protocols = [\"chat\", \"responses\"]"));
        assert_eq!(
            toml::from_str::<ProviderConfig>(&encoded)
                .unwrap()
                .capabilities,
            configured
        );
    }

    #[test]
    fn provider_capabilities_validate_protocol_membership_and_duplicates() {
        let mut provider = ProviderConfig {
            id: "mock".into(),
            name: String::new(),
            protocol: Protocol::Chat,
            capabilities: ProviderCapabilities {
                supported_protocols: vec![Protocol::Responses],
                ..Default::default()
            },
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: String::new(),
            api_keys: Vec::new(),
            models: Vec::new(),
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
        assert!(provider.validate().is_err());
        provider.capabilities.supported_protocols = vec![Protocol::Chat, Protocol::Chat];
        assert!(provider.validate().is_err());
        provider.capabilities.supported_protocols = vec![Protocol::Chat, Protocol::Responses];
        assert!(provider.validate().is_ok());
    }

    #[test]
    fn provider_snapshot_defaults_empty_protocol_metadata_and_stays_secret_free() {
        let mut config = Config::default();
        config.provider.push(ProviderConfig {
            id: "mock".into(),
            name: String::new(),
            protocol: Protocol::Anthropic,
            capabilities: ProviderCapabilities::default(),
            base_url: "http://127.0.0.1:1".into(),
            api_key: "super-secret".into(),
            api_keys: Vec::new(),
            models: Vec::new(),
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
        });
        let snapshot = config.snapshot();
        assert_eq!(
            snapshot.providers[0].capabilities.supported_protocols,
            vec![Protocol::Anthropic]
        );
        assert_eq!(snapshot.providers[0].capabilities.streaming, None);
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains("super-secret"));
    }

    #[test]
    fn key_rotation_preserves_configured_slots() {
        let rotator = KeyRotator::default();
        let keys = vec!["one".to_owned(), "two".to_owned()];

        assert_eq!(
            rotator.rotate("mock", 0, &keys),
            vec![(0, "one".to_owned()), (1, "two".to_owned())]
        );
        assert_eq!(
            rotator.rotate("mock", 0, &keys),
            vec![(1, "two".to_owned()), (0, "one".to_owned())]
        );
    }

    #[test]
    fn newer_key_generation_is_not_reset_by_a_stale_request() {
        let rotator = KeyRotator::default();
        let old = vec![
            "old-one".to_owned(),
            "old-two".to_owned(),
            "old-three".to_owned(),
        ];
        let new = vec!["new-one".to_owned(), "new-two".to_owned()];
        rotator.rotate("mock", 1, &old);
        rotator.rotate("mock", 1, &old);
        rotator.cool_down("mock", 1, 0, Duration::from_secs(60));
        assert_eq!(
            rotator.rotate("mock", 2, &new)[0],
            (0, "new-one".to_owned())
        );
        rotator.cool_down("mock", 2, 0, Duration::from_secs(60));
        rotator.rotate("mock", 1, &old);
        rotator.cool_down("mock", 1, 1, Duration::from_secs(60));
        assert_eq!(
            rotator.rotate("mock", 2, &new),
            vec![(1, "new-two".to_owned())]
        );
        let mut config = cooldown_config();
        config.provider[0].key_generation = 2;
        assert_eq!(rotator.cooldown_snapshot(&config)["mock"].len(), 1);
        assert!(rotator.cooldown_snapshot(&Config::default()).is_empty());
    }

    #[test]
    fn key_cooldown_hides_a_slot_until_it_expires() {
        let rotator = KeyRotator::default();
        let keys = vec!["one".to_owned(), "two".to_owned()];
        rotator.rotate("mock", 0, &keys);
        rotator.rotate("mock", 0, &keys);
        rotator.cool_down("mock", 0, 0, Duration::from_millis(20));

        assert_eq!(
            rotator.rotate("mock", 0, &keys),
            vec![(1, "two".to_owned())]
        );

        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            rotator.rotate("mock", 0, &keys),
            vec![(1, "two".to_owned()), (0, "one".to_owned())]
        );
    }

    #[test]
    fn cooldown_snapshot_reports_slots_and_expires_them() {
        let rotator = KeyRotator::default();
        rotator.cool_down("mock", 0, 0, Duration::from_millis(80));

        let snapshot = rotator.cooldown_snapshot(&cooldown_config());
        let slot = &snapshot["mock"]["0"];
        assert!(slot.remaining_ms > 0 && slot.remaining_ms <= 80);
        assert!(slot.until_unix_ms >= unix_now_ms());

        std::thread::sleep(Duration::from_millis(100));
        assert!(rotator.cooldown_snapshot(&cooldown_config()).is_empty());
    }

    #[test]
    fn weighting_spreads_a_provider_pool_by_each_keys_share() {
        let rotator = KeyRotator::default();
        let keys = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let weights = [3u32, 1, 4];
        let picks = || {
            rotator
                .rotate_routed("mock", 0, RoutingPolicy::Weighted, &keys, &weights)
                .into_iter()
                .map(|(slot, _)| slot)
                .collect::<Vec<_>>()
        };

        let mut firsts = Vec::new();
        for _ in 0..8 {
            firsts.push(picks()[0]);
        }
        // Every round of 8 keeps the 3 : 1 : 4 ratio exactly, not just on
        // average, and the heaviest key never takes three in a row while a
        // lighter one is ready.
        assert_eq!(firsts.iter().filter(|slot| **slot == 0).count(), 3);
        assert_eq!(firsts.iter().filter(|slot| **slot == 1).count(), 1);
        assert_eq!(firsts.iter().filter(|slot| **slot == 2).count(), 4);
        assert!(
            !firsts.windows(3).any(|window| window == [2, 2, 2]),
            "the heavy key ran three times: {firsts:?}"
        );
    }

    #[test]
    fn a_cooling_key_is_hidden_and_the_rest_share_its_weight() {
        let rotator = KeyRotator::default();
        let keys = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let weights = [3u32, 1, 4];
        rotator.cool_down("mock", 0, 2, Duration::from_secs(60));

        let mut firsts = Vec::new();
        for _ in 0..4 {
            let order = rotator.rotate_routed("mock", 0, RoutingPolicy::Weighted, &keys, &weights);
            // The cooling key is left out entirely while others are healthy,
            // matching how the pool already hides a key in cooldown.
            assert!(order.iter().all(|(slot, _)| *slot != 2));
            firsts.push(order[0].0);
        }
        assert_eq!(firsts.iter().filter(|slot| **slot == 0).count(), 3);
        assert_eq!(firsts.iter().filter(|slot| **slot == 1).count(), 1);
    }

    #[test]
    fn least_used_puts_the_lightest_key_first_and_a_wake_clears_its_rest() {
        let rotator = KeyRotator::default();
        let keys = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let order = || {
            rotator
                .rotate_routed("mock", 0, RoutingPolicy::Usage, &keys, &[])
                .into_iter()
                .map(|(slot, _)| slot)
                .collect::<Vec<_>>()
        };

        rotator.record_served("mock", 0, 0, 5000);
        rotator.record_served("mock", 0, 2, 10);
        assert_eq!(order(), vec![1, 2, 0]);

        // A key that answered with no reported usage still counts as serving
        // one request, so it keeps its place ahead of a key that never ran.
        rotator.cool_down("mock", 0, 1, Duration::from_secs(60));
        rotator.record_served("mock", 0, 1, 0);
        assert_eq!(order(), vec![1, 2, 0]);
    }

    #[test]
    fn provider_routing_policy_parses_weight_and_roundtrips_serde() {
        assert_eq!("weight".parse(), Ok(RoutingPolicy::Weighted));
        assert_eq!("weighted".parse(), Ok(RoutingPolicy::Weighted));
        assert_eq!(RoutingPolicy::Weighted.as_str(), "weight");
        assert_eq!(
            serde_json::to_string(&RoutingPolicy::Weighted).unwrap(),
            "\"weight\""
        );
        assert_eq!(
            serde_json::from_str::<RoutingPolicy>("\"weight\"").unwrap(),
            RoutingPolicy::Weighted
        );
        assert!("pace".parse::<RoutingPolicy>().is_err());
    }

    #[test]
    fn a_manual_pick_names_a_route_or_a_bare_model_id() {
        fn picked_group(routes: &[&str], pick: &str) -> GroupConfig {
            GroupConfig {
                id: "g".into(),
                name: String::new(),
                routes: routes.iter().map(|route| route.to_string()).collect(),
                rules: Vec::new(),
                classifier: String::new(),
                effort: String::new(),
                levels: Vec::new(),
                pick: pick.into(),
                auto: false,
                weights: Vec::new(),
                routing: RoutingPolicy::Manual,
                first_token_timeout_ms: 0,
                affinity: Default::default(),
                patience_s: None,
            }
        }
        let group = picked_group(&["a/one", "b/two"], "");
        // An exact route, cased any way, and a bare model id one member
        // has: writes resolve, reads stay lenient.
        assert_eq!(group.pick_member("b/two").unwrap(), "b/two");
        assert_eq!(group.pick_member("B/TWO").unwrap(), "b/two");
        assert_eq!(group.pick_member(" two ").unwrap(), "b/two");
        // Unknown and ambiguous names are refused at write time.
        assert!(group.pick_member("ghost").is_err());
        let same = picked_group(&["a/same", "b/same"], "");
        assert!(same.pick_member("same").is_err());
        // But reading stays lenient: a stale pick falls back, a bare one
        // resolves, and a manual group without one takes its first route.
        let mut stale = picked_group(&["a/one", "b/two"], "ghost");
        stale.validate().unwrap();
        assert_eq!(stale.pick, "a/one");
        let mut bare = picked_group(&["a/one", "b/two"], "two");
        bare.validate().unwrap();
        assert_eq!(bare.pick, "b/two");
        let mut manual = picked_group(&["a/one", "b/two"], "");
        manual.validate().unwrap();
        assert_eq!(manual.pick, "a/one");
        // Routed otherwise the stale pick just clears, kept for next time
        // only while it names a member.
        let mut order = picked_group(&["a/one", "b/two"], "ghost");
        order.routing = RoutingPolicy::Order;
        order.validate().unwrap();
        assert!(order.pick.is_empty());
        let mut kept = picked_group(&["a/one", "b/two"], "b/two");
        kept.routing = RoutingPolicy::Order;
        kept.validate().unwrap();
        assert_eq!(kept.pick, "b/two");
    }

    #[test]
    fn provider_weights_are_bounded_and_parallel_to_the_pool() {
        let mut provider = cooldown_config().provider.remove(0);
        provider.api_keys = vec!["one".to_owned(), "two".to_owned()];
        // A missing tail weighs nothing here and is treated as 1 by callers.
        provider.weights = vec![3];
        assert!(provider.validate().is_ok());
        assert_eq!(provider.key_weights(), vec![3, 0]);

        provider.weights = vec![0, MAX_KEY_WEIGHT + 1];
        assert!(provider.validate().is_err());

        provider.weights = vec![1, 1, 1];
        assert!(provider.validate().is_err());
    }

    #[test]
    fn per_key_concurrency_overrides_bound_and_resolve() {
        let mut provider = cooldown_config().provider.remove(0);
        provider.api_keys = vec!["one".to_owned(), "two".to_owned()];
        provider.max_concurrency = Some(2);
        // A missing tail takes the provider's limit; an unknown key too.
        provider.key_limits = vec![1];
        assert!(provider.validate().is_ok());
        assert_eq!(provider.lane_limit_for_key("one"), 1);
        assert_eq!(provider.lane_limit_for_key("two"), 2);
        assert_eq!(provider.lane_limit_for_key("missing"), 2);
        assert_eq!(provider.key_lane_limits(), vec![1, 2]);

        // An explicit zero lifts the provider's limit off that key.
        provider.key_limits = vec![1, 0];
        assert!(provider.validate().is_ok());
        assert_eq!(provider.lane_limit_for_key("two"), 0);
        assert_eq!(provider.key_lane_limits(), vec![1, 0]);

        provider.key_limits = vec![1, MAX_KEY_LIMIT + 1];
        assert!(provider.validate().is_err());

        provider.key_limits = vec![1, 1, 1];
        assert!(provider.validate().is_err());
    }

    fn cooldown_config() -> Config {
        Config {
            provider: vec![ProviderConfig {
                id: "mock".into(),
                name: String::new(),
                protocol: Protocol::Chat,
                base_url: "http://localhost/v1".into(),
                api_key: String::new(),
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
            }],
            ..Default::default()
        }
    }

    fn unix_now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    #[test]
    fn config_snapshot_is_route_metadata_without_secrets() {
        let mut config = Config {
            default_provider: "mock".into(),
            hidden_auto_groups: Vec::new(),
            no_auto_groups: false,
            key_cooldown_ms: 60_000,
            ..Config::default()
        };
        config.provider.push(ProviderConfig {
            id: "mock".into(),
            name: "Mock Provider".into(),
            protocol: Protocol::Chat,
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: String::new(),
            api_keys: vec!["secret-one".into(), "secret-two".into()],
            models: vec!["mock-model".into()],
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
            key_cooldown_ms: Some(1_200),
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
        });
        config.group.push(GroupConfig {
            id: "daily".into(),
            name: "Daily coding".into(),
            routes: vec!["mock/mock-model".into(), "backup/other".into()],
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

        let snapshot = config.snapshot();
        assert_eq!(snapshot.default_provider, "mock");
        assert_eq!(snapshot.providers.len(), 1);
        let provider = &snapshot.providers[0];
        assert_eq!(provider.id, "mock");
        assert_eq!(provider.name, "Mock Provider");
        assert_eq!(provider.protocol, Protocol::Chat);
        assert_eq!(provider.key_count, 2);
        assert_eq!(provider.key_cooldown_ms, 1_200);
        assert_eq!(provider.affinity, Affinity::Auto);
        assert_eq!(snapshot.groups[0].id, "daily");
        assert_eq!(snapshot.groups[0].routes.len(), 2);
        assert_eq!(snapshot.groups[0].affinity, Affinity::Auto);

        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains("secret-one"));
        assert!(!json.contains("secret-two"));
        assert!(!json.contains("magpie-lite"));
    }
    #[test]
    fn group_validation_allows_distinct_models_from_one_provider() {
        let mut group = GroupConfig {
            id: "same-provider".into(),
            name: String::new(),
            routes: vec!["mock/model-a".into(), "mock/model-b".into()],
            rules: Vec::new(),
            classifier: String::new(),
            effort: String::new(),
            levels: Vec::new(),
            pick: String::new(),
            auto: false,
            weights: Vec::new(),
            routing: RoutingPolicy::Order,
            first_token_timeout_ms: 0,
            affinity: Default::default(),
            patience_s: None,
        };

        assert!(group.validate().is_ok());
    }

    #[test]
    fn group_patience_defaults_and_clamps() {
        let group = GroupConfig {
            id: "g".into(),
            name: String::new(),
            routes: vec!["a/one".into()],
            rules: Vec::new(),
            classifier: String::new(),
            effort: String::new(),
            levels: Vec::new(),
            pick: String::new(),
            auto: false,
            weights: Vec::new(),
            routing: RoutingPolicy::Order,
            first_token_timeout_ms: 0,
            affinity: Default::default(),
            patience_s: None,
        };
        // Unset takes the reference default: a minute of re-asking.
        assert_eq!(group.patience(), std::time::Duration::from_secs(60));
        // A negative takes none: the first round's refusals stand.
        let mut group = group;
        group.patience_s = Some(-1);
        assert_eq!(group.patience(), std::time::Duration::ZERO);
        group.patience_s = Some(0);
        assert_eq!(group.patience(), std::time::Duration::ZERO);
        group.patience_s = Some(30);
        assert_eq!(group.patience(), std::time::Duration::from_secs(30));
        // Above the longest takes the longest.
        group.patience_s = Some(1_000);
        assert_eq!(group.patience(), std::time::Duration::from_secs(240));
    }

    #[test]
    fn group_routing_policy_parses_aliases_and_defaults_to_order() {
        assert_eq!(RoutingPolicy::default(), RoutingPolicy::Order);
        assert_eq!("round_robin".parse(), Ok(RoutingPolicy::Rotate));
        assert_eq!("least_used".parse(), Ok(RoutingPolicy::Usage));
        assert_eq!(RoutingPolicy::Rotate.as_str(), "rotate");
        let group: GroupConfig = toml::from_str(
            r#"id = "daily"
routes = ["mock/model"]
"#,
        )
        .unwrap();
        assert_eq!(group.routing, RoutingPolicy::Order);
        assert_eq!(group.first_token_timeout_ms, 0);
        assert_eq!(group.affinity, Affinity::Auto);
        let mut configured = group;
        configured.first_token_timeout_ms = 1234;
        configured.affinity = Affinity::Session;
        let encoded = toml::to_string(&configured).unwrap();
        let decoded: GroupConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.first_token_timeout_ms, 1234);
        assert_eq!(decoded.affinity, Affinity::Session);
    }

    #[test]
    fn affinity_parses_aliases_and_roundtrips_provider_and_group_config() {
        assert_eq!("".parse(), Ok(Affinity::Auto));
        assert_eq!("auto".parse(), Ok(Affinity::Auto));
        assert_eq!("session".parse(), Ok(Affinity::Session));
        assert_eq!("turn".parse(), Ok(Affinity::Turn));
        assert_eq!("off".parse(), Ok(Affinity::Off));
        assert!("forever".parse::<Affinity>().is_err());
        assert_eq!(Affinity::Session.as_str(), "session");

        let provider: ProviderConfig = toml::from_str(
            r#"id = "mock"
protocol = "chat"
base_url = "http://127.0.0.1:1/v1"
affinity = "turn"
"#,
        )
        .unwrap();
        assert_eq!(provider.affinity, Affinity::Turn);
        let restored: ProviderConfig =
            toml::from_str(&toml::to_string(&provider).unwrap()).unwrap();
        assert_eq!(restored.affinity, Affinity::Turn);

        let group: GroupConfig = toml::from_str(
            r#"id = "daily"
routes = ["mock/model"]
affinity = "session"
"#,
        )
        .unwrap();
        assert_eq!(group.affinity, Affinity::Session);
        assert_eq!(
            toml::from_str::<GroupConfig>(&toml::to_string(&group).unwrap())
                .unwrap()
                .affinity,
            Affinity::Session
        );
    }

    #[test]
    fn affinity_survives_a_full_config_save_and_load() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let mut config = Config {
            default_provider: "mock".into(),
            hidden_auto_groups: Vec::new(),
            no_auto_groups: false,
            ..Config::default()
        };
        config.provider.push(ProviderConfig {
            id: "mock".into(),
            name: "Mock".into(),
            protocol: Protocol::Chat,
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: "secret".into(),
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
            affinity: Affinity::Session,
            max_concurrency: None,
            max_rpm: None,
            queue_limit: None,
            queue_wait_s: None,
            icon: String::new(),
            key_generation: 0,
            pin_upstream: false,
            key_limits: Vec::new(),
        });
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
            routing: RoutingPolicy::Order,
            first_token_timeout_ms: 0,
            affinity: Affinity::Turn,
            patience_s: None,
        });
        config.save(&path).unwrap();
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded.provider[0].affinity, Affinity::Session);
        assert_eq!(loaded.group[0].affinity, Affinity::Turn);
        let snapshot = loaded.snapshot();
        assert_eq!(snapshot.providers[0].affinity, Affinity::Session);
        assert_eq!(snapshot.groups[0].affinity, Affinity::Turn);
    }

    #[test]
    fn free_first_spends_declared_free_routes_before_paid_ones() {
        let scheduler = KeyRotator::default();
        let routes = vec![
            "paid/one".to_owned(),
            "free/two".to_owned(),
            "paid/three".to_owned(),
            "free/four".to_owned(),
        ];
        // Free seats keep their listed order inside the free tier, and so
        // do the paid ones; the scheduler takes no state, so asking twice
        // answers the same (the reference's `FreeFirst`).
        let free = [false, true, false, true];
        let expected = vec![
            (1, "free/two".to_owned()),
            (3, "free/four".to_owned()),
            (0, "paid/one".to_owned()),
            (2, "paid/three".to_owned()),
        ];
        assert_eq!(
            scheduler.group_order("daily", RoutingPolicy::FreeFirst, &routes, &[], "", &free),
            expected
        );
        assert_eq!(
            scheduler.group_order("daily", RoutingPolicy::FreeFirst, &routes, &[], "", &free),
            expected
        );
        // A pool with nothing declared free behaves as ordered.
        assert_eq!(
            scheduler
                .group_order("none", RoutingPolicy::FreeFirst, &routes, &[], "", &[])
                .iter()
                .map(|(index, _)| *index)
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 3]
        );
        // A shorter declaration list treats the rest as paid.
        assert_eq!(
            scheduler
                .group_order(
                    "short",
                    RoutingPolicy::FreeFirst,
                    &routes,
                    &[],
                    "",
                    &[false, true]
                )
                .iter()
                .map(|(index, _)| *index)
                .collect::<Vec<_>>(),
            vec![1, 0, 2, 3]
        );
    }

    #[test]
    fn free_first_parses_its_aliases_and_round_trips() {
        for spelling in ["free_first", "free", "free-first"] {
            assert_eq!(
                spelling.parse::<RoutingPolicy>().unwrap(),
                RoutingPolicy::FreeFirst
            );
        }
        assert_eq!(RoutingPolicy::FreeFirst.as_str(), "free_first");
        // A bare enum is not a TOML value; the policy round-trips inside
        // the table it actually lives in.
        let toml = toml::to_string(&ProviderConfig {
            id: "mock".into(),
            name: String::new(),
            protocol: Protocol::Chat,
            capabilities: Default::default(),
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: String::new(),
            api_keys: Vec::new(),
            models: Vec::new(),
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
            free_models: Vec::new(),
            key_cooldown_ms: None,
            routing: RoutingPolicy::FreeFirst,
            weights: Vec::new(),
            affinity: Affinity::default(),
            max_concurrency: None,
            max_rpm: None,
            queue_limit: None,
            queue_wait_s: None,
            icon: String::new(),
            key_generation: 0,
            pin_upstream: false,
            key_limits: Vec::new(),
        })
        .unwrap();
        assert!(toml.contains("free_first"), "{toml}");
        let restored: ProviderConfig = toml::from_str(&toml).unwrap();
        assert_eq!(restored.routing, RoutingPolicy::FreeFirst);
    }

    #[test]
    fn snapshot_shows_which_group_routes_are_free() {
        let mut config = Config {
            provider: vec![
                ProviderConfig {
                    id: "paid".into(),
                    name: String::new(),
                    protocol: Protocol::Chat,
                    capabilities: Default::default(),
                    base_url: "http://127.0.0.1:1/v1".into(),
                    api_key: String::new(),
                    api_keys: Vec::new(),
                    models: vec!["m".into()],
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
                    free_models: Vec::new(),
                    key_cooldown_ms: None,
                    routing: RoutingPolicy::Order,
                    weights: Vec::new(),
                    affinity: Affinity::default(),
                    max_concurrency: None,
                    max_rpm: None,
                    queue_limit: None,
                    queue_wait_s: None,
                    icon: String::new(),
                    key_generation: 0,
                    pin_upstream: false,
                    key_limits: Vec::new(),
                },
                ProviderConfig {
                    id: "free".into(),
                    name: String::new(),
                    protocol: Protocol::Chat,
                    capabilities: Default::default(),
                    base_url: "http://127.0.0.1:1/v1".into(),
                    api_key: String::new(),
                    api_keys: Vec::new(),
                    models: vec!["m".into()],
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
                    free_models: vec!["m".into()],
                    key_cooldown_ms: None,
                    routing: RoutingPolicy::Order,
                    weights: Vec::new(),
                    affinity: Affinity::default(),
                    max_concurrency: None,
                    max_rpm: None,
                    queue_limit: None,
                    queue_wait_s: None,
                    icon: String::new(),
                    key_generation: 0,
                    pin_upstream: false,
                    key_limits: Vec::new(),
                },
            ],
            group: vec![GroupConfig {
                id: "daily".into(),
                name: String::new(),
                routes: vec!["paid/m".into(), "free/m".into()],
                weights: Vec::new(),
                rules: Vec::new(),
                classifier: String::new(),
                effort: String::new(),
                levels: Vec::new(),
                pick: String::new(),
                auto: false,
                routing: RoutingPolicy::FreeFirst,
                first_token_timeout_ms: 0,
                affinity: Affinity::default(),
                patience_s: None,
            }],
            ..Config::default()
        };
        config.default_provider = "paid".into();
        let snapshot = config.snapshot();
        assert_eq!(snapshot.groups[0].free, vec![false, true]);
        assert_eq!(snapshot.providers[1].free_models, vec!["m".to_owned()]);
        // The policy survives a save/load round trip beside the declaration.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        config.save(&path).unwrap();
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded.group[0].routing, RoutingPolicy::FreeFirst);
        assert_eq!(loaded.provider[1].free_models, vec!["m".to_owned()]);
    }

    #[test]
    fn declared_free_models_validate_and_match_case_insensitively() {
        let mut provider = ProviderConfig {
            id: "mock".into(),
            name: String::new(),
            protocol: Protocol::Chat,
            capabilities: Default::default(),
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: String::new(),
            api_keys: Vec::new(),
            models: Vec::new(),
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
            free_models: vec!["flash-free".into()],
            key_cooldown_ms: None,
            routing: RoutingPolicy::Order,
            weights: Vec::new(),
            affinity: Affinity::default(),
            max_concurrency: None,
            max_rpm: None,
            queue_limit: None,
            queue_wait_s: None,
            icon: String::new(),
            key_generation: 0,
            pin_upstream: false,
            key_limits: Vec::new(),
        };
        provider.validate().unwrap();
        assert!(provider.free_model("Flash-Free"));
        assert!(!provider.free_model("paid"));

        provider.free_models = vec!["has space".into()];
        assert!(provider.validate().is_err());
        provider.free_models = vec![String::new()];
        assert!(provider.validate().is_err());
    }

    #[test]
    fn group_route_scheduler_rotates_and_tracks_usage() {
        let scheduler = KeyRotator::default();
        let routes = vec!["a/one".to_owned(), "b/two".to_owned(), "c/three".to_owned()];
        assert_eq!(
            scheduler.group_order("daily", RoutingPolicy::Rotate, &routes, &[], "", &[]),
            vec![
                (0, "a/one".to_owned()),
                (1, "b/two".to_owned()),
                (2, "c/three".to_owned())
            ]
        );
        assert_eq!(
            scheduler.group_order("daily", RoutingPolicy::Rotate, &routes, &[], "", &[])[0],
            (1, "b/two".to_owned())
        );
        assert_eq!(
            scheduler.group_order("daily", RoutingPolicy::Rotate, &routes, &[], "", &[])[0],
            (2, "c/three".to_owned())
        );

        let usage = KeyRotator::default();
        assert_eq!(
            usage.group_order("daily", RoutingPolicy::Usage, &routes, &[], "", &[])[0].0,
            0
        );
        usage.record_group_attempt("daily", RoutingPolicy::Usage, &routes, &[], 0);
        assert_eq!(
            usage.group_order("daily", RoutingPolicy::Usage, &routes, &[], "", &[])[0].0,
            1
        );
        usage.record_group_attempt("daily", RoutingPolicy::Usage, &routes, &[], 1);
        assert_eq!(
            usage.group_order("daily", RoutingPolicy::Usage, &routes, &[], "", &[])[0].0,
            2
        );

        let changed = vec!["new/route".to_owned(), "other/route".to_owned()];
        assert_eq!(
            usage.group_order("daily", RoutingPolicy::Usage, &changed, &[], "", &[])[0],
            (0, "new/route".to_owned())
        );
    }

    #[test]
    fn manual_group_sends_to_its_pick_alone() {
        assert_eq!("manual".parse(), Ok(RoutingPolicy::Manual));
        assert_eq!(RoutingPolicy::Manual.as_str(), "manual");
        let scheduler = KeyRotator::default();
        let routes = vec!["a/one".to_owned(), "b/two".to_owned()];
        // The pick alone; the other member waits.
        assert_eq!(
            scheduler.group_order("daily", RoutingPolicy::Manual, &routes, &[], "b/two", &[]),
            vec![(1, "b/two".to_owned())]
        );
        // A pick naming nothing in the group is its first route, as
        // `validate` keeps it.
        assert_eq!(
            scheduler.group_order("daily", RoutingPolicy::Manual, &routes, &[], "z/gone", &[]),
            vec![(0, "a/one".to_owned())]
        );
        assert!(
            scheduler
                .group_order("gone", RoutingPolicy::Manual, &[], &[], "", &[])
                .is_empty()
        );
    }

    #[test]
    fn manual_group_pick_defaults_and_cleans() {
        let mut group = GroupConfig {
            id: "g".into(),
            name: String::new(),
            routes: vec!["a/one".to_owned(), "b/two".to_owned()],
            rules: Vec::new(),
            classifier: String::new(),
            effort: String::new(),
            levels: Vec::new(),
            pick: String::new(),
            auto: false,
            weights: Vec::new(),
            routing: RoutingPolicy::Manual,
            first_token_timeout_ms: 0,
            affinity: Default::default(),
            patience_s: None,
        };
        // Without one, a manual group sends to its first route.
        group.validate().unwrap();
        assert_eq!(group.pick, "a/one");
        // A pick taken out of the group is its first route again.
        group.pick = "z/gone".into();
        group.validate().unwrap();
        assert_eq!(group.pick, "a/one");
        // Kept while the group is routed otherwise; cleared when it names
        // nothing in the group.
        group.routing = RoutingPolicy::Order;
        group.pick = "b/two".into();
        group.validate().unwrap();
        assert_eq!(group.pick, "b/two");
        group.pick = "z/gone".into();
        group.validate().unwrap();
        assert!(group.pick.is_empty());
    }

    #[test]
    fn group_members_fix_an_effort_by_suffix() {
        let config = Config {
            provider: vec![
                found_provider("mock", &["a", "b"]),
                found_provider("caps", &["m:high"]),
            ],
            ..Config::default()
        };
        // A level name as the tail fixes that effort on the member, spelt
        // either case.
        assert_eq!(
            config.member_effort("mock/a:high"),
            ("mock/a".to_owned(), "high".to_owned())
        );
        assert_eq!(
            config.member_effort("mock/a:HIGH"),
            ("mock/a".to_owned(), "high".to_owned())
        );
        assert_eq!(
            config.member_effort("mock/a:xhigh"),
            ("mock/a".to_owned(), "xhigh".to_owned())
        );
        // No tail, or a tail no level is named by, fixes nothing.
        assert_eq!(
            config.member_effort("mock/a"),
            ("mock/a".to_owned(), String::new())
        );
        assert_eq!(
            config.member_effort("mock/a:ludicrous"),
            ("mock/a:ludicrous".to_owned(), String::new())
        );
        // The whole route being a listed model wins: the colon is the
        // model's own id, not an effort.
        assert_eq!(
            config.member_effort("caps/m:high"),
            ("caps/m:high".to_owned(), String::new())
        );
        // Resolving asks the vendor for the model's own id, the effort
        // riding the route for the send.
        let (provider, model, effort) = config
            .resolve_member("mock/a:high")
            .expect("member resolves");
        assert_eq!(provider.id, "mock");
        assert_eq!(model, "a");
        assert_eq!(effort, "high");
        // Cleaning spells members the send parses them, before the pick
        // and the rules are checked against the routes.
        let mut group = GroupConfig {
            id: "g".into(),
            name: String::new(),
            routes: vec!["mock/a:HIGH".to_owned(), "mock/b".to_owned()],
            rules: Vec::new(),
            classifier: String::new(),
            effort: String::new(),
            levels: Vec::new(),
            pick: "mock/a:HIGH".into(),
            auto: false,
            weights: Vec::new(),
            routing: RoutingPolicy::Order,
            first_token_timeout_ms: 0,
            affinity: Default::default(),
            patience_s: None,
        };
        config.clean_member_efforts(&mut group);
        assert_eq!(group.routes, vec!["mock/a:high", "mock/b"]);
        assert_eq!(group.pick, "mock/a:high");
        group.validate().unwrap();
        // A rule names its member as written, effort and all: the same
        // model without the suffix is another member, not this one.
        let mut group = GroupConfig {
            id: "g".into(),
            name: String::new(),
            routes: vec!["mock/a:high".to_owned(), "mock/b".to_owned()],
            rules: vec![crate::rules::Rule {
                use_: "mock/a".into(),
                tokens: 1,
                ..Default::default()
            }],
            classifier: String::new(),
            effort: String::new(),
            levels: Vec::new(),
            pick: String::new(),
            auto: false,
            weights: Vec::new(),
            routing: RoutingPolicy::Order,
            first_token_timeout_ms: 0,
            affinity: Default::default(),
            patience_s: None,
        };
        assert!(group.validate().is_err());
        group.rules[0].use_ = "mock/a:high".into();
        group.validate().unwrap();
    }

    fn found_provider(id: &str, models: &[&str]) -> ProviderConfig {
        ProviderConfig {
            id: id.into(),
            name: String::new(),
            protocol: Protocol::Chat,
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: "key".into(),
            api_keys: Vec::new(),
            models: models.iter().map(|model| model.to_string()).collect(),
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
    fn found_groups_serve_a_model_on_several_providers() {
        assert_eq!(auto_slug("Claude Opus 5.5"), "claude-opus-5-5");
        assert_eq!(auto_slug("deepseek-chat"), "deepseek-chat");
        // Vendors spelling one model apart agree on one id: a version's
        // dot (Fireworks' `p` too), gap runs as one `-`, no vendor
        // prefix, no snapshot date. Variants, dated pins and releases
        // stay their own.
        assert_eq!(same_model("Claude Opus 5.5"), "claude-opus-5-5");
        assert_eq!(same_model("claude-opus-5.5"), "claude-opus-5-5");
        assert_eq!(same_model("anthropic/claude-sonnet-5"), "claude-sonnet-5");
        assert_eq!(same_model("deepseek-v4p1"), "deepseek-v4-1");
        assert_eq!(same_model("GPT-6 Sol"), "gpt-6-sol");
        assert_eq!(same_model("claude-opus-5-5-20260801"), "claude-opus-5-5");
        assert_eq!(same_model("m@20260801"), "m");
        assert_eq!(
            same_model("deepseek-v4-1-flash-260910"),
            "deepseek-v4-1-flash"
        );
        assert_eq!(same_model("qwen3:batch"), "qwen3:batch");
        assert_eq!(same_model("qwen3-2507"), "qwen3-2507");
        assert_eq!(same_model("kimi-k2-0905"), "kimi-k2-0905");
        assert_eq!(same_model("gpt-4o-2024-08-06"), "gpt-4o-2024-08-06");
        let config = Config {
            provider: vec![
                found_provider("a", &["same", "solo-a"]),
                found_provider("b", &["same", "solo-b"]),
                found_provider("c", &["other"]),
            ],
            ..Config::default()
        };
        // Only the shared model is found, in provider order, both seats.
        let auto: Vec<_> = config
            .auto_groups()
            .into_iter()
            .filter(|g| g.id.starts_with("auto-"))
            .collect();
        assert_eq!(auto.len(), 1);
        let found = &auto[0];
        assert_eq!(found.id, "auto-same");
        assert_eq!(found.name, "same");
        assert!(found.auto);
        assert_eq!(found.routes, vec!["a/same".to_owned(), "b/same".to_owned()]);
        assert_eq!(found.routing, RoutingPolicy::Order);
        // Served, listed and resolved like a written group.
        assert_eq!(config.group("auto-same").unwrap().routes, found.routes);
        // Listed by its public ref, resolved by either spelling: the
        // internal id stays what it was, so both count as one group.
        assert!(config.catalog().iter().any(|(id, _)| id == "auto/same"));
        assert!(
            !config
                .catalog()
                .iter()
                .any(|(id, _)| id == "group/auto-same")
        );
        assert!(config.resolve("group/auto-same").is_some());
        assert!(config.resolve("auto/same").is_some());
        assert_eq!(config.group_by_ref("auto/same").unwrap().id, "auto-same");
        assert_eq!(
            config.group_by_ref("group/auto-same").unwrap().id,
            "auto-same"
        );
        // A bare model id without a provider in it names its found group
        // too (the reference's `GroupFor`); a model one provider alone
        // serves stays that provider's.
        assert_eq!(config.group_by_ref("same").unwrap().id, "auto-same");
        assert!(config.group_by_ref("solo-a").is_none());
        assert!(config.group_by_ref("auto/other").is_none());
        assert!(config.group_by_ref("daily").is_none());
    }

    #[test]
    fn default_groups_track_each_provider_model_list() {
        let mut config = Config {
            provider: vec![
                found_provider("a", &["chat-a"]),
                found_provider("b", &["chat-b"]),
            ],
            ..Config::default()
        };
        config.provider[0].embeddings = vec!["embed-a".into()];
        config.provider[1].rerankers = vec!["rank-b".into()];
        config.provider[1].ocrs = vec!["ocr-b".into()];

        let auto = config.auto_groups();
        let find = |id: &str| auto.iter().find(|g| g.id == id).unwrap();
        assert_eq!(find("llm").routes, vec!["a/chat-a", "b/chat-b"]);
        assert_eq!(find("embedding").routes, vec!["a/embed-a"]);
        assert_eq!(find("rerank").routes, vec!["b/rank-b"]);
        assert_eq!(find("ocr").routes, vec!["b/ocr-b"]);
        assert!(find("ocr").auto && find("ocr").name.is_empty());
        assert_eq!(config.group_public_ref(find("ocr")), "group/ocr");
        assert!(config.catalog().iter().any(|(id, _)| id == "group/llm"));
        assert!(!config.catalog().iter().any(|(id, _)| id == "group/ocr"));
        assert_eq!(config.resolve("group/llm").unwrap().0.id, "a");
        let (provider, model) = config
            .resolve_retrieval("group/ocr", crate::serves::Serves::Ocr)
            .unwrap();
        assert_eq!((provider.id.as_str(), model.as_str()), ("b", "ocr-b"));

        // A user group with a default id wins; hiding removes it from the
        // served list but still offers it back.
        let mut owned = config.clone();
        let mut mine = find("ocr").clone();
        mine.auto = false;
        mine.routes = vec!["a/chat-a".into()];
        owned.group.push(mine);
        assert!(!owned.auto_groups().iter().any(|g| g.id == "ocr"));
        assert_eq!(owned.group("ocr").unwrap().routes, vec!["a/chat-a"]);
        let mut hidden = config.clone();
        hidden.hidden_auto_groups = vec!["rerank".into()];
        assert!(!hidden.auto_groups().iter().any(|g| g.id == "rerank"));
        assert!(
            hidden
                .hidden_found_groups()
                .iter()
                .any(|g| g.id == "rerank")
        );

        // A default group stays listed with no routes until a provider
        // fills its list; it never enters the chat catalog that way.
        let chat_only = Config {
            provider: vec![found_provider("a", &["chat-a"])],
            ..Config::default()
        };
        let auto = chat_only.auto_groups();
        for id in ["embedding", "rerank", "ocr"] {
            let group = auto.iter().find(|g| g.id == id).unwrap();
            assert!(group.routes.is_empty());
            assert!(chat_only.group(id).is_some());
        }
        assert!(chat_only.resolve("group/ocr").is_none());
        assert!(chat_only.catalog().iter().any(|(id, _)| id == "group/llm"));
        assert!(!chat_only.catalog().iter().any(|(id, _)| id == "group/ocr"));
    }

    #[test]
    fn vendors_spelling_one_model_apart_share_its_found_group() {
        let config = Config {
            provider: vec![
                found_provider("a", &["Claude Opus 5.5"]),
                found_provider("b", &["claude-opus-5-5"]),
            ],
            ..Config::default()
        };
        // One group, under the agreed id, named for the first spelling,
        // each seat keeping the id its vendor lists.
        let auto: Vec<_> = config
            .auto_groups()
            .into_iter()
            .filter(|g| g.id.starts_with("auto-"))
            .collect();
        assert_eq!(auto.len(), 1);
        assert_eq!(auto[0].id, "auto-claude-opus-5-5");
        assert_eq!(auto[0].name, "Claude Opus 5.5");
        assert_eq!(
            auto[0].routes,
            vec![
                "a/Claude Opus 5.5".to_owned(),
                "b/claude-opus-5-5".to_owned()
            ]
        );
        // However spelt, the ref names the group, and the vendor is asked
        // for its own id.
        assert_eq!(
            config.found_group("claude-opus-5.5").unwrap().id,
            auto[0].id
        );
        assert_eq!(
            config.group_by_ref("Claude Opus 5.5").unwrap().id,
            auto[0].id
        );
        let (provider, model) = config.resolve("auto/claude-opus-5.5").expect("route");
        assert_eq!(provider.id, "a");
        assert_eq!(model, "Claude Opus 5.5");
        let (provider, model) = config.resolve("group/auto-claude-opus-5-5").expect("route");
        assert_eq!(provider.id, "a");
        assert_eq!(model, "Claude Opus 5.5");
    }

    #[test]
    fn a_provider_named_auto_keeps_the_old_found_refs() {
        let config = Config {
            provider: vec![
                found_provider("auto", &["same"]),
                found_provider("b", &["same"]),
            ],
            ..Config::default()
        };
        assert!(!config.auto_refs_on());
        // Listed by the old id; `auto/<x>` is that provider's model.
        assert!(
            config
                .catalog()
                .iter()
                .any(|(id, _)| id == "group/auto-same")
        );
        assert!(config.group_by_ref("auto/same").is_none());
        let (provider, model) = config
            .resolve("auto/same")
            .expect("provider auto's own model");
        assert_eq!(provider.id, "auto");
        assert_eq!(model, "same");
    }

    #[test]
    fn found_groups_yield_to_user_groups_and_hiding() {
        let providers = || {
            vec![
                found_provider("a", &["same"]),
                found_provider("b", &["same"]),
            ]
        };
        // A group the user wrote with a found id is theirs.
        let mut owned = Config {
            provider: providers(),
            ..Config::default()
        };
        owned.group.push(GroupConfig {
            id: "auto-same".into(),
            name: String::new(),
            routes: vec!["a/same".to_owned()],
            rules: Vec::new(),
            classifier: String::new(),
            effort: String::new(),
            levels: Vec::new(),
            pick: String::new(),
            auto: false,
            weights: Vec::new(),
            routing: RoutingPolicy::Order,
            first_token_timeout_ms: 0,
            affinity: Default::default(),
            patience_s: None,
        });
        assert!(owned.auto_groups().iter().all(|g| g.id != "auto-same"));
        let theirs = owned.group("auto-same").unwrap();
        assert!(!theirs.auto);
        assert_eq!(theirs.routes, vec!["a/same".to_owned()]);
        // Found-ness is derived, never written: validating clears it.
        let mut claimed = theirs.clone();
        claimed.auto = true;
        claimed.validate().unwrap();
        assert!(!claimed.auto);

        // A removed found group hides from serving and listing, shows for
        // bringing back, and resolves to nothing until it is.
        let mut hidden = Config {
            provider: providers(),
            hidden_auto_groups: vec!["auto-same".into()],
            no_auto_groups: false,
            ..Config::default()
        };
        assert!(hidden.auto_groups().iter().all(|g| g.id != "auto-same"));
        assert!(hidden.group("auto-same").is_none());
        assert!(hidden.resolve("group/auto-same").is_none());
        assert!(hidden.resolve("auto/same").is_none());
        assert!(
            !hidden
                .catalog()
                .iter()
                .any(|(id, _)| id == "group/auto-same")
        );
        assert!(!hidden.catalog().iter().any(|(id, _)| id == "auto/same"));
        let back = hidden.hidden_found_groups();
        assert_eq!(back.len(), 1);
        assert!(back[0].auto);
        assert_eq!(
            back[0].routes,
            vec!["a/same".to_owned(), "b/same".to_owned()]
        );
        let snapshot = hidden.snapshot();
        let last = snapshot.groups.last().unwrap();
        assert_eq!(last.id, "auto-same");
        assert!(last.auto && last.hidden);
        // Saving any group with its id unhides it.
        hidden.hidden_auto_groups.retain(|id| id != "auto-same");
        assert!(hidden.auto_groups().iter().any(|g| g.id == "auto-same"));
    }

    #[test]
    fn turning_found_groups_off_lists_nothing_but_serves_one_seat() {
        let providers = || {
            vec![
                found_provider("a", &["same"]),
                found_provider("b", &["same"]),
            ]
        };
        // Off, nothing found is listed, hidden, or catalogued; the default
        // category groups still are.
        let off = Config {
            provider: providers(),
            no_auto_groups: true,
            ..Config::default()
        };
        assert!(off.auto_groups().iter().all(|g| !g.id.starts_with("auto-")));
        assert!(off.auto_groups().iter().any(|g| g.id == "llm"));
        assert!(off.hidden_found_groups().is_empty());
        assert!(off.group("auto-same").is_none());
        assert!(off.found_group("same").is_none());
        assert!(off.group_by_ref("auto/same").is_none());
        assert!(off.group_by_ref("same").is_none());
        assert!(!off.catalog().iter().any(|(id, _)| id == "auto/same"));
        // Either spelling still serves: the first provider's seat.
        assert_eq!(
            off.auto_stand_in("auto/same"),
            Some(("a".to_owned(), "same".to_owned()))
        );
        assert_eq!(
            off.auto_stand_in("group/auto-same"),
            Some(("a".to_owned(), "same".to_owned()))
        );
        let (provider, model) = off.resolve("auto/same").expect("stand-in");
        assert_eq!(provider.id, "a");
        assert_eq!(model, "same");
        let (provider, model) = off.resolve("group/auto-same").expect("stand-in by old id");
        assert_eq!(provider.id, "a");
        assert_eq!(model, "same");
        // A group the user wrote with the id serves as itself, never as
        // a stand-in.
        let mut owned = Config {
            provider: providers(),
            no_auto_groups: true,
            ..Config::default()
        };
        owned.group.push(GroupConfig {
            id: "auto-same".into(),
            name: String::new(),
            routes: vec!["b/same".to_owned()],
            rules: Vec::new(),
            classifier: String::new(),
            effort: String::new(),
            levels: Vec::new(),
            pick: String::new(),
            auto: false,
            weights: Vec::new(),
            routing: RoutingPolicy::Order,
            first_token_timeout_ms: 0,
            affinity: Default::default(),
            patience_s: None,
        });
        assert!(owned.auto_stand_in("group/auto-same").is_none());
        let (provider, model) = owned
            .resolve("group/auto-same")
            .expect("user group serves itself");
        assert_eq!(provider.id, "b");
        assert_eq!(model, "same");
    }

    #[test]
    fn weighted_group_routes_keep_their_ratio_and_reset_on_a_weight_change() {
        let scheduler = KeyRotator::default();
        let routes = vec!["a/one".to_owned(), "b/two".to_owned(), "c/three".to_owned()];
        let weights = [3u32, 1, 4];
        let mut firsts = Vec::new();
        for _ in 0..8 {
            firsts.push(
                scheduler.group_order("daily", RoutingPolicy::Weighted, &routes, &weights, "", &[])
                    [0]
                .0,
            );
        }
        assert_eq!(firsts.iter().filter(|slot| **slot == 0).count(), 3);
        assert_eq!(firsts.iter().filter(|slot| **slot == 1).count(), 1);
        assert_eq!(firsts.iter().filter(|slot| **slot == 2).count(), 4);

        // A changed weight vector starts a fresh schedule, so stale state
        // from the old ratio never leaks into the new one.
        assert_eq!(
            scheduler.group_order(
                "daily",
                RoutingPolicy::Weighted,
                &routes,
                &[1, 1, 1],
                "",
                &[]
            )[0]
            .0,
            0
        );
    }

    #[test]
    fn group_weights_are_bounded_parallel_and_default_to_one() {
        let mut group = GroupConfig {
            id: "daily".into(),
            name: String::new(),
            routes: vec!["mock/one".into(), "mock/two".into()],
            rules: Vec::new(),
            classifier: String::new(),
            effort: String::new(),
            levels: Vec::new(),
            pick: String::new(),
            auto: false,
            weights: vec![3],
            routing: RoutingPolicy::Weighted,
            first_token_timeout_ms: 0,
            affinity: Default::default(),
            patience_s: None,
        };
        assert_eq!(group.route_weights(), vec![3, 1]);
        assert!(group.validate().is_ok());

        group.weights = vec![0, MAX_KEY_WEIGHT + 1];
        assert!(group.validate().is_err());
        group.weights = vec![1, 1, 1];
        assert!(group.validate().is_err());
    }

    #[test]
    fn zero_weighted_group_route_is_fallback_only() {
        let scheduler = KeyRotator::default();
        let routes = vec!["a/one".to_owned(), "b/two".to_owned()];
        for _ in 0..4 {
            let order =
                scheduler.group_order("daily", RoutingPolicy::Weighted, &routes, &[1, 0], "", &[]);
            assert_eq!(order[0].0, 0);
            assert_eq!(order[1].0, 1);
        }
    }

    #[test]
    fn provider_cooldown_overrides_the_gateway_default() {
        let config = Config::default();
        let mut provider = ProviderConfig {
            id: "mock".into(),
            name: String::new(),
            protocol: Protocol::Chat,
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: String::new(),
            api_keys: Vec::new(),
            models: Vec::new(),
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

        assert_eq!(config.key_cooldown_for(&provider), Duration::from_secs(60));
        provider.key_cooldown_ms = Some(0);
        assert_eq!(config.key_cooldown_for(&provider), Duration::ZERO);
    }
}

#[cfg(test)]
mod loop_guard_config_tests {
    use super::*;

    #[test]
    fn loop_guard_defaults_enabled_and_roundtrips_explicit_disable_and_snapshot() {
        let legacy: Config = toml::from_str("").unwrap();
        assert!(legacy.stream_loop_guard);
        assert!(legacy.snapshot().stream_loop_guard);
        assert!(Config::default().stream_loop_guard);
        let disabled: Config = toml::from_str("stream_loop_guard = false").unwrap();
        assert!(!disabled.stream_loop_guard);
        assert!(!disabled.snapshot().stream_loop_guard);
        let encoded = toml::to_string(&disabled).unwrap();
        assert!(encoded.contains("stream_loop_guard = false"));
        assert!(
            !toml::from_str::<Config>(&encoded)
                .unwrap()
                .stream_loop_guard
        );
        assert!(toml::from_str::<Config>("stream_loop_guard = 0").is_err());
        assert!(toml::from_str::<Config>("stream_loop_guard = \"false\"").is_err());
    }

    #[test]
    #[cfg(unix)]
    fn saved_config_is_owner_only_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        Config::default().save_with_revision(&path, 1).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "config.toml should be owner-only, got {mode:o}"
        );
        assert_eq!(Config::persisted_revision(&path).unwrap(), 1);
    }

    fn secretful_config() -> Config {
        let mut config = Config {
            token: "gateway-secret".to_owned(),
            admin_token: String::new(),
            ..Default::default()
        };
        config.tokens.push(TokenConfig {
            name: "laptop".to_owned(),
            token: "laptop-secret".to_owned(),
            role: Role::User,
            group: String::new(),
            ..TokenConfig::default()
        });
        config.provider.push(ProviderConfig {
            id: "acme".to_owned(),
            name: String::new(),
            protocol: Protocol::Chat,
            base_url: "http://127.0.0.1:9/v1".to_owned(),
            api_key: "legacy-key".to_owned(),
            api_keys: Vec::new(),
            models: Vec::new(),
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
            routing: RoutingPolicy::default(),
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
        });
        config.provider.push(ProviderConfig {
            id: "other".to_owned(),
            name: String::new(),
            protocol: Protocol::Chat,
            base_url: "http://127.0.0.1:9/v1".to_owned(),
            api_key: String::new(),
            api_keys: vec!["pool-a".to_owned(), "pool-b".to_owned()],
            models: Vec::new(),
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
            routing: RoutingPolicy::default(),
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
        });
        config
    }

    #[test]
    fn split_and_overlay_round_trip_preserves_credentials() {
        let config = secretful_config();
        let (stripped, secrets) = config.split_secrets();
        assert_eq!(secrets.token, "gateway-secret");
        assert_eq!(
            secrets.api_keys.get("acme").unwrap(),
            &vec!["legacy-key".to_owned()]
        );
        assert_eq!(
            secrets.api_keys.get("other").unwrap(),
            &vec!["pool-a".to_owned(), "pool-b".to_owned()]
        );
        assert!(stripped.token.is_empty() || stripped.token == default_token());
        assert!(
            stripped
                .provider
                .iter()
                .all(|p| p.api_key.is_empty() && p.api_keys.is_empty())
        );
        let mut merged = stripped;
        merged.overlay_secrets(&secrets);
        assert_eq!(merged.token, "gateway-secret");
        assert_eq!(
            merged.provider[0].api_key_pool(),
            vec!["legacy-key".to_owned()]
        );
        assert_eq!(
            merged.provider[1].api_key_pool(),
            vec!["pool-a".to_owned(), "pool-b".to_owned()]
        );
    }

    #[test]
    fn default_token_stays_in_toml() {
        let config = Config::default();
        assert!(!config.has_secrets());
        let (stripped, secrets) = config.split_secrets();
        assert!(secrets.token.is_empty());
        assert_eq!(stripped.token, default_token());
    }

    #[test]
    fn load_merged_migrates_plaintext_into_blob_with_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        secretful_config().save_with_revision(&path, 3).unwrap();
        let merged = Config::load_merged(&path).unwrap();
        assert_eq!(merged.token, "gateway-secret");
        let blob = crate::secrets::secrets_path_for(&path);
        assert!(blob.exists(), "migration should write secrets.enc");
        assert!(
            Config::secrets_backup_path_for(&path).exists(),
            "migration should back up the TOML"
        );
        let stripped = Config::load(&path).unwrap();
        assert!(
            !stripped.has_secrets(),
            "TOML on disk should be secret-free, got {:?}",
            stripped.token
        );
        assert_eq!(Config::persisted_revision(&path).unwrap(), 3);
        // Second load overlays from the blob.
        let again = Config::load_merged(&path).unwrap();
        assert_eq!(again.token, "gateway-secret");
        assert_eq!(
            again.provider[0].api_key_pool(),
            vec!["legacy-key".to_owned()]
        );
    }

    #[test]
    fn load_merged_without_secrets_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        Config::default().save_with_revision(&path, 1).unwrap();
        let merged = Config::load_merged(&path).unwrap();
        assert_eq!(merged.token, default_token());
        assert!(!crate::secrets::secrets_path_for(&path).exists());
        assert!(!Config::secrets_backup_path_for(&path).exists());
    }

    #[test]
    fn load_merged_missing_file_returns_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let merged = Config::load_merged(&path).unwrap();
        assert_eq!(merged.token, default_token());
    }

    #[test]
    fn save_merged_round_trips_through_load_merged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        secretful_config().save_merged(&path, 7).unwrap();
        assert_eq!(Config::persisted_revision(&path).unwrap(), 7);
        assert!(!Config::load(&path).unwrap().has_secrets());
        let merged = Config::load_merged(&path).unwrap();
        assert_eq!(merged.token, "gateway-secret");
        assert_eq!(merged.tokens[0].token, "laptop-secret");
        let stripped = Config::load(&path).unwrap();
        assert_eq!(stripped.tokens[0].name, "laptop");
        assert!(stripped.tokens[0].token.is_empty());
        assert_eq!(
            merged.provider[1].api_key_pool(),
            vec!["pool-a".to_owned(), "pool-b".to_owned()]
        );
    }

    #[test]
    fn save_merged_removes_secrets_blob_when_all_secrets_are_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        secretful_config().save_merged(&path, 1).unwrap();
        let secrets_path = crate::secrets::secrets_path_for(&path);
        assert!(secrets_path.exists());

        let mut cleared = Config::default();
        cleared.token.clear();
        cleared.save_merged(&path, 2).unwrap();
        assert!(!secrets_path.exists());

        let reloaded = Config::load_merged(&path).unwrap();
        assert!(reloaded.token.is_empty());
        assert!(reloaded.tokens.is_empty());
        assert!(reloaded.provider.is_empty());
    }

    #[test]
    fn named_tokens_validate_and_stay_secret_free_in_snapshots() {
        let mut config = Config::default();
        config.token = "gateway-token".into();
        config.tokens = vec![TokenConfig {
            name: "laptop".into(),
            token: "laptop-secret".into(),
            role: Role::User,
            group: String::new(),
            ..TokenConfig::default()
        }];
        config.validate_tokens_complete().unwrap();

        let snapshot = config.snapshot();
        assert_eq!(snapshot.tokens.len(), 1);
        assert_eq!(snapshot.tokens[0].name, "laptop");
        assert_eq!(snapshot.tokens[0].role, Role::User);
        assert!(
            !serde_json::to_string(&snapshot)
                .unwrap()
                .contains("laptop-secret")
        );

        // Reserved names, duplicate names, and reused secrets are refused.
        let mut reserved = config.clone();
        reserved.tokens[0].name = "admin".into();
        assert!(reserved.validate_tokens().is_err());
        let mut duplicate = config.clone();
        duplicate.tokens.push(TokenConfig {
            name: "laptop".into(),
            token: "other".into(),
            role: Role::User,
            group: String::new(),
            ..TokenConfig::default()
        });
        assert!(duplicate.validate_tokens().is_err());
        let mut reused = config.clone();
        reused.tokens.push(TokenConfig {
            name: "phone".into(),
            token: "laptop-secret".into(),
            role: Role::User,
            group: String::new(),
            ..TokenConfig::default()
        });
        assert!(reused.validate_tokens().is_err());
        let mut gateway_reuse = config.clone();
        gateway_reuse.tokens[0].token = "gateway-token".into();
        assert!(gateway_reuse.validate_tokens().is_err());

        // A stripped token (its secret lives in the blob) validates only
        // after the overlay fills it in.
        let mut stripped = config.clone();
        stripped.tokens[0].token.clear();
        assert!(stripped.validate_tokens().is_ok());
        assert!(stripped.validate_tokens_complete().is_err());
    }

    #[test]
    fn accounts_split_hashes_and_stay_secret_free_in_snapshots() {
        let mut config = Config::default();
        config.accounts = vec![AccountConfig {
            name: "ops".into(),
            password_hash: "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA".into(),
            password: String::new(),
            role: Role::Admin,
            group: String::new(),
        }];
        config.validate_accounts_complete().unwrap();
        assert!(config.has_secrets());

        let (stripped, secrets) = config.split_secrets();
        assert_eq!(
            secrets.password_hashes.get("ops").unwrap(),
            "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA"
        );
        assert!(stripped.accounts[0].password_hash.is_empty());
        assert!(stripped.validate_accounts().is_ok());
        assert!(stripped.validate_accounts_complete().is_err());

        let mut merged = stripped;
        merged.overlay_secrets(&secrets);
        assert_eq!(
            merged.accounts[0].password_hash,
            "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA"
        );

        let snapshot = config.snapshot();
        assert_eq!(snapshot.accounts.len(), 1);
        assert_eq!(snapshot.accounts[0].name, "ops");
        assert_eq!(snapshot.accounts[0].role, Role::Admin);
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains("argon2id"));

        // Account and token names share one namespace, and reserved names
        // stay unavailable to both.
        let mut token_conflict = config.clone();
        token_conflict.tokens.push(TokenConfig {
            name: "ops".into(),
            token: "ops-secret".into(),
            role: Role::User,
            group: String::new(),
            ..TokenConfig::default()
        });
        assert!(token_conflict.validate_tokens().is_err());
        let mut account_conflict = config.clone();
        account_conflict.tokens.push(TokenConfig {
            name: "laptop".into(),
            token: "laptop-secret".into(),
            role: Role::User,
            group: String::new(),
            ..TokenConfig::default()
        });
        account_conflict.accounts[0].name = "laptop".into();
        assert!(account_conflict.validate_accounts().is_err());
        let mut reserved = config.clone();
        reserved.accounts[0].name = "admin".into();
        assert!(reserved.validate_accounts().is_err());
    }

    #[test]
    #[cfg(feature = "accounts")]
    fn a_plaintext_toml_password_is_hashed_and_moved_into_the_blob() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
[[accounts]]
name = "alice"
password = "correct horse battery staple"
role = "admin"
"#,
        )
        .unwrap();
        assert!(Config::load(&path).unwrap().has_secrets());

        let merged = Config::load_merged(&path).unwrap();
        assert_eq!(merged.accounts[0].name, "alice");
        assert!(merged.accounts[0].password.is_empty());
        assert!(merged.accounts[0].password_hash.starts_with("$argon2id$"));
        assert!(crate::password::verify(
            &merged.accounts[0].password_hash,
            "correct horse battery staple"
        ));

        // The plaintext leaves the TOML and the hash lands in the blob.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("correct horse battery staple"));
        assert!(!text.contains("argon2id"));
        assert!(crate::secrets::secrets_path_for(&path).exists());
        let backup = std::fs::read_to_string(Config::secrets_backup_path_for(&path)).unwrap();
        assert!(!backup.contains("correct horse battery staple"));

        // A later load still signs in with the same password.
        let again = Config::load_merged(&path).unwrap();
        assert!(crate::password::verify(
            &again.accounts[0].password_hash,
            "correct horse battery staple"
        ));
    }

    #[test]
    #[cfg(feature = "accounts")]
    fn a_toml_password_replaces_the_stored_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
[[accounts]]
name = "alice"
password = "a first passphrase here"
role = "user"
"#,
        )
        .unwrap();
        Config::load_merged(&path).unwrap();

        std::fs::write(
            &path,
            r#"
[[accounts]]
name = "alice"
password = "a second passphrase here"
role = "user"
"#,
        )
        .unwrap();
        let merged = Config::load_merged(&path).unwrap();
        assert!(crate::password::verify(
            &merged.accounts[0].password_hash,
            "a second passphrase here"
        ));
        assert!(!crate::password::verify(
            &merged.accounts[0].password_hash,
            "a first passphrase here"
        ));
    }

    #[test]
    #[cfg(feature = "accounts")]
    fn a_short_toml_password_is_refused_and_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
[[accounts]]
name = "alice"
password = "short"
"#,
        )
        .unwrap();
        let error = Config::load_merged(&path).unwrap_err().to_string();
        assert!(error.contains("at least 10 characters"), "{error}");
        assert!(!crate::secrets::secrets_path_for(&path).exists());
        assert!(std::fs::read_to_string(&path).unwrap().contains("short"));
    }

    #[test]
    #[cfg(feature = "accounts")]
    fn account_hashes_round_trip_through_the_secrets_blob() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut config = Config::default();
        config.accounts = vec![AccountConfig {
            name: "alice".into(),
            password_hash: "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA".into(),
            password: String::new(),
            role: Role::User,
            group: String::new(),
        }];
        config.save_merged(&path, 4).unwrap();

        let stripped = Config::load(&path).unwrap();
        assert!(stripped.accounts[0].password_hash.is_empty());
        assert!(!stripped.has_secrets());
        assert!(!std::fs::read_to_string(&path).unwrap().contains("argon2id"));

        let merged = Config::load_merged(&path).unwrap();
        assert_eq!(merged.accounts[0].name, "alice");
        assert_eq!(
            merged.accounts[0].password_hash,
            "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA"
        );
    }

    #[test]
    fn damaged_blob_is_a_hard_error_naming_recover() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        secretful_config().save_with_revision(&path, 1).unwrap();
        Config::load_merged(&path).unwrap();
        let blob = crate::secrets::secrets_path_for(&path);
        std::fs::write(&blob, "{damaged").unwrap();
        let error = Config::load_merged(&path).unwrap_err().to_string();
        assert!(
            error.contains("secrets recover"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn recover_restores_backup_and_quarantines_blob() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        secretful_config().save_with_revision(&path, 2).unwrap();
        Config::load_merged(&path).unwrap();
        let blob = crate::secrets::secrets_path_for(&path);
        // Simulate a foreign-machine blob: valid envelope, wrong key.
        crate::secrets::save_secrets(&blob, "another-machine", &SecretsFile::default()).unwrap();
        assert!(Config::load_merged(&path).is_err());
        Config::recover_secrets(&path).unwrap();
        assert!(!blob.exists(), "bad blob should be quarantined aside");
        let restored = Config::load(&path).unwrap();
        assert_eq!(restored.token, "gateway-secret");
        // The next load re-migrates from the restored TOML.
        let merged = Config::load_merged(&path).unwrap();
        assert_eq!(merged.token, "gateway-secret");
        assert!(crate::secrets::secrets_path_for(&path).exists());
    }

    #[test]
    fn recover_without_backup_errors_actionably() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        Config::default().save_with_revision(&path, 1).unwrap();
        let error = Config::recover_secrets(&path).unwrap_err().to_string();
        assert!(
            error.contains("no secrets backup"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn pricing_toml_parses_and_overrides_the_upstream_cost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "token = \"t\"\n[pricing.models.\"mock/model\"]\ninput = 1.0\noutput = 2.0\n",
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        assert_eq!(
            config.pricing.sell_cost(
                "mock",
                "requested",
                "model",
                (1_000_000, 0, 0, 0),
                Some(0.25),
            ),
            Some(1.0)
        );
        assert_eq!(
            config.pricing.sell_cost(
                "mock",
                "requested",
                "other",
                (1_000_000, 0, 0, 0),
                Some(0.5),
            ),
            Some(0.5)
        );
        // A bare model entry is not a provider/model price.
        assert_eq!(
            config.pricing.sell_cost(
                "other",
                "requested",
                "model",
                (1_000_000, 0, 0, 0),
                Some(0.5),
            ),
            Some(0.5)
        );
    }

    #[test]
    fn group_multipliers_discount_both_price_layers() {
        let pricing = PricingConfig {
            models: [(
                "mock/model".to_owned(),
                crate::prices::ModelPrice {
                    input: 2.0,
                    output: 4.0,
                    cache_read: 0.0,
                    cache_write: 0.0,
                },
            )]
            .into_iter()
            .collect(),
            group_multipliers: [("vip".to_owned(), 0.5), ("free".to_owned(), 0.0)]
                .into_iter()
                .collect(),
            ..PricingConfig::default()
        };
        pricing.validate().unwrap();
        let tokens = (1_000_000, 0, 0, 0);
        assert_eq!(
            pricing.sell_quote_with("mock", "model", "model", tokens, None, 1.0),
            Some((2.0, true))
        );
        assert_eq!(
            pricing.sell_quote_with(
                "mock",
                "model",
                "model",
                tokens,
                None,
                pricing.multiplier_for("vip"),
            ),
            Some((1.0, true))
        );
        assert_eq!(pricing.multiplier_for("VIP"), 0.5);
        assert_eq!(pricing.multiplier_for("free"), 0.0);
        assert_eq!(pricing.multiplier_for("unknown"), 1.0);
        assert_eq!(pricing.multiplier_for(""), 1.0);
        // The fallback to the upstream list price is discounted too.
        assert_eq!(
            pricing.sell_quote_with(
                "other",
                "model",
                "model",
                tokens,
                Some(0.8),
                pricing.multiplier_for("vip"),
            ),
            Some((0.4, false))
        );
        assert!(pricing.validate().is_ok());
        let bad = PricingConfig {
            group_multipliers: [("vip".to_owned(), -1.0)].into_iter().collect(),
            ..PricingConfig::default()
        };
        assert!(bad.validate().is_err());
    }

    #[cfg(feature = "time-pricing")]
    #[test]
    fn time_of_use_prices_use_beijing_time_and_serving_route() {
        let mut pricing =
            toml::from_str::<Config>(include_str!("../../../config.external.example.toml"))
                .unwrap()
                .pricing;
        pricing.validate().unwrap();
        let quote = |model, minute: u64| {
            pricing.sell_quote_at(
                "DEEPSEEK",
                "group/daily",
                model,
                (0, 1_000_000, 0, 0),
                Some(8.0),
                "VIP",
                minute * 60_000,
            )
        };
        for (minute, expected) in [
            (59, 3.6),
            (60, 4.32),
            (599, 4.32),
            (600, 3.6),
            (900, 2.16),
            (960, 2.16),
            (1379, 2.16),
            (1380, 3.6),
            (1500, 4.32),
        ] {
            let (cost, explicit) = quote("DEEPSEEK-chat", minute).unwrap();
            assert!((cost - expected).abs() < 1e-9, "minute {minute}: {cost}");
            assert!(explicit);
        }
        assert_eq!(quote("other", 60), Some((7.2, false)));

        pricing.models.clear();
        let encoded = toml::to_string(&pricing).unwrap();
        let reloaded: PricingConfig = toml::from_str(&encoded).unwrap();
        let (cost, explicit) = reloaded
            .sell_quote_at(
                "deepseek",
                "daily",
                "deepseek-chat",
                (0, 1_000_000, 0, 0),
                None,
                "vip",
                60 * 60_000,
            )
            .unwrap();
        assert!((cost - 4.32).abs() < 1e-9, "{cost}");
        assert!(explicit);
        let (cost, explicit) = reloaded
            .sell_quote_at(
                "deepseek",
                "daily",
                "deepseek-chat",
                (0, 1_000_000, 0, 0),
                Some(8.0),
                "vip",
                59 * 60_000,
            )
            .unwrap();
        assert!((cost - 7.2).abs() < 1e-9, "{cost}");
        assert!(!explicit);
    }

    #[cfg(feature = "time-pricing")]
    #[test]
    fn time_of_use_rejects_invalid_and_overlapping_periods() {
        let parse = |offset, start, end, output| {
            let pricing: PricingConfig = serde_json::from_value(serde_json::json!({
                "time_of_use": {
                    "utc_offset": offset,
                    "models": {
                        "mock/model": [
                            { "start": "23:00", "end": "07:00", "input": 0.9, "output": 2.4 },
                            { "start": start, "end": end, "input": 1.0, "output": output },
                        ],
                    },
                },
            }))
            .unwrap();
            pricing.validate()
        };
        assert!(parse("+08:00", "07:00", "23:00", 0.0).is_ok());
        assert!(parse("+08:00", "06:00", "08:00", 1.0).is_err());
        assert!(parse("+08:00", "22:00", "00:00", 1.0).is_err());
        assert!(parse("+08:00", "07:00", "07:00", 1.0).is_err());
        assert!(parse("+08:00", "07:00", "24:00", 1.0).is_err());
        assert!(parse("+08:00", "07:00", "23:00", -1.0).is_err());
        assert!(parse("+00:00", "07:00", "23:00", 1.0).is_err());
    }

    #[test]
    fn group_members_are_priced_individually() {
        let mut pricing = PricingConfig::default();
        pricing.models.insert(
            "a/one".into(),
            crate::prices::ModelPrice {
                input: 1.0,
                output: 2.0,
                ..Default::default()
            },
        );
        pricing.models.insert(
            "b/two".into(),
            crate::prices::ModelPrice {
                input: 4.0,
                output: 8.0,
                ..Default::default()
            },
        );
        let ask = |provider: &str, model: &str| {
            pricing.sell_cost(
                provider,
                "group/daily",
                model,
                (1_000_000, 1_000_000, 0, 0),
                Some(0.01),
            )
        };
        assert_eq!(ask("a", "one"), Some(3.0));
        assert_eq!(ask("b", "two"), Some(12.0));
        // A member without its own entry falls back to the upstream cost.
        assert_eq!(ask("c", "three"), Some(0.01));
    }

    #[test]
    fn the_shipped_example_parses_and_matches_the_documented_shape() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("config.example.toml");
        let config = Config::load(&path).expect("config.example.toml should parse");

        let local = config
            .provider
            .iter()
            .find(|p| p.id == "local")
            .expect("example should ship a `local` provider");
        assert!(!local.models.is_empty());
        assert!(!local.embeddings.is_empty());
        assert!(!local.rerankers.is_empty());
        assert!(!local.ocrs.is_empty());

        let daily = config
            .group
            .iter()
            .find(|g| g.id == "daily")
            .expect("example should ship a `daily` group");
        assert!(!daily.routes.is_empty());
        assert!(!daily.rules.is_empty());

        // Hosted providers must round-trip their key pool and weights.
        let kimi = config
            .provider
            .iter()
            .find(|p| p.id == "kimi")
            .expect("example should ship a `kimi` provider");
        assert_eq!(kimi.api_keys.len(), 2);
        assert_eq!(kimi.weights.len(), 2);

        assert!(config.pricing.is_default());
        assert!(config.accounts.is_empty());

        let external = Config::load(&path.with_file_name("config.external.example.toml"))
            .expect("config.external.example.toml should parse");
        assert_ne!(config.port, external.port);
        assert!(external.token_is_public_default());
        assert_eq!(external.pricing.models.len(), 1);
        assert!(
            external
                .pricing
                .models
                .contains_key("deepseek/deepseek-chat")
        );
        assert_eq!(external.pricing.multiplier_for("vip"), 0.9);
    }

    #[test]
    fn provider_validate_blocks_link_local_and_unspecified_ips_but_allows_loopback_and_lan() {
        for bad in [
            "http://169.254.169.254/latest/meta-data/",
            "http://[fe80::1]/v1",
            "http://[::ffff:169.254.169.254]/v1",
            "http://0.0.0.0:8000/v1",
        ] {
            let provider: ProviderConfig = serde_json::from_value(serde_json::json!({
                "id": "bad",
                "protocol": "chat",
                "base_url": bad,
            }))
            .unwrap();
            assert!(provider.validate().is_err(), "{bad} should be rejected");
        }
        for good in [
            "http://127.0.0.1:11434/v1",
            "http://192.168.1.10:8000/v1",
            "https://100.67.8.211:31666/{model}/v1",
        ] {
            let provider: ProviderConfig = serde_json::from_value(serde_json::json!({
                "id": "good",
                "protocol": "chat",
                "base_url": good,
            }))
            .unwrap();
            assert!(provider.validate().is_ok(), "{good} should be allowed");
        }
    }

    #[test]
    fn provider_validate_handles_transport_auth_sni_host_and_templates() {
        let valid: ProviderConfig = serde_json::from_value(serde_json::json!({
            "id": "cncec",
            "protocol": "chat",
            "base_url": "https://100.67.8.211:31666",
            "path_template": "/{model}/v1/chat/completions",
            "auth_header": "X-CNCEC-Token",
            "auth_prefix": "",
            "extra_headers": {"X-Tenant": "seven"},
            "tls_ca_cert": "/etc/ssl/certs/cncec.pem",
            "tls_insecure_skip_verify": true,
            "tls_server_name": "llm.cncec.internal",
            "host_header": "llm.cncec.internal:31666",
            "images": ["flux-schnell"],
        }))
        .unwrap();
        valid.validate().unwrap();
        assert!(valid.serves("flux-schnell"));
        assert!(valid.lists_retrieval("flux-schnell", crate::serves::Serves::Image));

        for bad in [
            serde_json::json!({"id": "p", "protocol": "chat", "base_url": "https://{model}.example.com/v1"}),
            serde_json::json!({"id": "p", "protocol": "chat", "base_url": "https://api.example.com/v1", "path_template": "no-leading-slash"}),
            serde_json::json!({"id": "p", "protocol": "chat", "base_url": "https://api.example.com/v1", "path_template": "/../admin"}),
            serde_json::json!({"id": "p", "protocol": "chat", "base_url": "https://api.example.com/v1", "auth_header": "Host"}),
            serde_json::json!({"id": "p", "protocol": "chat", "base_url": "https://api.example.com/v1", "extra_headers": {"X-Bad": "a\nb"}}),
            serde_json::json!({"id": "p", "protocol": "chat", "base_url": "https://api.example.com/v1", "tls_server_name": "100.67.8.211"}),
            serde_json::json!({"id": "p", "protocol": "chat", "base_url": "https://api.example.com/v1", "host_header": "https://bad/path"}),
        ] {
            let p: ProviderConfig = serde_json::from_value(bad.clone()).unwrap();
            assert!(p.validate().is_err(), "expected validation failure for {bad}");
        }
    }

    #[test]
    fn env_secret_refs_load_without_rewriting_config_or_creating_blob() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let toml = r#"
port = 7001
token = "env:MAGPIE_TEST_GATEWAY_TOKEN"
default_provider = "cncec"

[[provider]]
id = "cncec"
protocol = "chat"
base_url = "https://100.67.8.211:31666"
api_keys = ["env:MAGPIE_TEST_UPSTREAM_KEY"]
models = ["deepseek-v3"]
images = ["flux-schnell"]
"#;
        std::fs::write(&path, toml).unwrap();

        let raw = Config::load(&path).unwrap();
        assert!(!raw.has_secrets());
        let (meta, secrets) = raw.split_secrets();
        assert_eq!(meta.token, "env:MAGPIE_TEST_GATEWAY_TOKEN");
        assert!(secrets.token.is_empty());
        assert!(secrets.api_keys.is_empty());

        // SAFETY: unique test-only environment variable names.
        unsafe {
            std::env::set_var("MAGPIE_TEST_GATEWAY_TOKEN", "gw-secret-from-env");
            std::env::set_var("MAGPIE_TEST_UPSTREAM_KEY", "sk-upstream-from-env");
        }
        let merged = Config::load_merged(&path).unwrap();
        unsafe {
            std::env::remove_var("MAGPIE_TEST_GATEWAY_TOKEN");
            std::env::remove_var("MAGPIE_TEST_UPSTREAM_KEY");
        }
        assert_eq!(merged.token, "gw-secret-from-env");
        assert_eq!(merged.provider[0].api_key_pool(), vec!["sk-upstream-from-env"]);
        assert!(!crate::secrets::secrets_path_for(&path).exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), toml);
    }

    #[test]
    fn image_default_group_and_multi_candidate_retrieval_resolution() {
        let mut config = Config::default();
        let p1: ProviderConfig = serde_json::from_value(serde_json::json!({
            "id": "primary",
            "protocol": "chat",
            "base_url": "http://127.0.0.1:8001/v1",
            "images": ["img-a"],
        }))
        .unwrap();
        let p2: ProviderConfig = serde_json::from_value(serde_json::json!({
            "id": "backup",
            "protocol": "chat",
            "base_url": "http://127.0.0.1:8002/v1",
            "images": ["img-b"],
        }))
        .unwrap();
        config.provider = vec![p1, p2];
        config.group.push(GroupConfig {
            id: "tbl-image".into(),
            name: "Bid Image".into(),
            routes: vec!["primary/img-a".into(), "backup/img-b".into()],
            rules: Vec::new(),
            classifier: String::new(),
            effort: String::new(),
            levels: Vec::new(),
            pick: String::new(),
            auto: false,
            weights: Vec::new(),
            routing: RoutingPolicy::Order,
            first_token_timeout_ms: 0,
            affinity: Affinity::Auto,
            patience_s: None,
        });

        let auto_img = config
            .auto_groups()
            .into_iter()
            .find(|g| g.id == "image")
            .expect("default image group should exist");
        assert_eq!(auto_img.routes, vec!["primary/img-a", "backup/img-b"]);
        assert!(!config.catalog().iter().any(|(id, _)| id == "group/image"));

        let candidates = config.resolve_retrieval_candidates("group/tbl-image", crate::serves::Serves::Image);
        assert_eq!(candidates.len(), 2);
        assert_eq!((candidates[0].0.id.as_str(), candidates[0].1.as_str()), ("primary", "img-a"));
        assert_eq!((candidates[1].0.id.as_str(), candidates[1].1.as_str()), ("backup", "img-b"));
    }
}
