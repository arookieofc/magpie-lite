//! Token-protected provider edits; responses contain routing metadata only.
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use crate::config::{
    Affinity, Config, ConfigSnapshot, Protocol, ProviderCapabilities, ProviderConfig,
    RoutingPolicy, default_provider_routing,
};
use crate::config_store::ConfigError;
use crate::server::{AppState, config_response, expected_config_revision, idempotency_request};
use crate::upstream;

/// Metadata is replaced; omitted keys preserve existing credentials.
/// An explicit empty pool clears credentials for an unauthenticated upstream.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProviderEdit {
    id: String,
    #[serde(default)]
    name: String,
    protocol: Protocol,
    base_url: String,
    /// Omitted on update to preserve existing metadata; `{}` clears it.
    capabilities: Option<ProviderCapabilities>,
    api_keys: Option<Vec<String>>,
    #[serde(default)]
    models: Vec<String>,
    /// Omitted on update to preserve the existing embedding list; `[]`
    /// clears it. Embedding models are served at `/v1/embeddings`, kept
    /// out of agents' chat pickers.
    embeddings: Option<Vec<String>>,
    /// Omitted on update to preserve the existing rerank list; `[]`
    /// clears it. Rerank models are served at `/v1/rerank`.
    rerankers: Option<Vec<String>>,
    /// Omitted on update to preserve the existing OCR list; `[]`
    /// clears it. OCR models are served at `/v1/ocr`.
    ocrs: Option<Vec<String>>,
    /// Omitted on update to preserve the existing image generation list; `[]`
    /// clears it. Image models are served at `/v1/images/generations`.
    images: Option<Vec<String>>,
    /// Omitted on update to preserve the existing path template; `""` clears it.
    path_template: Option<String>,
    /// Omitted on update to preserve the existing custom auth header; `""` clears it.
    auth_header: Option<String>,
    /// Omitted on update to preserve the existing auth prefix; `""` sets an
    /// explicit empty prefix (no prefix). Pass `clear_auth_prefix: true` to
    /// revert to protocol/header default.
    auth_prefix: Option<String>,
    #[serde(default)]
    clear_auth_prefix: bool,
    /// Omitted on update to preserve existing extra headers; `{}` clears them.
    extra_headers: Option<BTreeMap<String, String>>,
    /// Omitted on update to preserve the existing TLS CA cert; `""` clears it.
    tls_ca_cert: Option<String>,
    /// Omitted on update to preserve the existing TLS skip-verify flag.
    tls_insecure_skip_verify: Option<bool>,
    /// Omitted on update to preserve the existing TLS SNI server name; `""` clears it.
    tls_server_name: Option<String>,
    /// Omitted on update to preserve the existing Host header override; `""` clears it.
    host_header: Option<String>,
    /// Omitted on update to preserve the existing windows; `{}` clears them.
    contexts: Option<BTreeMap<String, u64>>,
    /// Omitted on update to preserve the existing Max outputs; `{}` clears them.
    outputs: Option<BTreeMap<String, u64>>,
    /// Omitted on update to preserve the existing free models; `[]` clears them.
    #[serde(default)]
    free_models: Option<Vec<String>>,
    key_cooldown_ms: Option<u64>,
    /// Omitted on update to preserve the existing policy.
    routing: Option<RoutingPolicy>,
    /// Omitted on update to preserve the existing affinity.
    affinity: Option<Affinity>,
    /// Omitted on update to preserve the existing limits.
    max_concurrency: Option<u32>,
    max_rpm: Option<u32>,
    queue_limit: Option<u32>,
    queue_wait_s: Option<u32>,
    /// Omitted on update to preserve the existing weights; `[]` clears them.
    weights: Option<Vec<u32>>,
    /// Omitted on update to preserve the existing per-key overrides; `[]`
    /// clears them.
    key_limits: Option<Vec<u32>>,
    /// Omitted on update to preserve the existing pinning.
    pin_upstream: Option<bool>,
    /// Omitted on update to preserve the existing icon; `""` clears it
    /// back to catalog-match-then-avatar. Accepts a vendored icon file,
    /// an `https:` image URL, or a `data:` URL from the file picker.
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    make_default: bool,
}

