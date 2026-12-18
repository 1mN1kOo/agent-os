use anyhow::Result;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_SWISS,
    FW_SEMIBOLD, HBITMAP, HDC, HGDIOBJ, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetSystemMetrics, PeekMessageW,
    RegisterClassExW, ShowWindow, TranslateMessage, UpdateLayeredWindow, MSG, PM_REMOVE,
    SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const DEFAULT_LABEL: &str = "Agent управляет ПК";
const AUTO_HIDE_SECS: u64 = 8;

struct OverlayState {
    pinned: bool,
    visible_until: Option<Instant>,
    label: String,
    action: Option<String>,
    dirty_text: bool,
    // Virtual agent cursor (independent from user's OS cursor)
    cursor_visible: bool,
    cursor_pos: (f32, f32),
    cursor_target: (f32, f32),
    click_ripple: Option<(f32, f32, Instant)>,
}

#[derive(Clone)]
pub struct ScreenOverlay {
    state: Arc<Mutex<OverlayState>>,
}

impl ScreenOverlay {
    pub fn spawn() -> Self {
        let state = Arc::new(Mutex::new(OverlayState {
            pinned: false,
            visible_until: None,
            label: DEFAULT_LABEL.to_string(),
            action: None,
            dirty_text: true,
            cursor_visible: false,
            cursor_pos: (640.0, 360.0),
            cursor_target: (640.0, 360.0),
            click_ripple: None,
        }));

        let bg_state = Arc::clone(&state);
        let _ = thread::Builder::new()
            .name("agent-os-overlay".into())
            .spawn(move || {
                if let Err(e) = run_overlay_loop(bg_state) {
                    tracing::warn!("Screen overlay thread exited: {}", e);
                }
            });

        Self { state }
    }

    /// Pulse the overlay when the agent performs an action (auto-hides after inactivity unless pinned)
    pub fn notify_activity(&self, action: impl Into<String>) {
        let mut s = self.state.lock().unwrap();
        let new_action = Some(action.into());
        if s.action != new_action {
            s.action = new_action;
            s.dirty_text = true;
        }
        s.visible_until = Some(Instant::now() + Duration::from_secs(AUTO_HIDE_SECS));
    }

    /// Move the independent virtual agent cursor to (x, y) and optionally trigger a click ripple
    pub fn move_cursor(&self, x: i32, y: i32, click: bool) {
        let mut s = self.state.lock().unwrap();
        let tx = x as f32;
        let ty = y as f32;
        if !s.cursor_visible {
            // Start slightly offset so the user sees a smooth glide-in
            s.cursor_pos = ((tx - 80.0).max(20.0), (ty - 60.0).max(20.0));
            s.cursor_visible = true;
        }
        s.cursor_target = (tx, ty);
        if click {
            s.click_ripple = Some((tx, ty, Instant::now()));
        }
        s.visible_until = Some(Instant::now() + Duration::from_secs(AUTO_HIDE_SECS));
    }

    /// Explicitly show/hide/pin the overlay and optionally customize the banner text
    pub fn configure(&self, visible: bool, label: Option<String>, pinned: Option<bool>) {
        let mut s = self.state.lock().unwrap();
        if let Some(lbl) = label {
            if !lbl.trim().is_empty() && s.label != lbl {
                s.label = lbl;
                s.dirty_text = true;
            }
        }
        if let Some(p) = pinned {
            s.pinned = p;
        }
        if visible {
            s.visible_until = Some(Instant::now() + Duration::from_secs(AUTO_HIDE_SECS));
        } else {
            s.pinned = false;
            s.visible_until = None;
            s.cursor_visible = false;
            s.click_ripple = None;
            s.action = None;
            s.dirty_text = true;
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

struct DibSurface {
    hdc: HDC,
    hbmp: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u32,
    width: i32,
    height: i32,
}

impl DibSurface {
    unsafe fn new(width: i32, height: i32) -> Result<Self> {
        let hdc = CreateCompatibleDC(HDC(std::ptr::null_mut()));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)?;
        let old_obj = SelectObject(hdc, HGDIOBJ(hbmp.0));
        Ok(Self {
            hdc,
            hbmp,
            old_obj,
            bits: bits_ptr as *mut u32,
            width,
            height,
        })
    }

    fn pixels_mut(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.width * self.height) as usize) }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.hdc, self.old_obj);
            let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
            let _ = DeleteDC(self.hdc);
        }
    }
}

struct CursorDrawInfo {
    visible: bool,
    x: f32,
    y: f32,
    ripple: Option<(f32, f32, f32)>, // (x, y, progress 0..1)
}

