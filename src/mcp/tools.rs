use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use crate::engine::uia::{ActRequest, SnapshotOptions, WaitRequest};
use crate::engine::window::WindowRect;
use crate::engine::{clipboard, input, ocr, vision, window, DesktopEngine};

pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "desktop_live_state",
            "description": "Instant real-time desktop state cached by the background LiveMonitor (~8Hz, <1ms lookup). Returns active window, last visual frame change %, exact dirty_rect (where on screen something just changed), time since last change, and recent live event timeline.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "max_events": { "type": "integer", "description": "Number of recent live events to return (default: 15)" },
                    "include_ocr": { "type": "boolean", "description": "Also run a fast OCR scan on the dirty_rect region if available (default: false)" }
                }
            }
        },
        {
            "name": "desktop_wait_change",
            "description": "Reactive closed-loop wait: blocks until the screen actually changes visually (by at least min_pct%) or focus switches, replacing blind sleep_ms delays. Returns the change event, exact dirty_rect, and optional OCR/UIA snapshot of what changed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "since_seq": { "type": "integer", "description": "Wait for events strictly newer than this sequence number (defaults to current seq)" },
                    "min_pct": { "type": "number", "description": "Minimum visual change percentage on the 32x18 grid (default: 2.0)" },
                    "timeout_ms": { "type": "integer", "description": "Maximum wait time in ms (default: 5000, max: 30000)" },
                    "ocr_dirty": { "type": "boolean", "description": "Immediately run fast OCR on the changed dirty_rect (default: false)" }
                }
            }
        },
        {
            "name": "desktop_ocr",
            "description": "Ultra-fast local Windows.Media.Ocr screen/window text parser (~40-90ms, zero PNG encoding, zero vision tokens). Returns every visible line of text with its exact screen coordinates @(x,y) so you can act immediately without staring at screenshots.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer", "description": "Optional target window HWND (defaults to full primary screen)" },
                    "filter": { "type": "string", "description": "Optional case-insensitive substring filter" },
                    "lang": { "type": "string", "description": "Optional OCR BCP-47 language tag (e.g. 'en-US', 'ru-RU'). Defaults to user profile language." },
                    "max_items": { "type": "integer", "description": "Maximum lines to return (default: 120)" },
                    "x": { "type": "integer", "description": "Optional region X" },
                    "y": { "type": "integer", "description": "Optional region Y" },
                    "width": { "type": "integer", "description": "Optional region width" },
                    "height": { "type": "integer", "description": "Optional region height" }
                }
            }
        },
        {
            "name": "desktop_click_text",
            "description": "Find visible text on screen using fast local Windows OCR and immediately click (or double-click/right-click) its exact center without needing a screenshot round-trip.",
            "inputSchema": {
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": { "type": "string", "description": "Text to locate and click (exact match preferred, substring fallback)" },
                    "hwnd": { "type": "integer", "description": "Optional target window HWND" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "description": "Mouse button (default: left)" },
                    "double": { "type": "boolean", "description": "Double-click instead of single click (default: false)" }
                }
            }
        },
        {
            "name": "desktop_batch",
            "description": "Execute a sequence of desktop actions (focus, click_text, act, cursor, hotkey, type, clipboard, sleep, snapshot, ocr) in a SINGLE MCP round-trip for maximum speed.",
            "inputSchema": {
                "type": "object",
                "required": ["steps"],
                "properties": {
                    "steps": {
                        "type": "array",
                        "description": "Ordered list of { \"tool\": \"desktop_...\", \"args\": { ... } } or { \"sleep_ms\": 150 }",
                        "items": { "type": "object" }
                    },
                    "stop_on_error": { "type": "boolean", "description": "Stop immediately if any step fails (default: true)" }
                }
            }
        },
        {
            "name": "desktop_observe",
            "description": "Observe-first unified call: captures BOTH the deep UIA semantic elements (@e1..@eN with coordinates) AND a Set-of-Mark annotated PNG screenshot with numbered purple badges (1, 2, 3...) drawn directly onto the UI elements. Use this BEFORE acting so you see the screen and exact @eN handles in one shot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer", "description": "Optional target window HWND (defaults to active foreground window)" },
                    "filter": { "type": "string", "description": "Optional case-insensitive filter on element name/role" },
                    "annotate": { "type": "boolean", "description": "Draw Set-of-Mark purple boxes & numbers on the screenshot (default: true)" },
                    "max_elements": { "type": "integer", "description": "Maximum interactive elements (default: 80)" },
                    "max_width": { "type": "integer", "description": "Max screenshot width in pixels (default: 1280)" },
                    "save_path": { "type": "string", "description": "Optional local file path to also save the annotated PNG" }
                }
            }
        },
        {
            "name": "desktop_handoff",
            "description": "Instant task handoff: returns the active window, currently focused UI element, recent user window/clipboard activity timeline, clipboard text preview, and a compact semantic UI tree of the active window so the agent can immediately continue where the user left off.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_tree": { "type": "boolean", "description": "Include semantic UI tree of active window (default: true)" },
                    "max_events": { "type": "integer", "description": "Number of recent timeline events (default: 10)" }
                }
            }
        },
        {
            "name": "desktop_windows",
            "description": "List all visible top-level Windows with their HWND, title, process name, bounds, and focus/minimized state.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "desktop_snapshot",
            "description": "Capture a fast semantic UI Automation tree of the active (or specified) window. Assigns short IDs (@e1, @e2, ...) to interactive elements for desktop_act. Use diff_only=true to see only changes since the last snapshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer", "description": "Target window HWND (defaults to active foreground window)" },
                    "diff_only": { "type": "boolean", "description": "Return only added/removed UI lines since last snapshot of this window (default: false)" },
                    "filter": { "type": "string", "description": "Case-insensitive substring filter on element name, role, or value" },
                    "max_depth": { "type": "integer", "description": "Maximum tree depth (default: 12)" },
                    "max_elements": { "type": "integer", "description": "Maximum emitted elements (default: 250)" }
                }
            }
        },
        {
            "name": "desktop_act",
            "description": "Perform a native UI Automation action on an element ID (@e1, @e2...) from the latest desktop_snapshot. Uses zero-coordinate native patterns (Invoke, Value, Toggle, Select, Expand, Scroll) with automatic SendInput fallback.",
            "inputSchema": {
                "type": "object",
                "required": ["id", "action"],
                "properties": {
                    "id": { "type": "string", "description": "Element ID from desktop_snapshot, e.g. '@e14'" },
                    "action": {
                        "type": "string",
                        "enum": ["click", "double_click", "right_click", "set_value", "focus", "toggle", "select", "expand", "collapse", "scroll"],
                        "description": "Action to perform"
                    },
                    "value": { "type": "string", "description": "Text for set_value, or direction for scroll ('up', 'down', 'page_up', 'page_down', 'left', 'right')" },
                    "return_diff": { "type": "boolean", "description": "Return semantic UI diff immediately after the action (default: false)" }
                }
            }
        },
        {
            "name": "desktop_hotkey",
            "description": "Send a keyboard shortcut combo (e.g. 'ctrl+c', 'alt+tab', 'ctrl+t', 'win+r', 'enter') or a comma-separated sequence (e.g. 'ctrl+l, enter'). Supports holding keys via hold_ms.",
            "inputSchema": {
                "type": "object",
                "required": ["keys"],
                "properties": {
                    "keys": { "type": "string", "description": "Key combination separated by '+', or sequence separated by ','" },
                    "hold_ms": { "type": "integer", "description": "Optional duration in ms to hold the keys down before releasing (default: 0)" }
                }
            }
        },
        {
            "name": "desktop_type",
            "description": "Type arbitrary Unicode text (supports Cyrillic, symbols, newlines) directly into the currently focused element.",
            "inputSchema": {
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": { "type": "string", "description": "Text to type" }
                }
            }
        },
        {
            "name": "desktop_window",
            "description": "Control a window (focus, minimize, maximize, restore, close, move_resize) or launch an app/URL/file.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["focus", "minimize", "maximize", "restore", "close", "move_resize", "launch"]
                    },
                    "hwnd": { "type": "integer", "description": "Window HWND (required for all actions except launch)" },
                    "target": { "type": "string", "description": "App executable, file path, or URL (for action='launch')" },
                    "args": { "type": "string", "description": "Optional arguments for action='launch'" },
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "width": { "type": "integer" },
                    "height": { "type": "integer" }
                }
            }
        },
        {
            "name": "desktop_clipboard",
            "description": "Read or write Windows clipboard text instantaneously.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["get", "set"] },
                    "text": { "type": "string", "description": "Text to copy when action='set'" }
                }
            }
        },
        {
            "name": "desktop_wait",
            "description": "Wait reactively until a UI element or window title matching 'query' appears, then return its semantic snapshot.",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "description": "Case-insensitive text to wait for in window title or UI tree" },
                    "hwnd": { "type": "integer", "description": "Optional target window HWND" },
                    "timeout_ms": { "type": "integer", "description": "Timeout in milliseconds (default: 5000, max: 30000)" }
                }
            }
        },
        {
            "name": "desktop_overlay",
            "description": "Control the on-screen purple neon edge glow and warning banner ('Agent is controlling PC'). The overlay activates automatically during agent actions, or can be explicitly pinned, hidden, or customized with a custom label.",
            "inputSchema": {
                "type": "object",
                "required": ["visible"],
                "properties": {
                    "visible": { "type": "boolean", "description": "Show or hide the screen glow and banner" },
                    "label": { "type": "string", "description": "Custom banner text (default: 'Agent is controlling PC')" },
                    "pinned": { "type": "boolean", "description": "Keep overlay visible indefinitely until hidden (default: false, auto-hides after 8s of inactivity)" }
                }
            }
        },
        {
            "name": "desktop_screenshot",
            "description": "Capture a fast Win32 screenshot of the screen or a specific window and return it as a PNG image block so the agent can visually see the screen (useful for Canvas, games, or visual verification).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hwnd": { "type": "integer", "description": "Optional window HWND (defaults to full primary screen)" },
                    "max_width": { "type": "integer", "description": "Max image width in pixels for fast transfer (default: 1280)" },
                    "save_path": { "type": "string", "description": "Optional local file path to also save the PNG" }
                }
            }
        },
        {
            "name": "desktop_cursor",
            "description": "Control the independent virtual agent cursor: move, click, double_click, hold LMB/RMB/MMB (down/up/hold), or smooth drag from (x,y) to (to_x,to_y) while preserving the user's cursor.",
            "inputSchema": {
                "type": "object",
                "required": ["x", "y"],
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "action": {
                        "type": "string",
                        "enum": ["move", "click", "double_click", "down", "up", "hold", "drag"],
                        "description": "Mouse action (default: 'click' if click=true else 'move')"
                    },
                    "click": { "type": "boolean", "description": "Shorthand for action='click'" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "description": "Mouse button: left (LMB), right (RMB), middle (MMB) (default: left)" },
                    "duration_ms": { "type": "integer", "description": "Duration in ms for 'hold' or 'drag' (default: 400)" },
                    "to_x": { "type": "integer", "description": "Target X for action='drag'" },
                    "to_y": { "type": "integer", "description": "Target Y for action='drag'" }
                }
            }
        }
    ])
}

