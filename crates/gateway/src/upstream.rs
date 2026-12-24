//! The upstream HTTP client: one place that knows each protocol's URL
//! shape and auth headers.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use magpie_core::ir::CompletionRequest;
use magpie_core::{anthropic, chat, gemini, responses};
use serde_json::{Value, json};

use crate::config::{Protocol, ProviderConfig};

use crate::billing::{drops_billing_line, strip_billing_line};

use crate::maxoutput::apply_user_output;

/// A configured HTTP client (connection pooling, no total timeout: streams
/// may run for a long while).
pub fn http_client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .build()?)
}

/// Short-lived HTTP client for local CLI calls to the gateway (bypasses env
/// proxies and applies bounded connect and request timeouts).
pub fn loopback_http_client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()?)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CustomClientKey {
    origin_host: String,
    origin_port: u16,
    tls_ca_cert: String,
    ca_stamp: (u64, u64),
    tls_insecure_skip_verify: bool,
    tls_server_name: String,
    http1_only: bool,
    connect_timeout_ms: u64,
    request_timeout_ms: Option<u64>,
}

static CUSTOM_CLIENTS: OnceLock<Mutex<HashMap<CustomClientKey, reqwest::Client>>> = OnceLock::new();

fn load_ca_pem_bytes(spec: &str) -> anyhow::Result<(Vec<u8>, (u64, u64))> {
    let trimmed = spec.trim();
    if trimmed.starts_with("-----BEGIN") {
        return Ok((trimmed.as_bytes().to_vec(), (0, trimmed.len() as u64)));
    }
    let meta = std::fs::metadata(trimmed)
        .map_err(|_| anyhow::anyhow!("could not read custom TLS CA certificate file"))?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let bytes = std::fs::read(trimmed)
        .map_err(|_| anyhow::anyhow!("could not read custom TLS CA certificate file"))?;
    Ok((bytes, (mtime, meta.len())))
}

/// Validate that a provider's `tls_ca_cert` setting (file path or inline PEM)
/// parses as at least one valid X.509 PEM certificate.
pub fn validate_tls_ca_cert(spec: &str) -> anyhow::Result<()> {
    if spec.is_empty() {
        return Ok(());
    }
    let (bytes, _) = load_ca_pem_bytes(spec)?;
    let certs = reqwest::Certificate::from_pem_bundle(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid PEM certificate in tls_ca_cert"))?;
    if certs.is_empty() {
        anyhow::bail!("tls_ca_cert did not contain any valid PEM certificates");
    }
    Ok(())
}

/// Whether this provider requires a dedicated `reqwest::Client` instead of the
/// shared default client.
pub fn needs_custom_client(p: &ProviderConfig) -> bool {
    !p.tls_ca_cert.is_empty()
        || p.tls_insecure_skip_verify
        || !p.tls_server_name.is_empty()
        || !p.host_header.is_empty()
}

/// Return a pooled HTTP client configured for `p`'s TLS, SNI, and `Host`
/// overrides, reusing `default` when none are set.
pub async fn client_for(
    default: &reqwest::Client,
    p: &ProviderConfig,
) -> anyhow::Result<reqwest::Client> {
    if !needs_custom_client(p) {
        return Ok(default.clone());
    }
    build_cached_client(p, Duration::from_secs(15), None).await
}

/// Build a bounded HTTP client for provider discovery/probe tools, applying
/// `p`'s TLS, SNI, and `Host` overrides.
pub async fn tool_client_for(p: &ProviderConfig) -> anyhow::Result<reqwest::Client> {
    build_cached_client(p, Duration::from_secs(5), Some(Duration::from_secs(10))).await
}

async fn build_cached_client(
    p: &ProviderConfig,
    connect_timeout: Duration,
    request_timeout: Option<Duration>,
) -> anyhow::Result<reqwest::Client> {
    let parsed = ProviderConfig::parse_base_url(&p.base_url)?;
    let origin_host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("provider base URL is missing a host"))?
        .to_owned();
    let origin_port = parsed.port_or_known_default().unwrap_or(443);

    let (ca_bytes, ca_stamp) = if !p.tls_ca_cert.is_empty() {
        let (bytes, stamp) = load_ca_pem_bytes(&p.tls_ca_cert)?;
        (Some(bytes), stamp)
    } else {
        (None, (0, 0))
    };

    let http1_only = !p.host_header.is_empty();
    let key = CustomClientKey {
        origin_host: origin_host.clone(),
        origin_port,
        tls_ca_cert: p.tls_ca_cert.clone(),
        ca_stamp,
        tls_insecure_skip_verify: p.tls_insecure_skip_verify,
        tls_server_name: p.tls_server_name.clone(),
        http1_only,
        connect_timeout_ms: connect_timeout.as_millis() as u64,
        request_timeout_ms: request_timeout.map(|d| d.as_millis() as u64),
    };

    let cache = CUSTOM_CLIENTS.get_or_init(|| Mutex::new(HashMap::new()));
    // Only reuse cached SNI-pinned clients for IP targets; DNS targets may
    // rotate IPs over time, so re-resolve when host is a DNS name.
    let stripped_origin = origin_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&origin_host);
    let origin_ip = stripped_origin.parse::<IpAddr>().ok();
    let cacheable = p.tls_server_name.is_empty() || origin_ip.is_some();

    if cacheable {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(client) = guard.get(&key) {
            return Ok(client.clone());
        }
    }

    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout);
    if let Some(timeout) = request_timeout {
        builder = builder.timeout(timeout);
    }
    if http1_only {
        builder = builder.http1_only();
    }
    if p.tls_insecure_skip_verify {
        builder = builder.danger_accept_invalid_certs(true);
    }
    if let Some(bytes) = ca_bytes {
        let certs = reqwest::Certificate::from_pem_bundle(&bytes)
            .map_err(|_| anyhow::anyhow!("invalid PEM certificate in tls_ca_cert"))?;
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }
    if !p.tls_server_name.is_empty() {
        if let Some(ip) = origin_ip {
            builder = builder.resolve(&p.tls_server_name, SocketAddr::new(ip, origin_port));
        } else {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((stripped_origin, origin_port))
                    .await
                    .map_err(|e| anyhow::anyhow!("could not resolve upstream host: {e}"))?
                    .collect();
            if addrs.is_empty() {
                anyhow::bail!("upstream host resolved to no addresses");
            }
            builder = builder.resolve_to_addrs(&p.tls_server_name, &addrs);
        }
    }
    let client = builder.build()?;
    if cacheable {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= 64 {
            guard.clear();
        }
        guard.insert(key, client.clone());
    }
    Ok(client)
}

