//! `/v1/embeddings`, `/v1/rerank` and `/v1/ocr` are not chats: the body
//! goes to the model's provider untranslated at its base plus the endpoint
//! path, the model id swapped for the provider's own, and the answer comes
//! back as the vendor said it — while billing, usage tracking, and audit work
//! like chat inference (the reference's `retrieve`, embeddings.go).

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use magpie_gateway::{AppState, Config, Protocol, ProviderConfig, RoutingPolicy, build_router};
use serde_json::{Value, json};

#[derive(Clone)]
struct MockRetrieval {
    last: Arc<Mutex<Option<(String, Value)>>>,
}

async fn upstream_endpoint(
    State(mock): State<MockRetrieval>,
    axum::extract::Path(path): axum::extract::Path<String>,
    body: axum::body::Bytes,
) -> Json<Value> {
    let v: Value = serde_json::from_slice(&body).expect("upstream body is JSON");
    *mock.last.lock().unwrap() = Some((path.clone(), v.clone()));
    match path.as_str() {
        "embeddings" => {
            let mut usage = json!({"prompt_tokens": 4, "total_tokens": 4});
            if v["model"] == "emb-reported" {
                usage["cost"] = json!(0.0025);
            }
            Json(json!({
                "object": "list",
                "data": [{"object": "embedding", "index": 0, "embedding": [0.1, 0.2]}],
                "model": v["model"],
                "usage": usage,
            }))
        }
        "rerank" => {
            if v["model"] == "cohere-rerank" {
                Json(json!({
                    "results": [{"index": 0, "relevance_score": 0.9}],
                    "model": v["model"],
                    "meta": {"billed_units": {"input_tokens": 12, "output_tokens": 3, "cost": 0.004}}
                }))
            } else {
                Json(json!({
                    "results": [{"index": 0, "relevance_score": 0.9}],
                    "model": v["model"],
                    "usage": {"total_tokens": 20}
                }))
            }
        }
        _ => Json(json!({
            "pages": [{"index": 0, "markdown": "extracted text"}],
            "model": v["model"],
            "usage": {"input_tokens": 500, "output_tokens": 100},
            "usage_info": {"pages_processed": 1, "cost": 0.0015}
        })),
    }
}

async fn spawn_upstream() -> (String, Arc<Mutex<Option<(String, Value)>>>) {
    let last = Arc::new(Mutex::new(None));
    let app = Router::new()
        .route("/v1/{*path}", post(upstream_endpoint))
        .with_state(MockRetrieval { last: last.clone() });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), last)
}

