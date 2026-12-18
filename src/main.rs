mod engine;
mod mcp;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use crate::engine::uia::SnapshotOptions;
use crate::engine::{window, DesktopEngine};

#[derive(Parser)]
#[command(
    name = "agent-os",
    version,
    about = "Ultra-fast Windows-native semantic desktop automation engine & MCP server"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Run MCP server over stdio (default — for Claude Code, Antigravity, Cursor)
    Mcp,
    /// Run MCP server over HTTP/SSE (for multi-agent / shared daemon mode)
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 7742)]
        port: u16,
        /// Optional bearer token required on /mcp, /sse, and /messages
        #[arg(long)]
        token: Option<String>,
    },
    /// Print semantic UI snapshot of the active (or given) window
    Snapshot {
        #[arg(long)]
        hwnd: Option<isize>,
        #[arg(long)]
        filter: Option<String>,
        #[arg(long, default_value_t = 12)]
        max_depth: usize,
        #[arg(long, default_value_t = 250)]
        max_elements: usize,
    },
    /// List all visible top-level windows
    Windows,
    /// Fast local Windows OCR scan of the active screen/window
    Ocr {
        #[arg(long)]
        hwnd: Option<isize>,
        #[arg(long)]
        filter: Option<String>,
        #[arg(long)]
        lang: Option<String>,
        #[arg(long, default_value_t = 120)]
        max_items: usize,
    },
    /// Preview the neon edge glow and warning banner overlay
    Overlay {
        #[arg(long, default_value_t = 5)]
        seconds: u64,
        #[arg(long, default_value = "Agent is controlling PC")]
        label: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    // Always log to stderr so MCP stdout stays clean
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    match cli.command.unwrap_or(Commands::Mcp) {
        Commands::Mcp => {
            let engine = DesktopEngine::new()?;
            mcp::stdio::run_stdio(engine).await?;
        }
        Commands::Serve { host, port, token } => {
            let engine = DesktopEngine::new()?;
            mcp::http::run_http(engine, &host, port, token).await?;
        }
        Commands::Snapshot {
            hwnd,
            filter,
            max_depth,
            max_elements,
        } => {
            let engine = DesktopEngine::new()?;
            let snap = engine.uia.snapshot(SnapshotOptions {
                hwnd,
                filter,
                max_depth,
                max_elements,
                diff_only: false,
                include_offscreen: false,
            })?;
            println!(
                "Window: \"{}\" [{}] (HWND: {}) | {} elements | {}ms\n{}",
                snap.window_title,
                snap.process_name,
                snap.hwnd,
                snap.element_count,
                snap.elapsed_ms,
                snap.tree_text
            );
        }
        Commands::Windows => {
            for w in window::list_windows() {
                println!(
                    "HWND:{:<10} [{:<22}] \"{}\" ({}x{}){}",
                    w.hwnd,
                    w.process_name,
                    w.title,
                    w.rect.width,
                    w.rect.height,
                    if w.is_focused { " [focused]" } else { "" }
                );
            }
        }
        Commands::Ocr {
            hwnd,
            filter,
            lang,
            max_items,
        } => {
            let res = crate::engine::ocr::scan_screen_lang(hwnd, None, lang.as_deref())?;
            print!("{}", res.format_compact(filter.as_deref(), max_items));
        }
        Commands::Overlay { seconds, label } => {
            let engine = DesktopEngine::new()?;
            engine.overlay.configure(true, Some(label), Some(true));
            tokio::time::sleep(std::time::Duration::from_secs(seconds)).await;
            engine.overlay.configure(false, None, Some(false));
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }

    Ok(())
}