pub fn dispatch(engine: &DesktopEngine, name: &str, args: Value) -> Result<Vec<Value>> {
    match name {
        "desktop_live_state" => {
            let max_events = args
                .get("max_events")
                .and_then(|v| v.as_u64())
                .unwrap_or(15) as usize;
            let include_ocr = args
                .get("include_ocr")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let snap = engine.live.snapshot(max_events);
            let mut out = format!(
                "[LIVE STATE seq={} | active=\"{}\" [{}] HWND:{:?} | last_change={:.1}% {}ms ago]\n",
                snap.seq,
                snap.active_title,
                snap.active_process,
                snap.active_hwnd,
                snap.last_change_pct,
                snap.last_change_ms_ago
            );
            if let Some(ref dr) = snap.last_dirty_rect {
                out.push_str(&format!(
                    "Last Dirty Rect: ({},{}) {}x{}\n",
                    dr.x, dr.y, dr.width, dr.height
                ));
            }
            if !snap.recent_events.is_empty() {
                out.push_str("Recent Events:\n");
                for ev in &snap.recent_events {
                    let dr_str = ev
                        .dirty_rect
                        .as_ref()
                        .map(|d| format!(" rect=({},{}) {}x{}", d.x, d.y, d.width, d.height))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "  #{} {} {}: {}{}\n",
                        ev.seq,
                        ev.timestamp.format("%H:%M:%S%.3f"),
                        ev.kind,
                        ev.summary,
                        dr_str
                    ));
                }
            }
            if include_ocr {
                if let Some(ref dr) = snap.last_dirty_rect {
                    if let Ok(ocr_res) =
                        ocr::scan_screen(None, Some((dr.x, dr.y, dr.width, dr.height)))
                    {
                        out.push_str("\nDirty-Region OCR:\n");
                        out.push_str(&ocr_res.format_compact(None, 30));
                    }
                }
            }
            return Ok(vec![json!({ "type": "text", "text": out })]);
        }
        "desktop_wait_change" => {
            let since_seq = args
                .get("since_seq")
                .and_then(|v| v.as_u64())
                .unwrap_or_else(|| engine.live.current_seq());
            let min_pct = args
                .get("min_pct")
                .and_then(|v| v.as_f64())
                .unwrap_or(2.0) as f32;
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(5000);
            let ocr_dirty = args
                .get("ocr_dirty")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            match engine.live.wait_for_change(since_seq, min_pct, timeout_ms) {
                Some(ev) => {
                    let mut out = format!(
                        "[CHANGE DETECTED #{} {}]: {}",
                        ev.seq, ev.kind, ev.summary
                    );
                    if let Some(ref dr) = ev.dirty_rect {
                        out.push_str(&format!(
                            " | dirty_rect=({},{}) {}x{}",
                            dr.x, dr.y, dr.width, dr.height
                        ));
                        if ocr_dirty {
                            if let Ok(ocr_res) =
                                ocr::scan_screen(None, Some((dr.x, dr.y, dr.width, dr.height)))
                            {
                                out.push('\n');
                                out.push_str(&ocr_res.format_compact(None, 30));
                            }
                        }
                    }
                    return Ok(vec![json!({ "type": "text", "text": out })]);
                }
                None => {
                    return Ok(vec![json!({
                        "type": "text",
                        "text": format!(
                            "[NO CHANGE after {}ms (since seq={}, min_pct={:.1}%)]",
                            timeout_ms, since_seq, min_pct
                        )
                    })]);
                }
            }
        }
        "desktop_ocr" => {
            let hwnd = args.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let filter = args.get("filter").and_then(|v| v.as_str());
            let lang = args.get("lang").and_then(|v| v.as_str());
            let max_items = args
                .get("max_items")
                .and_then(|v| v.as_u64())
                .unwrap_or(120) as usize;
            let region = match (
                args.get("x").and_then(|v| v.as_i64()),
                args.get("y").and_then(|v| v.as_i64()),
                args.get("width").and_then(|v| v.as_i64()),
                args.get("height").and_then(|v| v.as_i64()),
            ) {
                (Some(x), Some(y), Some(w), Some(h)) => Some((x as i32, y as i32, w as i32, h as i32)),
                _ => None,
            };
            engine.overlay.notify_activity("fast OCR scan");
            let res = ocr::scan_screen_lang(hwnd, region, lang)?;
            return Ok(vec![json!({
                "type": "text",
                "text": res.format_compact(filter, max_items)
            })]);
        }
        "desktop_click_text" => {
            let query = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required parameter 'text'"))?;
            let hwnd = args.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let btn_name = args.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            let btn = input::MouseButton::from_str(btn_name);
            let count = if args.get("double").and_then(|v| v.as_bool()).unwrap_or(false) {
                2
            } else {
                1
            };
            engine.overlay.notify_activity(format!("click \"{}\"", query));
            let res = ocr::scan_screen(hwnd, None)?;
            let item = res.find_first(query).ok_or_else(|| {
                anyhow!(
                    "Text '{}' not found via OCR ({} lines scanned in {}ms)",
                    query,
                    res.items.len(),
                    res.total_ms
                )
            })?;
            engine.overlay.move_cursor(item.cx, item.cy, true);
            input::mouse_click(item.cx, item.cy, btn, count)?;
            return Ok(vec![json!({
                "type": "text",
                "text": format!(
                    "OK [OCR {}ms]: clicked \"{}\" ({}) at ({}, {})",
                    res.total_ms, item.text, btn_name, item.cx, item.cy
                )
            })]);
        }
        "desktop_batch" => {
            let steps = args
                .get("steps")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("Missing required array 'steps'"))?;
            let stop_on_error = args
                .get("stop_on_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let t0 = std::time::Instant::now();
            let mut log = Vec::with_capacity(steps.len());

            for (idx, step) in steps.iter().enumerate() {
                if let Some(ms) = step.get("sleep_ms").and_then(|v| v.as_u64()) {
                    std::thread::sleep(std::time::Duration::from_millis(ms.min(10_000)));
                    log.push(format!("{}. sleep {}ms", idx + 1, ms));
                    continue;
                }
                let tool = step
                    .get("tool")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Step {} missing 'tool' or 'sleep_ms'", idx + 1))?;
                if tool == "desktop_batch" {
                    return Err(anyhow!("Nested desktop_batch is not allowed"));
                }
                let sub_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
                match dispatch(engine, tool, sub_args) {
                    Ok(content) => {
                        let first_text = content
                            .iter()
                            .find_map(|c| c.get("text").and_then(|t| t.as_str()))
                            .unwrap_or("ok");
                        log.push(format!("{}. {} -> {}", idx + 1, tool, first_text));
                    }
                    Err(e) => {
                        log.push(format!("{}. {} -> ERROR: {}", idx + 1, tool, e));
                        if stop_on_error {
                            return Err(anyhow!(
                                "Batch aborted at step {} ({}ms):\n{}",
                                idx + 1,
                                t0.elapsed().as_millis(),
                                log.join("\n")
                            ));
                        }
                    }
                }
            }
            return Ok(vec![json!({
                "type": "text",
                "text": format!(
                    "[BATCH {} steps completed in {}ms]\n{}",
                    steps.len(),
                    t0.elapsed().as_millis(),
                    log.join("\n")
                )
            })]);
        }
        "desktop_observe" => {
            let hwnd = args.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let filter = args.get("filter").and_then(|v| v.as_str()).map(String::from);
            let annotate = args.get("annotate").and_then(|v| v.as_bool()).unwrap_or(true);
            let max_elements = args
                .get("max_elements")
                .and_then(|v| v.as_u64())
                .unwrap_or(80) as usize;
            let max_width = args
                .get("max_width")
                .and_then(|v| v.as_u64())
                .unwrap_or(1280) as u32;
            let save_path = args.get("save_path").and_then(|v| v.as_str());

            engine.overlay.notify_activity("observing screen");
            let snap = engine.uia.snapshot(SnapshotOptions {
                hwnd,
                max_depth: 16,
                max_elements,
                diff_only: false,
                filter,
                include_offscreen: false,
            })?;

            let boxes = if annotate { snap.boxes.as_slice() } else { &[] };
            let shot = vision::capture_annotated_screen(Some(snap.hwnd), max_width, boxes, save_path)?;

            let summary = format!(
                "[OBSERVE \"{}\" ({}) HWND:{} | {} elements ({}ms) + {}x{} annotated PNG ({}ms)]\n{}",
                snap.window_title,
                snap.process_name,
                snap.hwnd,
                snap.element_count,
                snap.elapsed_ms,
                shot.width,
                shot.height,
                shot.elapsed_ms,
                snap.tree_text
            );
            return Ok(vec![
                json!({ "type": "text", "text": summary }),
                json!({
                    "type": "image",
                    "data": shot.png_base64,
                    "mimeType": "image/png"
                }),
            ]);
        }
        "desktop_screenshot" => {
            let hwnd = args.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let max_width = args
                .get("max_width")
                .and_then(|v| v.as_u64())
                .unwrap_or(1280) as u32;
            let save_path = args.get("save_path").and_then(|v| v.as_str());
            engine.overlay.notify_activity("vision screenshot");
            let shot = vision::capture_screen(hwnd, max_width, save_path)?;
            let meta = format!(
                "Captured {}x{} PNG in {}ms{}",
                shot.width,
                shot.height,
                shot.elapsed_ms,
                shot.saved_path
                    .as_deref()
                    .map(|p| format!(" (saved to {})", p))
                    .unwrap_or_default()
            );
            return Ok(vec![
                json!({ "type": "text", "text": meta }),
                json!({
                    "type": "image",
                    "data": shot.png_base64,
                    "mimeType": "image/png"
                }),
            ]);
        }
        "desktop_cursor" => {
            let x = args
                .get("x")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("Missing 'x'"))? as i32;
            let y = args
                .get("y")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("Missing 'y'"))? as i32;
            let click_flag = args.get("click").and_then(|v| v.as_bool()).unwrap_or(false);
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or(if click_flag { "click" } else { "move" });
            let btn_name = args.get("button").and_then(|v| v.as_str()).unwrap_or("left");
            let btn = input::MouseButton::from_str(btn_name);
            let duration_ms = args
                .get("duration_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(400);

            let msg = match action {
                "move" => {
                    engine.overlay.notify_activity(format!("cursor ({}, {})", x, y));
                    engine.overlay.move_cursor(x, y, false);
                    format!("Moved agent cursor to ({}, {})", x, y)
                }
                "click" => {
                    engine.overlay.notify_activity(format!("{} click ({}, {})", btn_name, x, y));
                    engine.overlay.move_cursor(x, y, true);
                    input::mouse_click(x, y, btn, 1)?;
                    format!("Clicked {} at ({}, {})", btn_name, x, y)
                }
                "double_click" => {
                    engine.overlay.notify_activity(format!("double-click ({}, {})", x, y));
                    engine.overlay.move_cursor(x, y, true);
                    input::mouse_click(x, y, btn, 2)?;
                    format!("Double-clicked {} at ({}, {})", btn_name, x, y)
                }
                "down" => {
                    engine.overlay.notify_activity(format!("hold {} down ({}, {})", btn_name, x, y));
                    engine.overlay.move_cursor(x, y, true);
                    input::mouse_down(x, y, btn)?;
                    format!("Pressed {} down at ({}, {})", btn_name, x, y)
                }
                "up" => {
                    engine.overlay.notify_activity(format!("release {} ({}, {})", btn_name, x, y));
                    engine.overlay.move_cursor(x, y, false);
                    input::mouse_up(x, y, btn)?;
                    format!("Released {} at ({}, {})", btn_name, x, y)
                }
                "hold" => {
                    engine.overlay.notify_activity(format!("hold {} {}ms", btn_name, duration_ms));
                    engine.overlay.move_cursor(x, y, true);
                    input::mouse_hold(x, y, btn, duration_ms)?;
                    format!("Held {} at ({}, {}) for {}ms", btn_name, x, y, duration_ms)
                }
                "drag" => {
                    let to_x = args
                        .get("to_x")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| anyhow!("action='drag' requires 'to_x'"))? as i32;
                    let to_y = args
                        .get("to_y")
                        .and_then(|v| v.as_i64())
                        .ok_or_else(|| anyhow!("action='drag' requires 'to_y'"))? as i32;
                    engine.overlay.notify_activity(format!(
                        "drag {} ({},{})->({},{})",
                        btn_name, x, y, to_x, to_y
                    ));
                    let ov = engine.overlay.clone();
                    input::mouse_drag(x, y, to_x, to_y, btn, duration_ms, move |cx, cy| {
                        ov.move_cursor(cx, cy, false);
                    })?;
                    format!(
                        "Dragged {} from ({}, {}) to ({}, {}) in {}ms",
                        btn_name, x, y, to_x, to_y, duration_ms
                    )
                }
                other => return Err(anyhow!("Unknown cursor action: {}", other)),
            };

            engine.live.record_action(&msg);
            return Ok(vec![json!({ "type": "text", "text": msg })]);
        }
        _ => {}
    }

    let text = dispatch_text(engine, name, args)?;
    if matches!(
        name,
        "desktop_act" | "desktop_hotkey" | "desktop_type" | "desktop_window" | "desktop_clipboard"
    ) {
        let short = text.lines().next().unwrap_or(&text);
        engine.live.record_action(format!("{}: {}", name, short));
    }
    Ok(vec![json!({ "type": "text", "text": text })])
}

