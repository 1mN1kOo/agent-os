use anyhow::{anyhow, Result};
use std::collections::HashMap;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{BSTR, Interface, VARIANT};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded, IUIAutomation,
    IUIAutomationCondition, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationScrollPattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, ScrollAmount_LargeDecrement, ScrollAmount_LargeIncrement,
    ScrollAmount_NoAmount, ScrollAmount_SmallDecrement, ScrollAmount_SmallIncrement,
    ToggleState_Indeterminate, ToggleState_Off, ToggleState_On, TreeScope_Subtree,
    UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId, UIA_CustomControlTypeId,
    UIA_DataGridControlTypeId, UIA_DataItemControlTypeId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_ExpandCollapsePatternId, UIA_GroupControlTypeId,
    UIA_HasKeyboardFocusPropertyId, UIA_HeaderControlTypeId, UIA_HeaderItemControlTypeId,
    UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId, UIA_InvokePatternId,
    UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId,
    UIA_ListControlTypeId, UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId,
    UIA_MenuControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PaneControlTypeId,
    UIA_ProgressBarControlTypeId, UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId,
    UIA_ScrollPatternId, UIA_SelectionItemPatternId, UIA_SliderControlTypeId,
    UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId, UIA_StatusBarControlTypeId,
    UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TableControlTypeId,
    UIA_TextControlTypeId, UIA_TitleBarControlTypeId, UIA_TogglePatternId,
    UIA_ToolBarControlTypeId, UIA_TreeControlTypeId, UIA_TreeItemControlTypeId,
    UIA_ValuePatternId, UIA_ValueValuePropertyId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::engine::input;
use crate::engine::overlay::ScreenOverlay;
use crate::engine::window;

#[derive(Debug, Clone)]
pub struct SnapshotOptions {
    pub hwnd: Option<isize>,
    pub max_depth: usize,
    pub max_elements: usize,
    pub diff_only: bool,
    pub filter: Option<String>,
    pub include_offscreen: bool,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            hwnd: None,
            max_depth: 12,
            max_elements: 250,
            diff_only: false,
            filter: None,
            include_offscreen: false,
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct ElementBox {
    pub index: usize,
    pub id: String,
    pub role: String,
    pub name: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone)]
pub struct SnapshotResult {
    pub hwnd: isize,
    pub window_title: String,
    pub process_name: String,
    pub element_count: usize,
    pub elapsed_ms: u128,
    pub is_diff: bool,
    pub tree_text: String,
    pub boxes: Vec<ElementBox>,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct FocusedSummary {
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub is_password: bool,
}

#[derive(Debug, Clone)]
pub struct ActRequest {
    pub element_id: String,
    pub action: String,
    pub value: Option<String>,
    pub return_diff: bool,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct ActResult {
    pub ok: bool,
    pub method: String,
    pub message: String,
    pub elapsed_ms: u128,
    pub diff: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WaitRequest {
    pub hwnd: Option<isize>,
    pub query: String,
    pub timeout_ms: u64,
}

enum WorkerCmd {
    Snapshot {
        opts: SnapshotOptions,
        reply: mpsc::Sender<Result<SnapshotResult>>,
    },
    Act {
        req: ActRequest,
        reply: mpsc::Sender<Result<ActResult>>,
    },
    Focused {
        reply: mpsc::Sender<Result<Option<FocusedSummary>>>,
    },
    WaitFor {
        req: WaitRequest,
        reply: mpsc::Sender<Result<SnapshotResult>>,
    },
}

pub struct UiaEngine {
    tx: mpsc::Sender<WorkerCmd>,
}

struct CachedNode {
    element: IUIAutomationElement,
    role: String,
    name: String,
    rect: RECT,
    is_password: bool,
}

impl UiaEngine {
    pub fn spawn(overlay: ScreenOverlay) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<WorkerCmd>();
        let (init_tx, init_rx) = mpsc::channel::<Result<()>>();

        thread::Builder::new()
            .name("agent-os-uia".into())
            .spawn(move || {
                unsafe {
                    let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                    if hr.is_err() {
                        let _ = init_tx.send(Err(anyhow!("CoInitializeEx failed: {:?}", hr)));
                        return;
                    }
                }

                let automation: IUIAutomation = match unsafe {
                    CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                } {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = init_tx.send(Err(anyhow!("CoCreateInstance(CUIAutomation) failed: {}", e)));
                        unsafe { CoUninitialize(); }
                        return;
                    }
                };

                let _ = init_tx.send(Ok(()));

                let mut state = WorkerState {
                    automation,
                    overlay,
                    cache: HashMap::new(),
                    last_hwnd: None,
                    last_lines: HashMap::new(),
                };

                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        WorkerCmd::Snapshot { opts, reply } => {
                            let _ = reply.send(state.snapshot(opts));
                        }
                        WorkerCmd::Act { req, reply } => {
                            let _ = reply.send(state.act(req));
                        }
                        WorkerCmd::Focused { reply } => {
                            let _ = reply.send(state.focused_element());
                        }
                        WorkerCmd::WaitFor { req, reply } => {
                            let _ = reply.send(state.wait_for(req));
                        }
                    }
                }

                unsafe { CoUninitialize(); }
            })?;