/// Rewrite a request URL's host to `p.tls_server_name` when SNI override is
/// configured; the custom client's `resolve()` pins TCP back to the original
/// endpoint while rustls sends the configured SNI.
pub fn rewrite_url_for_sni(url: &str, p: &ProviderConfig) -> anyhow::Result<String> {
    if p.tls_server_name.is_empty() {
        return Ok(url.to_owned());
    }
    let mut parsed = reqwest::Url::parse(url)?;
    parsed
        .set_host(Some(&p.tls_server_name))
        .map_err(|_| anyhow::anyhow!("invalid tls_server_name `{}`", p.tls_server_name))?;
    Ok(parsed.into())
}

/// Resolve the final upstream URL for a chat/responses/anthropic/gemini or
/// retrieval/image endpoint, supporting `{model}` in `base_url` and optional
/// `path_template` (`/{model}/v1/chat/completions` or `/{model}/v1/{endpoint}`).
pub fn resolve_endpoint_url(
    p: &ProviderConfig,
    model: &str,
    default_endpoint: &str,
    base_override: Option<&str>,
) -> anyhow::Result<String> {
    let escaped_model = path_escape(model);
    let raw_base = base_override.unwrap_or(&p.base_url);
    let base = raw_base.replace("{model}", &escaped_model);
    let base = base.trim_end_matches('/');
    let endpoint_clean = default_endpoint.trim_start_matches('/');
    let url = if !p.path_template.is_empty() && base_override.is_none() {
        let rendered = p
            .path_template
            .replace("{model}", &escaped_model)
            .replace("{endpoint}", endpoint_clean);
        format!("{base}{rendered}")
    } else if endpoint_clean.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{endpoint_clean}")
    };
    rewrite_url_for_sni(&url, p)
}

/// Build the upstream request body for a provider, translating from the IR
/// and renaming the model to the upstream's spelling.
pub fn build_request(
    p: &ProviderConfig,
    req: &CompletionRequest,
    model: &str,
    client_anthropic: bool,
) -> magpie_core::Result<Value> {
    // Claude Code's billing line, which changes every turn, to a vendor's
    // model or another API's Claude: its prompt cache would miss from the
    // first byte, so the line goes on only to a Claude model asked on
    // Anthropic's Messages API (the reference's `billing_line.go`, #1600).
    // A Max output the user set for the model lowers a request asking for
    // more on any target, and fills an unnamed limit headed for Anthropic's
    // API, which needs one (the reference's `maxoutput.go`, #1792).
    let strip = client_anthropic && drops_billing_line(p.protocol, model);
    let limit = p.output_of(model);
    let owned;
    let req = if strip || limit > 0 {
        let mut copy = req.clone();
        if strip {
            strip_billing_line(&mut copy.system);
        }
        apply_user_output(&mut copy, p.protocol, limit);
        owned = copy;
        &owned
    } else {
        req
    };
    let mut body = match p.protocol {
        Protocol::Chat => chat::encode_request(req, model),
        Protocol::Anthropic => anthropic::encode_request(req, model),
        Protocol::Responses => responses::encode_request(req, model),
        Protocol::Gemini => gemini::encode_request(req, model),
    }?;
    let host = ProviderConfig::parse_base_url(&p.base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned));
    if p.protocol == Protocol::Chat && host.as_deref() == Some("openrouter.ai") {
        if body.get("usage").is_none() {
            body["usage"] = json!({"include": true});
        }
        if let Some(options) = body.get("web_search_options") {
            if options.as_object().is_none_or(|m| !m.is_empty()) {
                return Err(magpie_core::CoreError::Invalid {
                    field: "web_search",
                    detail: "configured Chat search options cannot be translated to the OpenRouter web plugin".into(),
                });
            }
            body.as_object_mut()
                .expect("request body object")
                .remove("web_search_options");
            body["plugins"] = json!([{"id":"web"}]);
        }
    }
    // DeepSeek's chat API has no max_completion_tokens and ignores one,
    // so a client that asks OpenAI's way gets DeepSeek's 8K default. A
    // request that names max_tokens too goes as it is, since DeepSeek
    // reads that one. OpenAI's and Azure's APIs want the OpenAI field.
    if p.protocol == Protocol::Chat && host.as_deref() == Some("api.deepseek.com") {
        body = deepseek_reply_limit(body);
    }
    // A pinning Cline provider serves a DeepSeek model from DeepSeek's
    // own API: the Chat body names that upstream (the reference's
    // `clinePin`). Only Chat bodies pin, and only the models Cline
    // would route elsewhere; everything else passes through.
    body = crate::cline::pin_to_upstream(
        body,
        &p.base_url,
        p.pin_upstream,
        p.protocol == Protocol::Chat,
        model,
    );
    // DeepSeek's validator takes a tool pattern's null escape as `\u0000`,
    // not ECMAScript's `\0` (#370).
    body = crate::deepseek_schema::deepseek_tool_patterns(body, host.as_deref());
    // Moonshot refuses an untyped enum in a tool schema (#886), and since
    // kimi-k2.5 locks temperature and top_p.
    body = crate::kimi_schema::kimi_tool_enum_types(body, host.as_deref());
    // Moonshot expands a `$ref` and refuses a target that names no type.
    body = crate::kimi_schema::kimi_tool_ref_types(body, host.as_deref());
    body = crate::kimi_schema::kimi_locked_sampling(body, host.as_deref(), model);
    // OpenRouter's grammar compiler refuses a oneOf whose branches are not
    // provably disjoint; anyOf holds the same branches.
    body = crate::oneof_schema::one_of_as_any_of(body, host.as_deref());
    // xAI turns away a tool whose `pattern` Rust's regex syntax can't
    // parse, where ECMAScript reads the same pattern fine. Every protocol
    // carries tool schemas, so this runs wherever the tools are.
    body = crate::grok_schema::grok_tool_patterns(body, model, host.as_deref());
    // Gemini's function-calling schema is an OpenAPI subset: a list type,
    // an array with no items, or properties/enum with no type are refused
    // (the reference's `devinGeminiSchema`, `1530c5ef`). Every Gemini
    // upstream reads `functionDeclarations[].parameters` the same, so the
    // fix rides on the protocol rather than a host.
    body = crate::gemini_schema::gemini_tool_schemas(body, p.protocol == Protocol::Gemini);
    if p.protocol == Protocol::Responses
        && host.as_deref() == Some("api.x.ai")
        && let Some(include) = body.get_mut("include").and_then(Value::as_array_mut)
    {
        include.retain(|v| v != "web_search_call.action.sources");
        if include.is_empty() {
            body.as_object_mut()
                .expect("request body object")
                .remove("include");
        }
    }
    // Gemini names the model in the request URL, not in the JSON body.
    if p.protocol == Protocol::Gemini
        && let Some(object) = body.as_object_mut()
    {
        object.remove("model");
    }
    Ok(body)
}

