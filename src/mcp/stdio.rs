use anyhow::Result;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::{error, info};

use crate::engine::DesktopEngine;
use crate::mcp::{handle_rpc, JsonRpcRequest, JsonRpcResponse};

pub async fn run_stdio(engine: Arc<DesktopEngine>) -> Result<()> {
    info!("agent-os MCP stdio server started");
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let resp = match serde_json::from_str::<JsonRpcRequest>(trimmed) {
            Ok(req) => handle_rpc(Arc::clone(&engine), req).await,
            Err(e) => {
                error!("Failed to parse JSON-RPC: {}", e);
                Some(JsonRpcResponse::err(None, -32700, format!("Parse error: {}", e)))
            }
        };

        if let Some(r) = resp {
            let mut serialized = serde_json::to_string(&r)?;
            serialized.push('\n');
            stdout.write_all(serialized.as_bytes()).await?;
            stdout.flush().await?;
        }
    }

    info!("agent-os MCP stdio server exiting");
    Ok(())
}