        init_rx.recv()??;
        Ok(Self { tx })
    }

    pub fn snapshot(&self, opts: SnapshotOptions) -> Result<SnapshotResult> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(WorkerCmd::Snapshot { opts, reply })
            .map_err(|_| anyhow!("UIA worker thread stopped"))?;
        rx.recv().map_err(|_| anyhow!("UIA worker did not reply"))?
    }

    pub fn act(&self, req: ActRequest) -> Result<ActResult> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(WorkerCmd::Act { req, reply })
            .map_err(|_| anyhow!("UIA worker thread stopped"))?;
        rx.recv().map_err(|_| anyhow!("UIA worker did not reply"))?
    }

    pub fn focused(&self) -> Result<Option<FocusedSummary>> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(WorkerCmd::Focused { reply })
            .map_err(|_| anyhow!("UIA worker thread stopped"))?;
        rx.recv().map_err(|_| anyhow!("UIA worker did not reply"))?
    }

    pub fn wait_for(&self, req: WaitRequest) -> Result<SnapshotResult> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(WorkerCmd::WaitFor { req, reply })
            .map_err(|_| anyhow!("UIA worker thread stopped"))?;
        rx.recv().map_err(|_| anyhow!("UIA worker did not reply"))?
    }
}

struct WorkerState {
    automation: IUIAutomation,
    overlay: ScreenOverlay,
    cache: HashMap<String, CachedNode>,
    last_hwnd: Option<isize>,
    last_lines: HashMap<isize, Vec<String>>,
}

impl WorkerState {
    fn resolve_target_hwnd(&self, requested: Option<isize>) -> Result<HWND> {
        if let Some(h) = requested {
            Ok(HWND(h as *mut _))
        } else {
            let fg = unsafe { GetForegroundWindow() };
            if fg.0.is_null() {
                return Err(anyhow!("No active foreground window"));
            }
            Ok(fg)
        }
    }