fn same_origin(left: &str, right: &str) -> bool {
    let (Ok(l), Ok(r)) = (
        ProviderConfig::parse_base_url(left),
        ProviderConfig::parse_base_url(right),
    ) else {
        return false;
    };
    l.origin().is_tuple() && l.origin() == r.origin()
}

impl ProviderEdit {
    pub(crate) fn materialize(self, config: &Config) -> Result<ProviderConfig, String> {
        let existing = config.provider(&self.id);
        // An omitted object preserves a stored provider's metadata; a new
        // provider gets its vendor's preset when the host is known.
        let capabilities = self.capabilities.unwrap_or_else(|| {
            crate::presets::capabilities_for_add(
                existing.map(|p| &p.capabilities),
                &self.base_url,
                self.protocol,
            )
        });
        let (api_key, api_keys) = match self.api_keys {
            Some(keys) => (String::new(), keys),
            None => match existing {
                Some(p)
                    if p.api_key_pool().iter().any(|k| !k.is_empty())
                        && !same_origin(&p.base_url, &self.base_url) =>
                {
                    return Err(
                        "re-enter API keys when changing a provider's host or scheme".to_owned(),
                    );
                }
                Some(p) => (p.api_key.clone(), p.api_keys.clone()),
                None => Default::default(),
            },
        };
        let routing = self.routing.unwrap_or_else(|| {
            existing
                .map(|p| p.routing)
                .unwrap_or_else(default_provider_routing)
        });
        let weights = self
            .weights
            .unwrap_or_else(|| existing.map(|p| p.weights.clone()).unwrap_or_default());
        let key_limits = self
            .key_limits
            .unwrap_or_else(|| existing.map(|p| p.key_limits.clone()).unwrap_or_default());
        let pin_upstream = self
            .pin_upstream
            .or_else(|| existing.map(|p| p.pin_upstream))
            .unwrap_or(false);
        let contexts = self
            .contexts
            .unwrap_or_else(|| existing.map(|p| p.contexts.clone()).unwrap_or_default());
        let outputs = self
            .outputs
            .unwrap_or_else(|| existing.map(|p| p.outputs.clone()).unwrap_or_default());
        let free_models = self
            .free_models
            .unwrap_or_else(|| existing.map(|p| p.free_models.clone()).unwrap_or_default());
        let embeddings = self
            .embeddings
            .unwrap_or_else(|| existing.map(|p| p.embeddings.clone()).unwrap_or_default());
        let rerankers = self
            .rerankers
            .unwrap_or_else(|| existing.map(|p| p.rerankers.clone()).unwrap_or_default());
        let ocrs = self
            .ocrs
            .unwrap_or_else(|| existing.map(|p| p.ocrs.clone()).unwrap_or_default());
        let images = self
            .images
            .unwrap_or_else(|| existing.map(|p| p.images.clone()).unwrap_or_default());
        let path_template = self
            .path_template
            .unwrap_or_else(|| existing.map(|p| p.path_template.clone()).unwrap_or_default());
        let auth_header = self
            .auth_header
            .unwrap_or_else(|| existing.map(|p| p.auth_header.clone()).unwrap_or_default());
        let auth_prefix = if self.clear_auth_prefix {
            None
        } else {
            self.auth_prefix
                .or_else(|| existing.and_then(|p| p.auth_prefix.clone()))
        };
        let extra_headers = self
            .extra_headers
            .unwrap_or_else(|| existing.map(|p| p.extra_headers.clone()).unwrap_or_default());
        let tls_ca_cert = self
            .tls_ca_cert
            .unwrap_or_else(|| existing.map(|p| p.tls_ca_cert.clone()).unwrap_or_default());
        let tls_insecure_skip_verify = self
            .tls_insecure_skip_verify
            .or_else(|| existing.map(|p| p.tls_insecure_skip_verify))
            .unwrap_or(false);
        let tls_server_name = self
            .tls_server_name
            .unwrap_or_else(|| existing.map(|p| p.tls_server_name.clone()).unwrap_or_default());
        let host_header = self
            .host_header
            .unwrap_or_else(|| existing.map(|p| p.host_header.clone()).unwrap_or_default());
        let affinity = self
            .affinity
            .unwrap_or_else(|| existing.map(|p| p.affinity).unwrap_or_default());
        let max_concurrency = self
            .max_concurrency
            .or_else(|| existing.map(|p| p.max_concurrency).unwrap_or_default());
        let max_rpm = self
            .max_rpm
            .or_else(|| existing.map(|p| p.max_rpm).unwrap_or_default());
        let queue_limit = self
            .queue_limit
            .or_else(|| existing.map(|p| p.queue_limit).unwrap_or_default());
        let queue_wait_s = self
            .queue_wait_s
            .or_else(|| existing.map(|p| p.queue_wait_s).unwrap_or_default());
        let icon = self
            .icon
            .unwrap_or_else(|| existing.map(|p| p.icon.clone()).unwrap_or_default());
        crate::icons::validate_provider_icon(&icon)?;
        if !tls_ca_cert.is_empty() {
            upstream::validate_tls_ca_cert(&tls_ca_cert).map_err(|e| e.to_string())?;
        }
        Ok(ProviderConfig {
            id: self.id,
            name: self.name,
            protocol: self.protocol,
            base_url: self.base_url,
            capabilities,
            api_key,
            api_keys,
            models: self.models,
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
            key_cooldown_ms: self.key_cooldown_ms,
            routing,
            weights,
            key_limits,
            pin_upstream,
            icon,
            affinity,
            max_concurrency,
            max_rpm,
            queue_limit,
            queue_wait_s,
            key_generation: 0,
        })
    }

