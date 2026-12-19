pub mod antibypass;
pub mod http_download;

use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use chrono::Utc;
use dashmap::DashMap;
use rand::RngCore;
use reqwest::Client as HttpClient;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tower_http::cors::CorsLayer;
use tracing::{info, warn};

use crate::config::AppConfig;
use crate::web::antibypass::AntiBypassEngine;

pub type HealthProbe = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone)]
pub struct WebState {
    pub cfg: AppConfig,
    pub start_time: Instant,
    pub request_count: Arc<AtomicU64>,
    pub error_count: Arc<AtomicU64>,
    pub health_probe: HealthProbe,
    pub bot_healthy_flag: Arc<AtomicBool>,
    pub antibypass: Arc<AntiBypassEngine>,
    pub dwell_sessions: Arc<DashMap<String, Instant>>,
    pub rate_limiter: Arc<RateLimiter>,
    pub http_client: HttpClient,
    pub web_dir: PathBuf,
}

impl WebState {
    pub fn new(cfg: AppConfig, health_probe: HealthProbe) -> Self {
        let antibypass = Arc::new(AntiBypassEngine::new(&cfg.anti_bypass_secret));
        let web_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .map(|p| p.join("web"))
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("web"));

        let http_client = HttpClient::builder()
            .timeout(Duration::from_secs(6))
            .build()
            .expect("reqwest client init");

        Self {
            cfg,
            start_time: Instant::now(),
            request_count: Arc::new(AtomicU64::new(0)),
            error_count: Arc::new(AtomicU64::new(0)),
            health_probe,
            bot_healthy_flag: Arc::new(AtomicBool::new(true)),
            antibypass,
            dwell_sessions: Arc::new(DashMap::new()),
            rate_limiter: Arc::new(RateLimiter::new(120, Duration::from_secs(60))),
            http_client,
            web_dir,
        }
    }
}

pub struct RateLimiter {
    max_requests: usize,
    window: Duration,
    hits: DashMap<String, Arc<Mutex<VecDeque<Instant>>>>,
}

impl RateLimiter {
    pub fn new(max_requests: usize, window: Duration) -> Self {
        Self {
            max_requests,
            window,
            hits: DashMap::new(),
        }
    }

    pub async fn is_allowed(&self, ip: &str) -> bool {
        let q = self
            .hits
            .entry(ip.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(VecDeque::new())))
            .clone();
        let mut guard = q.lock().await;
        let now = Instant::now();
        while let Some(&front) = guard.front() {
            if now.duration_since(front) > self.window {
                guard.pop_front();
            } else {
                break;
            }
        }
        if guard.len() >= self.max_requests {
            return false;
        }
        guard.push_back(now);
        true
    }
}

pub fn extract_client_ip(headers: &HeaderMap, remote_ip: Option<&str>) -> String {
    for h in ["cf-connecting-ip", "x-real-ip"] {
        if let Some(val) = headers.get(h).and_then(|v| v.to_str().ok()) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
        && let Some(first) = xff.split(',').next().map(str::trim)
        && !first.is_empty()
    {
        return first.to_string();
    }
    remote_ip.unwrap_or("unknown").to_string()
}

pub fn build_router(state: WebState) -> Router {
    let shared = Arc::new(state);
    Router::new()
        .route("/health", get(health_handler))
        .route("/ping", get(ping_handler))
        .route("/stats", get(stats_handler))
        .route("/metrics", get(stats_handler))
        .route("/ddl/status", get(ddl_status_handler))
        .route("/verify", get(verify_page_handler))
        .route("/style.css", get(style_handler))
        .route("/script.js", get(script_handler))
        .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
        .route("/api/resolve", post(resolve_handler))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&shared),
            rate_limit_and_metrics_middleware,
        ))
        .layer(CorsLayer::permissive())
        .with_state(shared)
}