fn dispatch_text(engine: &DesktopEngine, name: &str, args: Value) -> Result<String> {
    match name {
        "desktop_handoff" => {
            engine.overlay.notify_activity("handoff");
            let include_tree = args
                .get("include_tree")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let max_events = args
                .get("max_events")
                .and_then(|v| v.as_u64())
                .unwrap_or(10) as usize;

            let active = window::get_active_window();
            let focused = engine.uia.focused().ok().flatten();
            let events = engine.handoff.recent_events(max_events);
            let clip = clipboard::get_text().unwrap_or_default();
            let clip_preview = if clip.chars().count() > 400 {
                let p: String = clip.chars().take(400).collect();
                format!("{}… ({} chars total)", p, clip.chars().count())
            } else {
                clip
            };

            let mut out = String::new();
            out.push_str("=== DESKTOP HANDOFF CONTEXT ===\n");
            if let Some(w) = &active {
                out.push_str(&format!(
                    "Active Window: \"{}\" [{}] (HWND: {}, {}x{})\n",
                    w.title, w.process_name, w.hwnd, w.rect.width, w.rect.height
                ));
            } else {
                out.push_str("Active Window: none\n");
            }

            if let Some(f) = focused {
                out.push_str(&format!("Focused Element: {} \"{}\"", f.role, f.name));
                if let Some(v) = f.value {
                    out.push_str(&format!(" val=\"{}\"", v));
                }
                out.push('\n');
            }

            if !clip_preview.is_empty() {
                out.push_str(&format!("Clipboard: \"{}\"\n", clip_preview.replace('\r', "")));
            }

            if !events.is_empty() {
                out.push_str("\nRecent Activity:\n");
                for ev in events {
                    let proc_str = ev
                        .process
                        .as_deref()
                        .map(|p| format!(" [{}]", p))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "- {} {}: {}{}\n",
                        ev.timestamp.format("%H:%M:%S"),
                        ev.kind,
                        ev.detail,
                        proc_str
                    ));
                }
            }

            if include_tree {
                if let Ok(snap) = engine.uia.snapshot(SnapshotOptions {
                    max_elements: 150,
                    ..Default::default()
                }) {
                    out.push_str(&format!(
                        "\nActive UI Tree ({} elements, {}ms):\n{}\n",
                        snap.element_count, snap.elapsed_ms, snap.tree_text
                    ));
                }
            }

            Ok(out)
        }
        "desktop_windows" => {
            let wins = window::list_windows();
            let mut out = format!("Visible Windows ({}):\n", wins.len());
            for w in wins {
                let mut flags = Vec::new();
                if w.is_focused {
                    flags.push("focused");
                }
                if w.is_minimized {
                    flags.push("minimized");
                }
                if w.is_maximized {
                    flags.push("maximized");
                }
                let flag_str = if flags.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", flags.join(","))
                };
                out.push_str(&format!(
                    "- HWND:{} [{}] \"{}\" ({},{} {}x{}){}\n",
                    w.hwnd,
                    w.process_name,
                    w.title,
                    w.rect.x,
                    w.rect.y,
                    w.rect.width,
                    w.rect.height,
                    flag_str
                ));
            }
            Ok(out)
        }
        "desktop_snapshot" => {
            engine.overlay.notify_activity("snapshot");
            let opts = SnapshotOptions {
                hwnd: args.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize),
                diff_only: args
                    .get("diff_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                filter: args.get("filter").and_then(|v| v.as_str()).map(String::from),
                max_depth: args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(12) as usize,
                max_elements: args
                    .get("max_elements")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(250) as usize,
                include_offscreen: false,
            };
            let snap = engine.uia.snapshot(opts)?;
            let kind = if snap.is_diff { "DIFF" } else { "SNAPSHOT" };
            Ok(format!(
                "[{} \"{}\" ({}) HWND:{} | {} elements | {}ms]\n{}",
                kind,
                snap.window_title,
                snap.process_name,
                snap.hwnd,
                snap.element_count,
                snap.elapsed_ms,
                snap.tree_text
            ))
        }
        "desktop_act" => {
            let id = args
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required parameter 'id'"))?
                .to_string();
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required parameter 'action'"))?
                .to_string();
            let value = args.get("value").and_then(|v| v.as_str()).map(String::from);
            let return_diff = args
                .get("return_diff")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            engine.overlay.notify_activity(format!("{} {}", action, id));

            let res = engine.uia.act(ActRequest {
                element_id: id,
                action,
                value,
                return_diff,
            })?;

            let mut out = format!("OK [{} | {}ms]: {}", res.method, res.elapsed_ms, res.message);
            if let Some(d) = res.diff {
                out.push_str("\n\nUI Diff:\n");
                out.push_str(&d);
            }
            Ok(out)
        }
        "desktop_hotkey" => {
            let keys = args
                .get("keys")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required parameter 'keys'"))?;
            let hold_ms = args.get("hold_ms").and_then(|v| v.as_u64()).unwrap_or(0);
            engine.overlay.notify_activity(if hold_ms > 0 {
                format!("hold {} ({}ms)", keys, hold_ms)
            } else {
                format!("hotkey {}", keys)
            });
            input::send_hotkey_ex(keys, hold_ms)?;
            Ok(format!("Sent hotkey: {} (hold_ms={})", keys, hold_ms))
        }
        "desktop_type" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required parameter 'text'"))?;
            engine.overlay.notify_activity("typing");
            input::type_unicode(text)?;
            Ok(format!("Typed {} characters", text.chars().count()))
        }
        "desktop_window" => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required parameter 'action'"))?;
            engine.overlay.notify_activity(format!("window {}", action));
            if action == "launch" {
                let target = args
                    .get("target")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("action='launch' requires 'target'"))?;
                let launch_args = args.get("args").and_then(|v| v.as_str());
                return window::launch_app(target, launch_args);
            }
            let hwnd = args
                .get("hwnd")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| anyhow!("Window action '{}' requires 'hwnd'", action))?
                as isize;
            let rect = if action == "move_resize" {
                Some(WindowRect {
                    x: args.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    y: args.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                    width: args.get("width").and_then(|v| v.as_i64()).unwrap_or(1000) as i32,
                    height: args.get("height").and_then(|v| v.as_i64()).unwrap_or(700) as i32,
                })
            } else {
                None
            };
            window::control_window(hwnd, action, rect)
        }
        "desktop_clipboard" => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required parameter 'action'"))?;
            match action {
                "get" => clipboard::get_text(),
                "set" => {
                    let text = args
                        .get("text")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| anyhow!("action='set' requires 'text'"))?;
                    clipboard::set_text(text)?;
                    Ok(format!("Copied {} characters to clipboard", text.chars().count()))
                }
                other => Err(anyhow!("Unknown clipboard action: {}", other)),
            }
        }
        "desktop_wait" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing required parameter 'query'"))?
                .to_string();
            let hwnd = args.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let timeout_ms = args
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(5000);
            engine.overlay.notify_activity(format!("wait '{}'", query));
            let snap = engine.uia.wait_for(WaitRequest {
                hwnd,
                query,
                timeout_ms,
            })?;
            Ok(format!(
                "[MATCHED \"{}\" ({}) HWND:{} | {} elements | {}ms]\n{}",
                snap.window_title,
                snap.process_name,
                snap.hwnd,
                snap.element_count,
                snap.elapsed_ms,
                snap.tree_text
            ))
        }
        "desktop_overlay" => {
            let visible = args
                .get("visible")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let label = args.get("label").and_then(|v| v.as_str()).map(String::from);
            let pinned = args.get("pinned").and_then(|v| v.as_bool());
            engine.overlay.configure(visible, label, pinned);
            Ok(format!(
                "Overlay updated (visible={}, pinned={:?})",
                visible, pinned
            ))
        }
        other => Err(anyhow!("Unknown tool: {}", other)),
    }
}