    fn focused_element(&self) -> Result<Option<FocusedSummary>> {
        unsafe {
            let Ok(el) = self.automation.GetFocusedElement() else {
                return Ok(None);
            };
            let ct = el.CurrentControlType().map(|c| c.0).unwrap_or(0);
            let role = control_type_short(ct).to_string();
            let name = el.CurrentName().map(|b| clean_str(&b.to_string(), 100)).unwrap_or_default();
            let is_password = el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false);
            let value = if is_password {
                Some("***[REDACTED]***".to_string())
            } else {
                read_value(&el)
            };
            Ok(Some(FocusedSummary {
                role,
                name,
                value,
                is_password,
            }))
        }
    }

    fn snapshot(&mut self, opts: SnapshotOptions) -> Result<SnapshotResult> {
        let start = Instant::now();
        let hwnd = self.resolve_target_hwnd(opts.hwnd)?;
        let hwnd_val = hwnd.0 as isize;
        let win_info = window::get_window_info(hwnd, unsafe { GetForegroundWindow() });
        let window_title = win_info
            .as_ref()
            .map(|w| w.title.clone())
            .unwrap_or_else(|| format!("HWND:{}", hwnd_val));
        let process_name = win_info
            .as_ref()
            .map(|w| w.process_name.clone())
            .unwrap_or_default();

        let root = unsafe {
            self.automation
                .ElementFromHandle(hwnd)
                .map_err(|e| anyhow!("ElementFromHandle failed for HWND {}: {}", hwnd_val, e))?
        };

        self.cache.clear();
        self.last_hwnd = Some(hwnd_val);

        let mut lines = Vec::with_capacity(128);
        let mut boxes = Vec::with_capacity(128);
        let mut counter = 0usize;
        let filter_lower = opts.filter.as_ref().map(|f| f.to_lowercase());

        // Fast path: FindAllBuildCache penetrates arbitrary depth (Firefox, Chrome, Electron) in one COM call
        let used_fast = self.fast_find_all_cached(
            &root,
            &opts,
            filter_lower.as_deref(),
            &mut counter,
            &mut lines,
            &mut boxes,
        );

        if !used_fast || counter == 0 {
            if let Ok(walker) = unsafe { self.automation.ControlViewWalker() } {
                self.walk_element(
                    &walker,
                    &root,
                    0,
                    0,
                    &opts,
                    filter_lower.as_deref(),
                    &mut counter,
                    &mut lines,
                    &mut boxes,
                );
            }
        }

        let elapsed_ms = start.elapsed().as_millis();

        let (tree_text, is_diff) = if opts.diff_only {
            if let Some(prev) = self.last_lines.get(&hwnd_val) {
                let diff = compute_line_diff(prev, &lines);
                self.last_lines.insert(hwnd_val, lines);
                (diff, true)
            } else {
                let text = lines.join("\n");
                self.last_lines.insert(hwnd_val, lines);
                (text, false)
            }
        } else {
            let text = lines.join("\n");
            self.last_lines.insert(hwnd_val, lines);
            (text, false)
        };

        Ok(SnapshotResult {
            hwnd: hwnd_val,
            window_title,
            process_name,
            element_count: counter,
            elapsed_ms,
            is_diff,
            tree_text,
            boxes,
        })
    }

    fn fast_find_all_cached(
        &mut self,
        root: &IUIAutomationElement,
        opts: &SnapshotOptions,
        filter_lower: Option<&str>,
        counter: &mut usize,
        lines: &mut Vec<String>,
        boxes: &mut Vec<ElementBox>,
    ) -> bool {
        unsafe {
            let Ok(cache_req) = self.automation.CreateCacheRequest() else {
                return false;
            };
            let _ = cache_req.AddProperty(UIA_NamePropertyId);
            let _ = cache_req.AddProperty(UIA_ControlTypePropertyId);
            let _ = cache_req.AddProperty(UIA_BoundingRectanglePropertyId);
            let _ = cache_req.AddProperty(UIA_IsEnabledPropertyId);
            let _ = cache_req.AddProperty(UIA_IsOffscreenPropertyId);
            let _ = cache_req.AddProperty(UIA_HasKeyboardFocusPropertyId);
            let _ = cache_req.AddProperty(UIA_IsPasswordPropertyId);
            let _ = cache_req.AddProperty(UIA_ValueValuePropertyId);

            // Build OR condition across all interactive control types
            let types = [
                UIA_ButtonControlTypeId.0,
                UIA_EditControlTypeId.0,
                UIA_HyperlinkControlTypeId.0,
                UIA_ComboBoxControlTypeId.0,
                UIA_CheckBoxControlTypeId.0,
                UIA_RadioButtonControlTypeId.0,
                UIA_TabItemControlTypeId.0,
                UIA_MenuItemControlTypeId.0,
                UIA_ListItemControlTypeId.0,
                UIA_TreeItemControlTypeId.0,
                UIA_SliderControlTypeId.0,
                UIA_DataItemControlTypeId.0,
                UIA_DocumentControlTypeId.0,
            ];

            let mut combined: Option<IUIAutomationCondition> = None;
            for ct in types {
                let var = VARIANT::from(ct);
                if let Ok(cond) = self
                    .automation
                    .CreatePropertyCondition(UIA_ControlTypePropertyId, &var)
                {
                    combined = match combined {
                        None => Some(cond),
                        Some(prev) => self.automation.CreateOrCondition(&prev, &cond).ok(),
                    };
                }
            }
            let Some(cond) = combined else {
                return false;
            };

            let Ok(arr) = root.FindAllBuildCache(TreeScope_Subtree, &cond, &cache_req) else {
                return false;
            };
            let len = arr.Length().unwrap_or(0);
            for i in 0..len {
                if *counter >= opts.max_elements {
                    break;
                }
                let Ok(el) = arr.GetElement(i) else {
                    continue;
                };
                let is_offscreen = el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
                let rect = el.CachedBoundingRectangle().unwrap_or_default();
                let bw = rect.right - rect.left;
                let bh = rect.bottom - rect.top;
                if !opts.include_offscreen && (is_offscreen || bw <= 2 || bh <= 2) {
                    continue;
                }

                let ct = el.CachedControlType().map(|c| c.0).unwrap_or(0);
                let role = control_type_short(ct);
                let name = el
                    .CachedName()
                    .map(|b| clean_str(&b.to_string(), 100))
                    .unwrap_or_default();
                let is_enabled = el.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
                let has_focus = el
                    .CachedHasKeyboardFocus()
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                let is_password = el.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false);

                // Skip unnamed generic list/doc containers unless focused
                if name.is_empty()
                    && !has_focus
                    && (ct == UIA_DocumentControlTypeId.0 || ct == UIA_ListItemControlTypeId.0)
                {
                    continue;
                }

                let value = if is_password {
                    Some("***[REDACTED]***".to_string())
                } else if ct == UIA_EditControlTypeId.0 || ct == UIA_ComboBoxControlTypeId.0 {
                    el.GetCachedPropertyValue(UIA_ValueValuePropertyId)
                        .ok()
                        .map(|v| clean_str(&v.to_string(), 140))
                        .filter(|s| !s.is_empty())
                } else {
                    None
                };

                if let Some(q) = filter_lower {
                    let matched = name.to_lowercase().contains(q)
                        || role.contains(q)
                        || value
                            .as_deref()
                            .map(|v| v.to_lowercase().contains(q))
                            .unwrap_or(false);
                    if !matched {
                        continue;
                    }
                }

                *counter += 1;
                let idx = *counter;
                let id = format!("@e{}", idx);
                let mut line = format!("{} {}", id, role);
                if !name.is_empty() {
                    line.push_str(" \"");
                    line.push_str(&name);
                    line.push('"');
                }
                if let Some(ref v) = value {
                    if v != &name {
                        line.push_str(" val=\"");
                        line.push_str(v);
                        line.push('"');
                    }
                }
                if has_focus {
                    line.push_str(" [focused]");
                }
                if !is_enabled {
                    line.push_str(" [disabled]");
                }
                line.push_str(&format!(
                    " @({},{})",
                    (rect.left + rect.right) / 2,
                    (rect.top + rect.bottom) / 2
                ));

                lines.push(line);
                boxes.push(ElementBox {
                    index: idx,
                    id: id.clone(),
                    role: role.to_string(),
                    name: name.clone(),
                    left: rect.left,
                    top: rect.top,
                    right: rect.right,
                    bottom: rect.bottom,
                });
                self.cache.insert(
                    id,
                    CachedNode {
                        element: el,
                        role: role.to_string(),
                        name,
                        rect,
                        is_password,
                    },
                );
            }
            true
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_element(
        &mut self,
        walker: &IUIAutomationTreeWalker,
        el: &IUIAutomationElement,
        depth: usize,
        indent: usize,
        opts: &SnapshotOptions,
        filter_lower: Option<&str>,
        counter: &mut usize,
        lines: &mut Vec<String>,
        boxes: &mut Vec<ElementBox>,
    ) {
        if depth > opts.max_depth || *counter >= opts.max_elements {
            return;
        }

        let (ct_id, role, name, is_offscreen, is_enabled, has_focus, is_password, rect) = unsafe {
            let ct = el.CurrentControlType().map(|c| c.0).unwrap_or(0);
            let role = control_type_short(ct);
            let name = el
                .CurrentName()
                .map(|b| clean_str(&b.to_string(), 120))
                .unwrap_or_default();
            let is_offscreen = el.CurrentIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
            let is_enabled = el.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
            let has_focus = el
                .CurrentHasKeyboardFocus()
                .map(|b| b.as_bool())
                .unwrap_or(false);
            let is_password = el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false);
            let rect = el.CurrentBoundingRectangle().unwrap_or_default();
            (ct, role, name, is_offscreen, is_enabled, has_focus, is_password, rect)
        };

        let zero_rect = (rect.right - rect.left) <= 0 || (rect.bottom - rect.top) <= 0;
        if !opts.include_offscreen && is_offscreen && zero_rect && depth > 0 {
            return;
        }

        let interactive = is_interactive_control(ct_id);
        let is_container = is_noise_container(ct_id);

        // Read value / toggle / selected only for relevant controls (keeps walk fast)
        let value = if is_password {
            Some("***[REDACTED]***".to_string())
        } else if ct_id == UIA_EditControlTypeId.0
            || ct_id == UIA_ComboBoxControlTypeId.0
            || ct_id == UIA_DocumentControlTypeId.0
            || ct_id == UIA_SliderControlTypeId.0
            || ct_id == UIA_SpinnerControlTypeId.0
        {
            read_value(el)
        } else {
            None
        };

        let toggle_state = if ct_id == UIA_CheckBoxControlTypeId.0 || ct_id == UIA_ButtonControlTypeId.0 {
            read_toggle(el)
        } else {
            None
        };

        let is_selected = if ct_id == UIA_TabItemControlTypeId.0
            || ct_id == UIA_ListItemControlTypeId.0
            || ct_id == UIA_TreeItemControlTypeId.0
            || ct_id == UIA_RadioButtonControlTypeId.0
        {
            read_selected(el)
        } else {
            false
        };

        // Decide whether to emit this node or collapse it
        let should_emit = depth == 0
            || interactive
            || (!is_container && !name.is_empty())
            || value.is_some()
            || has_focus;

        let mut next_indent = indent;

        if should_emit {
            let matches_filter = match filter_lower {
                None => true,
                Some(q) => {
                    name.to_lowercase().contains(q)
                        || role.contains(q)
                        || value
                            .as_deref()
                            .map(|v| v.to_lowercase().contains(q))
                            .unwrap_or(false)
                }
            };

            if matches_filter {
                *counter += 1;
                let id = format!("@e{}", *counter);
                let mut line = String::with_capacity(96);
                for _ in 0..indent.min(8) {
                    line.push_str("  ");
                }
                line.push_str(&id);
                line.push(' ');
                line.push_str(role);

                if !name.is_empty() {
                    line.push_str(" \"");
                    line.push_str(&name);
                    line.push('"');
                }
                if let Some(ref v) = value {
                    if !v.is_empty() && v != &name {
                        line.push_str(" val=\"");
                        line.push_str(v);
                        line.push('"');
                    }
                }
                if let Some(ts) = toggle_state {
                    line.push_str(" [");
                    line.push_str(ts);
                    line.push(']');
                }
                if is_selected {
                    line.push_str(" [selected]");
                }
                if has_focus {
                    line.push_str(" [focused]");
                }
                if !is_enabled {
                    line.push_str(" [disabled]");
                }

                lines.push(line);
                if (rect.right - rect.left) > 2 && (rect.bottom - rect.top) > 2 {
                    boxes.push(ElementBox {
                        index: *counter,
                        id: id.clone(),
                        role: role.to_string(),
                        name: name.clone(),
                        left: rect.left,
                        top: rect.top,
                        right: rect.right,
                        bottom: rect.bottom,
                    });
                }
                self.cache.insert(
                    id,
                    CachedNode {
                        element: el.clone(),
                        role: role.to_string(),
                        name,
                        rect,
                        is_password,
                    },
                );
                next_indent = indent + 1;
            }
        }

        // Traverse children
        let mut child = unsafe { walker.GetFirstChildElement(el).ok() };
        while let Some(c) = child {
            if *counter >= opts.max_elements {
                break;
            }
            self.walk_element(
                walker,
                &c,
                depth + 1,
                next_indent,
                opts,
                filter_lower,
                counter,
                lines,
                boxes,
            );
            child = unsafe { walker.GetNextSiblingElement(&c).ok() };
        }
    }

    fn act(&mut self, req: ActRequest) -> Result<ActResult> {
        let start = Instant::now();
        let node = self
            .cache
            .get(&req.element_id)
            .ok_or_else(|| {
                anyhow!(
                    "Element '{}' not found in cache. Call desktop_snapshot first.",
                    req.element_id
                )
            })?;

        let el = node.element.clone();
        let cached_rect = node.rect;
        let role = node.role.clone();
        let name = node.name.clone();
        let is_password = node.is_password;

        // Refresh live bounding rect if possible
        let rect = unsafe { el.CurrentBoundingRectangle().unwrap_or(cached_rect) };
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;

        // Glide the independent virtual agent cursor to the target element
        if rect.right > rect.left && rect.bottom > rect.top {
            let is_click = matches!(
                req.action.as_str(),
                "click" | "double_click" | "right_click" | "toggle" | "select" | "set_value"
            );
            self.overlay.move_cursor(cx, cy, is_click);
        }

        let (method, message) = match req.action.as_str() {
            "click" => {
                if try_invoke(&el) {
                    ("UIA.InvokePattern", format!("Invoked {} \"{}\"", role, name))
                } else if try_toggle(&el) {
                    ("UIA.TogglePattern", format!("Toggled {} \"{}\"", role, name))
                } else if try_select(&el) {
                    ("UIA.SelectionItemPattern", format!("Selected {} \"{}\"", role, name))
                } else {
                    if let Some(h) = self.last_hwnd {
                        let _ = window::focus_window(h);
                    }
                    let _ = unsafe { el.SetFocus() };
                    input::mouse_click(cx, cy, input::MouseButton::Left, 1)?;
                    ("SendInput.Click", format!("Clicked {} \"{}\" at ({}, {})", role, name, cx, cy))
                }
            }
            "double_click" => {
                if let Some(h) = self.last_hwnd {
                    let _ = window::focus_window(h);
                }
                input::mouse_click(cx, cy, input::MouseButton::Left, 2)?;
                ("SendInput.DoubleClick", format!("Double-clicked {} \"{}\" at ({}, {})", role, name, cx, cy))
            }
            "right_click" => {
                if let Some(h) = self.last_hwnd {
                    let _ = window::focus_window(h);
                }
                input::mouse_click(cx, cy, input::MouseButton::Right, 1)?;
                ("SendInput.RightClick", format!("Right-clicked {} \"{}\" at ({}, {})", role, name, cx, cy))
            }
            "set_value" => {
                let val = req
                    .value
                    .as_deref()
                    .ok_or_else(|| anyhow!("set_value requires 'value' parameter"))?;
                if is_password {
                    return Err(anyhow!(
                        "Refused to write into password field '{}' for safety",
                        req.element_id
                    ));
                }
                if try_set_value(&el, val) {
                    ("UIA.ValuePattern", format!("Set value on {} \"{}\"", role, name))
                } else {
                    if let Some(h) = self.last_hwnd {
                        let _ = window::focus_window(h);
                    }
                    let _ = unsafe { el.SetFocus() };
                    input::mouse_click(cx, cy, input::MouseButton::Left, 1)?;
                    thread::sleep(Duration::from_millis(30));
                    input::send_hotkey("ctrl+a")?;
                    thread::sleep(Duration::from_millis(20));
                    input::type_unicode(val)?;
                    ("SendInput.Type", format!("Typed into {} \"{}\"", role, name))
                }
            }
            "focus" => {
                if let Some(h) = self.last_hwnd {
                    let _ = window::focus_window(h);
                }
                unsafe {
                    el.SetFocus()
                        .map_err(|e| anyhow!("SetFocus failed: {}", e))?;
                }
                ("UIA.SetFocus", format!("Focused {} \"{}\"", role, name))
            }
            "toggle" => {
                if try_toggle(&el) {
                    ("UIA.TogglePattern", format!("Toggled {} \"{}\"", role, name))
                } else {
                    input::mouse_click(cx, cy, input::MouseButton::Left, 1)?;
                    ("SendInput.Click", format!("Clicked to toggle {} \"{}\"", role, name))
                }
            }
            "select" => {
                if try_select(&el) {
                    ("UIA.SelectionItemPattern", format!("Selected {} \"{}\"", role, name))
                } else {
                    input::mouse_click(cx, cy, input::MouseButton::Left, 1)?;
                    ("SendInput.Click", format!("Clicked to select {} \"{}\"", role, name))
                }
            }
            "expand" => {
                if try_expand_collapse(&el, true) {
                    ("UIA.ExpandCollapsePattern", format!("Expanded {} \"{}\"", role, name))
                } else {
                    input::mouse_click(cx, cy, input::MouseButton::Left, 1)?;
                    ("SendInput.Click", format!("Clicked to expand {} \"{}\"", role, name))
                }
            }
            "collapse" => {
                if try_expand_collapse(&el, false) {
                    ("UIA.ExpandCollapsePattern", format!("Collapsed {} \"{}\"", role, name))
                } else {
                    input::mouse_click(cx, cy, input::MouseButton::Left, 1)?;
                    ("SendInput.Click", format!("Clicked to collapse {} \"{}\"", role, name))
                }
            }
            "scroll" => {
                let dir = req.value.as_deref().unwrap_or("down");
                if try_scroll(&el, dir) {
                    ("UIA.ScrollPattern", format!("Scrolled {} on {} \"{}\"", dir, role, name))
                } else {
                    let delta = match dir {
                        "up" | "page_up" => 360,
                        _ => -360,
                    };
                    input::mouse_scroll(cx, cy, delta)?;
                    ("SendInput.Wheel", format!("Wheel-scrolled {} at ({}, {})", dir, cx, cy))
                }
            }
            other => return Err(anyhow!("Unknown action: {}", other)),
        };

        let diff = if req.return_diff {
            thread::sleep(Duration::from_millis(60));
            let snap_opts = SnapshotOptions {
                hwnd: self.last_hwnd,
                diff_only: true,
                ..Default::default()
            };
            self.snapshot(snap_opts).ok().map(|s| s.tree_text)
        } else {
            None
        };

        Ok(ActResult {
            ok: true,
            method: method.to_string(),
            message,
            elapsed_ms: start.elapsed().as_millis(),
            diff,
        })
    }

    fn wait_for(&mut self, req: WaitRequest) -> Result<SnapshotResult> {
        let deadline = Instant::now() + Duration::from_millis(req.timeout_ms.min(30_000));
        let query_lower = req.query.to_lowercase();

        loop {
            let snap = self.snapshot(SnapshotOptions {
                hwnd: req.hwnd,
                max_depth: 12,
                max_elements: 250,
                diff_only: false,
                filter: None,
                include_offscreen: false,
            })?;

            if snap.window_title.to_lowercase().contains(&query_lower)
                || snap.tree_text.to_lowercase().contains(&query_lower)
            {
                return Ok(snap);
            }

            if Instant::now() >= deadline {
                return Err(anyhow!(
                    "Timed out after {}ms waiting for '{}'",
                    req.timeout_ms,
                    req.query
                ));
            }
            thread::sleep(Duration::from_millis(120));
        }
    }
}

