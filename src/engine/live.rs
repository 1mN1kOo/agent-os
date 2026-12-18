use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HGDIOBJ, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, IsWindow};

use crate::engine::window;

const MAX_LIVE_EVENTS: usize = 60;
const SAMPLE_COLS: usize = 32;
const SAMPLE_ROWS: usize = 18;
const SAMPLE_COUNT: usize = SAMPLE_COLS * SAMPLE_ROWS;

#[derive(Debug, Clone, Serialize)]
pub struct DirtyRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveEvent {
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    pub kind: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hwnd: Option<isize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_pct: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty_rect: Option<DirtyRect>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveSnapshot {
    pub seq: u64,
    pub active_hwnd: Option<isize>,
    pub active_title: String,
    pub active_process: String,
    pub window_rect: Option<DirtyRect>,
    pub last_change_pct: f32,
    pub last_dirty_rect: Option<DirtyRect>,
    pub last_change_ms_ago: u64,
    pub recent_events: Vec<LiveEvent>,
}

struct LiveInner {
    seq: u64,
    active_hwnd: Option<isize>,
    active_title: String,
    active_process: String,
    window_rect: Option<DirtyRect>,
    last_change_pct: f32,
    last_dirty_rect: Option<DirtyRect>,
    last_change_at: Instant,
    events: VecDeque<LiveEvent>,
}

#[derive(Clone)]
pub struct LiveMonitor {
    inner: Arc<Mutex<LiveInner>>,
    tx: broadcast::Sender<LiveEvent>,
}

impl LiveMonitor {
    pub fn spawn() -> Self {
        let (tx, _rx) = broadcast::channel::<LiveEvent>(128);
        let inner = Arc::new(Mutex::new(LiveInner {
            seq: 0,
            active_hwnd: None,
            active_title: String::new(),
            active_process: String::new(),
            window_rect: None,
            last_change_pct: 0.0,
            last_dirty_rect: None,
            last_change_at: Instant::now(),
            events: VecDeque::with_capacity(MAX_LIVE_EVENTS),
        }));

        let monitor = Self { inner, tx };
        let bg = monitor.clone();

        let _ = thread::Builder::new()
            .name("agent-os-live".into())
            .spawn(move || run_live_loop(bg));

        monitor
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LiveEvent> {
        self.tx.subscribe()
    }

    pub fn current_seq(&self) -> u64 {
        self.inner.lock().unwrap().seq
    }

    pub fn record_event(
        &self,
        kind: impl Into<String>,
        summary: impl Into<String>,
        hwnd: Option<isize>,
        change_pct: Option<f32>,
        dirty_rect: Option<DirtyRect>,
    ) -> LiveEvent {
        let ev = {
            let mut g = self.inner.lock().unwrap();
            g.seq += 1;
            if let Some(pct) = change_pct {
                g.last_change_pct = pct;
                g.last_change_at = Instant::now();
            }
            if dirty_rect.is_some() {
                g.last_dirty_rect = dirty_rect.clone();
            }
            let ev = LiveEvent {
                seq: g.seq,
                timestamp: Utc::now(),
                kind: kind.into(),
                summary: summary.into(),
                hwnd,
                change_pct,
                dirty_rect,
            };
            if g.events.len() >= MAX_LIVE_EVENTS {
                g.events.pop_front();
            }
            g.events.push_back(ev.clone());
            ev
        };
        let _ = self.tx.send(ev.clone());
        ev
    }

    pub fn record_action(&self, summary: impl Into<String>) {
        let hwnd = self.inner.lock().unwrap().active_hwnd;
        self.record_event("action", summary, hwnd, None, None);
    }

    pub fn snapshot(&self, max_events: usize) -> LiveSnapshot {
        let g = self.inner.lock().unwrap();
        let skip = g.events.len().saturating_sub(max_events);
        LiveSnapshot {
            seq: g.seq,
            active_hwnd: g.active_hwnd,
            active_title: g.active_title.clone(),
            active_process: g.active_process.clone(),
            window_rect: g.window_rect.clone(),
            last_change_pct: g.last_change_pct,
            last_dirty_rect: g.last_dirty_rect.clone(),
            last_change_ms_ago: g.last_change_at.elapsed().as_millis() as u64,
            recent_events: g.events.iter().skip(skip).cloned().collect(),
        }
    }

    /// Block until a visual frame change (>= min_pct) or focus change happens after `since_seq`, or until timeout.
    pub fn wait_for_change(&self, since_seq: u64, min_pct: f32, timeout_ms: u64) -> Option<LiveEvent> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.clamp(50, 30_000));
        loop {
            {
                let g = self.inner.lock().unwrap();
                if let Some(ev) = g.events.iter().rev().find(|e| {
                    e.seq > since_seq
                        && (e.kind == "focus"
                            || (e.kind == "frame_change"
                                && e.change_pct.unwrap_or(0.0) >= min_pct))
                }) {
                    return Some(ev.clone());
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(40));
        }
    }
}

fn run_live_loop(mon: LiveMonitor) {
    let mut prev_hwnd: Option<isize> = None;
    let mut prev_title = String::new();
    let mut prev_sample: Option<[u8; SAMPLE_COUNT]> = None;

    loop {
        let fg = unsafe { GetForegroundWindow() };
        let fg_val = if fg.0.is_null() {
            None
        } else {
            Some(fg.0 as isize)
        };

        if let Some(hw_val) = fg_val {
            let win_info = window::get_window_info(fg, fg);
            if let Some(info) = win_info {
                let rect = DirtyRect {
                    x: info.rect.x,
                    y: info.rect.y,
                    width: info.rect.width,
                    height: info.rect.height,
                };
                let focus_changed = prev_hwnd != Some(hw_val) || prev_title != info.title;
                {
                    let mut g = mon.inner.lock().unwrap();
                    g.active_hwnd = Some(hw_val);
                    g.active_title = info.title.clone();
                    g.active_process = info.process_name.clone();
                    g.window_rect = Some(rect.clone());
                }
                if focus_changed {
                    prev_hwnd = Some(hw_val);
                    prev_title = info.title.clone();
                    prev_sample = None;
                    mon.record_event(
                        "focus",
                        format!("[{}] {}", info.process_name, info.title),
                        Some(hw_val),
                        None,
                        Some(rect),
                    );
                }

                // Low-overhead frame change detection on a 32x18 luma grid (no PNG encoding!)
                if let Some((sample, win_rect)) = capture_luma_grid(fg) {
                    if let Some(ref prev) = prev_sample {
                        let (pct, dirty) = diff_luma_grid(prev, &sample, &win_rect);
                        if pct >= 1.5 {
                            mon.record_event(
                                "frame_change",
                                format!("{:.1}% changed in [{}]", pct, info.process_name),
                                Some(hw_val),
                                Some((pct * 10.0).round() / 10.0),
                                dirty,
                            );
                        }
                    }
                    prev_sample = Some(sample);
                }
            }
        }

        thread::sleep(Duration::from_millis(120)); // ~8 Hz live perception, <0.5% CPU
    }
}

/// Captures a coarse 32x18 grayscale brightness grid of the active window in ~1-3ms.
fn capture_luma_grid(hwnd: HWND) -> Option<([u8; SAMPLE_COUNT], RECT)> {
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return None;
        }
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if w < 32 || h < 32 {
            return None;
        }

