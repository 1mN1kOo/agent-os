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
    GetSystemMetrics, GetWindowRect, IsWindow, SM_CXSCREEN, SM_CYSCREEN,
};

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
    let start = Instant::now();

    let (x, y, src_w, src_h) = unsafe {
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
            let w = GetSystemMetrics(SM_CXSCREEN).max(1);
            let h = GetSystemMetrics(SM_CYSCREEN).max(1);
            (0, 0, w, h)
        }
    };

    let mut bgra = vec![0u8; (src_w * src_h * 4) as usize];

    unsafe {
        let screen_dc = GetDC(HWND(std::ptr::null_mut()));
        let mem_dc = CreateCompatibleDC(screen_dc);
        let hbmp = CreateCompatibleBitmap(screen_dc, src_w, src_h);
        let old = SelectObject(mem_dc, HGDIOBJ(hbmp.0));

        let blt_res = BitBlt(mem_dc, 0, 0, src_w, src_h, screen_dc, x, y, SRCCOPY);

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: src_w,
                biHeight: -src_h, // top-down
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

    // Downscale if wider than max_width for fast LLM vision consumption
    let sw = src_w as u32;
    let sh = src_h as u32;
    let (out_w, out_h, rgb) = if max_width > 0 && sw > max_width {
        let scale = max_width as f32 / sw as f32;
        let dw = max_width;
        let dh = ((sh as f32 * scale) as u32).max(1);
        let mut rgb = Vec::with_capacity((dw * dh * 3) as usize);
        for dy in 0..dh {
            let sy = ((dy as f32 / scale) as u32).min(sh - 1);
            for dx in 0..dw {
                let sx = ((dx as f32 / scale) as u32).min(sw - 1);
                let idx = ((sy * sw + sx) * 4) as usize;
                rgb.push(bgra[idx + 2]);
                rgb.push(bgra[idx + 1]);
                rgb.push(bgra[idx]);
            }
        }
        (dw, dh, rgb)
    } else {
        let mut rgb = Vec::with_capacity((sw * sh * 3) as usize);
        for chunk in bgra.chunks_exact(4) {
            rgb.push(chunk[2]);
            rgb.push(chunk[1]);
            rgb.push(chunk[0]);
        }
        (sw, sh, rgb)
    };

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