/// DeepSeek's chat API has no `max_completion_tokens` and ignores one, so
/// a client that asks OpenAI's way gets DeepSeek's 8K default. Rename it
/// in place; a request that names `max_tokens` too goes as it is, since
/// DeepSeek reads that one. OpenAI's and Azure's APIs want OpenAI's field,
/// so no other host is touched.
fn deepseek_reply_limit(mut body: Value) -> Value {
    if body.get("max_tokens").is_some() {
        return body;
    }
    let Some(max) = body.get("max_completion_tokens").cloned() else {
        return body;
    };
    if let Some(object) = body.as_object_mut() {
        object.remove("max_completion_tokens");
        object.insert("max_tokens".into(), max);
    }
    body
}

/// POST the body upstream; the URL shape and auth follow the protocol.
pub async fn send(
    http: &reqwest::Client,
    p: &ProviderConfig,
    api_key: &str,
    body: &Value,
    model: &str,
    stream: bool,
) -> anyhow::Result<reqwest::Response> {
    send_at(http, p, api_key, body, model, stream, None).await
}

/// POST a pre-serialized JSON payload upstream without keeping the DOM tree alive across the await.
pub async fn send_json_bytes(
    http: &reqwest::Client,
    p: &ProviderConfig,
    api_key: &str,
    payload: Vec<u8>,
    model: &str,
    stream: bool,
) -> anyhow::Result<reqwest::Response> {
    send_json_bytes_at(http, p, api_key, payload, model, stream, None).await
}

/// `send` with an optional base override: a continuation's DeepSeek
/// `prefix` ask goes under `/beta`, beside the `/v1` the configured base
/// carries.
pub async fn send_at(
    http: &reqwest::Client,
    p: &ProviderConfig,
    api_key: &str,
    body: &Value,
    model: &str,
    stream: bool,
    base_override: Option<String>,
) -> anyhow::Result<reqwest::Response> {
    let payload = serde_json::to_vec(body)?;
    send_json_bytes_at(http, p, api_key, payload, model, stream, base_override).await
}

/// `send_at` accepting an already-serialized JSON byte buffer.
pub async fn send_json_bytes_at(
    http: &reqwest::Client,
    p: &ProviderConfig,
    api_key: &str,
    payload: Vec<u8>,
    model: &str,
    stream: bool,
    base_override: Option<String>,
) -> anyhow::Result<reqwest::Response> {
    let client = client_for(http, p).await?;
    let default_endpoint = match p.protocol {
        Protocol::Chat => "chat/completions".to_owned(),
        Protocol::Anthropic => "v1/messages".to_owned(),
        Protocol::Responses => "responses".to_owned(),
        Protocol::Gemini => {
            let method = if stream {
                "streamGenerateContent?alt=sse"
            } else {
                "generateContent"
            };
            format!("models/{}:{method}", path_escape(model))
        }
    };
    let effective_base = base_override.as_deref();
    let url = resolve_endpoint_url(p, model, &default_endpoint, effective_base)?;
    let mut req = client.post(&url);
    req = authenticate_provider(req, p, api_key);
    req = apply_provider_headers(req, p);
    // The Cline API answers its free models 403 without the desktop
    // app's headers (the reference's `ClineClient`, `cline.go`). The
    // headers ride on the effective base, so a continuation's base
    // override decides too; any other host's request is untouched.
    let cline_base = effective_base.unwrap_or(&p.base_url).trim_end_matches('/');
    if let Some(headers) = crate::cline::cline_headers(cline_base) {
        for (name, value) in headers {
            req = req.header(name, value);
        }
    }

    let resp = req
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(payload)
        .send()
        .await?;
    Ok(resp)
}