    fn apply(self, config: &mut Config) -> Result<(), ConfigError> {
        let make_default = self.make_default;
        let provider = self
            .materialize(config)
            .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
        config
            .set_provider(provider, make_default)
            .map_err(|error| (StatusCode::BAD_REQUEST, error.to_string()))
    }
}

fn decode(bytes: &[u8]) -> Result<ProviderEdit, &'static str> {
    serde_json::from_slice(bytes).map_err(
        |_| "expected provider JSON with id, protocol, base_url, optional metadata and api_keys",
    )
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(upstream::chat_error(status, message))).into_response()
}

fn response(result: Result<ConfigSnapshot, ConfigError>, status: StatusCode) -> Response {
    match result {
        Ok(snapshot) => config_response(status, snapshot),
        Err((status, message)) => error(status, &message),
    }
}

/// GET `/config/presets` — the vendor catalog for the console's Add
/// sheet: makers' own APIs, one-key relays and local servers, with
/// the default base URL and protocol each tile prefills.
/// The `icon` field names the vendored logo under `ui/public/icons`
/// (`-color` files are full-color pictures, the rest are single-tone
/// masks); `None` means the console falls back to an initial avatar.
#[derive(Serialize)]
pub struct VendorPresetView {
    #[serde(flatten)]
    pub preset: &'static crate::presets::VendorPreset,
    pub icon: Option<&'static str>,
}