fn try_invoke(el: &IUIAutomationElement) -> bool {
    unsafe {
        if let Ok(unk) = el.GetCurrentPattern(UIA_InvokePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationInvokePattern>() {
                return pat.Invoke().is_ok();
            }
        }
        false
    }
}

fn try_set_value(el: &IUIAutomationElement, val: &str) -> bool {
    unsafe {
        if let Ok(unk) = el.GetCurrentPattern(UIA_ValuePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationValuePattern>() {
                let bstr = BSTR::from(val);
                return pat.SetValue(&bstr).is_ok();
            }
        }
        false
    }
}

fn try_toggle(el: &IUIAutomationElement) -> bool {
    unsafe {
        if let Ok(unk) = el.GetCurrentPattern(UIA_TogglePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationTogglePattern>() {
                return pat.Toggle().is_ok();
            }
        }
        false
    }
}

fn try_select(el: &IUIAutomationElement) -> bool {
    unsafe {
        if let Ok(unk) = el.GetCurrentPattern(UIA_SelectionItemPatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationSelectionItemPattern>() {
                return pat.Select().is_ok();
            }
        }
        false
    }
}

fn try_expand_collapse(el: &IUIAutomationElement, expand: bool) -> bool {
    unsafe {
        if let Ok(unk) = el.GetCurrentPattern(UIA_ExpandCollapsePatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationExpandCollapsePattern>() {
                let state = pat.CurrentExpandCollapseState().ok();
                if expand {
                    if state != Some(ExpandCollapseState_Expanded) {
                        return pat.Expand().is_ok();
                    }
                    return true;
                } else {
                    if state != Some(ExpandCollapseState_Collapsed) {
                        return pat.Collapse().is_ok();
                    }
                    return true;
                }
            }
        }
        false
    }
}

