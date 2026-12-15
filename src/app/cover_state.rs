use super::api::{ApiState, CoverGatePermit};
use super::cover_presentation::CoverPresentation;
use super::next_list_generation;
use super::owned_task::SharedTask;
use super::owned_task::peek_shared_future;
use super::owned_task::spawn_shared;
use crate::render::cover_pipeline::CoverKey;
use crate::render::cover_renderer::{decode_tile, render_cover_ascii};
use crate::render::wake::WakeSignal;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::layout::Size;
use ratatui::style::Style;
use ratatui::widgets::Block;
use ratatui::widgets::Paragraph;
use std::ops::Range;
use std::sync::Arc;

pub(super) type CoverFuture = SharedTask<Arc<[u8]>>;

pub(crate) type AsciiFuture = SharedTask<String>;

#[derive(Clone, Default)]
pub(crate) struct CoverFetchState {
    pub(super) url: Option<String>,
    pub(super) image: Option<CoverFuture>,
    pub(crate) ascii: Option<AsciiFuture>,
    pub(super) size: Size,
    identity: u64,
    pub(crate) wake: WakeSignal,
}

impl CoverFetchState {
    pub(crate) fn load(&mut self, api: ApiState, url: String) {
        self.wake = api.wake_signal();
        self.identity = next_list_generation();
        let cover_url = url.clone();
        let fut = Box::pin(async move { api.fetch_tile_cover(&cover_url).await.ok() });
        self.image = Some(spawn_shared(fut, self.wake.clone()));
        self.url = Some(url);
        self.size = Size::ZERO;
        self.ascii = None;
    }

    pub(crate) fn render(
        &mut self,
        frame: &mut Frame,
        covers: &mut CoverPresentation,
        area: Rect,
        text_style: Style,
        bg_style: Option<Style>,
        draw_ascii: bool,
    ) {
        self.render_rows(
            frame,
            covers,
            area,
            area.height,
            0..area.height,
            text_style,
            bg_style,
            draw_ascii,
        );
    }

    /// Partial views copy rows of the full-size prepared surface. Scrolling does
    /// not create additional image geometry, codecs, or cropped cache entries.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_rows(
        &mut self,
        frame: &mut Frame,
        covers: &mut CoverPresentation,
        area: Rect,
        full_rows: u16,
        visible: Range<u16>,
        text_style: Style,
        bg_style: Option<Style>,
        draw_ascii: bool,
    ) {
        let visible_rows = visible
            .end
            .min(full_rows)
            .saturating_sub(visible.start.min(full_rows));
        if area.is_empty() || full_rows == 0 || visible_rows == 0 {
            return;
        }
        let area = Rect {
            height: area.height.min(visible_rows),
            ..area
        };
        if area.is_empty() {
            return;
        }

        if let Some(bg) = bg_style {
            frame.render_widget(Block::default().style(bg), area);
        }

        // 缓存按**整块图**尺寸键控：部分可见时不会每帧重建。
        let size = Size::new(area.width, full_rows);
        if draw_ascii {
            if (self.ascii.is_none() || self.size != size)
                && let Some(bytes) = peek_shared_future(&self.image)
            {
                // Retry only when this tile is drawn again. Offscreen tiles never
                // compete with the next viewport for newly released slots.
                self.ascii = covers
                    .ascii_gate
                    .try_acquire(Some(&self.wake))
                    .map(|permit| {
                        make_ascii_future(bytes.clone(), size, self.wake.clone(), permit)
                    });
                self.size = size;
            }
            let placeholder;
            let ascii = match peek_shared_future(&self.ascii) {
                Some(x) => x.as_str(),
                None => {
                    placeholder = placeholder_cover_ascii(area.width, full_rows, '░');
                    &placeholder
                }
            };
            frame.render_widget(
                Paragraph::new(ascii)
                    .style(text_style)
                    .scroll((visible.start, 0)),
                area,
            );
            return;
        }

        if let Some(image) = peek_shared_future(&self.image) {
            covers.show(
                frame,
                CoverKey {
                    hash: self.identity,
                    format: covers.format,
                    width: area.width,
                    height: full_rows,
                },
                image,
                area,
                visible.start,
            );
        }
    }
}

fn make_ascii_future(
    bytes: Arc<[u8]>,
    size: Size,
    wake: WakeSignal,
    permit: CoverGatePermit<'static>,
) -> AsciiFuture {
    let fut = Box::pin(async move {
        compio::runtime::spawn_blocking(move || {
            let _permit = permit;
            decode_tile(&bytes).map(|img| render_cover_ascii(&img, size.width, size.height))
        })
        .await
        .ok()
        .flatten()
    });
    spawn_shared(fut, wake)
}

fn placeholder_cover_ascii(width: u16, height: u16, ch: char) -> String {
    if width == 0 || height == 0 {
        return String::new();
    }

    let row = ch.to_string().repeat(width as usize);
    let mut out = String::new();
    for _ in 0..height {
        out.push_str(&row);
        out.push('\n');
    }
    out
}