        let screen_dc = GetDC(HWND(std::ptr::null_mut()));
        let mem_dc = CreateCompatibleDC(screen_dc);
        let hbmp = CreateCompatibleBitmap(screen_dc, SAMPLE_COLS as i32, SAMPLE_ROWS as i32);
        let old = SelectObject(mem_dc, HGDIOBJ(hbmp.0));

        // Stretch-copy down to tiny 32x18 bitmap directly via GDI
        let ok = StretchBlt(
            mem_dc,
            0,
            0,
            SAMPLE_COLS as i32,
            SAMPLE_ROWS as i32,
            screen_dc,
            r.left,
            r.top,
            w,
            h,
            SRCCOPY,
        )
        .as_bool();

        let mut bgra = [0u8; SAMPLE_COUNT * 4];
        if ok {
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: SAMPLE_COLS as i32,
                    biHeight: -(SAMPLE_ROWS as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            GetDIBits(
                mem_dc,
                hbmp,
                0,
                SAMPLE_ROWS as u32,
                Some(bgra.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
        }

        SelectObject(mem_dc, old);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);

        if !ok {
            return None;
        }

        let mut grid = [0u8; SAMPLE_COUNT];
        for (i, px) in bgra.chunks_exact(4).enumerate() {
            // Fast integer luma: (B + 2*G + R) >> 2
            grid[i] = ((px[0] as u16 + (px[1] as u16) * 2 + px[2] as u16) >> 2) as u8;
        }
        Some((grid, r))
    }
}

fn diff_luma_grid(
    prev: &[u8; SAMPLE_COUNT],
    curr: &[u8; SAMPLE_COUNT],
    win_rect: &RECT,
) -> (f32, Option<DirtyRect>) {
    let mut changed = 0usize;
    let mut min_c = SAMPLE_COLS;
    let mut min_r = SAMPLE_ROWS;
    let mut max_c = 0usize;
    let mut max_r = 0usize;

    for row in 0..SAMPLE_ROWS {
        for col in 0..SAMPLE_COLS {
            let idx = row * SAMPLE_COLS + col;
            let diff = prev[idx].abs_diff(curr[idx]);
            if diff >= 14 {
                changed += 1;
                min_c = min_c.min(col);
                min_r = min_r.min(row);
                max_c = max_c.max(col);
                max_r = max_r.max(row);
            }
        }
    }

    let pct = (changed as f32 / SAMPLE_COUNT as f32) * 100.0;
    let dirty = if changed > 0 {
        let win_w = (win_rect.right - win_rect.left).max(1) as f32;
        let win_h = (win_rect.bottom - win_rect.top).max(1) as f32;
        let x0 = win_rect.left + ((min_c as f32 / SAMPLE_COLS as f32) * win_w) as i32;
        let y0 = win_rect.top + ((min_r as f32 / SAMPLE_ROWS as f32) * win_h) as i32;
        let x1 = win_rect.left + (((max_c + 1) as f32 / SAMPLE_COLS as f32) * win_w) as i32;
        let y1 = win_rect.top + (((max_r + 1) as f32 / SAMPLE_ROWS as f32) * win_h) as i32;
        Some(DirtyRect {
            x: x0,
            y: y0,
            width: (x1 - x0).max(1),
            height: (y1 - y0).max(1),
        })
    } else {
        None
    };

    (pct, dirty)
}
