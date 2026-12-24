//! `/v1/embeddings`, `/v1/rerank` and `/v1/ocr`: retrieval calls that are not
//! chats, so nothing is translated — the body goes to the model's
//! provider at its base URL plus the endpoint path as the agent sent it,
//! the model id swapped for the provider's own, and the vendor's answer
//! comes back as it said it (the reference's `retrieve`,
//! `internal/gateway/embeddings.go`).

use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures::StreamExt as _;
use serde_json::{Value, json};

use magpie_core::ir::{CompletionRequest, Usage};
use magpie_router::serves::Serves;

use crate::config::ProviderConfig;
use crate::config_store::Principal;
use crate::server::AppState;
use crate::upstream;
use crate::usage::RequestTracker;

/// A vendor answers one embedding in seconds; a long rerank batch takes
/// a minute or two (the reference's `retrieveTimeout`).
const RETRIEVE_TIMEOUT: Duration = Duration::from_secs(180);
/// The largest retrieval answer passed on: big enough for a full batch,
/// bounded so a dishonest upstream cannot stream forever.
const ANSWER_LIMIT: usize = 256 * 1024 * 1024;

fn error(status: StatusCode, message: &str) -> Response {
    let wire = reqwest::StatusCode::from_u16(status.as_u16())
        .unwrap_or(reqwest::StatusCode::INTERNAL_SERVER_ERROR);
    (status, axum::Json(upstream::chat_error(wire, message))).into_response()
}

/// Serve `POST /v1/embeddings`: OpenAI's embedding shape forwarded to
/// the provider that lists the asked model among `embeddings`.
pub async fn embeddings(
    state: State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    retrieve(state, principal, body, Serves::Embedding, "/embeddings", "embeddings").await
}

/// Serve `POST /v1/rerank`: the Cohere/Jina/Voyage-shared shape
/// forwarded to the provider that lists the asked model among
/// `rerankers`.
pub async fn rerank(
    state: State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    retrieve(state, principal, body, Serves::Rerank, "/rerank", "rerank").await
}

/// Serve `POST /v1/ocr`: image/document text extraction forwarded to
/// the provider that lists the asked model among `ocrs`.
pub async fn ocr(
    state: State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    retrieve(state, principal, body, Serves::Ocr, "/ocr", "ocr").await
}

/// Serve `POST /v1/images/generations`: OpenAI's image generation shape
/// forwarded to the provider that lists the asked model among `images`.
pub async fn images_generations(
    state: State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    retrieve(
        state,
        principal,
        body,
        Serves::Image,
        "/images/generations",
        "images",
    )
    .await
}

