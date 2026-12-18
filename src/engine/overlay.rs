use anyhow::Result;
use std::collections::VecDeque;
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

const DEFAULT_LABEL: &str = "Agent is controlling PC";
const AUTO_HIDE_SECS: u64 = 8;
const TRAIL_LEN: usize = 8;

struct OverlayState {
    pinned: bool,
    visible_until: Option<Instant>,
    label: String,
    action: Option<String>,
    dirty_text: bool,
    cursor_visible: bool,
    cursor_pos: (f32, f32),
    cursor_target: (f32, f32),
    cursor_trail: VecDeque<(f32, f32)>,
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
            cursor_trail: VecDeque::with_capacity(TRAIL_LEN + 1),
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

    pub fn notify_activity(&self, action: impl Into<String>) {
        let mut s = self.state.lock().unwrap();
        let new_action = Some(action.into());
        if s.action != new_action {
            s.action = new_action;
            s.dirty_text = true;
        }
        s.visible_until = Some(Instant::now() + Duration::from_secs(AUTO_HIDE_SECS));
    }

    pub fn move_cursor(&self, x: i32, y: i32, click: bool) {
        let mut s = self.state.lock().unwrap();
        let tx = x as f32;
        let ty = y as f32;
        if !s.cursor_visible {
            s.cursor_pos = ((tx - 90.0).max(20.0), (ty - 70.0).max(20.0));
            s.cursor_trail.clear();
            s.cursor_visible = true;
        }
        s.cursor_target = (tx, ty);
        if click {
            s.click_ripple = Some((tx, ty, Instant::now()));
        }
        s.visible_until = Some(Instant::now() + Duration::from_secs(AUTO_HIDE_SECS));
    }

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
            s.cursor_trail.clear();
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
    trail: Vec<(f32, f32)>,
    ripple: Option<(f32, f32, f32)>,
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
        let pill_max_w = 580i32.min(screen_w - 80);
        let pill_h = 44i32;
        let mut text_mask = DibSurface::new(pill_max_w, pill_h)?;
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

                let prev_pos = s.cursor_pos;
                s.cursor_pos.0 += (s.cursor_target.0 - s.cursor_pos.0) * 0.34;
                s.cursor_pos.1 += (s.cursor_target.1 - s.cursor_pos.1) * 0.34;

                if s.cursor_visible {
                    let moved = (s.cursor_pos.0 - prev_pos.0).hypot(s.cursor_pos.1 - prev_pos.1);
                    if moved > 1.2 {
                        s.cursor_trail.push_back(prev_pos);
                        while s.cursor_trail.len() > TRAIL_LEN {
                            s.cursor_trail.pop_front();
                        }
                    } else if !s.cursor_trail.is_empty() {
                        s.cursor_trail.pop_front();
                    }
                }

