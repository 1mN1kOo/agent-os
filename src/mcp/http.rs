use anyhow::Result;
use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_stream::StreamExt;
use tracing::{info, warn};
use uuid::Uuid;

use crate::engine::DesktopEngine;
use crate::mcp::{handle_rpc, JsonRpcRequest};

#[derive(Clone)]
struct AppState {
    engine: Arc<DesktopEngine>,
    sessions: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<String>>>>,
    auth_token: Option<Arc<String>>,
}

#[derive(Deserialize)]
struct SessionQuery {
    #[serde(rename = "sessionId")]
    session_id: String,
}

/// Removes the SSE session from the map when the response stream is dropped (client disconnect).
struct SessionCleanup {
    id: String,
    sessions: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<String>>>>,
}

impl Drop for SessionCleanup {
    fn drop(&mut self) {
        if let Ok(mut map) = self.sessions.lock() {
            map.remove(&self.id);
        }
    }
}

pub async fn run_http(
    engine: Arc<DesktopEngine>,
    host: &str,
    port: u16,
    token: Option<String>,
) -> Result<()> {
    let auth_token = token
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .map(Arc::new);

    if host != "127.0.0.1" && host != "localhost" && auth_token.is_none() {
        warn!(
            "HTTP server bound to '{}' without --token! Consider passing --token for security.",
            host
        );
    }

    let state = AppState {
        engine,
        sessions: Arc::new(Mutex::new(HashMap::new())),
        auth_token,
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/mcp", post(handle_streamable_mcp))
        .route("/sse", get(handle_sse))
        .route("/messages", post(handle_sse_message))
        .route("/live", get(handle_live_sse))
        .with_state(state);

    let addr = format!("{}:{}", host, port);
    info!("agent-os MCP HTTP/SSE server listening on http://{}", addr);
    info!("  Streamable HTTP endpoint: http://{}/mcp", addr);
    info!("  Legacy SSE endpoint:      http://{}/sse", addr);
    info!("  Live perception stream:   http://{}/live", addr);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn health() -> &'static str {
    "ok"
}

fn check_request_security(headers: &HeaderMap, expected_token: Option<&Arc<String>>) -> Result<(), StatusCode> {
    // Block cross-origin browser requests (DNS rebinding protection)
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let lower = origin.to_lowercase();
        let allowed = lower.starts_with("http://127.0.0.1")
            || lower.starts_with("http://localhost")
            || lower.starts_with("https://127.0.0.1")
            || lower.starts_with("https://localhost");
        if !allowed {
            return Err(StatusCode::FORBIDDEN);
        }
    }

    if let Some(tok) = expected_token {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let provided = auth.strip_prefix("Bearer ").unwrap_or(auth);
        if provided != tok.as_str() {
            return Err(StatusCode::UNAUTHORIZED);
        }
    }

    Ok(())
}

async fn handle_streamable_mcp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<JsonRpcRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    if let Err(code) = check_request_security(&headers, state.auth_token.as_ref()) {
        return (
            code,
            Json(serde_json::json!({ "error": "Unauthorized or forbidden origin" })),
        );
    }

    match handle_rpc(Arc::clone(&state.engine), req).await {
        Some(resp) => (
            StatusCode::OK,
            Json(serde_json::to_value(resp).unwrap_or_default()),
        ),
        None => (StatusCode::ACCEPTED, Json(serde_json::json!({}))),
    }
}

async fn handle_sse(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>>, StatusCode> {
    check_request_security(&headers, state.auth_token.as_ref())?;

    let session_id = Uuid::new_v4().to_string();
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    state.sessions.lock().unwrap().insert(session_id.clone(), tx);

    let cleanup = Arc::new(SessionCleanup {
        id: session_id.clone(),
        sessions: Arc::clone(&state.sessions),
    });

    let endpoint_event = Event::default()
        .event("endpoint")
        .data(format!("/messages?sessionId={}", session_id));

    let init_stream = tokio_stream::once(Ok(endpoint_event));
    let msg_stream = UnboundedReceiverStream::new(rx).map(move |data| {
        let _keep = &cleanup;
        Ok(Event::default().event("message").data(data))
    });

    Ok(Sse::new(init_stream.chain(msg_stream)).keep_alive(KeepAlive::default()))
}

async fn handle_sse_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SessionQuery>,
    Json(req): Json<JsonRpcRequest>,
) -> StatusCode {
    if let Err(code) = check_request_security(&headers, state.auth_token.as_ref()) {
        return code;
    }

    let tx = state.sessions.lock().unwrap().get(&q.session_id).cloned();
    let Some(tx) = tx else {
        return StatusCode::NOT_FOUND;
    };

    if let Some(resp) = handle_rpc(Arc::clone(&state.engine), req).await {
        if let Ok(json_str) = serde_json::to_string(&resp) {
            if tx.send(json_str).is_err() {
                state.sessions.lock().unwrap().remove(&q.session_id);
                return StatusCode::GONE;
            }
        }
    }
    StatusCode::ACCEPTED
}

/// Real-time SSE stream of live desktop perception events (focus, frame_change, dirty_rect, actions).
async fn handle_live_sse(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>>, StatusCode> {
    check_request_security(&headers, state.auth_token.as_ref())?;

    let initial_snap = state.engine.live.snapshot(10);
    let init_json = serde_json::to_string(&initial_snap).unwrap_or_default();
    let init_event = Event::default().event("snapshot").data(init_json);

    let rx = state.engine.live.subscribe();
    let live_stream = tokio_stream::wrappers::BroadcastStream::new(rx).filter_map(|msg| match msg {
        Ok(ev) => {
            let json_str = serde_json::to_string(&ev).ok()?;
            Some(Ok(Event::default().event(ev.kind).data(json_str)))
        }
        Err(_) => None,
    });

    let init_stream = tokio_stream::once(Ok(init_event));
    Ok(Sse::new(init_stream.chain(live_stream)).keep_alive(KeepAlive::default()))
}
