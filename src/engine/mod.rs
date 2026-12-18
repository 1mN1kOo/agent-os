pub mod clipboard;
pub mod handoff;
pub mod input;
pub mod live;
pub mod ocr;
pub mod overlay;
pub mod uia;
pub mod vision;
pub mod window;

use anyhow::Result;
use std::sync::Arc;

use handoff::HandoffTracker;
use live::LiveMonitor;
use overlay::ScreenOverlay;
use uia::UiaEngine;

pub struct DesktopEngine {
    pub uia: UiaEngine,
    pub handoff: HandoffTracker,
    pub overlay: ScreenOverlay,
    pub live: LiveMonitor,
}

impl DesktopEngine {
    pub fn new() -> Result<Arc<Self>> {
        let overlay = ScreenOverlay::spawn();
        let uia = UiaEngine::spawn(overlay.clone())?;
        let handoff = HandoffTracker::spawn();
        let live = LiveMonitor::spawn();
        Ok(Arc::new(Self {
            uia,
            handoff,
            overlay,
            live,
        }))
    }
}