                let ripple = if let Some((rx, ry, rt)) = s.click_ripple {
                    let elapsed = now.duration_since(rt).as_secs_f32();
                    if elapsed < 0.52 {
                        Some((rx, ry, elapsed / 0.52))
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
                    trail: s.cursor_trail.iter().copied().collect(),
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
                cached_pill_w = (chars * 9 + 76).clamp(240, pill_max_w);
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
        left: 36,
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

/// Rich purple/violet/magenta neon palette:
/// Deep Electric Violet (#8B5CF6) <-> Vivid Orchid Magenta (#E040FB) <-> Royal Indigo (#6C47FF)
fn purple_neon(phase: f32) -> (f32, f32, f32) {
    let s1 = 0.5 + 0.5 * phase.sin();
    let s2 = 0.5 + 0.5 * (phase * 0.7 + 2.1).cos();
    let r = 118.0 + 106.0 * s1; // 118 .. 224
    let g = 52.0 + 48.0 * s2;   // 52  .. 100
    let b = 245.0 + 10.0 * s1;  // 245 .. 255
    (r, g, b)
}

fn expand_rect(
    acc: Option<(usize, usize, usize, usize)>,
    r: (usize, usize, usize, usize),
) -> Option<(usize, usize, usize, usize)> {
    Some(match acc {
        Some((x0, y0, x1, y1)) => (x0.min(r.0), y0.min(r.1), x1.max(r.2), y1.max(r.3)),
        None => r,
    })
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

    if let Some((x0, y0, x1, y1)) = prev_cursor_rect {
        for y in y0..y1.min(h) {
            let row = y * w;
            px[row + x0.min(w)..row + x1.min(w)].fill(0);
        }
    }

    // Wider, airier purple neon bloom on the sides + soft aura on top/bottom
    let side_glow: usize = 64;
    let tb_glow: usize = 34;
    let pulse = 0.80 + 0.20 * (t * 2.4).sin();

    let top_clear = tb_glow.max((14 + pill_h + 24) as usize).min(h);
    px[..top_clear * w].fill(0);
    let bot_start = h.saturating_sub(tb_glow);
    px[bot_start * w..].fill(0);
    for y in top_clear..bot_start {
        let row = y * w;
        px[row..row + side_glow.min(w)].fill(0);
        let rstart = w.saturating_sub(side_glow);
        px[row + rstart..row + w].fill(0);
    }

    // 1. Left & Right two-layer purple neon glow (crisp bright rim + smooth wide bloom)
    for y in 0..h {
        let row = y * w;
        let yn = y as f32 / h as f32;
        let wave_l = 0.85 + 0.15 * (yn * 6.0 - t * 2.6).sin();
        let wave_r = 0.85 + 0.15 * (yn * 6.0 + t * 2.6).sin();
        let (rl, gl, bl) = purple_neon(yn * 3.8 - t * 1.9);
        let (rr, gr, br) = purple_neon(yn * 3.8 + t * 1.9 + 1.6);

        for x in 0..side_glow.min(w) {
            let d = x as f32 / side_glow as f32;
            let bloom = (1.0 - d).powf(2.6) * 0.62;
            let core = if x < 4 { (1.0 - x as f32 / 4.0) * 0.42 } else { 0.0 };
            let alpha = ((bloom + core) * wave_l * pulse * fade).min(0.95);
            // Slight lavender-white highlight on the very first 2 pixels
            let boost = if x < 2 { 55.0 } else { 0.0 };
            px[row + x] = premul_bgra(rl + boost, gl + boost, bl, alpha);
        }

        for dx in 0..side_glow.min(w) {
            let x = w - 1 - dx;
            let d = dx as f32 / side_glow as f32;
            let bloom = (1.0 - d).powf(2.6) * 0.62;
            let core = if dx < 4 { (1.0 - dx as f32 / 4.0) * 0.42 } else { 0.0 };
            let alpha = ((bloom + core) * wave_r * pulse * fade).min(0.95);
            let boost = if dx < 2 { 55.0 } else { 0.0 };
            px[row + x] = premul_bgra(rr + boost, gr + boost, br, alpha);
        }
    }

    // 2. Top & Bottom soft violet glow
    for y in 0..tb_glow.min(h) {
        let d = y as f32 / tb_glow as f32;
        let bloom = (1.0 - d).powf(2.6) * 0.44;
        let core = if y < 3 { (1.0 - y as f32 / 3.0) * 0.34 } else { 0.0 };
        let alpha_base = (bloom + core) * pulse * fade;
        let row_top = y * w;
        let row_bot = (h - 1 - y) * w;

        for x in 0..w {
            let xn = x as f32 / w as f32;
            let (rt, gt, bt) = purple_neon(xn * 4.2 + t * 1.7);
            px[row_top + x] = blend_over(px[row_top + x], rt, gt, bt, alpha_base);
            px[row_bot + x] = blend_over(px[row_bot + x], rt, gt, bt, alpha_base);
        }
    }

    // 3. Top-Center Glassmorphic Pill Banner with soft purple outer glow
    let pw = pill_w as usize;
    let ph = pill_h as usize;
    let pill_x = (w.saturating_sub(pw)) / 2;
    let pill_y = 16usize;
    let radius = (ph as f32) * 0.5;
    let halo_pad = 12usize;

    let mask_pixels = unsafe {
        std::slice::from_raw_parts(
            text_mask.bits,
            (text_mask.width * text_mask.height) as usize,
        )
    };
    let mask_stride = text_mask.width as usize;

    let dot_cx = 21.0f32;
    let dot_cy = ph as f32 * 0.5;
    let dot_pulse = 0.60 + 0.40 * (t * 4.5).sin();

    let y_start = pill_y.saturating_sub(halo_pad);
    let y_end = (pill_y + ph + halo_pad).min(h);
    let x_start = pill_x.saturating_sub(halo_pad);
    let x_end = (pill_x + pw + halo_pad).min(w);

    for sy in y_start..y_end {
        let row = sy * w;
        let py_f = sy as f32 - pill_y as f32 + 0.5;
        let dy = py_f - radius;

        for sx in x_start..x_end {
            let px_f = sx as f32 - pill_x as f32 + 0.5;
            let dx = if px_f < radius {
                radius - px_f
            } else if px_f > pw as f32 - radius {
                px_f - (pw as f32 - radius)
            } else {
                0.0
            };
            let dist = (dx * dx + dy * dy).sqrt() - radius;

            if dist > halo_pad as f32 {
                continue;
            }

            let xn = (sx - x_start) as f32 / (x_end - x_start).max(1) as f32;
            let (br_r, br_g, br_b) = purple_neon(xn * 2.8 + t * 2.2);

            let mut pixel = px[row + sx];

            // Outer purple drop-glow around pill
            if dist > 0.0 {
                let g_a = (1.0 - dist / halo_pad as f32).powf(2.4) * 0.36 * pulse * fade;
                pixel = blend_over(pixel, br_r, br_g, br_b, g_a);
                px[row + sx] = pixel;
                continue;
            }

            // Deep dark-violet translucent glass fill
            let cov = (1.0 - dist.max(0.0)).clamp(0.0, 1.0);
            pixel = blend_over(pixel, 15.0, 10.0, 28.0, 0.89 * cov * fade);

            // Subtle inner top highlight
            if py_f < ph as f32 * 0.45 && dist < -1.5 {
                let sheen = (1.0 - py_f / (ph as f32 * 0.45)) * 0.08 * fade;
                pixel = blend_over(pixel, 210.0, 175.0, 255.0, sheen);
            }

            // Crisp neon violet border
            if dist > -2.0 {
                let border_a = (1.0 - (dist + 0.8).abs() / 1.4).clamp(0.0, 1.0);
                pixel = blend_over(pixel, br_r + 25.0, br_g + 25.0, br_b, border_a * 0.95 * fade);
            }

            // Pulsing violet-magenta live dot
            let ddx = px_f - dot_cx;
            let ddy = py_f - dot_cy;
            let ddist = (ddx * ddx + ddy * ddy).sqrt();
            if ddist < 11.0 {
                if ddist < 4.5 {
                    let dc = (4.5 - ddist).clamp(0.0, 1.0);
                    pixel = blend_over(pixel, 224.0, 110.0, 255.0, dc * fade);
                } else {
                    let halo = ((11.0 - ddist) / 6.5).powf(2.0) * 0.62 * dot_pulse;
                    pixel = blend_over(pixel, 192.0, 80.0, 255.0, halo * fade);
                }
            }

            // Anti-aliased text
            let pi = (sx as isize - pill_x as isize) as usize;
            let pj = (sy as isize - pill_y as isize) as usize;
            if pi < pw && pj < ph {
                let m = mask_pixels[pj * mask_stride + pi];
                let text_lum = ((m >> 16) & 0xFF) as f32 / 255.0;
                if text_lum > 0.01 {
                    pixel = blend_over(pixel, 246.0, 242.0, 255.0, text_lum * fade);
                }
            }

            px[row + sx] = pixel;
        }
    }

    // 4. Virtual Agent Cursor: motion trail + double click ripple + glowing violet arrow
    let mut dirty: Option<(usize, usize, usize, usize)> = None;

    // Motion trail dots
    let trail_len = cursor.trail.len();
    for (idx, &(tx, ty)) in cursor.trail.iter().enumerate() {
        let frac = (idx + 1) as f32 / (trail_len + 1) as f32;
        let r = 2.5 + frac * 4.5;
        let a_base = frac.powf(1.6) * 0.45 * fade;
        let bx0 = (tx - r - 2.0).max(0.0) as usize;
        let by0 = (ty - r - 2.0).max(0.0) as usize;
        let bx1 = ((tx + r + 2.0) as usize).min(w);
        let by1 = ((ty + r + 2.0) as usize).min(h);
        for sy in by0..by1 {
            let row = sy * w;
            let dy = sy as f32 - ty;
            for sx in bx0..bx1 {
                let dx = sx as f32 - tx;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist < r {
                    let fall = (1.0 - dist / r).powf(1.5);
                    px[row + sx] = blend_over(px[row + sx], 196.0, 96.0, 255.0, fall * a_base);
                }
            }
        }
        dirty = expand_rect(dirty, (bx0, by0, bx1, by1));
    }

    // Double concentric click ripple
    if let Some((rx, ry, prog)) = cursor.ripple {
        let max_r = 42.0f32;
        let cur_r1 = 6.0 + prog * max_r;
        let cur_r2 = 2.0 + (prog * 0.72) * max_r;
        let ring_alpha = (1.0 - prog).powf(1.3) * 0.90 * fade;
        let bx0 = (rx - max_r - 5.0).max(0.0) as usize;
        let by0 = (ry - max_r - 5.0).max(0.0) as usize;
        let bx1 = ((rx + max_r + 5.0) as usize).min(w);
        let by1 = ((ry + max_r + 5.0) as usize).min(h);

        for sy in by0..by1 {
            let row = sy * w;
            let dy = sy as f32 - ry;
            for sx in bx0..bx1 {
                let dx = sx as f32 - rx;
                let dist = (dx * dx + dy * dy).sqrt();
                let ring1 = (1.0 - (dist - cur_r1).abs() / 3.2).clamp(0.0, 1.0);
                let ring2 = (1.0 - (dist - cur_r2).abs() / 2.2).clamp(0.0, 1.0) * 0.6;
                let combined = (ring1 + ring2).min(1.0);
                if combined > 0.01 {
                    px[row + sx] =
                        blend_over(px[row + sx], 216.0, 102.0, 255.0, combined * ring_alpha);
                }
            }
        }
        dirty = expand_rect(dirty, (bx0, by0, bx1, by1));
    }

    if cursor.visible {
        let cx = cursor.x;
        let cy = cursor.y;
        let bx0 = (cx - 12.0).max(0.0) as usize;
        let by0 = (cy - 12.0).max(0.0) as usize;
        let bx1 = ((cx + 58.0) as usize).min(w);
        let by1 = ((cy + 44.0) as usize).min(h);

        let (cr, cg, cb) = purple_neon(t * 2.5);

        // Soft purple aura behind cursor tip + crisp neon pointer arrow
        for sy in by0..by1 {
            let row = sy * w;
            let ly = sy as f32 - cy;
            for sx in bx0..bx1 {
                let lx = sx as f32 - cx;
                let d_tip = (lx - 5.0).hypot(ly - 8.0);
                if d_tip < 18.0 {
                    let aura = (1.0 - d_tip / 18.0).powf(2.2) * 0.34 * fade;
                    px[row + sx] = blend_over(px[row + sx], cr, cg, cb, aura);
                }
                if lx >= -1.5 && lx <= 18.0 && ly >= -1.5 && ly <= 25.0 {
                    let inside = point_in_cursor(lx, ly);
                    let border = !inside
                        && (point_in_cursor(lx - 1.3, ly)
                            || point_in_cursor(lx + 1.3, ly)
                            || point_in_cursor(lx, ly - 1.3)
                            || point_in_cursor(lx, ly + 1.3));
                    if inside {
                        px[row + sx] =
                            blend_over(px[row + sx], cr + 30.0, cg + 35.0, 255.0, 0.97 * fade);
                    } else if border {
                        px[row + sx] = blend_over(px[row + sx], 18.0, 10.0, 32.0, 0.96 * fade);
                    }
                }
            }
        }

        // Purple-bordered "AI" badge next to cursor
        let tag_x = (cx + 16.0) as usize;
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
                    blend_over(px[row + sx], cr + 25.0, cg + 25.0, 255.0, 0.94 * fade)
                } else {
                    blend_over(px[row + sx], 18.0, 11.0, 34.0, 0.92 * fade)
                };
                let lum = ((tag_px[ty * tw + tx] >> 16) & 0xFF) as f32 / 255.0;
                if lum > 0.01 {
                    p = blend_over(p, 246.0, 240.0, 255.0, lum * fade);
                }
                px[row + sx] = p;
            }
        }

        dirty = expand_rect(dirty, (bx0, by0, bx1, by1));
    }

    dirty
}

#[inline]
fn point_in_cursor(x: f32, y: f32) -> bool {
    if x < 0.0 || y < 0.0 || y > 22.0 {
        return false;
    }
    if y <= 15.0 {
        x <= y * 0.85
    } else {
        let max_x = (22.0 - y) * 0.86;
        x <= max_x
    }
}
