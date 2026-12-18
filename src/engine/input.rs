use anyhow::{anyhow, Result};
use std::mem::size_of;
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY,
    VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F10, VK_F11,
    VK_F12, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME, VK_INSERT, VK_LEFT,
    VK_LWIN, VK_MENU, VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6,
    VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_SNAPSHOT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SetCursorPos, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub fn from_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "right" | "rmb" | "пкм" => Self::Right,
            "middle" | "mmb" | "скм" => Self::Middle,
            _ => Self::Left,
        }
    }

    fn flags(self) -> (
        windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
        windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    ) {
        match self {
            MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        }
    }
}

fn to_virtual_desktop_coords(x: i32, y: i32) -> (i32, i32) {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

        let nx = (((x - vx) as i64 * 65535) / (vw - 1).max(1) as i64) as i32;
        let ny = (((y - vy) as i64 * 65535) / (vh - 1).max(1) as i64) as i32;
        (nx.clamp(0, 65535), ny.clamp(0, 65535))
    }
}

fn send_inputs(inputs: &[INPUT]) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent == 0 {
        return Err(anyhow!(
            "SendInput failed (possibly blocked by UIPI/elevation)"
        ));
    }
    Ok(())
}

fn mouse_event_abs(
    nx: i32,
    ny: i32,
    flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: nx,
                dy: ny,
                mouseData: 0,
                dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

pub fn mouse_click(x: i32, y: i32, button: MouseButton, count: u32) -> Result<()> {
    let mut saved_pos = POINT::default();
    let has_saved = unsafe { GetCursorPos(&mut saved_pos).is_ok() };

    let (nx, ny) = to_virtual_desktop_coords(x, y);
    let (down_flag, up_flag) = button.flags();

    send_inputs(&[mouse_event_abs(nx, ny, MOUSEEVENTF_MOVE)])?;
    thread::sleep(Duration::from_millis(10));

    for i in 0..count.max(1) {
        send_inputs(&[
            mouse_event_abs(nx, ny, down_flag),
            mouse_event_abs(nx, ny, up_flag),
        ])?;
        if i + 1 < count {
            thread::sleep(Duration::from_millis(35));
        }
    }

    if has_saved {
        unsafe {
            let _ = SetCursorPos(saved_pos.x, saved_pos.y);
        }
    }
    Ok(())
}

/// Press and hold a mouse button down at (x, y) without releasing yet
pub fn mouse_down(x: i32, y: i32, button: MouseButton) -> Result<()> {
    let (nx, ny) = to_virtual_desktop_coords(x, y);
    let (down_flag, _) = button.flags();
    send_inputs(&[mouse_event_abs(nx, ny, MOUSEEVENTF_MOVE)])?;
    thread::sleep(Duration::from_millis(10));
    send_inputs(&[mouse_event_abs(nx, ny, down_flag)])
}

/// Release a mouse button at (x, y)
pub fn mouse_up(x: i32, y: i32, button: MouseButton) -> Result<()> {
    let (nx, ny) = to_virtual_desktop_coords(x, y);
    let (_, up_flag) = button.flags();
    send_inputs(&[mouse_event_abs(nx, ny, MOUSEEVENTF_MOVE)])?;
    thread::sleep(Duration::from_millis(5));
    send_inputs(&[mouse_event_abs(nx, ny, up_flag)])
}

/// RAII guard that guarantees a held mouse button is released even if an intermediate SendInput fails.
struct MouseReleaseGuard {
    button: MouseButton,
    saved_pos: Option<POINT>,
    active: bool,
}

impl MouseReleaseGuard {
    fn new(button: MouseButton, saved_pos: Option<POINT>) -> Self {
        Self {
            button,
            saved_pos,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
        if let Some(p) = self.saved_pos {
            unsafe {
                let _ = SetCursorPos(p.x, p.y);
            }
        }
    }
}

impl Drop for MouseReleaseGuard {
    fn drop(&mut self) {
        if self.active {
            let (_, up_flag) = self.button.flags();
            let (nx, ny) = self
                .saved_pos
                .map(|p| to_virtual_desktop_coords(p.x, p.y))
                .unwrap_or((0, 0));
            let _ = send_inputs(&[mouse_event_abs(nx, ny, up_flag)]);
            if let Some(p) = self.saved_pos {
                unsafe {
                    let _ = SetCursorPos(p.x, p.y);
                }
            }
        }
    }
}

/// Hold a mouse button at (x, y) for `duration_ms` and release, restoring the user's cursor
pub fn mouse_hold(x: i32, y: i32, button: MouseButton, duration_ms: u64) -> Result<()> {
    let mut saved_pos = POINT::default();
    let saved = unsafe { GetCursorPos(&mut saved_pos).is_ok() }.then_some(saved_pos);

    let (nx, ny) = to_virtual_desktop_coords(x, y);
    let (down_flag, up_flag) = button.flags();

    send_inputs(&[mouse_event_abs(nx, ny, MOUSEEVENTF_MOVE)])?;
    thread::sleep(Duration::from_millis(10));
    send_inputs(&[mouse_event_abs(nx, ny, down_flag)])?;
    let mut release_guard = MouseReleaseGuard::new(button, saved);

    thread::sleep(Duration::from_millis(duration_ms.clamp(20, 15_000)));
    send_inputs(&[mouse_event_abs(nx, ny, up_flag)])?;
    release_guard.disarm();
    Ok(())
}

/// Smooth drag with held LMB/RMB/MMB from (x1, y1) to (x2, y2), calling `on_step` for visual cursor updates
pub fn mouse_drag<F>(
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    button: MouseButton,
    duration_ms: u64,
    mut on_step: F,
) -> Result<()>
where
    F: FnMut(i32, i32),
{
    let mut saved_pos = POINT::default();
    let saved = unsafe { GetCursorPos(&mut saved_pos).is_ok() }.then_some(saved_pos);

    let (down_flag, up_flag) = button.flags();
    let (nx1, ny1) = to_virtual_desktop_coords(x1, y1);
    on_step(x1, y1);
    send_inputs(&[mouse_event_abs(nx1, ny1, MOUSEEVENTF_MOVE)])?;
    thread::sleep(Duration::from_millis(15));
    send_inputs(&[mouse_event_abs(nx1, ny1, down_flag)])?;
    let mut release_guard = MouseReleaseGuard::new(button, saved);

    let dur = duration_ms.clamp(60, 10_000);
    let steps = (dur / 16).clamp(6, 120);
    let step_delay = Duration::from_millis((dur / steps).max(5));

    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let cx = x1 + ((x2 - x1) as f32 * t) as i32;
        let cy = y1 + ((y2 - y1) as f32 * t) as i32;
        let (nx, ny) = to_virtual_desktop_coords(cx, cy);
        on_step(cx, cy);
        send_inputs(&[mouse_event_abs(nx, ny, MOUSEEVENTF_MOVE)])?;
        thread::sleep(step_delay);
    }

    let (nx2, ny2) = to_virtual_desktop_coords(x2, y2);
    send_inputs(&[mouse_event_abs(nx2, ny2, up_flag)])?;
    release_guard.disarm();
    Ok(())
}

pub fn mouse_scroll(x: i32, y: i32, delta: i32) -> Result<()> {
    let mut saved_pos = POINT::default();
    let has_saved = unsafe { GetCursorPos(&mut saved_pos).is_ok() };

    let (nx, ny) = to_virtual_desktop_coords(x, y);
    let inputs = [
        mouse_event_abs(nx, ny, MOUSEEVENTF_MOVE),
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: delta as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    send_inputs(&inputs)?;

    if has_saved {
        unsafe {
            let _ = SetCursorPos(saved_pos.x, saved_pos.y);
        }
    }
    Ok(())
}

pub fn type_unicode(text: &str) -> Result<()> {
    // Win11 RichEdit / Notepad drops or corrupts rapid KEYEVENTF_UNICODE bursts.
    // For multi-char/multi-line text, paste atomically via clipboard ONLY if clipboard doesn't hold images/files.
    if (text.chars().count() > 10 || text.contains('\n')) && !crate::engine::clipboard::has_non_text_format() {
        let _busy = crate::engine::clipboard::AgentClipboardGuard::enter();
        let prev = crate::engine::clipboard::get_text().ok();
        if crate::engine::clipboard::set_text(text).is_ok() {
            let res = send_hotkey("ctrl+v");
            thread::sleep(Duration::from_millis(60));
            if let Some(old_text) = prev {
                let _ = crate::engine::clipboard::set_text(&old_text);
            }
            if res.is_ok() {
                return Ok(());
            }
        }
    }

    let mut inputs = Vec::with_capacity(text.len() * 2);
    for code_unit in text.encode_utf16() {
        if code_unit == '\n' as u16 {
            inputs.push(key_vk(VK_RETURN, false));
            inputs.push(key_vk(VK_RETURN, true));
            continue;
        }
        if code_unit == '\r' as u16 {
            continue;
        }
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code_unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code_unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    // For longer / multi-line text, Win11 apps (e.g. Notepad RichEdit) can drop bursts of KEYEVENTF_UNICODE.
    // Send character-by-character with a tiny yield so every keystroke lands reliably.
    for chunk in inputs.chunks(2) {
        send_inputs(chunk)?;
        if text.chars().count() > 8 {
            thread::sleep(Duration::from_millis(3));
        }
    }
    Ok(())
}

fn key_vk(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn parse_vk(token: &str) -> Result<VIRTUAL_KEY> {
    let t = token.trim().to_lowercase();
    let vk = match t.as_str() {
        "ctrl" | "control" => VK_CONTROL,
        "alt" | "menu" => VK_MENU,
        "shift" => VK_SHIFT,
        "win" | "meta" | "super" | "cmd" => VK_LWIN,
        "enter" | "return" => VK_RETURN,
        "esc" | "escape" => VK_ESCAPE,
        "tab" => VK_TAB,
        "space" => VK_SPACE,
        "backspace" | "bs" => VK_BACK,
        "delete" | "del" => VK_DELETE,
        "insert" | "ins" => VK_INSERT,
        "home" => VK_HOME,
        "end" => VK_END,
        "pgup" | "pageup" | "page_up" => VK_PRIOR,
        "pgdn" | "pagedown" | "page_down" => VK_NEXT,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "capslock" | "caps" => VK_CAPITAL,
        "printscreen" | "prtsc" => VK_SNAPSHOT,
        "f1" => VK_F1,
        "f2" => VK_F2,
        "f3" => VK_F3,
        "f4" => VK_F4,
        "f5" => VK_F5,
        "f6" => VK_F6,
        "f7" => VK_F7,
        "f8" => VK_F8,
        "f9" => VK_F9,
        "f10" => VK_F10,
        "f11" => VK_F11,
        "f12" => VK_F12,
        "," | "comma" => VK_OEM_COMMA,
        "." | "period" => VK_OEM_PERIOD,
        "/" | "slash" => VK_OEM_2,
        ";" | "semicolon" => VK_OEM_1,
        "'" | "quote" => VK_OEM_7,
        "[" | "lbracket" => VK_OEM_4,
        "]" | "rbracket" => VK_OEM_6,
        "\\" | "backslash" => VK_OEM_5,
        "-" | "minus" => VK_OEM_MINUS,
        "=" | "equal" | "plus" => VK_OEM_PLUS,
        "`" | "grave" | "tilde" => VK_OEM_3,
        single if single.len() == 1 => {
            let ch = single.chars().next().unwrap().to_ascii_uppercase();
            if ch.is_ascii_alphanumeric() {
                VIRTUAL_KEY(ch as u16)
            } else {
                return Err(anyhow!("Unsupported key token: '{}'", token));
            }
        }
        _ => return Err(anyhow!("Unknown key token: '{}'", token)),
    };
    Ok(vk)
}

pub fn send_hotkey(combo: &str) -> Result<()> {
    send_hotkey_ex(combo, 0)
}

/// Send a hotkey combo (or comma-separated sequence like "ctrl+l, enter"), optionally holding keys for `hold_ms`
pub fn send_hotkey_ex(combo: &str, hold_ms: u64) -> Result<()> {
    let steps: Vec<&str> = combo
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if steps.is_empty() {
        return Err(anyhow!("Empty hotkey string"));
    }

    for (idx, step) in steps.iter().enumerate() {
        let tokens: Vec<&str> = step
            .split('+')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if tokens.is_empty() {
            continue;
        }
        let mut vks = Vec::with_capacity(tokens.len());
        for t in tokens {
            vks.push(parse_vk(t)?);
        }

        let downs: Vec<INPUT> = vks.iter().map(|&vk| key_vk(vk, false)).collect();
        let ups: Vec<INPUT> = vks.iter().rev().map(|&vk| key_vk(vk, true)).collect();

        send_inputs(&downs)?;
        if hold_ms > 0 {
            thread::sleep(Duration::from_millis(hold_ms.clamp(20, 15_000)));
        }
        send_inputs(&ups)?;

        if idx + 1 < steps.len() {
            thread::sleep(Duration::from_millis(60));
        }
    }
    Ok(())
}