async fn retrieve(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
    kind: Serves,
    path: &str,
    protocol_name: &str,
) -> Response {
    let mut request: Value = match serde_json::from_slice(&body) {
        Ok(value @ Value::Object(_)) => value,
        _ => return error(StatusCode::BAD_REQUEST, "the body isn't a JSON object"),
    };
    let asked = request
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if asked.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "name the model: \"model\" is a magpie model id, as /v1/models lists them",
        );
    }
    let config = state.config.load();
    let candidates: Vec<(ProviderConfig, String)> = config
        .resolve_retrieval_candidates(&asked, kind)
        .into_iter()
        .map(|(provider, model)| (provider.clone(), model))
        .collect();
    if candidates.is_empty() {
        let what = match kind {
            Serves::Embedding => "an embedding",
            Serves::Rerank => "a rerank",
            Serves::Ocr => "an OCR",
            Serves::Image => "an image generation",
            _ => "a retrieval",
        };
        return error(
            StatusCode::NOT_FOUND,
            &format!("no provider lists {asked} as {what} model"),
        );
    }

    let (principal_name, api_key_name, sees_upstream_cost) = match principal.as_ref() {
        Some(Extension(p)) => (
            p.name.as_str(),
            p.api_key_name.as_str(),
            p.sees_upstream_cost(),
        ),
        None => ("", "", true),
    };
    #[cfg(feature = "external")]
    let group = principal
        .as_ref()
        .map(|Extension(p)| p.group.clone())
        .unwrap_or_default();

    let (first_provider, first_model) = &candidates[0];
    let creq = CompletionRequest {
        model: asked,
        stream: false,
        ..CompletionRequest::default()
    };
    let mut tracker = RequestTracker::new(
        state.requests.clone(),
        protocol_name,
        principal_name,
        &creq,
        &first_provider.id,
        first_model,
        0,
    );
    tracker.set_api_key_name(api_key_name);
    tracker.set_base_url(&first_provider.base_url);
    #[cfg(feature = "external")]
    {
        tracker.set_pricing(&config.pricing);
        tracker.set_group(&group);
        let has_audit = state
            .requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .audit_store()
            .is_some();
        if has_audit {
            tracker = match tokio::task::spawn_blocking(move || {
                tracker.reserve_audit()?;
                Ok::<_, anyhow::Error>(tracker)
            })
            .await
            .map_err(anyhow::Error::from)
            .and_then(|res| res)
            {
                Ok(reserved) => reserved,
                Err(err) => {
                    tracing::error!(error = %err, "could not reserve retrieval usage audit");
                    return error(StatusCode::SERVICE_UNAVAILABLE, "usage audit unavailable");
                }
            };
        }
    }

    // Build flattened attempt list across all candidate providers and their
    // rotated key pools so group failover works seamlessly alongside key
    // rotation.
    let mut attempts: Vec<(ProviderConfig, String, usize, String)> = Vec::new();
    for (provider, model) in candidates {
        let rotated = state.key_rotation.rotate(
            &provider.id,
            provider.key_generation,
            &provider.api_key_pool(),
        );
        let keys: Vec<(usize, String)> = if rotated.is_empty() {
            vec![(0, String::new())]
        } else {
            rotated
        };
        for (slot, api_key) in keys.into_iter().take(16) {
            attempts.push((provider.clone(), model.clone(), slot, api_key));
            if attempts.len() >= 32 {
                break;
            }
        }
        if attempts.len() >= 32 {
            break;
        }
    }

    let mut last_status = StatusCode::BAD_GATEWAY;
    let mut last_body: Option<Vec<u8>> = None;
    let attempt_limit = attempts.len();
    for (index, (provider, model, slot, api_key)) in attempts.into_iter().enumerate() {
        let last = index + 1 == attempt_limit;
        last_body = None;
        // The vendor is asked for the model's own id: `provider/model`,
        // `group/<id>` and bare names alike resolve to the configured
        // upstream spelling.
        request["model"] = json!(model);
        tracker.set_base_url(&provider.base_url);
        tracker.begin_attempt(&provider.id, &model, slot);
        tracker.push_try(&provider.id, &model, slot, "", 0);

        let url = match upstream::resolve_endpoint_url(&provider, &model, path, None) {
            Ok(url) => url,
            Err(_) => {
                last_status = StatusCode::BAD_GATEWAY;
                tracker.record_attempt(&provider.id, slot, "upstream_unreachable");
                if last {
                    break;
                }
                continue;
            }
        };
        let deadline = tokio::time::Instant::now() + RETRIEVE_TIMEOUT;
        let result = tokio::time::timeout_at(
            deadline,
            send(&state.http, &provider, &api_key, &url, &request),
        )
        .await;
        let response = match result {
            Ok(Ok(response)) => response,
            Ok(Err(_)) => {
                last_status = StatusCode::BAD_GATEWAY;
                tracker.record_attempt(&provider.id, slot, "upstream_unreachable");
                if last {
                    break;
                }
                continue;
            }
            Err(_) => {
                last_status = StatusCode::GATEWAY_TIMEOUT;
                tracker.record_attempt(&provider.id, slot, "upstream_timeout");
                if last {
                    break;
                }
                continue;
            }
        };
        tracker.first_bytes();
        last_status = response.status();
        // A successful answer, or one the vendor meant for this caller
        // (a bad request, a missing model), comes back as it came; only a
        // key's own refusal — auth, quota, rate limit — or server error
        // tries the next key / fallback route.
        let retry = matches!(
            last_status.as_u16(),
            401 | 402 | 403 | 429 | 500 | 502 | 503 | 504
        );
        let mut bytes = match tokio::time::timeout_at(deadline, read_bounded(response)).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(message)) => {
                tracker.record_attempt(&provider.id, slot, "upstream_error");
                tracker.finish_async("upstream_error", &Usage::default()).await;
                #[cfg(feature = "external")]
                if tracker.audit_commit_failed() {
                    return error(StatusCode::SERVICE_UNAVAILABLE, "usage audit unavailable");
                }
                return error(StatusCode::BAD_GATEWAY, &message);
            }
            Err(_) => {
                last_status = StatusCode::GATEWAY_TIMEOUT;
                tracker.record_attempt(&provider.id, slot, "upstream_timeout");
                if last {
                    break;
                }
                continue;
            }
        };
        if retry && !last {
            tracker.record_attempt(&provider.id, slot, "upstream_error");
            last_body = Some(bytes);
            continue;
        }
        if last_status.is_success() {
            if let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) {
                let usage = decode_retrieval_usage(&value);
                tracker.observe_usage(&usage);
                if !sees_upstream_cost && strip_upstream_cost(&mut value) {
                    bytes = serde_json::to_vec(&value).unwrap_or(bytes);
                }
            }
            tracker.record_attempt(&provider.id, slot, "ok");
            tracker.finish_async("ok", &Usage::default()).await;
        } else {
            tracker.record_attempt(&provider.id, slot, "upstream_error");
            tracker.finish_async("upstream_error", &Usage::default()).await;
        }
        #[cfg(feature = "external")]
        if tracker.audit_commit_failed() {
            return error(StatusCode::SERVICE_UNAVAILABLE, "usage audit unavailable");
        }
        return reply(last_status, bytes);
    }
    let final_status = if last_body.is_some() {
        "upstream_error"
    } else if last_status == StatusCode::GATEWAY_TIMEOUT {
        "upstream_timeout"
    } else {
        "upstream_unreachable"
    };
    tracker.finish_async(final_status, &Usage::default()).await;
    #[cfg(feature = "external")]
    if tracker.audit_commit_failed() {
        return error(StatusCode::SERVICE_UNAVAILABLE, "usage audit unavailable");
    }
    match last_body {
        Some(body) => reply(last_status, body),
        None => error(
            last_status,
            if last_status == StatusCode::GATEWAY_TIMEOUT {
                "upstream provider timed out"
            } else {
                "could not reach upstream provider"
            },
        ),
    }
}