async fn rate_limit_and_metrics_middleware(
    State(state): State<Arc<WebState>>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let remote = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_string());
    let ip = extract_client_ip(req.headers(), remote.as_deref());

    let skip_rate_limit = matches!(path.as_str(), "/health" | "/ping" | "/ddl/status")
        || path.starts_with("/dl/")
        || matches!(ip.as_str(), "127.0.0.1" | "::1" | "localhost");

    if !skip_rate_limit && !state.rate_limiter.is_allowed(&ip).await {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": "Rate limit exceeded",
                "message": "Too many requests. Please try again later."
            })),
        )
            .into_response();
    }

    state.request_count.fetch_add(1, Ordering::Relaxed);
    let resp = next.run(req).await;
    if resp.status().is_server_error() {
        state.error_count.fetch_add(1, Ordering::Relaxed);
    }
    resp
}

#[derive(Serialize)]
struct HealthBody {
    status: &'static str,
    timestamp: String,
    uptime_seconds: f64,
    checks: Value,
}

async fn health_handler(State(state): State<Arc<WebState>>) -> impl IntoResponse {
    let uptime = state.start_time.elapsed().as_secs_f64();
    let total = state.request_count.load(Ordering::Relaxed);
    let errors = state.error_count.load(Ordering::Relaxed);
    let error_rate = if total > 0 {
        (errors as f64 / total as f64) * 100.0
    } else {
        0.0
    };
    let is_server_healthy = (total < 20) || (error_rate < 5.0);
    let bot_status = (state.health_probe)() && state.bot_healthy_flag.load(Ordering::Relaxed);
    let is_healthy = is_server_healthy && bot_status;

    let status_code = if is_healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    let body = HealthBody {
        status: if is_healthy { "healthy" } else { "degraded" },
        timestamp: Utc::now().to_rfc3339(),
        uptime_seconds: (uptime * 100.0).round() / 100.0,
        checks: json!({
            "server": if is_server_healthy { "ok" } else { "error" },
            "bot": if bot_status { "ok" } else { "error" },
            "error_rate": format!("{error_rate:.2}%"),
            "total_requests": total,
            "total_errors": errors
        }),
    };

    (
        status_code,
        [("Cache-Control", "no-cache, no-store, must-revalidate")],
        Json(body),
    )
}

async fn ping_handler() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            ("Cache-Control", "no-cache"),
            ("Content-Type", "text/plain"),
        ],
        "pong",
    )
}

async fn stats_handler(State(state): State<Arc<WebState>>) -> Json<Value> {
    let uptime = state.start_time.elapsed().as_secs_f64();
    let total = state.request_count.load(Ordering::Relaxed);
    let errors = state.error_count.load(Ordering::Relaxed);
    Json(json!({
        "service": "autorename-rs",
        "uptime_seconds": (uptime * 100.0).round() / 100.0,
        "performance": {
            "total_requests": total,
            "total_errors": errors,
        }
    }))
}

async fn ddl_status_handler(State(state): State<Arc<WebState>>) -> Json<Value> {
    Json(json!({
        "status": "online",
        "engine": state.cfg.download_engine,
        "fast_ddl_enabled": state.cfg.use_fast_ddl,
        "parallel_backend": state.cfg.ddl_parallel_backend,
    }))
}

async fn verify_page_handler(State(state): State<Arc<WebState>>) -> Response {
    let idx = state.web_dir.join("index.html");
    let Ok(html) = tokio::fs::read_to_string(&idx).await else {
        return (StatusCode::NOT_FOUND, "Verification Gateway UI not found").into_response();
    };

    let now = Instant::now();
    state
        .dwell_sessions
        .retain(|_, ts| now.duration_since(*ts) <= Duration::from_secs(300));
    if state.dwell_sessions.len() >= 10_000 {
        let drop_keys: Vec<String> = state
            .dwell_sessions
            .iter()
            .take(5_000)
            .map(|r| r.key().clone())
            .collect();
        for k in drop_keys {
            state.dwell_sessions.remove(&k);
        }
    }

    let mut nonce_bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let session_nonce = nonce_bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    state.dwell_sessions.insert(session_nonce.clone(), now);

    let enabled = if state.cfg.turnstile_enabled {
        "true"
    } else {
        "false"
    };
    let rendered = html
        .replace("{{TURNSTILE_SITE_KEY}}", &state.cfg.turnstile_site_key)
        .replace("{{TURNSTILE_ENABLED}}", enabled)
        .replace("{{DWELL_NONCE}}", &session_nonce);
    Html(rendered).into_response()
}

