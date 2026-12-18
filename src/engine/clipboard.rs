use anyhow::{anyhow, Result};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_BITMAP, CF_DIB, CF_HDROP, CF_UNICODETEXT};

static AGENT_CLIPBOARD_BUSY: AtomicBool = AtomicBool::new(false);

pub fn is_agent_busy() -> bool {
    AGENT_CLIPBOARD_BUSY.load(Ordering::Acquire)
}

/// RAII flag telling HandoffTracker not to touch or record clipboard while agent performs atomic paste.
pub struct AgentClipboardGuard;

impl AgentClipboardGuard {
    pub fn enter() -> Self {
        AGENT_CLIPBOARD_BUSY.store(true, Ordering::Release);
        Self
    }
}

impl Drop for AgentClipboardGuard {
    fn drop(&mut self) {
        AGENT_CLIPBOARD_BUSY.store(false, Ordering::Release);
    }
}

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn open_clipboard_retry() -> Result<ClipboardGuard> {
    let mut last_err = None;
    for attempt in 0..5 {
        match unsafe { OpenClipboard(HWND(std::ptr::null_mut())) } {
            Ok(()) => return Ok(ClipboardGuard),
            Err(e) => {
                last_err = Some(e);
                if attempt < 4 {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
    Err(anyhow!(
        "OpenClipboard failed after retries: {:?}",
        last_err
    ))
}

/// Returns true if the clipboard contains images or files (non-text) that would be destroyed by text paste.
pub fn has_non_text_format() -> bool {
    unsafe {
        let has_image = IsClipboardFormatAvailable(CF_BITMAP.0 as u32).is_ok()
            || IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok();
        let has_files = IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok();
        has_image || has_files
    }
}

pub fn get_text() -> Result<String> {
    unsafe {
        let _guard = open_clipboard_retry()?;

        let Ok(handle) = GetClipboardData(CF_UNICODETEXT.0 as u32) else {
            return Ok(String::new());
        };
        if handle.0.is_null() {
            return Ok(String::new());
        }

        let hglobal = HGLOBAL(handle.0);
        let ptr = GlobalLock(hglobal) as *const u16;
        if ptr.is_null() {
            return Ok(String::new());
        }

        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let text = String::from_utf16_lossy(slice);
        let _ = GlobalUnlock(hglobal);
        Ok(text)
    }
}

pub fn set_text(text: &str) -> Result<()> {
    unsafe {
        let _guard = open_clipboard_retry()?;

        EmptyClipboard().map_err(|e| anyhow!("EmptyClipboard failed: {}", e))?;

        let wide: Vec<u16> = OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let bytes = wide.len() * std::mem::size_of::<u16>();

        let hglobal = GlobalAlloc(GMEM_MOVEABLE, bytes)
            .map_err(|e| anyhow!("GlobalAlloc failed: {}", e))?;
        let ptr = GlobalLock(hglobal) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(hglobal);
            return Err(anyhow!("GlobalLock failed"));
        }

        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hglobal);

        if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hglobal.0)) {
            let _ = GlobalFree(hglobal);
            return Err(anyhow!("SetClipboardData failed: {}", e));
        }

        Ok(())
    }
}
