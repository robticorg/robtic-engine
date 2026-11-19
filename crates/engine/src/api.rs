//! Internal HTTP API (LAN only): health for Docker/Portainer, and `/validate` so the dashboard checks rules and regex
//! with the engine's own parser (the source of truth).

use crate::process::Engine;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[derive(Clone)]
pub struct ApiState {
    pub engine: Arc<Engine>,
    pub token: Option<String>,
}

pub fn router(state: ApiState) -> Router {
    Router::new().route("/health", get(health)).route("/validate", post(validate)).with_state(state)
}

async fn health(State(s): State<ApiState>) -> (StatusCode, Json<Value>) {
    let connected = s.engine.connected.load(Ordering::Relaxed);
    let db = s.engine.store.ping().await;
    let code = if db { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (code, Json(json!({
        "ok": db,
        "gateway": connected,
        "database": db,
        "dryRun": s.engine.dry_run,
        "events": s.engine.events.load(Ordering::Relaxed),
        "actions": s.engine.actions.load(Ordering::Relaxed),
        "version": env!("CARGO_PKG_VERSION"),
    })))
}

#[derive(Deserialize)]
struct ValidateBody {
    #[serde(default)]
    rules: Option<String>,
    #[serde(default)]
    regex: Vec<String>,
}

async fn validate(State(s): State<ApiState>, headers: HeaderMap, Json(body): Json<ValidateBody>) -> (StatusCode, Json<Value>) {
    if let Some(t) = &s.token {
        if headers.get("x-internal-token").and_then(|v| v.to_str().ok()) != Some(t.as_str()) {
            return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })));
        }
    }
    let rules = body.rules.as_deref().filter(|r| !r.trim().is_empty()).map(|src| match robtic_rules::parse(src) {
        Ok(set) => json!({ "ok": true, "rules": set.rules.len(), "inputs": set.inputs }),
        Err(e) => json!({ "ok": false, "error": e }),
    });
    let regex: Vec<Value> = body.regex.iter().enumerate().filter_map(|(i, r)| {
        if r.len() > 260 {
            return Some(json!({ "index": i, "error": "over 260 characters" }));
        }
        robtic_automod::compile_regex(r).err().map(|e| json!({ "index": i, "error": e }))
    }).collect();
    let ok = rules.as_ref().is_none_or(|r| r["ok"] == true) && regex.is_empty();
    (StatusCode::OK, Json(json!({ "ok": ok, "rules": rules, "regexErrors": regex })))
}
