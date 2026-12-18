use anyhow::{anyhow, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use std::time::Instant;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
    SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, GetWindowRect, IsWindow, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::engine::uia::ElementBox;

pub struct ScreenshotResult {
    pub width: u32,
    pub height: u32,
    pub png_base64: String,
    pub saved_path: Option<String>,
    pub elapsed_ms: u128,
}

pub fn capture_screen(
    hwnd: Option<isize>,
    max_width: u32,
    save_path: Option<&str>,
) -> Result<ScreenshotResult> {
    capture_annotated_screen(hwnd, max_width, &[], save_path)
}

/// Capture screen or window PNG and optionally draw Set-of-Mark purple bounding boxes & numeric tags (1, 2, 3...)
pub fn capture_annotated_screen(
    hwnd: Option<isize>,
    max_width: u32,
    boxes: &[ElementBox],
    save_path: Option<&str>,
) -> Result<ScreenshotResult> {
    let start = Instant::now();

    let (origin_x, origin_y, src_w, src_h) = unsafe {
        if let Some(h) = hwnd {
            let hw = HWND(h as *mut _);
            if !IsWindow(hw).as_bool() {
                return Err(anyhow!("Window HWND {} does not exist", h));
            }
            let mut r = RECT::default();
            GetWindowRect(hw, &mut r).map_err(|e| anyhow!("GetWindowRect failed: {}", e))?;
            let w = (r.right - r.left).max(1);
            let h = (r.bottom - r.top).max(1);
            (r.left, r.top, w, h)
        } else {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            (x, y, w, h)
        }
    };

    let mut bgra = vec![0u8; (src_w * src_h * 4) as usize];

    unsafe {
        let screen_dc = GetDC(HWND(std::ptr::null_mut()));
        let mem_dc = CreateCompatibleDC(screen_dc);
        let hbmp = CreateCompatibleBitmap(screen_dc, src_w, src_h);
        let old = SelectObject(mem_dc, HGDIOBJ(hbmp.0));

        let blt_res = BitBlt(mem_dc, 0, 0, src_w, src_h, screen_dc, origin_x, origin_y, SRCCOPY);

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: src_w,
                biHeight: -src_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        if blt_res.is_ok() {
            GetDIBits(
                mem_dc,
                hbmp,
                0,
                src_h as u32,
                Some(bgra.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
        }

        SelectObject(mem_dc, old);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);

        blt_res.map_err(|e| anyhow!("BitBlt failed: {}", e))?;
    }

    let sw = src_w as u32;
    let sh = src_h as u32;
    let scale = if max_width > 0 && sw > max_width {
        max_width as f32 / sw as f32
    } else {
        1.0
    };
    let out_w = ((sw as f32 * scale) as u32).max(1);
    let out_h = ((sh as f32 * scale) as u32).max(1);

    let mut rgb = Vec::with_capacity((out_w * out_h * 3) as usize);
    if scale < 0.999 {
        for dy in 0..out_h {
            let sy = ((dy as f32 / scale) as u32).min(sh - 1);
            for dx in 0..out_w {
                let sx = ((dx as f32 / scale) as u32).min(sw - 1);
                let idx = ((sy * sw + sx) * 4) as usize;
                rgb.push(bgra[idx + 2]);
                rgb.push(bgra[idx + 1]);
                rgb.push(bgra[idx]);
            }
        }
    } else {
        for chunk in bgra.chunks_exact(4) {
            rgb.push(chunk[2]);
            rgb.push(chunk[1]);
            rgb.push(chunk[0]);
        }
    }

    // Draw Set-of-Mark annotations (purple boxes + numbered badges matching @e1, @e2...)
    for b in boxes {
        let x0 = (((b.left - origin_x) as f32) * scale) as i32;
        let y0 = (((b.top - origin_y) as f32) * scale) as i32;
        let x1 = (((b.right - origin_x) as f32) * scale) as i32;
        let y1 = (((b.bottom - origin_y) as f32) * scale) as i32;
        if x1 <= 0 || y1 <= 0 || x0 >= out_w as i32 || y0 >= out_h as i32 {
            continue;
        }
        draw_rect_outline(&mut rgb, out_w, out_h, x0, y0, x1, y1, (192, 92, 255));
        let tag = format!("{}", b.index);
        draw_badge(&mut rgb, out_w, out_h, x0.max(0), y0.max(0), &tag);
    }

    let mut png_bytes = Vec::with_capacity((out_w * out_h) as usize);
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, out_w, out_h);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgb)?;
    }

    let saved = if let Some(path) = save_path {
        std::fs::write(path, &png_bytes)?;
        Some(path.to_string())
    } else {
        None
    };

    Ok(ScreenshotResult {
        width: out_w,
        height: out_h,
        png_base64: BASE64.encode(&png_bytes),
        saved_path: saved,
        elapsed_ms: start.elapsed().as_millis(),
    })
}

fn set_px(rgb: &mut [u8], w: u32, h: u32, x: i32, y: i32, color: (u8, u8, u8)) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return;
    }
    let i = ((y as u32 * w + x as u32) * 3) as usize;
    rgb[i] = color.0;
    rgb[i + 1] = color.1;
    rgb[i + 2] = color.2;
}

fn draw_rect_outline(
    rgb: &mut [u8],
    w: u32,
    h: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    color: (u8, u8, u8),
) {
    let lx0 = x0.clamp(0, w as i32 - 1);
    let lx1 = x1.clamp(0, w as i32 - 1);
    let ly0 = y0.clamp(0, h as i32 - 1);
    let ly1 = y1.clamp(0, h as i32 - 1);
    for x in lx0..=lx1 {
        set_px(rgb, w, h, x, ly0, color);
        set_px(rgb, w, h, x, ly1, color);
    }
    for y in ly0..=ly1 {
        set_px(rgb, w, h, lx0, y, color);
        set_px(rgb, w, h, lx1, y, color);
    }
}

/// Tiny 3x5 bitmap font for digits 0-9 (zero dependencies, ultra-fast)
fn digit_glyph(ch: char) -> [u8; 5] {
    match ch {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        _ => [0, 0, 0, 0, 0],
    }
}

fn draw_badge(rgb: &mut [u8], w: u32, h: u32, x: i32, y: i32, label: &str) {
    let chars: Vec<char> = label.chars().collect();
    let bw = (chars.len() as i32) * 4 + 3;
    let bh = 9i32;
    let bx = x.clamp(0, (w as i32 - bw - 1).max(0));
    let by = (y - bh).max(0);

    // Fill dark-purple pill background
    for py in by..(by + bh) {
        for px in bx..(bx + bw) {
            set_px(rgb, w, h, px, py, (44, 16, 86));
        }
    }
    // Bright violet border
    draw_rect_outline(rgb, w, h, bx, by, bx + bw - 1, by + bh - 1, (216, 120, 255));

    // Draw crisp white digits
    for (ci, ch) in chars.iter().enumerate() {
        let g = digit_glyph(*ch);
        let ox = bx + 2 + (ci as i32) * 4;
        let oy = by + 2;
        for (row, bits) in g.iter().enumerate() {
            for col in 0..3 {
                if (bits >> (2 - col)) & 1 == 1 {
                    set_px(rgb, w, h, ox + col, oy + row as i32, (255, 255, 255));
                }
            }
        }
    }
}