async fn style_handler(State(state): State<Arc<WebState>>) -> Response {
    serve_static_asset(state.web_dir.join("style.css"), "text/css").await
}

async fn script_handler(State(state): State<Arc<WebState>>) -> Response {
    serve_static_asset(state.web_dir.join("script.js"), "application/javascript").await
}

async fn serve_static_asset(path: PathBuf, content_type: &'static str) -> Response {
    match tokio::fs::read_to_string(path).await {
        Ok(content) => Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", content_type)
            .body(Body::from(content))
            .unwrap(),
        Err(_) => (StatusCode::NOT_FOUND, "").into_response(),
    }
}

#[derive(Deserialize)]
struct ResolveRequest {
    token: Option<String>,
    fingerprint: Option<Fingerprint>,
    is_poisoned: Option<bool>,
    honeypot: Option<bool>,
    session_nonce: Option<String>,
    turnstile_token: Option<String>,
    cf_turnstile_response: Option<String>,
    pow_nonce: Option<String>,
}

#[derive(Deserialize)]
struct Fingerprint {
    webdriver: Option<bool>,
}

async fn resolve_handler(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Json(body): Json<ResolveRequest>,
) -> Response {
    let token = body.token.unwrap_or_default().trim().to_string();
    if token.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "Missing token");
    }
    if token.len() < 100 {
        return json_err(StatusCode::BAD_REQUEST, "Token rejected: invalid structure");
    }

    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    for banned in [
        "curl",
        "python-requests",
        "aiohttp",
        "wget",
        "postman",
        "scrapy",
        "urllib",
        "httpx",
    ] {
        if ua.contains(banned) {
            return json_err(StatusCode::FORBIDDEN, "Automated tools blocked");
        }
    }

    if body.fingerprint.and_then(|f| f.webdriver) == Some(true) {
        return json_err(StatusCode::FORBIDDEN, "WebDriver automation detected");
    }

    if body.is_poisoned.unwrap_or(false) || body.honeypot.unwrap_or(false) {
        warn!(ua = %ua, "Honeypot decoy triggered");
        return (
            StatusCode::OK,
            Json(json!({ "success": true, "url": "https://t.me/Nick_Bypass_Bot" })),
        )
            .into_response();
    }

    if let Some(nonce) = body.session_nonce.map(|s| s.trim().to_string())
        && let Some((_, loaded_at)) = state.dwell_sessions.remove(&nonce)
        && loaded_at.elapsed() < Duration::from_millis(1200)
    {
        return json_err(
            StatusCode::TOO_MANY_REQUESTS,
            "Bot detected: Resolution submitted too quickly without human interaction.",
        );
    }

    if state.cfg.turnstile_enabled {
        let cf_token = body
            .turnstile_token
            .or(body.cf_turnstile_response)
            .unwrap_or_default()
            .trim()
            .to_string();
        let cf_secret = state.cfg.turnstile_secret_key.trim();
        if !cf_token.is_empty() || (!cf_secret.is_empty() && !cf_secret.starts_with("1x0000")) {
            if cf_token.is_empty() {
                return json_err(
                    StatusCode::BAD_REQUEST,
                    "Human verification required. Please complete the robot check.",
                );
            }
            let ip = extract_client_ip(&headers, None);
            let mut form = vec![("secret", cf_secret.to_string()), ("response", cf_token)];
            if ip != "unknown" {
                form.push(("remoteip", ip));
            }
            if let Ok(resp) = state
                .http_client
                .post("https://challenges.cloudflare.com/turnstile/v0/siteverify")
                .form(&form)
                .send()
                .await
                && resp.status().is_success()
                && let Ok(cf_json) = resp.json::<Value>().await
                && !cf_json
                    .get("success")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            {
                return json_err(
                    StatusCode::BAD_REQUEST,
                    "Cloudflare robot verification failed. Please try again.",
                );
            }
        }
    }

    let pow_nonce = body.pow_nonce.map(|s| s.trim().to_string());
    match state
        .antibypass
        .resolve_token(&token, pow_nonce.as_deref(), true)
    {
        Ok(payload) => (
            StatusCode::OK,
            Json(json!({ "success": true, "url": payload.r })),
        )
            .into_response(),
        Err(reason) => json_err(StatusCode::BAD_REQUEST, &reason),
    }
}

