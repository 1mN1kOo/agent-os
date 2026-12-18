# agent-os

A Windows-native desktop automation engine and MCP server written in Rust. Built so MCP agents (Claude Code, Antigravity, Cursor, etc.) can control a PC directly through Windows UI Automation instead of looping over full-screen screenshots and guessing pixel coordinates.

It walks the native UIA control tree, strips out noise containers, assigns short element IDs (`@e1`, `@e2`, ...), and invokes native UIA patterns (`Invoke`, `Value`, `Toggle`, `Select`, `Expand`, `Scroll`) in milliseconds. On heavy Electron apps like Discord, a semantic snapshot takes ~50–75 ms.

## Preview

Whenever an agent interacts with the desktop, a click-through purple neon border and top status pill (`Agent is controlling PC`) appear along with an independent `AI` cursor (with motion trail and click ripples). The overlay uses `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`, never steals focus, and restores the user's real OS cursor after fallback input events.

![Live mouse drag drawing in Firefox Private Window](assets/demo-draw.png)

![Independent AI cursor browsing rust-lang.org in Private Window](assets/demo-browse.png)

## Features

- **Live Real-Time Perception (`desktop_live_state`, `desktop_wait_change`, `GET /live`)**: A lightweight background `LiveMonitor` (~8 Hz, 32×18 luma grid diff via GDI `StretchBlt`) continuously tracks active window focus, visual change percentage, exact `dirty_rect`, and agent actions — zero PNG encoding, <1ms cached state lookup, reactive wait replacing blind `sleep_ms`, and a real-time SSE event stream at `/live`.
- **Fast local Windows OCR (`desktop_ocr`, `desktop_click_text`)**: Runs built-in `Windows.Media.Ocr` directly on raw `BitBlt` BGRA memory (no PNG encoding, no external dependencies, no VLM image tokens). Parses a full 2560x1440 screen into text lines with exact `@(x,y)` coordinates in **~160 ms** (faster on single windows/regions), and lets agents click visible text directly in one call.
- **Single-round-trip batching (`desktop_batch`)**: Execute a whole sequence (`focus` -> `click_text` -> `type` -> `hotkey` -> `sleep_ms` -> `ocr` / `snapshot`) in one MCP call instead of burning multiple LLM turns.
- **Observe-First (`desktop_observe`) + Deep UIA (`FindAllBuildCache`)**: Pulls interactive elements from any nesting depth (including Firefox, Chrome, and Electron) in a single COM call, draws purple Set-of-Mark numbered badges (`1, 2, 3...`) onto a ~50ms Win32 PNG screenshot, and returns both the annotated image and `@e1..@eN` handles in one shot.
- **Semantic UIA tree + diff mode**: `desktop_snapshot` returns a compact accessibility tree with `@eN` handles. Pass `diff_only: true` or `return_diff: true` to receive only what changed between steps. Password fields (`IsPassword`) are redacted as `***[REDACTED]***` and blocked from accidental writes.
- **Task handoff (`desktop_handoff`)**: A background thread keeps an in-memory ring buffer of recent window switches and clipboard updates so an agent can pick up right where you left off in a single call.
- **Full mouse & keyboard control**: Left/right/middle clicks, double-click, button hold (`down`, `up`, `hold`), smooth `drag`, Unicode typing, hotkeys, sequences (`ctrl+t, enter`), and key holding (`hold_ms`).
- **Window & clipboard management**: List windows, `focus`, `minimize`, `maximize`, `restore`, `close`, `move_resize`, `launch` apps/URLs, and instant clipboard `get`/`set`.
- **Fast vision fallback (`desktop_screenshot`)**: Native Win32 `BitBlt` to PNG (~45–60 ms), returned directly as an MCP `image` block for canvases, games, or visual checks.
- **Dual MCP transports**: `stdio` for local agent spawning and `HTTP/SSE` (`/mcp`, `/sse`) for running a shared daemon across multiple agents.

## Build

Requires Rust on Windows 10/11:

```powershell
git clone https://github.com/1mN1kOo/agent-os.git
cd agent-os
cargo build --release
```

Binary output: `target\release\agent-os.exe`.

## Connecting to Agents

**Claude Code:**
```powershell
claude mcp add agent-os -- C:\projects\agent-os\target\release\agent-os.exe mcp
```

**Antigravity / Cursor (`mcp_config.json`):**
```json
{
  "mcpServers": {
    "agent-os": {
      "command": "C:\\projects\\agent-os\\target\\release\\agent-os.exe",
      "args": ["mcp"]
    }
  }
}
```

**Shared HTTP/SSE daemon:**
```powershell
.\target\release\agent-os.exe serve --host 127.0.0.1 --port 7742
```
Endpoints: `http://127.0.0.1:7742/mcp` (Streamable HTTP), `http://127.0.0.1:7742/sse` (legacy SSE), and `http://127.0.0.1:7742/live` (real-time desktop perception SSE stream).

## Quick CLI Checks

```powershell
.\target\release\agent-os.exe windows
.\target\release\agent-os.exe snapshot
.\target\release\agent-os.exe overlay --seconds 5
```

## MCP Tools

| Tool | Description |
| --- | --- |
| `desktop_live_state` | Instant cached live state (~8 Hz monitor): active window, visual change %, exact `dirty_rect`, recent events |
| `desktop_wait_change` | Reactive closed-loop wait until the screen actually changes visually or focus switches (+ optional dirty-region OCR) |
| `desktop_ocr` | Fast local `Windows.Media.Ocr` parser returning visible text + exact `@(x,y)` coordinates (~160 ms on 1440p) |
| `desktop_click_text` | Locate visible text via local OCR and immediately click its center |
| `desktop_batch` | Run multiple desktop actions in a single MCP round-trip |
| `desktop_observe` | Observe-first: deep UIA (`@e1..@eN`) + Set-of-Mark annotated PNG screenshot in a single call |
| `desktop_handoff` | Active window, focused element, clipboard preview, recent activity timeline, UI tree |
| `desktop_windows` | List visible top-level windows (`HWND`, process, title, bounds, state) |
| `desktop_snapshot` | Semantic UIA tree (`@e1..@eN`) with `filter` and `diff_only` |
| `desktop_act` | Native UIA actions: `click`, `double_click`, `right_click`, `set_value`, `focus`, `toggle`, `select`, `expand`, `collapse`, `scroll` |
| `desktop_cursor` | Independent AI cursor: `move`, `click`, `double_click`, `down`, `up`, `hold`, `drag` (LMB/RMB/MMB) |
| `desktop_hotkey` | Key combinations, comma-separated sequences, and key holding (`hold_ms`) |
| `desktop_type` | Unicode text input into the current focus |
| `desktop_window` | `focus`, `minimize`, `maximize`, `restore`, `close`, `move_resize`, `launch` |
| `desktop_clipboard` | Instant clipboard `get` / `set` |
| `desktop_wait` | Reactive wait for a matching window or UI element |
| `desktop_screenshot` | Fast Win32 PNG screenshot returned as an MCP `image` block |
| `desktop_overlay` | Show, hide, pin, or relabel the purple neon edge glow and status banner |

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