/// Shared authentication for inference and administrative provider checks,
/// honoring optional per-provider `auth_header` and `auth_prefix` overrides.
pub(crate) fn authenticate_provider(
    mut request: reqwest::RequestBuilder,
    p: &ProviderConfig,
    api_key: &str,
) -> reqwest::RequestBuilder {
    if p.auth_header.is_empty() && p.auth_prefix.is_none() {
        return authenticate(request, p.protocol, api_key);
    }
    if p.protocol == Protocol::Anthropic
        && !p
            .extra_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("anthropic-version"))
    {
        request = request.header("anthropic-version", "2023-06-01");
    }
    if api_key.is_empty() {
        return request;
    }
    let header_name = if !p.auth_header.is_empty() {
        p.auth_header.as_str()
    } else {
        match p.protocol {
            Protocol::Chat | Protocol::Responses => "authorization",
            Protocol::Anthropic => "x-api-key",
            Protocol::Gemini => "x-goog-api-key",
        }
    };
    let prefix = match &p.auth_prefix {
        Some(prefix) => prefix.as_str(),
        None if header_name.eq_ignore_ascii_case("authorization") => "Bearer ",
        None => "",
    };
    request.header(header_name, format!("{prefix}{api_key}"))
}

/// Apply static per-provider extra headers and explicit `Host` override.
pub(crate) fn apply_provider_headers(
    mut request: reqwest::RequestBuilder,
    p: &ProviderConfig,
) -> reqwest::RequestBuilder {
    for (name, value) in &p.extra_headers {
        request = request.header(name.as_str(), value.as_str());
    }
    if !p.host_header.is_empty() {
        request = request.header(reqwest::header::HOST, p.host_header.as_str());
    }
    request
}

/// Shared default authentication for inference and administrative checks.
pub(crate) fn authenticate(
    mut request: reqwest::RequestBuilder,
    protocol: Protocol,
    api_key: &str,
) -> reqwest::RequestBuilder {
    match protocol {
        Protocol::Chat | Protocol::Responses => {
            if !api_key.is_empty() {
                request = request.bearer_auth(api_key);
            }
        }
        Protocol::Anthropic => {
            request = request.header("anthropic-version", "2023-06-01");
            if !api_key.is_empty() {
                request = request.header("x-api-key", api_key);
            }
        }
        Protocol::Gemini => {
            if !api_key.is_empty() {
                request = request.header("x-goog-api-key", api_key);
            }
        }
    }
    request
}

/// An upstream error response after its body has been consumed.
#[derive(Debug)]
pub struct UpstreamError {
    /// A readable message for agents and logs.
    pub message: String,
    /// The parsed JSON body, when there was one. It is used only to extract
    /// cooldown metadata and is never persisted.
    pub body: Value,
}

/// The most of an upstream error body worth reading. A vendor that answers
/// an error with a whole page (or a reply) must not hold the client while
/// it is read; past this the status alone is the message.
const MAX_ERROR_BODY: usize = 1 << 20;