fn json_err(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "success": false, "error": error }))).into_response()
}

pub async fn serve_web(
    state: WebState,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let addr = format!("{}:{}", state.cfg.webhook_host, state.cfg.webhook_port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    info!(bind = %addr, "Axum production web server listening");
    let app = build_router(state);
    let mut rx = shutdown_rx;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = rx.wait_for(|v| *v).await;
    })
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use sha2::{Digest, Sha256};
    use tower::ServiceExt;

    #[test]
    fn extracts_proxy_client_ip_correctly() {
        let mut h = HeaderMap::new();
        h.insert("cf-connecting-ip", "1.2.3.4".parse().unwrap());
        h.insert("x-forwarded-for", "5.6.7.8, 10.0.0.1".parse().unwrap());
        assert_eq!(extract_client_ip(&h, Some("10.0.0.9")), "1.2.3.4");

        let mut h2 = HeaderMap::new();
        h2.insert("x-forwarded-for", "9.8.7.6, 10.0.0.1".parse().unwrap());
        assert_eq!(extract_client_ip(&h2, Some("10.0.0.9")), "9.8.7.6");
    }

    #[tokio::test]
    async fn health_ping_stats_and_resolve_endpoints() {
        let mut cfg = AppConfig::from_env();
        cfg.anti_bypass_secret = "route-test-secret".to_string();
        cfg.turnstile_enabled = false;

        let healthy = Arc::new(AtomicBool::new(true));
        let probe_ref = Arc::clone(&healthy);
        let state = WebState::new(cfg, Arc::new(move || probe_ref.load(Ordering::Relaxed)));
        let token = state
            .antibypass
            .generate_token(123, "t1", "https://example.org/final", 600, 1000)
            .unwrap();

        let seed = &token[..32];
        let mut pow_nonce = String::new();
        for i in 0_u64.. {
            let mut hasher = Sha256::new();
            hasher.update(format!("{seed}:{i}").as_bytes());
            let sum = hasher.finalize();
            let hex: String = sum.iter().map(|b| format!("{b:02x}")).collect();
            if hex.starts_with("000") {
                pow_nonce = i.to_string();
                break;
            }
        }

        let app = build_router(state);

        // /health -> 200
        let resp = app
            .clone()
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // /ping -> pong
        let resp = app
            .clone()
            .oneshot(Request::get("/ping").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], b"pong");

        // /api/resolve -> curl blocked with 403
        let bad_ua = Request::post("/api/resolve")
            .header("content-type", "application/json")
            .header("user-agent", "curl/8.5")
            .body(Body::from(format!(
                r#"{{"token":"{token}","pow_nonce":"{pow_nonce}"}}"#
            )))
            .unwrap();
        let resp = app.clone().oneshot(bad_ua).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // /api/resolve -> valid browser succeeds
        let ok_req = Request::post("/api/resolve")
            .header("content-type", "application/json")
            .header("user-agent", "Mozilla/5.0")
            .body(Body::from(format!(
                r#"{{"token":"{token}","pow_nonce":"{pow_nonce}"}}"#
            )))
            .unwrap();
        let resp = app.clone().oneshot(ok_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["success"], true);
        assert_eq!(body["url"], "https://example.org/final");

        // Degraded probe -> 503
        healthy.store(false, Ordering::Relaxed);
        let resp = app
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