async fn spawn_gateway(
    upstream: String,
    embeddings: Vec<String>,
    rerankers: Vec<String>,
    ocrs: Vec<String>,
) -> String {
    let config = Config {
        port: 0,
        token: "magpie-lite".into(),
        admin_token: String::new(),
        ingress: Default::default(),
        tokens: Vec::new(),
        accounts: Vec::new(),
        key_cooldown_ms: 60_000,
        stream_first_content_timeout_ms: Config::default().stream_first_content_timeout_ms,
        stream_idle_timeout_ms: Config::default().stream_idle_timeout_ms,
        stream_progress_timeout_ms: Config::default().stream_progress_timeout_ms,
        stream_keepalive_interval_ms: Config::default().stream_keepalive_interval_ms,
        stream_keepalive_max_silence_ms: Config::default().stream_keepalive_max_silence_ms,
        stream_responses_hold_timeout_ms: Config::default().stream_responses_hold_timeout_ms,
        stream_loop_guard: Config::default().stream_loop_guard,
        history_path: None,
        pricing: Default::default(),
        default_provider: "mock".into(),
        hidden_auto_groups: Vec::new(),
        no_auto_groups: false,
        vision: None,
        provider: vec![ProviderConfig {
            id: "mock".into(),
            name: "Mock".into(),
            protocol: Protocol::Chat,
            capabilities: Default::default(),
            base_url: format!("{upstream}/v1"),
            api_key: "test-key".into(),
            api_keys: Vec::new(),
            models: vec!["mock-chat".into()],
            embeddings,
            rerankers,
            ocrs,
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
        group: Vec::new(),
    };
    let state = Arc::new(AppState {
        config: magpie_gateway::ConfigStore::new(config, None),
        http: magpie_gateway::upstream::http_client().unwrap(),
        requests: Arc::new(Mutex::new(magpie_gateway::usage::RequestLog::default())),
        key_rotation: magpie_gateway::KeyRotator::default(),
        affinity: magpie_gateway::AffinityStore::default(),
        lanes: magpie_gateway::lanes::Lanes::default(),
        rpms: magpie_gateway::lanes::Rpms::default(),
    });
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn embeddings_passes_through_by_bare_and_qualified_id() {
    let (upstream, last) = spawn_upstream().await;
    let gw = spawn_gateway(
        upstream,
        vec!["text-embedding-3-small".into()],
        Vec::new(),
        Vec::new(),
    )
    .await;

    for asked in ["text-embedding-3-small", "mock/text-embedding-3-small"] {
        let resp = reqwest::Client::new()
            .post(format!("{gw}/v1/embeddings"))
            .bearer_auth("magpie-lite")
            .json(&json!({"model": asked, "input": "hi"}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            200,
            "{}",
            resp.text().await.unwrap_or_default()
        );
        let (path, sent) = last.lock().unwrap().clone().expect("upstream called");
        assert_eq!(path, "embeddings");
        assert_eq!(sent["model"], "text-embedding-3-small");
        assert_eq!(sent["input"], "hi");
    }
}

#[tokio::test]
async fn rerank_passes_through() {
    let (upstream, last) = spawn_upstream().await;
    let gw = spawn_gateway(
        upstream,
        Vec::new(),
        vec!["bge-reranker-v2-m3".into()],
        Vec::new(),
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("{gw}/v1/rerank"))
        .bearer_auth("magpie-lite")
        .json(&json!({"model": "bge-reranker-v2-m3", "query": "q", "documents": ["a", "b"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let (path, sent) = last.lock().unwrap().clone().expect("upstream called");
    assert_eq!(path, "rerank");
    assert_eq!(sent["model"], "bge-reranker-v2-m3");
}

#[tokio::test]
async fn ocr_passes_through() {
    let (upstream, last) = spawn_upstream().await;
    let gw = spawn_gateway(
        upstream,
        Vec::new(),
        Vec::new(),
        vec!["paddle-ocr-v4".into()],
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("{gw}/v1/ocr"))
        .bearer_auth("magpie-lite")
        .json(&json!({"model": "paddle-ocr-v4", "image": "data:image/png;base64,AA=="}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let (path, sent) = last.lock().unwrap().clone().expect("upstream called");
    assert_eq!(path, "ocr");
    assert_eq!(sent["model"], "paddle-ocr-v4");
}

#[tokio::test]
async fn unknown_and_chat_models_are_not_retrieval() {
    let (upstream, _) = spawn_upstream().await;
    let gw = spawn_gateway(upstream, vec!["emb-1".into()], Vec::new(), Vec::new()).await;

    // A chat model must not route to /v1/embeddings, and an embedding
    // model must not route to /v1/rerank.
    for (path, model) in [
        ("embeddings", "mock-chat"),
        ("rerank", "emb-1"),
        ("embeddings", "nope"),
        // A qualified id names a provider, not a permission: the model
        // still has to be listed for the API being called.
        ("embeddings", "mock/mock-chat"),
        ("ocr", "mock/emb-1"),
    ] {
        let resp = reqwest::Client::new()
            .post(format!("{gw}/v1/{path}"))
            .bearer_auth("magpie-lite")
            .json(&json!({"model": model}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 404, "{path} {model}");
    }
}

#[tokio::test]
async fn retrieval_records_usage_and_reported_cost_for_all_three_endpoints() {
    let (upstream, _) = spawn_upstream().await;
    let gw = spawn_gateway(
        upstream,
        vec!["emb-reported".into()],
        vec!["jina-rerank".into(), "cohere-rerank".into()],
        vec!["paddle-ocr".into()],
    )
    .await;
    let client = reqwest::Client::new();

    for (endpoint, body) in [
        ("embeddings", json!({"model": "mock/emb-reported", "input": "hi"})),
        ("rerank", json!({"model": "mock/jina-rerank", "query": "q", "documents": ["a"]})),
        ("rerank", json!({"model": "mock/cohere-rerank", "query": "q", "documents": ["a"]})),
        ("ocr", json!({"model": "mock/paddle-ocr", "image": "data:image/png;base64,AA=="})),
    ] {
        let resp = client
            .post(format!("{gw}/v1/{endpoint}"))
            .bearer_auth("magpie-lite")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "{endpoint}");
    }

    let trace: Value = client
        .get(format!("{gw}/api/trace"))
        .bearer_auth("magpie-lite")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let routes = trace["routes"].as_array().unwrap();
    assert_eq!(routes.len(), 4);

    assert_eq!(routes[0]["client_protocol"], "embeddings");
    assert_eq!(routes[0]["usage"]["input"], 4);
    assert!((routes[0]["upstream_cost"].as_f64().unwrap() - 0.0025).abs() < 1e-12);

    assert_eq!(routes[1]["client_protocol"], "rerank");
    assert_eq!(routes[1]["usage"]["input"], 20);

    assert_eq!(routes[2]["client_protocol"], "rerank");
    assert_eq!(routes[2]["usage"]["input"], 12);
    assert_eq!(routes[2]["usage"]["output"], 3);
    assert!((routes[2]["upstream_cost"].as_f64().unwrap() - 0.004).abs() < 1e-12);

    assert_eq!(routes[3]["client_protocol"], "ocr");
    assert_eq!(routes[3]["usage"]["input"], 500);
    assert_eq!(routes[3]["usage"]["output"], 100);
    assert!((routes[3]["upstream_cost"].as_f64().unwrap() - 0.0015).abs() < 1e-12);

    let stats: Value = client
        .get(format!("{gw}/stats"))
        .bearer_auth("magpie-lite")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let total_up = stats["recent_usage"]["totals"]["upstream_cost"]
        .as_f64()
        .unwrap();
    assert!((total_up - (0.0025 + 0.004 + 0.0015)).abs() < 1e-12);
}

#[tokio::test]
#[cfg(feature = "external")]
async fn external_retrieval_bills_models_tou_group_strips_cost_and_enforces_rpm() {
    use magpie_gateway::{AccountConfig, Role};

    let (upstream, _) = spawn_upstream().await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let db = directory.path().join("magpie.db");
    let store = Arc::new(magpie_store::Store::open_audit(&db).unwrap());
    let requests = Arc::new(Mutex::new(
        magpie_gateway::usage::RequestLog::open_audit(store.clone(), None).unwrap(),
    ));

    let admin_pw = "admin retrieval secret";
    let mut config = Config {
        port: 0,
        token: "magpie-lite".into(),
        accounts: vec![AccountConfig {
            name: "test-operator".into(),
            password_hash: magpie_gateway::password::hash(admin_pw).unwrap(),
            role: Role::Admin,
            ..AccountConfig::default()
        }],
        provider: vec![ProviderConfig {
            id: "mock".into(),
            name: "Mock".into(),
            protocol: Protocol::Chat,
            capabilities: Default::default(),
            base_url: format!("{upstream}/v1"),
            api_key: "test-key".into(),
            api_keys: Vec::new(),
            models: vec!["mock-chat".into()],
            embeddings: vec!["emb-explicit".into()],
            rerankers: vec!["cohere-rerank".into()],
            ocrs: vec!["ocr-tou".into()],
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
        default_provider: "mock".into(),
        ..Config::default()
    };
    config.ingress.inference_rpm_per_key = 3;
    config.pricing.group_multipliers.insert("vip".into(), 0.5);
    config.pricing.models.insert(
        "mock/emb-explicit".into(),
        magpie_gateway::prices::ModelPrice {
            input: 2.0,
            output: 0.0,
            cache_read: 0.0,
            cache_write: 0.0,
        },
    );
    config.save_merged(&path, 1).unwrap();

    let state = Arc::new(AppState {
        config: magpie_gateway::ConfigStore::new(
            Config::load_merged(&path).unwrap(),
            Some(path.clone()),
        ),
        http: magpie_gateway::upstream::http_client().unwrap(),
        requests: requests.clone(),
        key_rotation: Default::default(),
        affinity: Default::default(),
        lanes: Default::default(),
        rpms: Default::default(),
    });
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let gw = format!("http://{addr}");
    let client = reqwest::Client::new();

    let login: Value = client
        .post(format!("{gw}/auth/login"))
        .json(&json!({"name": "test-operator", "password": admin_pw}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let admin_session = login["token"].as_str().unwrap();

    let mut pricing = serde_json::to_value(&config.pricing).unwrap();
    pricing["time_of_use"] = json!({
        "models": {
            "mock/ocr-tou": [
                { "start": "00:00", "end": "12:00", "input": 10.0, "output": 20.0, "cache_read": 0.0, "cache_write": 0.0 },
                { "start": "12:00", "end": "00:00", "input": 10.0, "output": 20.0, "cache_read": 0.0, "cache_write": 0.0 }
            ]
        }
    });
    let put = client
        .put(format!("{gw}/config/pricing"))
        .bearer_auth(admin_session)
        .json(&pricing)
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), 200);

    let created = client
        .post(format!("{gw}/config/accounts"))
        .bearer_auth(admin_session)
        .json(&json!({"name": "alice", "password": "user secret pw", "group": "vip"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let issued: Value = client
        .post(format!("{gw}/config/accounts/alice/keys"))
        .bearer_auth(admin_session)
        .json(&json!({"name": "laptop"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_key = issued["token"].as_str().unwrap();

    // 1. Embeddings billed at explicit pricing.models * vip (0.5):
    // 4 input tokens @ $2/1M * 0.5 = 0.000004
    let r_emb = client
        .post(format!("{gw}/v1/embeddings"))
        .bearer_auth(alice_key)
        .json(&json!({"model": "mock/emb-explicit", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_emb.status(), 200);

    // 2. Rerank billed via upstream-reported meta.billed_units.cost (0.004) * vip (0.5) = 0.002,
    // and meta.billed_units.cost must be stripped from user's HTTP response body.
    let r_rerank = client
        .post(format!("{gw}/v1/rerank"))
        .bearer_auth(alice_key)
        .json(&json!({"model": "mock/cohere-rerank", "query": "q", "documents": ["a"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_rerank.status(), 200);
    let rerank_body: Value = r_rerank.json().await.unwrap();
    assert!(rerank_body["meta"]["billed_units"].get("cost").is_none());
    assert_eq!(rerank_body["meta"]["billed_units"]["input_tokens"], 12);

    // 3. OCR billed via time_of_use direct price (10 in, 20 out) * vip (0.5):
    // ((500 * 10 + 100 * 20) / 1e6) * 0.5 = 0.0035,
    // and usage_info.cost must be stripped from user's HTTP response body.
    let r_ocr = client
        .post(format!("{gw}/v1/ocr"))
        .bearer_auth(alice_key)
        .json(&json!({"model": "mock/ocr-tou", "image": "data:image/png;base64,AA=="}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_ocr.status(), 200);
    let ocr_body: Value = r_ocr.json().await.unwrap();
    assert!(ocr_body["usage_info"].get("cost").is_none());
    assert_eq!(ocr_body["usage_info"]["pages_processed"], 1);

    // 4th inference call on the same API key within a minute hits 429 + Retry-After.
    let limited = client
        .post(format!("{gw}/v1/embeddings"))
        .bearer_auth(alice_key)
        .json(&json!({"model": "mock/emb-explicit", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(limited.status(), 429);
    assert!(limited.headers().contains_key("retry-after"));

    // User /stats hides upstream_cost; admin /stats sees exact upstream_cost + billed cost.
    let user_stats: Value = client
        .get(format!("{gw}/stats"))
        .bearer_auth(alice_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(user_stats["recent_usage"]["totals"]["requests"], 3);
    assert!(user_stats["recent_requests"][0].get("upstream_cost").is_none());
    let expected_cost = 0.000_004 + 0.002 + 0.0035;
    assert!(
        (user_stats["recent_usage"]["totals"]["cost"]
            .as_f64()
            .unwrap()
            - expected_cost)
            .abs()
            < 1e-12
    );

    let admin_stats: Value = client
        .get(format!("{gw}/stats"))
        .bearer_auth(admin_session)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let admin_reqs = admin_stats["recent_requests"].as_array().unwrap();
    assert_eq!(admin_reqs.len(), 3);
    assert_eq!(admin_reqs[0]["client_protocol"], "embeddings");
    assert_eq!(admin_reqs[1]["client_protocol"], "rerank");
    assert!((admin_reqs[1]["upstream_cost"].as_f64().unwrap() - 0.004).abs() < 1e-12);
    assert_eq!(admin_reqs[2]["client_protocol"], "ocr");
    assert!((admin_reqs[2]["upstream_cost"].as_f64().unwrap() - 0.0015).abs() < 1e-12);

    // Verify persistence in SQLite audit store across reload.
    let reopened = magpie_store::Store::open_audit(&db).unwrap();
    let persisted_rows = reopened.load_recent(10).unwrap();
    assert_eq!(persisted_rows.len(), 3);
    server.abort();
}

#[tokio::test]
async fn images_generations_and_group_failover_with_path_template_custom_auth_and_host() {
    use axum::http::{HeaderMap, StatusCode};

    let captured = Arc::new(Mutex::new(Vec::<(String, Option<String>, Option<String>, Option<String>, Value)>::new()));
    let cap_ok = captured.clone();

    // Primary upstream always fails with 503 to verify group failover.
    let primary_app = Router::new().fallback(|| async {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"message": "primary down"}})),
        )
    });
    let primary_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let primary_addr = primary_listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(primary_listener, primary_app).await.unwrap() });

    // Backup upstream expects `/{model}/v1/{endpoint}`, custom auth header, extra header, and Host override.
    let backup_app = Router::new().route(
        "/{model}/v1/{*rest}",
        post(
            move |axum::extract::Path((model, rest)): axum::extract::Path<(String, String)>,
                  headers: HeaderMap,
                  body: axum::body::Bytes| {
                let cap = cap_ok.clone();
                async move {
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    let auth = headers
                        .get("x-cncec-token")
                        .and_then(|h| h.to_str().ok())
                        .map(str::to_owned);
                    let tenant = headers
                        .get("x-tenant")
                        .and_then(|h| h.to_str().ok())
                        .map(str::to_owned);
                    let host = headers
                        .get("host")
                        .and_then(|h| h.to_str().ok())
                        .map(str::to_owned);
                    cap.lock()
                        .unwrap()
                        .push((format!("/{model}/v1/{rest}"), auth, tenant, host, v.clone()));
                    if rest == "images/generations" {
                        Json(json!({
                            "created": 1,
                            "data": [{"url": "https://img.local/out.png"}],
                            "usage": {"input_tokens": 10, "output_tokens": 20}
                        }))
                    } else {
                        Json(json!({
                            "id": "chatcmpl-1",
                            "object": "chat.completion",
                            "created": 1,
                            "model": v["model"],
                            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
                        }))
                    }
                }
            },
        ),
    );
    let backup_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let backup_addr = backup_listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(backup_listener, backup_app).await.unwrap() });

    let primary: ProviderConfig = serde_json::from_value(json!({
        "id": "primary",
        "protocol": "chat",
        "base_url": format!("http://{primary_addr}/v1"),
        "api_keys": ["sk-primary"],
        "images": ["img-primary"]
    }))
    .unwrap();
    let backup: ProviderConfig = serde_json::from_value(json!({
        "id": "backup",
        "protocol": "chat",
        "base_url": format!("http://{backup_addr}"),
        "path_template": "/{model}/v1/{endpoint}",
        "auth_header": "X-CNCEC-Token",
        "auth_prefix": "",
        "extra_headers": {"X-Tenant": "seven"},
        "host_header": "llm.cncec.internal",
        "api_keys": ["raw-cncec-secret"],
        "models": ["deepseek-v3"],
        "images": ["flux-schnell"]
    }))
    .unwrap();
    let mut cfg = Config {
        default_provider: "backup".into(),
        provider: vec![primary, backup],
        ..Config::default()
    };
    cfg.group.push(serde_json::from_value(json!({
        "id": "tbl-image",
        "name": "Image slot",
        "routes": ["primary/img-primary", "backup/flux-schnell"]
    })).unwrap());

    let state = Arc::new(AppState {
        config: magpie_gateway::ConfigStore::new(cfg, None),
        http: magpie_gateway::upstream::http_client().unwrap(),
        requests: Arc::new(Mutex::new(magpie_gateway::usage::RequestLog::default())),
        key_rotation: magpie_gateway::KeyRotator::default(),
        affinity: magpie_gateway::AffinityStore::default(),
        lanes: magpie_gateway::lanes::Lanes::default(),
        rpms: magpie_gateway::lanes::Rpms::default(),
    });
    let gw_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(gw_listener, build_router(state)).await.unwrap() });

    let client = reqwest::Client::new();
    // 1. /v1/images/generations via group/tbl-image fails over from primary -> backup.
    let img_resp = client
        .post(format!("http://{gw_addr}/v1/images/generations"))
        .bearer_auth("magpie-lite")
        .json(&json!({"model": "group/tbl-image", "prompt": "a bridge"}))
        .send()
        .await
        .unwrap();
    assert_eq!(img_resp.status(), 200);
    let img_body: Value = img_resp.json().await.unwrap();
    assert_eq!(img_body["data"][0]["url"], "https://img.local/out.png");

    // 2. /v1/chat/completions uses path_template, custom auth header (no Bearer prefix), extra header, and Host override.
    let chat_resp = client
        .post(format!("http://{gw_addr}/v1/chat/completions"))
        .bearer_auth("magpie-lite")
        .json(&json!({
            "model": "backup/deepseek-v3",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(chat_resp.status(), 200);
    let chat_body: Value = chat_resp.json().await.unwrap();
    assert_eq!(chat_body["choices"][0]["message"]["content"], "ok");

    let log = captured.lock().unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].0, "/flux-schnell/v1/images/generations");
    assert_eq!(log[0].1.as_deref(), Some("raw-cncec-secret"));
    assert_eq!(log[0].2.as_deref(), Some("seven"));
    assert_eq!(log[0].3.as_deref(), Some("llm.cncec.internal"));
    assert_eq!(log[0].4["model"], "flux-schnell");

    assert_eq!(log[1].0, "/deepseek-v3/v1/chat/completions");
    assert_eq!(log[1].1.as_deref(), Some("raw-cncec-secret"));
    assert_eq!(log[1].2.as_deref(), Some("seven"));
    assert_eq!(log[1].3.as_deref(), Some("llm.cncec.internal"));
}