/// Pull a readable message out of an upstream error body. Takes the
/// response: reading its body consumes it, and callers only want the
/// status after this. At most `MAX_ERROR_BODY` bytes are read; a longer
/// body is dropped, as its head is not worth holding a client for.
pub async fn error_detail(mut resp: reqwest::Response) -> UpstreamError {
    let status = resp.status();
    let mut bytes = Vec::new();
    if resp
        .content_length()
        .is_some_and(|length| length > MAX_ERROR_BODY as u64)
    {
        return UpstreamError {
            message: format!("upstream {status}"),
            body: Value::Null,
        };
    }
    loop {
        let chunk = match resp.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => {
                return UpstreamError {
                    message: format!("upstream {status}"),
                    body: Value::Null,
                };
            }
        };
        if bytes.len() + chunk.len() > MAX_ERROR_BODY {
            return UpstreamError {
                message: format!("upstream {status}"),
                body: Value::Null,
            };
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return UpstreamError {
            message: format!("upstream {status}"),
            body: Value::Null,
        };
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let body = serde_json::from_str(&text).unwrap_or(Value::Null);
    let message = body
        .pointer("/error/message")
        .or_else(|| body.pointer("/message"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or(text);
    UpstreamError {
        message: format!("upstream {status}: {message}"),
        body,
    }
}

/// An error body in the Chat Completions shape.
pub fn chat_error(status: reqwest::StatusCode, message: &str) -> Value {
    let kind = if status == reqwest::StatusCode::BAD_REQUEST {
        "invalid_request_error"
    } else {
        "upstream_error"
    };
    chat_error_kind(status, message, kind)
}

/// A Chat-shaped error with the type the client sees, not the status's
/// default. The reference's `writeErrorSaid` names the type for each
/// status (a 413 is `request_too_large`, an overflow a 400
/// `context_length_exceeded`) and says it in every client shape.
pub fn chat_error_kind(status: reqwest::StatusCode, message: &str, kind: &str) -> Value {
    let code = if magpie_core::stream_error::overflow_words(message) {
        json!("context_length_exceeded")
    } else {
        json!(status.as_u16())
    };
    json!({"error": {"message": message, "type": kind, "code": code}})
}

/// An error body in the Gemini generateContent shape.
pub fn gemini_error(status: reqwest::StatusCode, message: &str) -> Value {
    gemini_error_reason(status, message, gemini_reason(status.as_u16()))
}

pub fn gemini_reason(status: u16) -> &'static str {
    match status {
        400 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        408 => "DEADLINE_EXCEEDED",
        413 => "INVALID_ARGUMENT",
        429 => "RESOURCE_EXHAUSTED",
        500 => "INTERNAL",
        502 | 503 | 529 => "UNAVAILABLE",
        _ => "UNKNOWN",
    }
}

/// A Gemini-shaped error with the reason the client sees.
pub fn gemini_error_reason(
    status: reqwest::StatusCode,
    message: &str,
    reason: &'static str,
) -> Value {
    json!({"error": {"code": status.as_u16(), "message": message, "status": reason}})
}

/// An error body in the Anthropic Messages shape.
pub fn anthropic_error(status: reqwest::StatusCode, message: &str) -> Value {
    let kind = match status.as_u16() {
        400 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        529 => "overloaded_error",
        _ => "api_error",
    };
    anthropic_error_kind(message, kind)
}

/// An Anthropic-shaped error with the type the client sees.
pub fn anthropic_error_kind(message: &str, kind: &str) -> Value {
    json!({"type": "error", "error": {"type": kind, "message": message}})
}
/// Percent-encode a model for one path segment.
fn path_escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// An error body in the OpenAI Responses shape.
pub fn responses_error(status: reqwest::StatusCode, message: &str) -> Value {
    let kind = if status == reqwest::StatusCode::BAD_REQUEST {
        "invalid_request_error"
    } else {
        "upstream_error"
    };
    responses_error_kind(status, message, kind)
}

/// A Responses-shaped error with the type the client sees.
pub fn responses_error_kind(status: reqwest::StatusCode, message: &str, kind: &str) -> Value {
    chat_error_kind(status, message, kind)
}

#[cfg(test)]
mod search_tests {
    use super::*;

    fn provider(protocol: Protocol, url: &str) -> ProviderConfig {
        serde_json::from_value(json!({"id":"fixture", "protocol":protocol, "base_url":url}))
            .unwrap()
    }
    fn search_request() -> CompletionRequest {
        responses::decode_request(
            &json!({"model":"client", "input":"hello", "tools":[{"type":"web_search"}]}),
        )
        .unwrap()
    }

    /// Serve one error body on a loopback port, and hand back the
    /// response as the gateway would read it.
    async fn error_response(body: Vec<u8>, length: Option<usize>) -> reqwest::Response {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request).await;
            let length = match length {
                Some(length) => format!("Content-Length: {length}\r\n"),
                None => String::new(),
            };
            let head = format!("HTTP/1.1 400 Bad Request\r\n{length}Connection: close\r\n\r\n");
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        reqwest::Client::new()
            .post(format!("http://{address}/"))
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn an_error_body_past_the_limit_is_reported_by_status_alone() {
        // A Content-Length that already says it is too long is not read.
        let resp = error_response(vec![b'x'; 8], Some(MAX_ERROR_BODY + 1)).await;
        let error = error_detail(resp).await;
        assert_eq!(error.message, "upstream 400 Bad Request");
        assert_eq!(error.body, Value::Null);
        // A body that only outgrows the limit while it is read is dropped
        // too, and the stream ends without a hang.
        let resp = error_response(vec![b'x'; MAX_ERROR_BODY + 1], None).await;
        let error = error_detail(resp).await;
        assert_eq!(error.message, "upstream 400 Bad Request");
        assert_eq!(error.body, Value::Null);
    }

    #[tokio::test]
    async fn a_normal_error_body_keeps_its_readable_message() {
        let body = br#"{"error":{"message":"model is gone"}}"#.to_vec();
        let resp = error_response(body.clone(), Some(body.len())).await;
        let error = error_detail(resp).await;
        assert_eq!(error.message, "upstream 400 Bad Request: model is gone");
        assert_eq!(error.body["error"]["message"], "model is gone");
    }

    #[test]
    fn openrouter_uses_web_plugin_only_on_its_exact_host() {
        for url in [
            "https://openrouter.ai/api/v1",
            "https://OPENROUTER.AI:443/api/v1",
        ] {
            let out = build_request(
                &provider(Protocol::Chat, url),
                &search_request(),
                "up",
                false,
            )
            .unwrap();
            assert_eq!(out["plugins"], json!([{"id":"web"}]));
            assert!(out.get("web_search_options").is_none());
        }
        for url in [
            "https://openrouter.ai.evil.invalid/v1",
            "https://example.invalid/openrouter.ai/v1",
            "https://api.openai.com/v1",
        ] {
            let out = build_request(
                &provider(Protocol::Chat, url),
                &search_request(),
                "up",
                false,
            )
            .unwrap();
            assert!(out.get("plugins").is_none());
            assert_eq!(out["web_search_options"], json!({}));
        }
    }

    #[test]
    fn openrouter_does_not_silently_drop_native_chat_search_options() {
        let request = chat::decode_request(&json!({"model":"client", "messages":[],
            "web_search_options":{"search_context_size":"low"}}))
        .unwrap();
        assert!(
            build_request(
                &provider(Protocol::Chat, "https://openrouter.ai/api/v1"),
                &request,
                "up",
                false,
            )
            .is_err()
        );
        let out = build_request(
            &provider(Protocol::Chat, "https://api.openai.com/v1"),
            &request,
            "up",
            false,
        )
        .unwrap();
        assert_eq!(out["web_search_options"]["search_context_size"], "low");
    }

    #[test]
    fn xai_does_not_receive_openai_search_sources_include() {
        for (url, has_include) in [
            ("https://api.x.ai/v1", false),
            ("https://api.x.ai.evil.invalid/v1", true),
            ("https://api.openai.com/v1", true),
        ] {
            let out = build_request(
                &provider(Protocol::Responses, url),
                &search_request(),
                "up",
                false,
            )
            .unwrap();
            assert_eq!(out["tools"][0]["type"], "web_search");
            assert_eq!(out.get("include").is_some(), has_include);
        }
    }

    #[test]
    fn deepseek_reads_openais_reply_limit_as_max_tokens() {
        // A body naming only OpenAI's field: DeepSeek would ignore it and
        // fall back to its 8K default.
        let renamed = deepseek_reply_limit(json!({"model":"m", "max_completion_tokens":700}));
        assert_eq!(renamed["max_tokens"], 700);
        assert!(renamed.get("max_completion_tokens").is_none());
        // A body that already names max_tokens keeps it, and drops nothing
        // else it was sent.
        let both = deepseek_reply_limit(json!({"model":"m", "max_tokens":900,
            "max_completion_tokens":700, "temperature":0.2}));
        assert_eq!(both["max_tokens"], 900);
        assert_eq!(both["max_completion_tokens"], 700);
        assert_eq!(both["temperature"], 0.2);
        // Nothing to rename comes back as it was.
        let plain = deepseek_reply_limit(json!({"model":"m", "messages":[]}));
        assert_eq!(plain, json!({"model":"m", "messages":[]}));
        // The rule is wired to DeepSeek's Chat API alone: OpenAI's, a
        // lookalike host and a non-Chat protocol keep OpenAI's field.
        let request = chat::decode_request(&json!({"model":"m",
            "messages":[{"role":"user","content":"hi"}], "max_tokens":700}))
        .unwrap();
        for host in [
            "https://api.openai.com/v1",
            "https://api.deepseek.com.evil.invalid/v1",
        ] {
            let out =
                build_request(&provider(Protocol::Chat, host), &request, "up", false).unwrap();
            assert_eq!(out["max_tokens"], 700);
        }
    }
    #[test]
    fn disabled_search_never_enables_openrouter_plugin_or_search_include() {
        let request = responses::decode_request(
            &json!({"model":"m", "tools":[{"type":"web_search"}], "tool_choice":"none"}),
        )
        .unwrap();
        for (protocol, url) in [
            (Protocol::Chat, "https://openrouter.ai/api/v1"),
            (Protocol::Responses, "https://api.openai.com/v1"),
        ] {
            let out = build_request(&provider(protocol, url), &request, "up", false).unwrap();
            for key in ["plugins", "tools", "web_search_options", "include"] {
                assert!(out.get(key).is_none());
            }
        }
    }

    #[test]
    fn a_grok_tool_pattern_is_respelled_before_it_goes_upstream() {
        let request = anthropic::decode_request(&json!({"model":"client", "max_tokens":16,
            "messages":[{"role":"user","content":"hi"}],
            "tools":[{"name":"t","input_schema":{"type":"object","properties":{
                "x":{"type":"string","pattern":"^[^\\s[\\]]+$"}}}}]}))
        .unwrap();
        // A relay that serves Grok under its own model name.
        let out = build_request(
            &provider(Protocol::Anthropic, "https://relay.example/v1"),
            &request,
            "grok-4.6",
            true,
        )
        .unwrap();
        assert_eq!(
            out["tools"][0]["input_schema"]["properties"]["x"]["pattern"],
            r"^[^\s\[\]]+$"
        );
        // xAI's own API counts by its host, whatever the model is called.
        let xai = build_request(
            &provider(Protocol::Anthropic, "https://api.x.ai/v1"),
            &request,
            "my-alias",
            true,
        )
        .unwrap();
        assert_eq!(
            xai["tools"][0]["input_schema"]["properties"]["x"]["pattern"],
            r"^[^\s\[\]]+$"
        );
        // Another model's tools go as they came, on a relay or on a
        // lookalike host.
        for (url, model) in [
            ("https://relay.example/v1", "claude-sonnet-5"),
            ("https://api.x.ai.evil.invalid/v1", "claude-sonnet-5"),
        ] {
            let other =
                build_request(&provider(Protocol::Anthropic, url), &request, model, true).unwrap();
            assert_eq!(
                other["tools"][0]["input_schema"]["properties"]["x"]["pattern"],
                r"^[^\s[\]]+$"
            );
        }
    }

    #[test]
    fn a_deepseek_tool_pattern_gets_its_null_escape_respelled() {
        let request = chat::decode_request(&json!({"model":"client",
            "messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"Artifact","parameters":{
                "type":"object","properties":{
                    "content":{"type":"string","pattern":"^[^\\0]*$"}}}}}]}))
        .unwrap();
        let out = build_request(
            &provider(Protocol::Chat, "https://api.deepseek.com/v1"),
            &request,
            "up",
            false,
        )
        .unwrap();
        assert_eq!(
            out["tools"][0]["function"]["parameters"]["properties"]["content"]["pattern"],
            r"^[^\u0000]*$"
        );
        // Every other host keeps ECMAScript's own spelling.
        for url in [
            "https://api.openai.com/v1",
            "https://api.deepseek.com.evil.invalid/v1",
        ] {
            let other =
                build_request(&provider(Protocol::Chat, url), &request, "up", false).unwrap();
            assert_eq!(
                other["tools"][0]["function"]["parameters"]["properties"]["content"]["pattern"],
                r"^[^\0]*$"
            );
        }
    }

    #[test]
    fn a_kimi_tool_enum_gets_its_type_and_a_locked_model_loses_its_sampling() {
        let request = chat::decode_request(&json!({"model":"client",
            "messages":[{"role":"user","content":"hi"}], "temperature":0.1, "top_p":1,
            "tools":[{"type":"function","function":{"name":"t","parameters":{
                "type":"object","properties":{"kind":{"enum":["text","icon"]}}}}}]}))
        .unwrap();
        let out = build_request(
            &provider(Protocol::Chat, "https://api.moonshot.ai/v1"),
            &request,
            "kimi-k2.5",
            false,
        )
        .unwrap();
        assert_eq!(
            out["tools"][0]["function"]["parameters"]["properties"]["kind"]["type"],
            "string"
        );
        assert!(out.get("temperature").is_none());
        assert!(out.get("top_p").is_none());
        // A range model keeps the sampling it was given.
        let ranged = build_request(
            &provider(Protocol::Chat, "https://api.moonshot.ai/v1"),
            &request,
            "kimi-k2-0905-preview",
            false,
        )
        .unwrap();
        assert_eq!(ranged["temperature"], 0.1);
        assert_eq!(ranged["top_p"], 1.0);
        // Another host keeps both the untyped enum and the sampling.
        let other = build_request(
            &provider(Protocol::Chat, "https://api.openai.com/v1"),
            &request,
            "kimi-k2.5",
            false,
        )
        .unwrap();
        assert!(
            other["tools"][0]["function"]["parameters"]["properties"]["kind"]
                .get("type")
                .is_none()
        );
        assert_eq!(other["temperature"], 0.1);
    }

    #[test]
    fn a_kimi_ref_target_is_typed_on_every_upstream_dialect() {
        let schema = json!({
            "type":"object",
            "properties":{
                "a":{"$ref":"#/$defs/oneOf"},
                "b":{"$ref":"#/$defs/allOf"},
                "c":{"$ref":"#/$defs/props"},
                "d":{"$ref":"#/$defs/minLength"},
                "e":{"$ref":"#/$defs/any"},
                "f":{"$ref":"#/$defs/empty"}
            },
            "$defs":{
                "oneOf":{"oneOf":[{"type":"string"},{"type":"number"}]},
                "allOf":{"allOf":[{"type":"string"}]},
                "props":{"properties":{"x":{"type":"string"}}},
                "minLength":{"minLength":1},
                "any":{"anyOf":[{"type":"string"},{"$ref":"#/$defs/any"}]},
                "empty":{}
            }
        });
        for (protocol, base_url) in [
            (Protocol::Chat, "https://api.kimi.com/coding/v1"),
            (Protocol::Anthropic, "https://api.kimi.com/coding"),
            (Protocol::Responses, "https://api.kimi.com/coding/v1"),
            (Protocol::Gemini, "https://api.kimi.com/coding/v1beta"),
        ] {
            let client = json!({
                "model":"client",
                "messages":[{"role":"user","content":"hi"}],
                "max_tokens":16,
                "tools":[{"type":"function","function":{"name":"t","parameters":schema}}],
            });
            let request = chat::decode_request(&client).unwrap();
            let out =
                build_request(&provider(protocol, base_url), &request, "kimi-k3", false).unwrap();
            let schema = out
                .pointer("/tools/0/function/parameters")
                .or_else(|| out.pointer("/tools/0/parameters"))
                .or_else(|| out.pointer("/tools/0/input_schema"))
                .or_else(|| out.pointer("/tools/0/functionDeclarations/0/parameters"))
                .expect("the tool schema");
            let defs = &schema["$defs"];
            if protocol == Protocol::Gemini {
                // Gemini's OpenAPI subset takes no list type: the union
                // Kimi's typing wrote is spelled as anyOf branches
                // (gemini_schema, the reference's devinGeminiSchema).
                assert!(
                    !matches!(defs["oneOf"]["type"], Value::Array(_)),
                    "{protocol:?}"
                );
                let branches = defs["oneOf"]["anyOf"].as_array().expect("anyOf branches");
                assert!(
                    branches.contains(&json!({"type": "string"}))
                        && branches.contains(&json!({"type": "number"})),
                    "{protocol:?}: {branches:?}"
                );
            } else {
                assert_eq!(
                    defs["oneOf"]["type"],
                    json!(["string", "number"]),
                    "{protocol:?}"
                );
            }
            assert_eq!(defs["allOf"]["type"], "string", "{protocol:?}");
            assert_eq!(defs["props"]["type"], "object", "{protocol:?}");
            assert_eq!(defs["minLength"]["type"], "string", "{protocol:?}");
            assert!(defs["any"].get("type").is_none(), "{protocol:?}");
            assert!(defs["empty"].get("type").is_none(), "{protocol:?}");
        }

        // Another provider is sent the schema unchanged.
        let request = chat::decode_request(&json!({
            "model":"client","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"t","parameters":schema}}],
        }))
        .unwrap();
        let other = build_request(
            &provider(Protocol::Chat, "https://api.openai.com/v1"),
            &request,
            "kimi-k3",
            false,
        )
        .unwrap();
        assert!(
            other["tools"][0]["function"]["parameters"]["$defs"]["oneOf"]
                .get("type")
                .is_none()
        );
    }

    #[test]
    fn an_openrouter_tool_one_of_reaches_it_as_any_of() {
        let request = chat::decode_request(&json!({"model":"client",
            "messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"t","parameters":{
                "type":"object","properties":{"x":{"oneOf":[
                    {"type":"string"},{"type":"integer"}]}}}}}]}))
        .unwrap();
        let out = build_request(
            &provider(Protocol::Chat, "https://openrouter.ai/api/v1"),
            &request,
            "up",
            false,
        )
        .unwrap();
        let x = &out["tools"][0]["function"]["parameters"]["properties"]["x"];
        assert!(x.get("oneOf").is_none());
        assert_eq!(x["anyOf"], json!([{"type":"string"},{"type":"integer"}]));
        // Every other host keeps oneOf.
        let other = build_request(
            &provider(Protocol::Chat, "https://api.openai.com/v1"),
            &request,
            "up",
            false,
        )
        .unwrap();
        assert_eq!(
            other["tools"][0]["function"]["parameters"]["properties"]["x"]["oneOf"],
            json!([{"type":"string"},{"type":"integer"}])
        );
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;

    fn provider(url: &str, pin_upstream: bool) -> ProviderConfig {
        serde_json::from_value(
            json!({"id":"fixture", "protocol":"chat", "base_url":url, "pin_upstream":pin_upstream}),
        )
        .unwrap()
    }

    fn chat_request() -> CompletionRequest {
        chat::decode_request(&json!({"model":"client",
            "messages":[{"role":"user","content":"hi"}]}))
        .unwrap()
    }

    fn pinned(body: &Value) -> bool {
        body.get("providerOptions") == Some(&json!({"gateway": {"only": ["deepseek"]}}))
    }

    #[test]
    fn a_pinning_cline_provider_pins_deepseek_chat_bodies() {
        // The Chat body a pinning Cline provider sends for a DeepSeek
        // model names DeepSeek's own API; the same model through the
        // same provider unpinned, or through another vendor pinned,
        // carries no such field.
        let out = build_request(
            &provider("https://api.cline.bot/api/v1", true),
            &chat_request(),
            "cline-pass/deepseek-v4.1-flash",
            false,
        )
        .unwrap();
        assert!(pinned(&out), "{out}");
        let unpinned = build_request(
            &provider("https://api.cline.bot/api/v1", false),
            &chat_request(),
            "cline-pass/deepseek-v4.1-flash",
            false,
        )
        .unwrap();
        assert!(unpinned.get("providerOptions").is_none(), "{unpinned}");
        let elsewhere = build_request(
            &provider("https://api.openai.com/v1", true),
            &chat_request(),
            "deepseek-v4-pro",
            false,
        )
        .unwrap();
        assert!(elsewhere.get("providerOptions").is_none(), "{elsewhere}");
    }

    #[test]
    fn pinning_never_touches_free_models_or_client_options() {
        // Cline's free models are served where Cline puts them, and a
        // client naming its own providerOptions keeps them.
        let free = build_request(
            &provider("https://api.cline.bot/api/v1", true),
            &chat_request(),
            "cline-free/deepseek-v4.1-flash",
            false,
        )
        .unwrap();
        assert!(free.get("providerOptions").is_none(), "{free}");
        let mut body = build_request(
            &provider("https://api.cline.bot/api/v1", true),
            &chat_request(),
            "deepseek-v4-pro",
            false,
        )
        .unwrap();
        assert!(pinned(&body), "pinned first, {body}");
        body["providerOptions"] = json!({"gateway": {"only": ["other"]}});
        let kept = crate::cline::pin_to_upstream(
            body,
            "https://api.cline.bot/api/v1",
            true,
            true,
            "deepseek-v4-pro",
        );
        assert_eq!(
            kept["providerOptions"],
            json!({"gateway": {"only": ["other"]}}),
            "client's own options stand, {kept}"
        );
    }

    #[test]
    fn openrouter_requests_usage_cost_accounting_only_on_exact_host() {
        for url in [
            "https://openrouter.ai/api/v1",
            "https://OPENROUTER.AI:443/api/v1",
        ] {
            let out = build_request(
                &provider(url, false),
                &chat_request(),
                "openai/gpt-4o",
                false,
            )
            .unwrap();
            assert_eq!(out["usage"], json!({"include": true}), "{out}");
        }
        for url in [
            "https://openrouter.ai.evil.invalid/v1",
            "https://example.invalid/openrouter.ai/v1",
            "https://api.openai.com/v1",
        ] {
            let out = build_request(
                &provider(url, false),
                &chat_request(),
                "gpt-4o",
                false,
            )
            .unwrap();
            assert!(out.get("usage").is_none(), "{out}");
        }
    }

    #[test]
    fn resolve_endpoint_url_supports_model_templates_and_sni_host_rewrite() {
        let p_base_tpl: ProviderConfig = serde_json::from_value(json!({
            "id": "cncec",
            "protocol": "chat",
            "base_url": "https://100.67.8.211:31666/{model}/v1",
            "tls_server_name": "llm.cncec.internal"
        }))
        .unwrap();
        assert_eq!(
            resolve_endpoint_url(&p_base_tpl, "deepseek-v3", "chat/completions", None).unwrap(),
            "https://llm.cncec.internal:31666/deepseek-v3/v1/chat/completions"
        );

        let p_path_tpl: ProviderConfig = serde_json::from_value(json!({
            "id": "cncec2",
            "protocol": "chat",
            "base_url": "https://100.67.8.211:31666",
            "path_template": "/{model}/v1/{endpoint}"
        }))
        .unwrap();
        assert_eq!(
            resolve_endpoint_url(&p_path_tpl, "flux/v1", "images/generations", None).unwrap(),
            "https://100.67.8.211:31666/flux%2Fv1/v1/images/generations"
        );

        assert!(validate_tls_ca_cert("-----BEGIN CERTIFICATE-----\nnot-valid\n-----END CERTIFICATE-----").is_err());
    }
}
