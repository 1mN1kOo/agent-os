use anyhow::{anyhow, Result};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

pub fn get_text() -> Result<String> {
    unsafe {
        OpenClipboard(HWND(std::ptr::null_mut()))
            .map_err(|e| anyhow!("OpenClipboard failed: {}", e))?;
        let _guard = ClipboardGuard;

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
        OpenClipboard(HWND(std::ptr::null_mut()))
            .map_err(|e| anyhow!("OpenClipboard failed: {}", e))?;
        let _guard = ClipboardGuard;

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
            return Err(anyhow!("GlobalLock failed"));
        }

        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hglobal);

        SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hglobal.0))
            .map_err(|e| anyhow!("SetClipboardData failed: {}", e))?;

        Ok(())
    }
}