fn parse_reported_cost(obj: &serde_json::Map<String, Value>) -> Option<f64> {
    obj.get("cost")
        .and_then(Value::as_f64)
        .or_else(|| obj.get("total_cost").and_then(Value::as_f64))
        .filter(|cost| cost.is_finite() && *cost >= 0.0)
}

fn decode_retrieval_usage(value: &Value) -> Usage {
    let mut usage = magpie_core::chat::response_usage(value);
    if let Some(u) = value.get("usage").and_then(Value::as_object) {
        if usage.input.is_none() {
            usage.input = u.get("input_tokens").and_then(Value::as_u64);
        }
        if usage.output.is_none() {
            usage.output = u.get("output_tokens").and_then(Value::as_u64);
        }
        if usage.input.is_none() && usage.output.is_none() {
            usage.input = u.get("total_tokens").and_then(Value::as_u64);
        }
    }
    if usage.input.is_none() && usage.output.is_none() {
        for ptr in ["/meta/billed_units", "/meta/tokens"] {
            if let Some(obj) = value.pointer(ptr).and_then(Value::as_object) {
                let input = obj
                    .get("input_tokens")
                    .or_else(|| obj.get("prompt_tokens"))
                    .and_then(Value::as_u64);
                let output = obj
                    .get("output_tokens")
                    .or_else(|| obj.get("completion_tokens"))
                    .and_then(Value::as_u64);
                if input.is_some() || output.is_some() {
                    usage.input = input;
                    usage.output = output;
                    break;
                }
                if let Some(total) = obj.get("total_tokens").and_then(Value::as_u64) {
                    usage.input = Some(total);
                    break;
                }
            }
        }
    }
    if usage.cost.is_none() {
        for candidate in [
            value.get("usage_info").and_then(Value::as_object),
            value.pointer("/meta/billed_units").and_then(Value::as_object),
        ] {
            if let Some(cost) = candidate.and_then(parse_reported_cost) {
                usage.cost = Some(cost);
                break;
            }
        }
    }
    usage
}

