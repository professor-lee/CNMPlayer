use super::api::{COVER_VALIDATION_GATE, CoverGate};
use crate::render::cover_pipeline::CoverKey;
use crate::render::cover_pipeline::CoverPipeline;
use crate::render::cover_pipeline::CoverSource;
use crate::render::cover_pipeline::CoverStatus;
use crate::render::wake::WakeSignal;
use ratatui::Frame;
use ratatui::layout::Rect;
use std::sync::Arc;

/// Layout records visible resources; task admission happens after painting,
/// never inside a widget or while a terminal output buffer is borrowed.
pub(crate) struct CoverPresentation {
    pub(crate) pipeline: CoverPipeline,
    pub(super) format: crate::render::cover_pipeline::Format,
    pub(super) ascii_gate: &'static CoverGate,
    demands: Vec<(CoverKey, Arc<[u8]>)>,
}

impl CoverPresentation {
    pub(super) fn new(wake: WakeSignal) -> Self {
        Self {
            pipeline: CoverPipeline::new(wake),
            format: Default::default(),
            ascii_gate: &COVER_VALIDATION_GATE,
            demands: Vec::new(),
        }
    }

    pub(crate) fn begin_frame(&mut self, config: &crate::data::config::Config) {
        self.format = crate::render::cover_pipeline::Format::from_config(config);
        self.demands.clear();
        self.pipeline.begin_frame();
    }

    pub(super) fn show(
        &mut self,
        frame: &mut Frame,
        key: CoverKey,
        image: &Arc<[u8]>,
        area: Rect,
        source_row: u16,
    ) {
        if self.pipeline.observe(key) == CoverStatus::Loading {
            self.demands.push((key, image.clone()));
        }
        self.pipeline
            .paint(frame.buffer_mut(), area, area, 0, source_row, key);
    }

    pub(crate) fn prepare(&mut self) {
        for (key, image) in self.demands.drain(..) {
            self.pipeline.request(key, &image, CoverSource::Tile);
        }
        self.pipeline.end_frame();
    }

    pub(crate) fn poll(&mut self) -> bool {
        self.pipeline.poll()
    }
}