pub async fn presets() -> Json<Vec<VendorPresetView>> {
    Json(
        crate::presets::VENDORS
            .iter()
            .map(|preset| VendorPresetView {
                preset,
                icon: crate::presets::vendor_icon(preset.id),
            })
            .collect(),
    )
}
pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let expected = match expected_config_revision(&headers) {
        Ok(value) => value,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let request = match idempotency_request(&state.config, &headers, "provider.create", &bytes) {
        Ok(value) => value,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let edit = match decode(&bytes) {
        Ok(edit) => edit,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let result = if let Some(request) = request {
        state
            .config
            .update_idempotent(expected, request, move |config| {
                if config.provider(&edit.id).is_some() {
                    return Err((StatusCode::CONFLICT, "provider already exists".to_owned()));
                }
                edit.apply(config)
            })
            .await
            .map(|(snapshot, _)| snapshot)
    } else {
        state
            .config
            .update_if_revision(expected, move |config| {
                if config.provider(&edit.id).is_some() {
                    return Err((StatusCode::CONFLICT, "provider already exists".to_owned()));
                }
                edit.apply(config)
            })
            .await
    };
    response(result, StatusCode::CREATED)
}

pub async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let expected = match expected_config_revision(&headers) {
        Ok(value) => value,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let scope = format!("provider.update:{id}");
    let request = match idempotency_request(&state.config, &headers, &scope, &bytes) {
        Ok(value) => value,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let edit = match decode(&bytes) {
        Ok(edit) => edit,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    if edit.id != id {
        return error(StatusCode::BAD_REQUEST, "body id must match path id");
    }
    let result = if let Some(request) = request {
        state
            .config
            .update_idempotent(expected, request, move |config| {
                if config.provider(&id).is_none() {
                    return Err((StatusCode::NOT_FOUND, "provider not found".to_owned()));
                }
                edit.apply(config)
            })
            .await
            .map(|(snapshot, _)| snapshot)
    } else {
        state
            .config
            .update_if_revision(expected, move |config| {
                if config.provider(&id).is_none() {
                    return Err((StatusCode::NOT_FOUND, "provider not found".to_owned()));
                }
                edit.apply(config)
            })
            .await
    };
    response(result, StatusCode::OK)
}

pub async fn delete(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let expected = match expected_config_revision(&headers) {
        Ok(value) => value,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let scope = format!("provider.delete:{id}");
    let request = match idempotency_request(&state.config, &headers, &scope, &[]) {
        Ok(value) => value,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let result = if let Some(request) = request {
        state
            .config
            .update_idempotent(expected, request, move |config| {
                if config.provider(&id).is_none() {
                    return Err((StatusCode::NOT_FOUND, "provider not found".to_owned()));
                }
                config
                    .remove_provider(&id)
                    .map_err(|error| (StatusCode::CONFLICT, error.to_string()))
            })
            .await
            .map(|(snapshot, _)| snapshot)
    } else {
        state
            .config
            .update_if_revision(expected, move |config| {
                if config.provider(&id).is_none() {
                    return Err((StatusCode::NOT_FOUND, "provider not found".to_owned()));
                }
                config
                    .remove_provider(&id)
                    .map_err(|error| (StatusCode::CONFLICT, error.to_string()))
            })
            .await
    };
    response(result, StatusCode::OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyless_provider_allows_origin_change_while_keyed_requires_reentry() {
        let mut cfg = Config::default();
        let edit_keyless: ProviderEdit = serde_json::from_value(serde_json::json!({
            "id": "ollama",
            "protocol": "chat",
            "base_url": "http://127.0.0.1:11434/v1",
            "models": ["llama3"]
        }))
        .unwrap();
        edit_keyless.apply(&mut cfg).unwrap();

        let move_keyless: ProviderEdit = serde_json::from_value(serde_json::json!({
            "id": "ollama",
            "protocol": "chat",
            "base_url": "http://127.0.0.1:11435/v1",
            "models": ["llama3"]
        }))
        .unwrap();
        assert!(move_keyless.materialize(&cfg).is_ok());

        let add_keyed: ProviderEdit = serde_json::from_value(serde_json::json!({
            "id": "openai",
            "protocol": "chat",
            "base_url": "https://api.openai.com/v1",
            "api_keys": ["sk-test"],
            "models": ["gpt-5"]
        }))
        .unwrap();
        add_keyed.apply(&mut cfg).unwrap();

        let move_keyed: ProviderEdit = serde_json::from_value(serde_json::json!({
            "id": "openai",
            "protocol": "chat",
            "base_url": "https://proxy.example/v1",
            "models": ["gpt-5"]
        }))
        .unwrap();
        assert!(move_keyed.materialize(&cfg).is_err());
    }
}
