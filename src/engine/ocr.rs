use anyhow::{anyhow, Result};
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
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

thread_local! {
    static OCR_CACHE: RefCell<HashMap<String, OcrEngine>> = RefCell::new(HashMap::new());
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct OcrItem {
    pub text: String,
    pub cx: i32,
    pub cy: i32,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

pub struct OcrResult {
    pub items: Vec<OcrItem>,
    pub lang: String,
    pub capture_ms: u128,
    pub ocr_ms: u128,
    pub total_ms: u128,
    pub width: i32,
    pub height: i32,
}

impl OcrResult {
    pub fn format_compact(&self, filter: Option<&str>, max_items: usize) -> String {
        let filter_lower = filter.map(|f| f.to_lowercase());
        let mut out = format!(
            "[OCR {}x{} lang={} | capture {}ms + ocr {}ms = {}ms | {} lines]\n",
            self.width,
            self.height,
            self.lang,
            self.capture_ms,
            self.ocr_ms,
            self.total_ms,
            self.items.len()
        );
        let mut emitted = 0usize;
        for item in &self.items {
            if let Some(q) = filter_lower.as_deref() {
                if !item.text.to_lowercase().contains(q) {
                    continue;
                }
            }
            if emitted >= max_items {
                out.push_str(&format!(
                    "... (+{} more)\n",
                    self.items.len().saturating_sub(emitted)
                ));
                break;
            }
            out.push_str(&format!("\"{}\" @({},{})\n", item.text, item.cx, item.cy));
            emitted += 1;
        }
        out
    }

    pub fn find_first(&self, query: &str) -> Option<&OcrItem> {
        let q = query.to_lowercase();
        self.items
            .iter()
            .find(|i| i.text.to_lowercase() == q)
            .or_else(|| self.items.iter().find(|i| i.text.to_lowercase().contains(&q)))
    }
}

fn get_or_create_engine(lang: Option<&str>) -> Result<(OcrEngine, String)> {
    let key = lang.unwrap_or("default").to_string();
    OCR_CACHE.with(|cache| {
        if let Some(eng) = cache.borrow().get(&key) {
            return Ok((eng.clone(), key.clone()));
        }
        let eng = if let Some(tag) = lang {
            let l = Language::CreateLanguage(&HSTRING::from(tag))
                .map_err(|e| anyhow!("Invalid OCR language tag '{}': {}", tag, e))?;
            OcrEngine::TryCreateFromLanguage(&l).map_err(|e| {
                anyhow!(
                    "OCR language '{}' is not installed on this Windows machine: {}",
                    tag,
                    e
                )
            })?
        } else {
            OcrEngine::TryCreateFromUserProfileLanguages()
                .map_err(|e| anyhow!("OcrEngine::TryCreateFromUserProfileLanguages failed: {}", e))?
        };
        cache.borrow_mut().insert(key.clone(), eng.clone());
        Ok((eng, key))
    })
}

/// Capture screen/window (multi-monitor virtual desktop when hwnd=None) directly into BGRA and run cached Windows.Media.Ocr.
pub fn scan_screen(hwnd: Option<isize>, region: Option<(i32, i32, i32, i32)>) -> Result<OcrResult> {
    scan_screen_lang(hwnd, region, None)
}

pub fn scan_screen_lang(
    hwnd: Option<isize>,
    region: Option<(i32, i32, i32, i32)>,
    lang: Option<&str>,
) -> Result<OcrResult> {
    let t0 = Instant::now();

    let (origin_x, origin_y, src_w, src_h) = if let Some((rx, ry, rw, rh)) = region {
        (rx, ry, rw.max(1), rh.max(1))
    } else {
        unsafe {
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
                // Virtual desktop bounds (covers all connected monitors)
                let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
                let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
                (x, y, w, h)
            }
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

    for px in bgra.chunks_exact_mut(4) {
        px[3] = 255;
    }

    let capture_ms = t0.elapsed().as_millis();
    let t_ocr = Instant::now();

    let writer = DataWriter::new().map_err(|e| anyhow!("DataWriter::new failed: {}", e))?;
    writer
        .WriteBytes(&bgra)
        .map_err(|e| anyhow!("DataWriter::WriteBytes failed: {}", e))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| anyhow!("DataWriter::DetachBuffer failed: {}", e))?;

    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        src_w,
        src_h,
    )
    .map_err(|e| anyhow!("CreateCopyFromBuffer failed: {}", e))?;

    let (engine, used_lang) = get_or_create_engine(lang)?;

    let ocr_res = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| anyhow!("RecognizeAsync failed: {}", e))?
        .get()
        .map_err(|e| anyhow!("RecognizeAsync wait failed: {}", e))?;

    let lines = ocr_res
        .Lines()
        .map_err(|e| anyhow!("OcrResult::Lines failed: {}", e))?;

    let mut items = Vec::with_capacity(lines.Size().unwrap_or(0) as usize);
    for line in lines {
        let Ok(text_h) = line.Text() else {
            continue;
        };
        let text = text_h.to_string_lossy().trim().to_string();
        if text.is_empty() {
            continue;
        }
        let Ok(words) = line.Words() else {
            continue;
        };
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        let mut found_word = false;

        for w in words {
            if let Ok(r) = w.BoundingRect() {
                min_x = min_x.min(r.X);
                min_y = min_y.min(r.Y);
                max_x = max_x.max(r.X + r.Width);
                max_y = max_y.max(r.Y + r.Height);
                found_word = true;
            }
        }

        if found_word {
            let left = origin_x + min_x as i32;
            let top = origin_y + min_y as i32;
            let width = (max_x - min_x).max(1.0) as i32;
            let height = (max_y - min_y).max(1.0) as i32;
            items.push(OcrItem {
                text,
                cx: left + width / 2,
                cy: top + height / 2,
                left,
                top,
                width,
                height,
            });
        }
    }

    let ocr_ms = t_ocr.elapsed().as_millis();
    let total_ms = t0.elapsed().as_millis();

    Ok(OcrResult {
        items,
        lang: used_lang,
        capture_ms,
        ocr_ms,
        total_ms,
        width: src_w,
        height: src_h,
    })
}