fn try_scroll(el: &IUIAutomationElement, dir: &str) -> bool {
    unsafe {
        if let Ok(unk) = el.GetCurrentPattern(UIA_ScrollPatternId) {
            if let Ok(pat) = unk.cast::<IUIAutomationScrollPattern>() {
                let (h, v) = match dir {
                    "up" => (ScrollAmount_NoAmount, ScrollAmount_SmallDecrement),
                    "down" => (ScrollAmount_NoAmount, ScrollAmount_SmallIncrement),
                    "page_up" => (ScrollAmount_NoAmount, ScrollAmount_LargeDecrement),
                    "page_down" => (ScrollAmount_NoAmount, ScrollAmount_LargeIncrement),
                    "left" => (ScrollAmount_SmallDecrement, ScrollAmount_NoAmount),
                    "right" => (ScrollAmount_SmallIncrement, ScrollAmount_NoAmount),
                    _ => (ScrollAmount_NoAmount, ScrollAmount_SmallIncrement),
                };
                return pat.Scroll(h, v).is_ok();
            }
        }
        false
    }
}

fn read_value(el: &IUIAutomationElement) -> Option<String> {
    unsafe {
        let unk = el.GetCurrentPattern(UIA_ValuePatternId).ok()?;
        let pat = unk.cast::<IUIAutomationValuePattern>().ok()?;
        let bstr = pat.CurrentValue().ok()?;
        let s = clean_str(&bstr.to_string(), 160);
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

fn read_toggle(el: &IUIAutomationElement) -> Option<&'static str> {
    unsafe {
        let unk = el.GetCurrentPattern(UIA_TogglePatternId).ok()?;
        let pat = unk.cast::<IUIAutomationTogglePattern>().ok()?;
        let state = pat.CurrentToggleState().ok()?;
        if state == ToggleState_On {
            Some("checked")
        } else if state == ToggleState_Off {
            Some("unchecked")
        } else if state == ToggleState_Indeterminate {
            Some("indeterminate")
        } else {
            None
        }
    }
}

fn read_selected(el: &IUIAutomationElement) -> bool {
    unsafe {
        let Ok(unk) = el.GetCurrentPattern(UIA_SelectionItemPatternId) else {
            return false;
        };
        let Ok(pat) = unk.cast::<IUIAutomationSelectionItemPattern>() else {
            return false;
        };
        pat.CurrentIsSelected().map(|b| b.as_bool()).unwrap_or(false)
    }
}

fn clean_str(s: &str, max_chars: usize) -> String {
    let compact: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if compact.chars().count() > max_chars {
        let mut out: String = compact.chars().take(max_chars).collect();
        out.push('…');
        out
    } else {
        compact
    }
}

fn control_type_short(id: i32) -> &'static str {
    if id == UIA_ButtonControlTypeId.0 {
        "btn"
    } else if id == UIA_EditControlTypeId.0 {
        "input"
    } else if id == UIA_TextControlTypeId.0 {
        "text"
    } else if id == UIA_CheckBoxControlTypeId.0 {
        "chk"
    } else if id == UIA_RadioButtonControlTypeId.0 {
        "radio"
    } else if id == UIA_ComboBoxControlTypeId.0 {
        "combo"
    } else if id == UIA_HyperlinkControlTypeId.0 {
        "link"
    } else if id == UIA_TabControlTypeId.0 {
        "tabs"
    } else if id == UIA_TabItemControlTypeId.0 {
        "tab"
    } else if id == UIA_MenuControlTypeId.0 {
        "menu"
    } else if id == UIA_MenuBarControlTypeId.0 {
        "menubar"
    } else if id == UIA_MenuItemControlTypeId.0 {
        "menuitem"
    } else if id == UIA_ListControlTypeId.0 {
        "list"
    } else if id == UIA_ListItemControlTypeId.0 {
        "item"
    } else if id == UIA_TreeControlTypeId.0 {
        "tree"
    } else if id == UIA_TreeItemControlTypeId.0 {
        "treeitem"
    } else if id == UIA_WindowControlTypeId.0 {
        "win"
    } else if id == UIA_PaneControlTypeId.0 {
        "pane"
    } else if id == UIA_DocumentControlTypeId.0 {
        "doc"
    } else if id == UIA_GroupControlTypeId.0 {
        "group"
    } else if id == UIA_ToolBarControlTypeId.0 {
        "toolbar"
    } else if id == UIA_StatusBarControlTypeId.0 {
        "status"
    } else if id == UIA_TitleBarControlTypeId.0 {
        "titlebar"
    } else if id == UIA_SliderControlTypeId.0 {
        "slider"
    } else if id == UIA_SpinnerControlTypeId.0 {
        "spinner"
    } else if id == UIA_SplitButtonControlTypeId.0 {
        "splitbtn"
    } else if id == UIA_ProgressBarControlTypeId.0 {
        "progress"
    } else if id == UIA_ScrollBarControlTypeId.0 {
        "scrollbar"
    } else if id == UIA_TableControlTypeId.0 || id == UIA_DataGridControlTypeId.0 {
        "table"
    } else if id == UIA_DataItemControlTypeId.0 {
        "row"
    } else if id == UIA_HeaderControlTypeId.0 || id == UIA_HeaderItemControlTypeId.0 {
        "header"
    } else if id == UIA_ImageControlTypeId.0 {
        "img"
    } else if id == UIA_CustomControlTypeId.0 {
        "custom"
    } else {
        "el"
    }
}

