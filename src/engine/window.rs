use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, IsZoomed, PostMessageW, SetForegroundWindow, SetWindowPos, ShowWindow,
    GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, WM_CLOSE, WS_EX_TOOLWINDOW,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub process_name: String,
    pub pid: u32,
    pub rect: WindowRect,
    pub is_focused: bool,
    pub is_minimized: bool,
    pub is_maximized: bool,
}

fn get_process_name(pid: u32) -> String {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        );
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if ok.is_ok() && size > 0 {
            let full = String::from_utf16_lossy(&buf[..size as usize]);
            return full
                .rsplit('\\')
                .next()
                .unwrap_or(&full)
                .to_string();
        }
        String::new()
    }
}

pub fn get_window_info(hwnd: HWND, foreground: HWND) -> Option<WindowInfo> {
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return None;
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let mut title_buf = vec![0u16; (len + 1) as usize];
        let copied = GetWindowTextW(hwnd, &mut title_buf);
        let title = String::from_utf16_lossy(&title_buf[..copied as usize]);
        if title.trim().is_empty() {
            return None;
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process_name = get_process_name(pid);

        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        let rect = WindowRect {
            x: r.left,
            y: r.top,
            width: r.right - r.left,
            height: r.bottom - r.top,
        };

        let is_minimized = IsIconic(hwnd).as_bool();
        let is_maximized = IsZoomed(hwnd).as_bool();
        let is_focused = hwnd == foreground;

        Some(WindowInfo {
            hwnd: hwnd.0 as isize,
            title,
            process_name,
            pid,
            rect,
            is_focused,
            is_minimized,
            is_maximized,
        })
    }
}

pub fn get_active_window() -> Option<WindowInfo> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        get_window_info(fg, fg)
    }
}

struct EnumState {
    foreground: HWND,
    windows: Vec<WindowInfo>,
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut EnumState);

    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }

    // Skip tool windows (floating palettes, tooltips)
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }

    if let Some(info) = get_window_info(hwnd, state.foreground) {
        if info.rect.width > 0 && info.rect.height > 0 || info.is_minimized {
            state.windows.push(info);
        }
    }

    BOOL(1)
}

pub fn list_windows() -> Vec<WindowInfo> {
    unsafe {
        let mut state = EnumState {
            foreground: GetForegroundWindow(),
            windows: Vec::new(),
        };
        let _ = EnumWindows(
            Some(enum_windows_proc),
            LPARAM(&mut state as *mut EnumState as isize),
        );
        // Put focused window first
        state.windows.sort_by_key(|w| (!w.is_focused, w.is_minimized));
        state.windows
    }
}

pub fn focus_window(hwnd_val: isize) -> Result<()> {
    unsafe {
        let hwnd = HWND(hwnd_val as *mut _);
        if !IsWindow(hwnd).as_bool() {
            return Err(anyhow!("Window HWND {} does not exist", hwnd_val));
        }

        let fg = GetForegroundWindow();
        let is_iconic = IsIconic(hwnd).as_bool();

        // Fast path: already focused and visible — never touch Z-order (avoids Electron/DWM black flash!)
        if fg == hwnd && !is_iconic {
            return Ok(());
        }

        if is_iconic {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }

        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(hwnd, None);
        let current_tid = GetCurrentThreadId();

        let attached_fg = fg_tid != 0 && fg_tid != current_tid && AttachThreadInput(current_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0 && target_tid != current_tid && target_tid != fg_tid && AttachThreadInput(current_tid, target_tid, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        // Only use TOPMOST/NOTOPMOST toggle as a last resort if Windows blocked foreground switch
        if GetForegroundWindow() != hwnd {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(hwnd);
        }

        if attached_target {
            let _ = AttachThreadInput(current_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(current_tid, fg_tid, false);
        }

        Ok(())
    }
}

pub fn control_window(
    hwnd_val: isize,
    action: &str,
    rect: Option<WindowRect>,
) -> Result<String> {
    unsafe {
        let hwnd = HWND(hwnd_val as *mut _);
        if !IsWindow(hwnd).as_bool() {
            return Err(anyhow!("Window HWND {} does not exist", hwnd_val));
        }

        match action {
            "focus" => {
                focus_window(hwnd_val)?;
                Ok(format!("Focused window {}", hwnd_val))
            }
            "minimize" => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
                Ok(format!("Minimized window {}", hwnd_val))
            }
            "maximize" => {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                Ok(format!("Maximized window {}", hwnd_val))
            }
            "restore" => {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                Ok(format!("Restored window {}", hwnd_val))
            }
            "close" => {
                PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0))?;
                Ok(format!("Sent WM_CLOSE to window {}", hwnd_val))
            }
            "move_resize" => {
                let r = rect.ok_or_else(|| anyhow!("move_resize requires x, y, width, height"))?;
                SetWindowPos(
                    hwnd,
                    HWND(std::ptr::null_mut()),
                    r.x,
                    r.y,
                    r.width,
                    r.height,
                    SWP_NOZORDER,
                )?;
                Ok(format!(
                    "Moved/resized window {} to ({}, {}, {}x{})",
                    hwnd_val, r.x, r.y, r.width, r.height
                ))
            }
            other => Err(anyhow!("Unknown window action: {}", other)),
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn launch_app(target: &str, args: Option<&str>) -> Result<String> {
    unsafe {
        let verb = to_wide("open");
        let file = to_wide(target);
        let params = args.map(to_wide);
        let params_ptr = params
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or(PCWSTR::null());

        let res = ShellExecuteW(
            HWND(std::ptr::null_mut()),
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            params_ptr,
            PCWSTR::null(),
            SW_SHOW,
        );

        if (res.0 as isize) <= 32 {
            return Err(anyhow!(
                "ShellExecuteW failed for '{}' (code {})",
                target,
                res.0 as isize
            ));
        }

        Ok(format!("Launched '{}'", target))
    }
}
