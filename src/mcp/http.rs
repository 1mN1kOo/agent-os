use anyhow::Result;
use axum::{
    extract::{Query, State},
    http::StatusCode,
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
use tracing::info;
use uuid::Uuid;

use crate::engine::DesktopEngine;
use crate::mcp::{handle_rpc, JsonRpcRequest};

#[derive(Clone)]
struct AppState {
    engine: Arc<DesktopEngine>,
    sessions: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<String>>>>,
}

#[derive(Deserialize)]
struct SessionQuery {
    #[serde(rename = "sessionId")]
    session_id: String,
}

pub async fn run_http(engine: Arc<DesktopEngine>, host: &str, port: u16) -> Result<()> {
    let state = AppState {
        engine,
        sessions: Arc::new(Mutex::new(HashMap::new())),
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/mcp", post(handle_streamable_mcp))
        .route("/sse", get(handle_sse))
        .route("/messages", post(handle_sse_message))
        .with_state(state);

    let addr = format!("{}:{}", host, port);
    info!("agent-os MCP HTTP/SSE server listening on http://{}", addr);
    info!("  Streamable HTTP endpoint: http://{}/mcp", addr);
    info!("  Legacy SSE endpoint:      http://{}/sse", addr);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn health() -> &'static str {
    "ok"
}

async fn handle_streamable_mcp(
    State(state): State<AppState>,
    Json(req): Json<JsonRpcRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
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
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let session_id = Uuid::new_v4().to_string();
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    state.sessions.lock().unwrap().insert(session_id.clone(), tx);

    let endpoint_event = Event::default()
        .event("endpoint")
        .data(format!("/messages?sessionId={}", session_id));

    let init_stream = tokio_stream::once(Ok(endpoint_event));
    let msg_stream = UnboundedReceiverStream::new(rx)
        .map(|data| Ok(Event::default().event("message").data(data)));

    Sse::new(init_stream.chain(msg_stream)).keep_alive(KeepAlive::default())
}

async fn handle_sse_message(
    State(state): State<AppState>,
    Query(q): Query<SessionQuery>,
    Json(req): Json<JsonRpcRequest>,
) -> StatusCode {
    let tx = state.sessions.lock().unwrap().get(&q.session_id).cloned();
    let Some(tx) = tx else {
        return StatusCode::NOT_FOUND;
    };

    if let Some(resp) = handle_rpc(Arc::clone(&state.engine), req).await {
        if let Ok(json_str) = serde_json::to_string(&resp) {
            let _ = tx.send(json_str);
        }
    }
    StatusCode::ACCEPTED
}