fn run_overlay_loop(state: Arc<Mutex<OverlayState>>) -> Result<()> {
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class_name = to_wide("AgentOsOverlayClass");

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(640);
        let screen_h = GetSystemMetrics(SM_CYSCREEN).max(480);

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;

        let hwnd = CreateWindowExW(
            ex_style,
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            screen_w,
            screen_h,
            HWND(std::ptr::null_mut()),
            None,
            hinstance,
            None,
        )?;

        let mut canvas = DibSurface::new(screen_w, screen_h)?;
        let pill_max_w = 560i32.min(screen_w - 80);
        let pill_h = 42i32;
        let mut text_mask = DibSurface::new(pill_max_w, pill_h)?;

        // Small surface for the "AI" tag next to the virtual cursor
        let mut ai_tag_mask = DibSurface::new(34, 18)?;

        let font_name = to_wide("Segoe UI");
        let hfont = CreateFontW(
            -16,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(font_name.as_ptr()),
        );
        let _old_font = SelectObject(text_mask.hdc, HGDIOBJ(hfont.0));
        SetBkMode(text_mask.hdc, TRANSPARENT);
        SetTextColor(text_mask.hdc, COLORREF(0x00FFFFFF));

        let small_font = CreateFontW(
            -12,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(font_name.as_ptr()),
        );
        let _old_small = SelectObject(ai_tag_mask.hdc, HGDIOBJ(small_font.0));
        SetBkMode(ai_tag_mask.hdc, TRANSPARENT);
        SetTextColor(ai_tag_mask.hdc, COLORREF(0x00FFFFFF));
        render_simple_mask(&mut ai_tag_mask, "AI");

        let mut is_shown = false;
        let mut fade: f32 = 0.0;
        let start_time = Instant::now();
        let mut cached_pill_w = 340i32;
        let mut prev_dirty_rect: Option<(usize, usize, usize, usize)> = None;

        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let now = Instant::now();
            let (want_visible, full_text, needs_text_redraw, cursor_info) = {
                let mut s = state.lock().unwrap();
                let active = s.pinned || s.visible_until.map(|t| now < t).unwrap_or(false);
                let dirty = s.dirty_text;
                if dirty {
                    s.dirty_text = false;
                }
                let text = match &s.action {
                    Some(act) if !act.is_empty() => format!("{}  •  {}", s.label, act),
                    _ => s.label.clone(),
                };

                // Smooth ease-out interpolation of virtual agent cursor
                s.cursor_pos.0 += (s.cursor_target.0 - s.cursor_pos.0) * 0.34;
                s.cursor_pos.1 += (s.cursor_target.1 - s.cursor_pos.1) * 0.34;

                let ripple = if let Some((rx, ry, rt)) = s.click_ripple {
                    let elapsed = now.duration_since(rt).as_secs_f32();
                    if elapsed < 0.45 {
                        Some((rx, ry, elapsed / 0.45))
                    } else {
                        s.click_ripple = None;
                        None
                    }
                } else {
                    None
                };

                let cinfo = CursorDrawInfo {
                    visible: s.cursor_visible,
                    x: s.cursor_pos.0,
                    y: s.cursor_pos.1,
                    ripple,
                };
                (active, text, dirty, cinfo)
            };

            if want_visible {
                fade = (fade + 0.14).min(1.0);
            } else {
                fade = (fade - 0.08).max(0.0);
            }

            if fade <= 0.001 {
                if is_shown {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    is_shown = false;
                }
                thread::sleep(Duration::from_millis(80));
                continue;
            }

            if needs_text_redraw || !is_shown {
                let chars = full_text.chars().count() as i32;
                cached_pill_w = (chars * 9 + 74).clamp(240, pill_max_w);
                render_text_mask(&mut text_mask, &full_text, cached_pill_w, pill_h);
            }

            let t = start_time.elapsed().as_secs_f32();
            prev_dirty_rect = render_frame(
                &mut canvas,
                &text_mask,
                &ai_tag_mask,
                cached_pill_w,
                pill_h,
                t,
                fade,
                &cursor_info,
                prev_dirty_rect,
            );

            if !is_shown {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                is_shown = true;
            }

            let pt_src = POINT { x: 0, y: 0 };
            let pt_dst = POINT { x: 0, y: 0 };
            let size = SIZE {
                cx: screen_w,
                cy: screen_h,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            let _ = UpdateLayeredWindow(
                hwnd,
                HDC(std::ptr::null_mut()),
                Some(&pt_dst),
                Some(&size),
                canvas.hdc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );

            thread::sleep(Duration::from_millis(33));
        }
    }
}