fn strip_upstream_cost(value: &mut Value) -> bool {
    let mut stripped = false;
    let mut strip_obj = |maybe: Option<&mut Value>| {
        if let Some(map) = maybe.and_then(Value::as_object_mut) {
            stripped |= map.remove("cost").is_some();
            stripped |= map.remove("total_cost").is_some();
        }
    };
    strip_obj(value.get_mut("usage"));
    strip_obj(value.get_mut("usage_info"));
    strip_obj(value.pointer_mut("/meta/billed_units"));
    stripped
}

fn reply(status: StatusCode, body: Vec<u8>) -> Response {
    (
        status,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response()
}

/// POST `request` to `url` using the provider's TLS/SNI client, auth header,
/// and custom headers.
async fn send(
    http: &reqwest::Client,
    provider: &ProviderConfig,
    api_key: &str,
    url: &str,
    request: &Value,
) -> anyhow::Result<reqwest::Response> {
    let client = upstream::client_for(http, provider).await?;
    let req = upstream::authenticate_provider(client.post(url), provider, api_key);
    let req = upstream::apply_provider_headers(req, provider);
    Ok(req.json(request).send().await?)
}

/// Read an answer bounded: `remaining` counts down per chunk so a
/// missing or dishonest Content-Length cannot grow it.
async fn read_bounded(response: reqwest::Response) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|length| length > ANSWER_LIMIT as u64)
    {
        return Err("provider response exceeded the retrieval size limit".to_owned());
    }
    let mut remaining = ANSWER_LIMIT;
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "provider answer was cut off".to_owned())?;
        if chunk.len() > remaining {
            return Err("provider response exceeded the retrieval size limit".to_owned());
        }
        remaining -= chunk.len();
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_retrieval_usage_reads_openai_total_cohere_and_ocr_shapes() {
        let emb = decode_retrieval_usage(&json!({
            "usage": {"prompt_tokens": 12, "total_tokens": 12}
        }));
        assert_eq!(emb.input, Some(12));
        assert_eq!(emb.output, None);

        let total_only = decode_retrieval_usage(&json!({
            "usage": {"total_tokens": 99}
        }));
        assert_eq!(total_only.input, Some(99));
        assert_eq!(total_only.output, None);

        let cohere = decode_retrieval_usage(&json!({
            "meta": {"billed_units": {"input_tokens": 45, "output_tokens": 2}}
        }));
        assert_eq!(cohere.input, Some(45));
        assert_eq!(cohere.output, Some(2));

        let cohere_tokens = decode_retrieval_usage(&json!({
            "meta": {"tokens": {"total_tokens": 60}}
        }));
        assert_eq!(cohere_tokens.input, Some(60));

        let ocr = decode_retrieval_usage(&json!({
            "usage": {"input_tokens": 500, "output_tokens": 120},
            "usage_info": {"pages_processed": 1, "cost": 0.001}
        }));
        assert_eq!(ocr.input, Some(500));
        assert_eq!(ocr.output, Some(120));
        assert_eq!(ocr.cost, Some(0.001));
    }

    #[test]
    fn strip_upstream_cost_removes_cost_keys_from_retrieval_objects() {
        let mut body = json!({
            "model": "m",
            "usage": {"prompt_tokens": 10, "cost": 0.01, "total_cost": 0.01},
            "usage_info": {"pages_processed": 2, "cost": 0.002},
            "meta": {"billed_units": {"input_tokens": 10, "total_cost": 0.003}}
        });
        assert!(strip_upstream_cost(&mut body));
        assert_eq!(body["usage"], json!({"prompt_tokens": 10}));
        assert_eq!(body["usage_info"], json!({"pages_processed": 2}));
        assert_eq!(body["meta"]["billed_units"], json!({"input_tokens": 10}));
        assert!(!strip_upstream_cost(&mut body));
    }
}
