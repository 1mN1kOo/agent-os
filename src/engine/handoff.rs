use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::engine::{clipboard, window};

const MAX_EVENTS: usize = 30;

#[derive(Debug, Clone, Serialize)]
pub struct ActivityEvent {
    pub timestamp: DateTime<Utc>,
    pub kind: String,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hwnd: Option<isize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
}

pub struct HandoffTracker {
    events: Arc<Mutex<VecDeque<ActivityEvent>>>,
}

impl HandoffTracker {
    pub fn spawn() -> Self {
        let events = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_EVENTS)));
        let events_bg = Arc::clone(&events);

        let _ = thread::Builder::new()
            .name("agent-os-handoff".into())
            .spawn(move || {
                let mut last_hwnd: Option<isize> = None;
                let mut last_title = String::new();
                let mut last_clip_hash: u64 = 0;

                loop {
                    if let Some(w) = window::get_active_window() {
                        if last_hwnd != Some(w.hwnd) || last_title != w.title {
                            last_hwnd = Some(w.hwnd);
                            last_title = w.title.clone();
                            push_event(
                                &events_bg,
                                ActivityEvent {
                                    timestamp: Utc::now(),
                                    kind: "window_focus".into(),
                                    detail: w.title,
                                    hwnd: Some(w.hwnd),
                                    process: Some(w.process_name),
                                },
                            );
                        }
                    }

                    if !clipboard::is_agent_busy() {
                        if let Ok(clip) = clipboard::get_text() {
                            if !clip.is_empty() {
                                let h = fnv1a_hash(clip.as_bytes());
                                if h != last_clip_hash {
                                    last_clip_hash = h;
                                    let preview: String = clip.chars().take(80).collect();
                                    let suffix = if clip.chars().count() > 80 { "…" } else { "" };
                                    push_event(
                                        &events_bg,
                                        ActivityEvent {
                                            timestamp: Utc::now(),
                                            kind: "clipboard_change".into(),
                                            detail: format!("{}{} ({} chars)", preview.replace('\n', " "), suffix, clip.chars().count()),
                                            hwnd: None,
                                            process: None,
                                        },
                                    );
                                }
                            }
                        }
                    }

                    thread::sleep(Duration::from_millis(400));
                }
            });

        Self { events }
    }

    pub fn recent_events(&self, limit: usize) -> Vec<ActivityEvent> {
        let guard = self.events.lock().unwrap();
        let len = guard.len();
        let skip = len.saturating_sub(limit);
        guard.iter().skip(skip).cloned().collect()
    }
}

fn push_event(buf: &Arc<Mutex<VecDeque<ActivityEvent>>>, ev: ActivityEvent) {
    let mut guard = buf.lock().unwrap();
    if guard.len() >= MAX_EVENTS {
        guard.pop_front();
    }
    guard.push_back(ev);
}

fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}