fn render_text_mask(mask: &mut DibSurface, text: &str, pill_w: i32, pill_h: i32) {
    mask.pixels_mut().fill(0);
    let mut wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
    let mut rect = RECT {
        left: 34,
        top: 0,
        right: pill_w - 14,
        bottom: pill_h,
    };
    unsafe {
        DrawTextW(
            mask.hdc,
            &mut wide,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }
}

fn render_simple_mask(mask: &mut DibSurface, text: &str) {
    mask.pixels_mut().fill(0);
    let mut wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: mask.width,
        bottom: mask.height,
    };
    unsafe {
        DrawTextW(
            mask.hdc,
            &mut wide,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }
}

#[inline]
fn premul_bgra(r: f32, g: f32, b: f32, a: f32) -> u32 {
    let a_clamped = a.clamp(0.0, 1.0);
    let aa = (a_clamped * 255.0) as u32;
    let rr = (r.clamp(0.0, 255.0) * a_clamped) as u32;
    let gg = (g.clamp(0.0, 255.0) * a_clamped) as u32;
    let bb = (b.clamp(0.0, 255.0) * a_clamped) as u32;
    (aa << 24) | (rr << 16) | (gg << 8) | bb
}

#[inline]
fn blend_over(dst: u32, r: f32, g: f32, b: f32, a: f32) -> u32 {
    let a = a.clamp(0.0, 1.0);
    let inv_a = 1.0 - a;

    let da = ((dst >> 24) & 0xFF) as f32 / 255.0;
    let dr = ((dst >> 16) & 0xFF) as f32;
    let dg = ((dst >> 8) & 0xFF) as f32;
    let db = (dst & 0xFF) as f32;

    let out_a = (a + da * inv_a).clamp(0.0, 1.0);
    let out_r = (r * a + dr * inv_a).clamp(0.0, 255.0);
    let out_g = (g * a + dg * inv_a).clamp(0.0, 255.0);
    let out_b = (b * a + db * inv_a).clamp(0.0, 255.0);

    ((out_a * 255.0) as u32) << 24
        | (out_r as u32) << 16
        | (out_g as u32) << 8
        | (out_b as u32)
}

fn neon_color(phase: f32) -> (f32, f32, f32) {
    let mix = 0.5 + 0.5 * phase.sin();
    let r = 124.0 * mix;
    let g = 229.0 * (1.0 - mix) + 77.0 * mix;
    let b = 255.0;
    (r, g, b)
}

#[allow(clippy::too_many_arguments)]
fn render_frame(
    canvas: &mut DibSurface,
    text_mask: &DibSurface,
    ai_tag_mask: &DibSurface,
    pill_w: i32,
    pill_h: i32,
    t: f32,
    fade: f32,
    cursor: &CursorDrawInfo,
    prev_cursor_rect: Option<(usize, usize, usize, usize)>,
) -> Option<(usize, usize, usize, usize)> {
    let w = canvas.width as usize;
    let h = canvas.height as usize;
    let px = canvas.pixels_mut();

    // Clear previous virtual cursor + ripple bounding box
    if let Some((x0, y0, x1, y1)) = prev_cursor_rect {
        for y in y0..y1.min(h) {
            let row = y * w;
            px[row + x0.min(w)..row + x1.min(w)].fill(0);
        }
    }

    let side_glow: usize = 46;
    let tb_glow: usize = 26;
    let pulse = 0.78 + 0.22 * (t * 2.6).sin();

    // Clear edge glow & pill regions
    let top_clear = tb_glow.max((18 + pill_h + 12) as usize).min(h);
    px[..top_clear * w].fill(0);
    let bot_start = h.saturating_sub(tb_glow);
    px[bot_start * w..].fill(0);
    for y in top_clear..bot_start {
        let row = y * w;
        px[row..row + side_glow.min(w)].fill(0);
        let rstart = w.saturating_sub(side_glow);
        px[row + rstart..row + w].fill(0);
    }

    // 1. Left & Right glowing borders
    for y in 0..h {
        let row = y * w;
        let yn = y as f32 / h as f32;
        let (rl, gl, bl) = neon_color(yn * 3.5 - t * 1.8);
        let (rr, gr, br) = neon_color(yn * 3.5 + t * 1.8 + 1.4);

        for x in 0..side_glow.min(w) {
            let d = x as f32 / side_glow as f32;
            let falloff = (1.0 - d).powf(2.4);
            let edge_boost = if x < 3 { 0.35 } else { 0.0 };
            let alpha = ((falloff * 0.58 + edge_boost) * pulse * fade).min(0.92);
            px[row + x] = premul_bgra(rl, gl, bl, alpha);
        }

        for dx in 0..side_glow.min(w) {
            let x = w - 1 - dx;
            let d = dx as f32 / side_glow as f32;
            let falloff = (1.0 - d).powf(2.4);
            let edge_boost = if dx < 3 { 0.35 } else { 0.0 };
            let alpha = ((falloff * 0.58 + edge_boost) * pulse * fade).min(0.92);
            px[row + x] = premul_bgra(rr, gr, br, alpha);
        }
    }

    // 2. Top & Bottom subtle glowing borders
    for y in 0..tb_glow.min(h) {
        let d = y as f32 / tb_glow as f32;
        let falloff = (1.0 - d).powf(2.5);
        let edge_boost = if y < 2 { 0.30 } else { 0.0 };
        let alpha_base = (falloff * 0.42 + edge_boost) * pulse * fade;
        let row_top = y * w;
        let row_bot = (h - 1 - y) * w;

        for x in 0..w {
            let xn = x as f32 / w as f32;
            let (rt, gt, bt) = neon_color(xn * 4.0 + t * 1.6);
            px[row_top + x] = blend_over(px[row_top + x], rt, gt, bt, alpha_base);
            px[row_bot + x] = blend_over(px[row_bot + x], rt, gt, bt, alpha_base);
        }
    }

    // 3. Top-Center Pill Banner
    let pw = pill_w as usize;
    let ph = pill_h as usize;
    let pill_x = (w.saturating_sub(pw)) / 2;
    let pill_y = 14usize;
    let radius = (ph as f32) * 0.5;
    let (br_r, br_g, br_b) = neon_color(t * 2.0);

    let mask_pixels = unsafe {
        std::slice::from_raw_parts(
            text_mask.bits,
            (text_mask.width * text_mask.height) as usize,
        )
    };
    let mask_stride = text_mask.width as usize;

    let dot_cx = 20.0f32;
    let dot_cy = ph as f32 * 0.5;
    let dot_pulse = 0.65 + 0.35 * (t * 5.0).sin();

    for py in 0..ph {
        let sy = pill_y + py;
        if sy >= h {
            break;
        }
        let row = sy * w;
        let dy = py as f32 + 0.5 - radius;

        for px_i in 0..pw {
            let sx = pill_x + px_i;
            if sx >= w {
                break;
            }
            let fx = px_i as f32 + 0.5;
            let dx = if fx < radius {
                radius - fx
            } else if fx > pw as f32 - radius {
                fx - (pw as f32 - radius)
            } else {
                0.0
            };
            let dist = (dx * dx + dy * dy).sqrt() - radius;
            if dist > 1.5 {
                continue;
            }

            let cov = (1.0 - dist).clamp(0.0, 1.0);
            let mut pixel = blend_over(px[row + sx], 11.0, 15.0, 26.0, 0.88 * cov * fade);

            if dist > -1.8 {
                let border_a = (1.0 - (dist + 0.6).abs() / 1.4).clamp(0.0, 1.0);
                pixel = blend_over(pixel, br_r, br_g, br_b, border_a * 0.92 * fade);
            }

            let ddx = fx - dot_cx;
            let ddy = (py as f32 + 0.5) - dot_cy;
            let ddist = (ddx * ddx + ddy * ddy).sqrt();
            if ddist < 9.5 {
                if ddist < 4.5 {
                    let dc = (4.5 - ddist).clamp(0.0, 1.0);
                    pixel = blend_over(pixel, 0.0, 235.0, 255.0, dc * fade);
                } else {
                    let halo = ((9.5 - ddist) / 5.0).powf(2.0) * 0.55 * dot_pulse;
                    pixel = blend_over(pixel, 0.0, 229.0, 255.0, halo * fade);
                }
            }

            let m = mask_pixels[py * mask_stride + px_i];
            let text_lum = ((m >> 16) & 0xFF) as f32 / 255.0;
            if text_lum > 0.01 {
                pixel = blend_over(pixel, 240.0, 248.0, 255.0, text_lum * fade);
            }

            px[row + sx] = pixel;
        }
    }

    // 4. Virtual Agent Cursor + Click Ripple (independent of user's mouse!)
    let mut dirty: Option<(usize, usize, usize, usize)> = None;

    if let Some((rx, ry, prog)) = cursor.ripple {
        let max_r = 34.0f32;
        let cur_r = 6.0 + prog * max_r;
        let ring_alpha = (1.0 - prog).powf(1.4) * 0.85 * fade;
        let bx0 = (rx - max_r - 4.0).max(0.0) as usize;
        let by0 = (ry - max_r - 4.0).max(0.0) as usize;
        let bx1 = ((rx + max_r + 4.0) as usize).min(w);
        let by1 = ((ry + max_r + 4.0) as usize).min(h);

        for sy in by0..by1 {
            let row = sy * w;
            let dy = sy as f32 - ry;
            for sx in bx0..bx1 {
                let dx = sx as f32 - rx;
                let dist = (dx * dx + dy * dy).sqrt();
                let ring = (1.0 - (dist - cur_r).abs() / 3.2).clamp(0.0, 1.0);
                if ring > 0.01 {
                    px[row + sx] = blend_over(px[row + sx], 0.0, 235.0, 255.0, ring * ring_alpha);
                }
            }
        }
        dirty = Some((bx0, by0, bx1, by1));
    }

    if cursor.visible {
        let cx = cursor.x;
        let cy = cursor.y;
        let bx0 = (cx - 4.0).max(0.0) as usize;
        let by0 = (cy - 4.0).max(0.0) as usize;
        let bx1 = ((cx + 54.0) as usize).min(w);
        let by1 = ((cy + 40.0) as usize).min(h);

        // Draw crisp neon pointer arrow (tip at cx, cy)
        // Polygon: (0,0) -> (0,22) -> (6,16) -> (14,16)
        for sy in by0..by1 {
            let row = sy * w;
            let ly = sy as f32 - cy;
            for sx in bx0..bx1 {
                let lx = sx as f32 - cx;
                if lx >= -1.5 && lx <= 18.0 && ly >= -1.5 && ly <= 25.0 {
                    let inside = point_in_cursor(lx, ly);
                    let border = !inside && (
                        point_in_cursor(lx - 1.2, ly)
                            || point_in_cursor(lx + 1.2, ly)
                            || point_in_cursor(lx, ly - 1.2)
                            || point_in_cursor(lx, ly + 1.2)
                    );
                    if inside {
                        px[row + sx] = blend_over(px[row + sx], 0.0, 229.0, 255.0, 0.96 * fade);
                    } else if border {
                        px[row + sx] = blend_over(px[row + sx], 10.0, 14.0, 26.0, 0.95 * fade);
                    }
                }
            }
        }

        // Draw small "AI" badge next to cursor
        let tag_x = (cx + 15.0) as usize;
        let tag_y = (cy + 16.0) as usize;
        let tw = ai_tag_mask.width as usize;
        let th = ai_tag_mask.height as usize;
        let tag_px = unsafe { std::slice::from_raw_parts(ai_tag_mask.bits, tw * th) };

        for ty in 0..th {
            let sy = tag_y + ty;
            if sy >= h {
                break;
            }
            let row = sy * w;
            for tx in 0..tw {
                let sx = tag_x + tx;
                if sx >= w {
                    break;
                }
                let on_edge = tx == 0 || ty == 0 || tx + 1 == tw || ty + 1 == th;
                let mut p = if on_edge {
                    blend_over(px[row + sx], 0.0, 229.0, 255.0, 0.90 * fade)
                } else {
                    blend_over(px[row + sx], 12.0, 18.0, 34.0, 0.90 * fade)
                };
                let lum = ((tag_px[ty * tw + tx] >> 16) & 0xFF) as f32 / 255.0;
                if lum > 0.01 {
                    p = blend_over(p, 235.0, 250.0, 255.0, lum * fade);
                }
                px[row + sx] = p;
            }
        }

        dirty = Some(match dirty {
            Some((dx0, dy0, dx1, dy1)) => (dx0.min(bx0), dy0.min(by0), dx1.max(bx1), dy1.max(by1)),
            None => (bx0, by0, bx1, by1),
        });
    }

    dirty
}

#[inline]
fn point_in_cursor(x: f32, y: f32) -> bool {
    if x < 0.0 || y < 0.0 || y > 22.0 {
        return false;
    }
    // Main arrow body: x <= y * 0.72 and below diagonal notch
    if y <= 15.0 {
        x <= y * 0.85
    } else {
        // Tail cutout from (6, 15) down to (0, 22)
        let max_x = (22.0 - y) * 0.86;
        x <= max_x
    }
}