fn is_interactive_control(id: i32) -> bool {
    id == UIA_ButtonControlTypeId.0
        || id == UIA_EditControlTypeId.0
        || id == UIA_CheckBoxControlTypeId.0
        || id == UIA_RadioButtonControlTypeId.0
        || id == UIA_ComboBoxControlTypeId.0
        || id == UIA_HyperlinkControlTypeId.0
        || id == UIA_TabItemControlTypeId.0
        || id == UIA_MenuItemControlTypeId.0
        || id == UIA_ListItemControlTypeId.0
        || id == UIA_TreeItemControlTypeId.0
        || id == UIA_SliderControlTypeId.0
        || id == UIA_SpinnerControlTypeId.0
        || id == UIA_SplitButtonControlTypeId.0
        || id == UIA_DataItemControlTypeId.0
}

fn is_noise_container(id: i32) -> bool {
    id == UIA_PaneControlTypeId.0
        || id == UIA_GroupControlTypeId.0
        || id == UIA_CustomControlTypeId.0
        || id == UIA_ToolBarControlTypeId.0
        || id == UIA_TitleBarControlTypeId.0
        || id == UIA_ScrollBarControlTypeId.0
        || id == UIA_TabControlTypeId.0
        || id == UIA_ListControlTypeId.0
        || id == UIA_TreeControlTypeId.0
        || id == UIA_TableControlTypeId.0
        || id == UIA_DataGridControlTypeId.0
        || id == UIA_ImageControlTypeId.0
}

fn strip_id(line: &str) -> &str {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix('@') {
        if let Some(idx) = rest.find(' ') {
            return &rest[idx + 1..];
        }
    }
    trimmed
}

fn compute_line_diff(prev: &[String], curr: &[String]) -> String {
    use std::collections::HashSet;
    let prev_set: HashSet<&str> = prev.iter().map(|s| strip_id(s)).collect();
    let curr_set: HashSet<&str> = curr.iter().map(|s| strip_id(s)).collect();

    let mut out = Vec::new();
    for line in prev {
        if !curr_set.contains(strip_id(line)) {
            out.push(format!("- {}", line.trim_start()));
        }
    }
    for line in curr {
        if !prev_set.contains(strip_id(line)) {
            out.push(format!("+ {}", line.trim_start()));
        }
    }
    if out.is_empty() {
        "No UI changes detected.".to_string()
    } else {
        out.join("\n")
    }
}
